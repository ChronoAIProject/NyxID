//! Guests may reuse an owner-established model route, never choose one.
use super::model_diagnostic::{Reason, refuse};
use super::*;
use crate::models::{
    assistant_agent::{AssistantAgent, OwnerModelRoute},
    assistant_conversation::AssistantConversation,
};

/// Shared recipients run their own model lane. They are deliberately neither
/// owner-route guests nor owners whose callbacks may establish a route.
pub(crate) fn is_shared_chat(chat: &acks::ChatAuthority) -> bool {
    chat.org_agent_access
        .as_ref()
        .is_some_and(|access| access.shared().is_some())
}

pub(crate) fn owner_model_route_allowed(chat: &acks::ChatAuthority) -> bool {
    !chat.guest
        && !is_shared_chat(chat)
        && chat
            .org_agent_access
            .as_ref()
            .is_none_or(|a| a.workspace().is_none())
}

pub(super) async fn conversation(
    db: &Database,
    chat: &acks::ChatAuthority,
) -> AppResult<AssistantConversation> {
    let row = db
        .collection::<AssistantConversation>("assistant_conversations")
        .find_one(doc! {"_id":&chat.conversation_id,"user_id":&chat.user_id,
        "agent_id":&chat.agent_id,"credential_api_key_id":&chat.api_key_id,
        "active_turn.turn_id":&chat.turn_id})
        .await?
        .ok_or(AppError::AssistantTurnRequired)?;
    if row.guest_turn != chat.guest
        || super::super::assistant_nyxagent::live_turn(&row, Utc::now())
            .is_none_or(|turn| turn.stop_requested)
    {
        return Err(AppError::AssistantTurnRequired);
    }
    Ok(row)
}

async fn input(db: &Database, chat: &acks::ChatAuthority) -> AppResult<Option<String>> {
    let mut filter = scope(chat)?;
    filter.insert("kind", "input_admission");
    Ok(db
        .collection::<Document>(COLLECTION)
        .find_one(filter)
        .await?
        .and_then(|row| row.get_str("input_admission").ok().map(str::to_owned)))
}

pub(super) async fn route(
    db: &Database,
    chat: &acks::ChatAuthority,
    profile: &str,
    connection: Option<&str>,
    target: &crate::services::proxy_service::ProxyTarget,
    operation: &Value,
) -> AppResult<OwnerModelRoute> {
    route_for_actor(
        db,
        &chat.user_id,
        Some(&chat.api_key_id),
        profile,
        connection,
        target,
        operation,
    )
    .await
}

pub(crate) async fn route_for_actor(
    db: &Database,
    actor: &str,
    api_key: Option<&str>,
    profile: &str,
    connection: Option<&str>,
    target: &crate::services::proxy_service::ProxyTarget,
    operation: &Value,
) -> AppResult<OwnerModelRoute> {
    // Held execution digests deliberately use a process-local credential MAC.
    // Durable routes instead bind producer-owned credential identities/epochs,
    // which survive replica changes and lazy OAuth token refreshes.
    let credential = if let Some(id) = connection {
        let authority = crate::services::proxy_service::read_connection_authority(db, actor, id)
            .await?
            .ok_or(AppError::GuestModelRouteRequired)?;
        let override_key = if let Some(api_key) = api_key {
            crate::services::proxy_service::read_agent_credential_override_identity(
                db, actor, api_key, id, target,
            )
            .await?
        } else {
            None
        };
        credential_identity(
            &authority,
            override_key.map(|key| (key.api_key_id, key.credential_epoch)),
        )
    } else {
        // The catalog master credential route is identified by its catalog
        // service (bound below); never derive identity from credential material.
        json!({"master": true})
    };
    Ok(bound_route(
        profile, connection, target, operation, credential,
    ))
}

fn credential_identity(
    authority: &crate::services::proxy_service::UserServiceResolution,
    override_key: Option<(String, i64)>,
) -> Value {
    json!({"key":authority.api_key_id,"epoch":authority.credential_epoch,
            "master":authority.master_credential,"revision":authority.master_credential_revision,
            "override":override_key})
}

fn bound_route(
    profile: &str,
    connection: Option<&str>,
    target: &crate::services::proxy_service::ProxyTarget,
    operation: &Value,
    credential: Value,
) -> OwnerModelRoute {
    OwnerModelRoute {
        profile: profile.to_owned(),
        catalog_service_id: target.service.id.clone(),
        connection_id: connection.map(str::to_owned),
        operation: selection_fingerprint(operation),
        execution: digest(
            json!({"version":1,"target":execution_projection_digest(target, false),
            "credential":credential}),
        ),
    }
}

/// The admitted input token bounds model rounds to the same server-started
/// turn, just as for owners. Provider payloads necessarily include evolving
/// context/tool results; this is not a claim that raw prompt bytes are equal.
pub(super) async fn require(
    db: &Database,
    chat: &acks::ChatAuthority,
    connection: Option<&str>,
    target: &crate::services::proxy_service::ProxyTarget,
    operation: &mut Value,
) -> AppResult<()> {
    if is_shared_chat(chat) {
        return refuse(db, chat, Reason::SharedChat).await;
    }
    let row = conversation(db, chat).await?;
    let Some(admitted) = input(db, chat).await? else {
        return refuse(db, chat, Reason::NoAdmission).await;
    };
    if operation
        .get("input_admission")
        .is_some_and(|value| value != &json!(admitted))
    {
        return refuse(db, chat, Reason::NoAdmission).await;
    }
    operation["input_admission"] = json!(admitted);
    let Some(agent) = db
        .collection::<AssistantAgent>("assistant_agents")
        .find_one(doc! {"_id":&chat.agent_id,"user_id":row.agent_owner_id.as_deref().unwrap_or(&chat.user_id),"destroyed_at":null})
        .await?
    else {
        return refuse(db, chat, Reason::AgentUnavailable).await;
    };
    let setup_route = crate::services::assistant_guest_model_setup::recorded_route(
        db,
        &chat.user_id,
        &chat.agent_id,
        &row.model,
    )
    .await?;
    if let Some(bound) = &setup_route
        && *bound == route(db, chat, &row.model, connection, target, operation).await?
    {
        return Ok(());
    }
    if let Some(bound) = row.owner_model_route.as_deref().or_else(|| {
        agent
            .owner_model_route
            .as_deref()
            .filter(|bound| bound.profile == row.model)
    }) {
        let actual = match route(db, chat, &row.model, connection, target, operation).await {
            Ok(route) => route,
            Err(AppError::GuestModelRouteRequired) => {
                return refuse(db, chat, Reason::ConnectionNotPlatform).await;
            }
            Err(error) => return Err(error),
        };
        if bound == &actual {
            return Ok(());
        }
        return refuse(db, chat, Reason::RouteMismatch).await;
    }
    let reason = if setup_route.is_some() {
        Reason::RouteMismatch
    } else {
        Reason::OwnerSetupRequired
    };
    refuse(db, chat, reason).await
}

#[derive(serde::Deserialize)]
struct ActiveRoute {
    thread: AssistantConversation,
    agent: AssistantAgent,
    service: UserService,
}

/// Only a direct, active platform route without an override can use this
/// bounded join. The fallback handles missing evidence, other owners, large
/// documents and overrides, including their normal refusal semantics.
async fn active_route(
    db: &Database,
    chat: &acks::ChatAuthority,
    id: &str,
) -> AppResult<Option<ActiveRoute>> {
    let mut input = scope(chat)?;
    input.extend(
        doc! {"kind":"input_admission","$expr":{"$eq":[{"$type":"$input_admission"},"string"]}},
    );
    let mut attempt = scope(chat)?;
    attempt.extend(doc! {"kind":"model_attempt","active":true});
    let user = &chat.user_id;
    let key = &chat.api_key_id;
    let pipeline = [
        doc! {"$match":input},
        doc! {"$limit":1},
        doc! {"$project":{"_id":1}},
        doc! {"$lookup":{"from":COLLECTION,"pipeline":[{"$match":attempt},{"$limit":1},{"$project":{"_id":1}}],"as":"attempt"}},
        doc! {"$match":{"attempt.0":{"$exists":true}}},
        doc! {"$lookup":{"from":"assistant_conversations","pipeline":[{"$match":{
        "_id":&chat.conversation_id,"user_id":user,"agent_id":&chat.agent_id,
        "credential_api_key_id":key,"active_turn.turn_id":&chat.turn_id,
        "$or":[{"agent_owner_id":null},{"agent_owner_id":user}]}}],"as":"thread"}},
        doc! {"$unwind":"$thread"},
        doc! {"$lookup":{"from":"assistant_agents","pipeline":[{"$match":{
        "_id":&chat.agent_id,"user_id":user,"destroyed_at":null}}],"as":"agent"}},
        doc! {"$unwind":"$agent"},
        doc! {"$lookup":{"from":"user_services","pipeline":[{"$match":{
        "_id":id,"user_id":user,"is_active":true}}],"as":"service"}},
        doc! {"$unwind":"$service"},
        doc! {"$lookup":{"from":"agent_service_bindings","pipeline":[{"$match":{
        "api_key_id":key,"user_service_id":id,"user_id":user}},{"$limit":1},{"$project":{"_id":1}}],"as":"overrides"}},
        doc! {"$match":{"overrides.0":{"$exists":false},"$expr":{"$lt":[{"$bsonSize":"$$ROOT"},16*1024*1024]}}},
    ];
    let Some(row) = db
        .collection::<Document>(COLLECTION)
        .aggregate(pipeline)
        .with_type::<ActiveRoute>()
        .await?
        .try_next()
        .await?
    else {
        return Ok(None);
    };
    if row.thread.guest_turn != chat.guest
        || super::super::assistant_nyxagent::live_turn(&row.thread, Utc::now())
            .is_none_or(|turn| turn.stop_requested)
    {
        return Err(AppError::AssistantTurnRequired);
    }
    Ok((row
        .thread
        .agent_owner_id
        .as_ref()
        .is_none_or(|owner| owner == user)
        && crate::services::platform_key_service::binding(&row.service) == "platform")
        .then_some(row))
}

/// Only normal owner model admission establishes a route. Each thread retains
/// its exact owner-established route; matching agent profiles also establish
/// the shared default for new threads. Guests never learn from their callback.
pub(super) async fn remember_owner(
    db: &Database,
    chat: &acks::ChatAuthority,
    connection: Option<&str>,
    target: &crate::services::proxy_service::ProxyTarget,
    operation: &Value,
) -> AppResult<()> {
    if !owner_model_route_allowed(chat) || !chat.turn_live || chat.turn_stopped {
        return Ok(());
    }
    let joined = if let Some(id) = connection
        && super::authority::personal_reader(chat)
        && crate::services::proxy_service::uses_server_held_master(target)
    {
        Box::pin(active_route(db, chat, id)).await?
    } else {
        None
    };
    let (row, agent, bound) = if let Some(ActiveRoute {
        thread,
        agent,
        service,
    }) = joined
    {
        let authority = Box::pin(crate::services::proxy_service::direct_route_metadata(
            db,
            &chat.user_id,
            service,
        ))
        .await?;
        let credential = credential_identity(&authority, None);
        let bound = bound_route(&thread.model, connection, target, operation, credential);
        (thread, agent, bound)
    } else {
        if input(db, chat).await?.is_none() {
            return Ok(());
        }
        // Ordinary raw inference and tool calls outside the engine's model attempt
        // retain their behavior but cannot establish the agent's runtime route.
        let mut attempt = scope(chat)?;
        attempt.extend(doc! {"kind":"model_attempt","active":true});
        if db
            .collection::<Document>(COLLECTION)
            .find_one(attempt)
            .await?
            .is_none()
        {
            return Ok(());
        }
        let row = conversation(db, chat).await?;
        let agent_filter = doc! {"_id":&chat.agent_id,"user_id":row.agent_owner_id.as_deref().unwrap_or(&chat.user_id),"destroyed_at":null};
        let Some(agent) = db
            .collection::<AssistantAgent>("assistant_agents")
            .find_one(agent_filter.clone())
            .await?
        else {
            return Ok(());
        };
        // Preserve deliberate per-thread profiles and legacy channel defaults.
        // A different profile establishes only this thread's route, not the agent's.
        let bound = route(db, chat, &row.model, connection, target, operation).await?;
        (row, agent, bound)
    };
    let agent_filter = doc! {"_id":&chat.agent_id,"user_id":row.agent_owner_id.as_deref().unwrap_or(&chat.user_id),"destroyed_at":null};
    if row.owner_model_route.as_deref() == Some(&bound)
        && (agent.model != row.model || agent.owner_model_route.as_deref() == Some(&bound))
    {
        return Ok(());
    }
    let value = bson::to_bson(&bound)
        .map_err(|_| AppError::Internal("Model route binding failed".into()))?;
    let context = (db.clone(), chat.clone(), agent_filter, row.model, value);
    crate::services::transaction_service::run_db_only(db, &context, |tx, (db, chat, agent_filter, profile, value)| {
        Box::pin(async move {
            crate::services::erasure_admission::fence_in_session(db, &chat.user_id, tx).await?;
            let live = db.collection::<Document>("assistant_conversations").update_one(
                doc! {"_id":&chat.conversation_id,"user_id":&chat.user_id,"agent_id":&chat.agent_id,
                    "credential_api_key_id":&chat.api_key_id,"model":profile,"active_turn.turn_id":&chat.turn_id,
                    "guest_turn":false,"active_turn.stop_requested":false},
                doc! {"$inc":{"owner_model_route_fence":1_i64},"$set":{"owner_model_route":value}}).session(&mut *tx).await?;
            if live.matched_count != 1 { return Err(AppError::AssistantTurnRequired); }
            // An organization member's exact model identity belongs to that
            // acting person, never an org-wide default for other members.
            if agent_filter.get_str("user_id")==Ok(chat.user_id.as_str()) {
                let mut filter = agent_filter.clone();
                filter.insert("model", profile);
                db.collection::<Document>("assistant_agents").update_one(filter,
                    doc! {"$set":{"owner_model_route":value}}).session(tx).await?;
            }
            Ok(())
        })
    }).await
}

#[tokio::test]
async fn active_route_excludes_chat_overrides_and_destroyed_agents() {
    use crate::services::assistant_authority_tests::{connected, orchestrator_fixture};
    let f = orchestrator_fixture("active_route_guards").await;
    let db = &f.state.db;
    let id = connected(db, &f.owner, "model", "https://example.com").await;
    db.collection::<Document>("user_services")
        .update_one(
            doc! {"_id":&id},
            doc! {"$set":{"credential_binding":"platform"}},
        )
        .await
        .unwrap();
    begin_model_attempt(db, &f.row).await.unwrap();
    let eligible = async || active_route(db, &f.chat, &id).await.unwrap().is_some();
    assert!(eligible().await);
    let overrides = db.collection::<Document>("agent_service_bindings");
    let inserted = overrides.insert_one(doc!{
        "_id":uuid::Uuid::new_v4().to_string(),"api_key_id":&f.chat.api_key_id,
        "user_id":&f.owner,"user_service_id":&id,"user_api_key_id":uuid::Uuid::new_v4().to_string(),
        "created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()
    }).await.unwrap();
    assert!(!eligible().await);
    overrides
        .delete_one(doc! {"_id":inserted.inserted_id})
        .await
        .unwrap();
    assert!(eligible().await);
    let update = db
        .collection::<Document>("assistant_agents")
        .update_one(
            doc! {"_id":&f.chat.agent_id},
            doc! {"$set":{"destroyed_at":bson::DateTime::now()}},
        )
        .await
        .unwrap();
    assert_eq!(update.modified_count, 1);
    assert!(!eligible().await);
    db.drop().await.unwrap();
}
