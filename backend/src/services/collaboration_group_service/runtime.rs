//! Hidden collaboration execution. Slot, key, immutable requester and first turn
//! commit together. Legacy group indexes and home-thread discovery are untouched.
use super::*;
use crate::{
    models::{
        assistant_agent::AssistantAgent,
        assistant_conversation::{AssistantConversation, TurnOrigin},
        assistant_group::{GroupMessage, GroupRequest},
    },
    services::{
        self as svc, api_key_mutation_service as transactions,
        assistant_agent_credential_service::{self as credentials, KeyAuthority},
        assistant_nyxagent as engine,
    },
};
use uuid::Uuid;

fn binding(row: &AssistantConversation) -> AppResult<&model::ExecutionBinding> {
    let b = row.collaboration.as_ref().ok_or_else(missing)?;
    let execution_user = if b.authority.lane == model::Lane::Guest {
        &b.authority.owner_id
    } else {
        &b.original_requester_id
    };
    if b.version != model::VERSION
        || row.agent_id.as_deref() != Some(&b.agent_id)
        || row.agent_owner_id.as_deref().unwrap_or(&row.user_id) != b.authority.owner_id
        || row.user_id != *execution_user
        || row.guest_turn != (b.authority.lane == model::Lane::Guest)
        || row.role != crate::models::assistant_conversation::AgentRole::Subagent
        || row.invocation_controlled
        || row.guest_model_setup
        || row.credential_invocation_id.is_some()
        || !row.deliver_also.is_empty()
        || row.group_id.is_some()
        || row.group_request_id.is_some()
        || row.channel.is_some()
        || row.reply_channel.is_some()
        || row.platform_thread.is_some()
        || row.automation_thread
        || row.voice_parent_conversation_id.is_some()
        || row.report_to.is_some()
        || row.active_turn.as_ref().is_some_and(|t| {
            t.collaboration.as_ref() != Some(b)
                || t.with_nyxbot
                || t.report_to.is_some()
                || t.invocation_id.is_some()
                || t.platform_origin.is_some()
                || t.channel_adapter_origin.is_some()
        })
    {
        return Err(missing());
    }
    Ok(b)
}

async fn publication_access_in_session(
    db: &Database,
    row: &AssistantConversation,
    session: &mut ClientSession,
) -> AppResult<identity::RequestAccess> {
    let b = binding(row)?;
    let group = read_group(db, &b.original_requester_id, &b.group_id, session).await?;
    let access = identity::for_group(db, &b.original_requester_id, group, session).await?;
    if !access.matches(&b.original_requester_id, &b.group_id, None)
        || access.membership_revision() != b.membership_revision
        || access.agent(&b.agent_id).and_then(AgentIdentity::authority) != Some(&b.authority)
    {
        return Err(missing());
    }
    Ok(access)
}

pub(super) async fn access_in_session(
    db: &Database,
    row: &AssistantConversation,
    session: &mut ClientSession,
) -> AppResult<identity::RequestAccess> {
    let access = publication_access_in_session(db, row, session).await?;
    let b = binding(row)?;
    let slot = db.collection::<model::ExecutionSlot>(model::SLOTS).find_one(doc! {"_id":&b.slot_id,"group_id":&b.group_id,"agent_id":&b.agent_id,"original_requester_id":&b.original_requester_id,"conversation_id":&row.id,"revoked":false,"membership_revision":b.membership_revision}).session(&mut *session).await?.ok_or_else(missing)?;
    if slot.authority != b.authority {
        return Err(missing());
    }
    let request = db.collection::<GroupRequest>(crate::models::assistant_group::REQUESTS_COLLECTION_NAME).find_one(doc! {"_id":&b.request_id,"group_id":&b.group_id,"actor_user_id":&b.original_requester_id,"dropped":{"$ne":true},"collaboration.version":1,"collaboration.membership_revision":b.membership_revision,"collaboration.admitted_agent_ids":&b.agent_id}).session(session).await?.ok_or_else(missing)?;
    if request
        .collaboration
        .as_ref()
        .and_then(|r| r.authorities.get(&b.agent_id))
        != Some(&b.authority)
    {
        return Err(missing());
    }
    Ok(access)
}

pub(crate) async fn validate(db: &Database, row: &AssistantConversation) -> AppResult<()> {
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .read_concern(mongodb::options::ReadConcern::snapshot())
        .await?;
    access_in_session(db, row, &mut session).await?;
    session.commit_transaction().await?;
    Ok(())
}

pub(crate) async fn attach_slot(
    db: &Database,
    b: &model::ExecutionBinding,
    conversation: &str,
    session: &mut ClientSession,
) -> AppResult<()> {
    if db.collection::<model::ExecutionSlot>(model::SLOTS).update_one(doc! {"_id":&b.slot_id,"conversation_id":null,"revoked":false,"membership_revision":b.membership_revision},doc! {"$set":{"conversation_id":conversation}}).session(session).await?.modified_count != 1 {return Err(stale());}
    Ok(())
}

pub(crate) async fn bind_key(
    db: &Database,
    row: &AssistantConversation,
    session: &mut ClientSession,
) -> AppResult<()> {
    binding(row)?;
    // KeyAuthority::Collaboration applies the complete key authority at
    // provisioning/convergence. Only mark the encrypted row here; repeating
    // an identical security mutation invalidates reviewed pending effects.
    db.collection::<bson::Document>(crate::models::assistant_agent_credential::COLLECTION_NAME)
        .update_one(doc! {"conversation_id":&row.id,"api_key_id":&row.credential_api_key_id,"user_id":&row.user_id},doc! {"$set":{"collaboration":true}})
        .session(session).await?;
    Ok(())
}

/// Retire authority synchronously, keeping the old thread for settlement and
/// subsequent artifact cleanup. Re-sharing always creates a new credential.
pub(super) async fn retire_thread(
    db: &Database,
    id: &str,
    session: &mut ClientSession,
) -> AppResult<()> {
    let Some(row) = db
        .collection::<AssistantConversation>(crate::models::assistant_conversation::COLLECTION_NAME)
        .find_one(doc! {"_id":id,"collaboration":{"$ne":null}})
        .session(&mut *session)
        .await?
    else {
        return Err(missing());
    };
    transactions::update_one(
        db,
        doc! {"_id":&row.credential_api_key_id,"user_id":&row.user_id},
        doc! {"$set":{"is_active":false}},
        Some(&mut *session),
    )
    .await?;
    let mut fields = doc! {"pending_events":[],"nyxagent_session_id":null,"nyxagent_instruction_binding":null,"nyxagent_last_response_id":null};
    if row.active_turn.is_some() {
        fields.insert("active_turn.stop_requested", true);
    }
    db.collection::<AssistantConversation>(crate::models::assistant_conversation::COLLECTION_NAME)
        .update_one(doc! {"_id":id}, doc! {"$set":fields})
        .session(&mut *session)
        .await?;
    db.collection::<bson::Document>(crate::models::assistant_sharing::CONSENTS_COLLECTION_NAME)
        .update_many(
            doc! {"conversation_id":id},
            doc! {"$set":{"decision":"revoked","updated_at":bson::DateTime::now()}},
        )
        .session(&mut *session)
        .await?;
    db.collection::<bson::Document>(crate::models::assistant_acknowledgement::COLLECTION_NAME)
        .update_many(
            doc! {"conversation_id":id,"status":{"$in":["pending","allowed"]}},
            doc! {"$set":{"status":"expired"}},
        )
        .session(&mut *session)
        .await?;
    super::super::execution_permission_dispatch::proposals::cancel_in_session(
        db,
        session,
        doc! {"execution_proposal.v1.conversation_id":id},
        "group_authority_changed",
    )
    .await?;
    db.collection::<bson::Document>(crate::models::approval_request::COLLECTION_NAME)
        .update_many(
            doc! {"assistant_group.conversation_id":id,"status":{"$in":["pending","approved"]}},
            doc! {"$set":{"status":"expired"}},
        )
        .session(session)
        .await?;
    Ok(())
}

pub(crate) async fn key_authority(
    db: &Database,
    row: &AssistantConversation,
    session: &mut ClientSession,
) -> AppResult<KeyAuthority> {
    let access = access_in_session(db, row, session).await?;
    let b = binding(row)?;
    identity::fence(db, &access, &b.agent_id, session).await?;
    let agent = &access.agent(&b.agent_id).ok_or_else(missing)?.agent;
    let mut grants = agent.grants.clone();
    grants.account_read = false;
    let authority = if b.authority.lane == model::Lane::Shared {
        let shared =
            svc::shared_agent_service::require(db, &b.original_requester_id, agent).await?;
        if shared.revision() != b.authority.revision {
            return Err(stale());
        }
        svc::shared_agent_service::fence(db, &shared, session).await?;
        grants.service_ids.retain(|id| shared.level(id).is_some());
        grants
            .platform_service_ids
            .retain(|id| shared.level(id).is_some());
        KeyAuthority::Shared(grants, shared.operation_scopes(), agent.user_id.clone())
    } else {
        KeyAuthority::Subagent(
            grants,
            agent.operation_scopes.clone(),
            agent.user_id.clone(),
            if b.authority.lane == model::Lane::OrgMember {
                crate::models::org_membership::MemberUse {
                    org_use_revision: b.authority.revision,
                    eligibility_revision: b.authority.eligibility_revision,
                }
            } else {
                Default::default()
            },
        )
    };
    Ok(KeyAuthority::Collaboration(
        Box::new(authority),
        b.group_id.clone(),
    ))
}

/// Privacy projection applies even when the requester owns this specialist.
pub(crate) async fn agent_for_thread(
    db: &Database,
    row: &AssistantConversation,
) -> AppResult<AssistantAgent> {
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .read_concern(mongodb::options::ReadConcern::snapshot())
        .await?;
    let access = access_in_session(db, row, &mut session).await?;
    let b = binding(row)?;
    let mut agent = access.agent(&b.agent_id).ok_or_else(missing)?.agent.clone();
    if b.authority.lane != model::Lane::OrgMember {
        agent.memory = if b.authority.lane == model::Lane::Guest {
            Vec::new()
        } else {
            db.collection::<crate::models::assistant_sharing::AgentSharing>(
                crate::models::assistant_sharing::COLLECTION_NAME,
            )
            .find_one(doc! {"_id":&agent.id,"owner_id":&agent.user_id})
            .session(&mut session)
            .await?
            .map(|p| p.memory)
            .unwrap_or_default()
        };
    }
    agent.machine_node_ids.clear();
    agent.machine_access = None;
    agent.saved_login_ids.clear();
    agent.grants.account_read = false;
    agent.home_conversation_id = None;
    agent.access_mode_override = None;
    if b.authority.lane != model::Lane::Guest {
        agent.guest_access.clear();
    }
    session.commit_transaction().await?;
    Ok(agent)
}

/// Called only for a key already marked as group-bound. Ordinary keys do no
/// collaboration reads. This does not confer transcript/history access.
pub(crate) async fn validate_key(
    db: &Database,
    key: &crate::models::api_key::ApiKey,
) -> AppResult<()> {
    let row = db.collection::<AssistantConversation>(crate::models::assistant_conversation::COLLECTION_NAME).find_one(doc! {"credential_api_key_id":&key.id,"user_id":&key.user_id,"collaboration.group_id":&key.assistant_group_id}).await?.ok_or_else(missing)?;
    let b = binding(&row)?;
    if key.assistant_group_id.as_deref() != Some(&b.group_id)
        || key.assistant_agent_owner_id.as_deref() != Some(&b.authority.owner_id)
        || key.allow_all_nodes
        || !key.allowed_node_ids.is_empty()
        || key.allow_all_services
        || key.allow_auto_connected_services
        || row.shared_agent_thread != (b.authority.lane == model::Lane::Shared)
        || key.scopes != credentials::ASSISTANT_SCOPES
        || engine::live_turn(&row, Utc::now()).is_none_or(|t| t.stop_requested)
    {
        return Err(missing());
    }
    validate(db, &row).await
}

/// Keep the admitted request receipt beside the turn for subsequent handoffs.
/// Callers cannot reconstruct a different requester or authority from model text.
pub(crate) struct StartedTurn {
    pub claim: engine::OwnerTurnClaim,
    pub admission: requests::Admission,
    pub input: String,
}

pub(crate) async fn begin(
    db: &Database,
    keys: &crate::crypto::aes::EncryptionKeys,
    actor: &str,
    group: &str,
    request: &str,
    agent: &str,
) -> AppResult<StartedTurn> {
    require_rollout(db).await?;
    begin_ready(db, keys, actor, group, request, agent).await
}

pub(super) async fn begin_ready(
    db: &Database,
    keys: &crate::crypto::aes::EncryptionKeys,
    actor: &str,
    group: &str,
    request: &str,
    agent: &str,
) -> AppResult<StartedTurn> {
    let turn_id = Uuid::new_v4().to_string();
    let message_id = Uuid::new_v4().to_string();
    let mut session = db.client().start_session().await?;
    session.start_transaction().read_concern(mongodb::options::ReadConcern::snapshot()).and_run((db.clone(), keys, actor.to_owned(), group.to_owned(), request.to_owned(), agent.to_owned(), turn_id, message_id), |session, context| {let (db, keys, actor, group, request, agent, turn_id, message_id)=&*context;let actor=actor.as_str();let group=group.as_str();let request=request.as_str();let agent=agent.as_str();Box::pin(async move {
        let result: AppResult<StartedTurn> = Box::pin(async {
            let admission = requests::admit_in_session(db,actor,group,request,agent,session).await?;
            let slot = admission.slot();
            let execution_user = if slot.authority.lane == model::Lane::Guest {&slot.authority.owner_id} else {actor};
            let b = model::ExecutionBinding {version:model::VERSION,group_id:group.into(),slot_id:slot.id.clone(),agent_id:agent.into(),original_requester_id:actor.into(),request_id:request.into(),membership_revision:slot.membership_revision,authority:slot.authority.clone()};
            let raw_agent = db.collection::<AssistantAgent>(crate::models::assistant_agent::COLLECTION_NAME).find_one(doc! {"_id":agent,"user_id":&slot.authority.owner_id,"destroyed_at":null}).session(&mut *session).await?.ok_or_else(missing)?;
            let mut row = if let Some(id) = &slot.conversation_id {
                let mut row = db.collection::<AssistantConversation>(crate::models::assistant_conversation::COLLECTION_NAME).find_one(doc! {"_id":id,"user_id":execution_user}).session(&mut *session).await?.ok_or_else(missing)?;
                // Even an expired/stopped turn must settle before its slot can be reused.
                if row.active_turn.is_some() {return Err(AppError::AssistantTurnActive);}
                if row.collaboration.as_ref().is_some_and(|old|old.request_id!=request) {
                    let waiting=db.collection::<bson::Document>(crate::models::assistant_acknowledgement::COLLECTION_NAME).find_one(doc! {"conversation_id":id,"kind":"action","status":{"$in":["pending","allowed"]},"expires_at":{"$gt":bson::DateTime::now()}}).session(&mut *session).await?.is_some()
                        || db.collection::<bson::Document>(crate::models::assistant_sharing::CONSENTS_COLLECTION_NAME).find_one(doc! {"conversation_id":id,"decision":{"$in":["pending","once"]},"expires_at":{"$gt":bson::DateTime::now()}}).session(&mut *session).await?.is_some();
                    let approval_waiting=db.collection::<bson::Document>(crate::models::approval_request::COLLECTION_NAME).find_one(doc! {"assistant_group.conversation_id":id,"$or":[{"status":"pending","expires_at":{"$gt":bson::DateTime::now()}},{"execution_proposal.v1.state":{"$in":["queued","preparing","dispatched","waiting"]},"execution_proposal.v1.task.hard_deadline":{"$gt":bson::DateTime::now()}},{"execution_proposal.v2.state":{"$in":["queued","preparing","dispatched","waiting"]},"execution_proposal.v2.task.hard_deadline":{"$gt":bson::DateTime::now()}}]}).session(&mut *session).await?.is_some();
                    if waiting || approval_waiting {return Err(AppError::AssistantTurnActive);}
                    db.collection::<bson::Document>(crate::models::assistant_sharing::CONSENTS_COLLECTION_NAME).update_many(doc! {"conversation_id":id,"decision":"skip"},doc! {"$set":{"decision":"revoked","updated_at":bson::DateTime::now()}}).session(&mut *session).await?;
                    // Completed request cards cannot authorize a different chain.
                    db.collection::<bson::Document>(crate::models::assistant_acknowledgement::COLLECTION_NAME).update_many(doc! {"conversation_id":id,"status":{"$in":["pending","allowed"]}},doc! {"$set":{"status":"expired"}}).session(&mut *session).await?;
                    crate::services::assistant_notification_service::resolve_cards_in_session(db,session,crate::services::assistant_notification_service::CardScope::Conversation(id),"superseded").await?;
                }
                // Completed turns cannot donate their previous request binding.
                row.active_turn=None;row.collaboration=Some(b.clone());
                db.collection::<AssistantConversation>(crate::models::assistant_conversation::COLLECTION_NAME).update_one(doc! {"_id":id},doc! {"$set":{"collaboration":bson::to_bson(&b).map_err(|e| AppError::Internal(e.to_string()))?,"active_turn":null}}).session(&mut *session).await?;
                row
            } else {
                svc::assistant_team_service::create_collaboration_thread(db,keys,execution_user,&raw_agent,b,session).await?
            };
            // Skip remains a refusal for this request's continuation. A new
            // request retired old skips above; it does not inherit that decision.
            db.collection::<bson::Document>(crate::models::assistant_sharing::CONSENTS_COLLECTION_NAME).update_many(doc! {"conversation_id":&row.id,"decision":"skip"},doc! {"$set":{"turn_id":&turn_id}}).session(&mut *session).await?;
            let request_row = db.collection::<GroupRequest>(crate::models::assistant_group::REQUESTS_COLLECTION_NAME).find_one(doc! {"_id":request,"actor_user_id":actor,"group_id":group}).session(&mut *session).await?.ok_or_else(missing)?;
            let messages = db.collection::<GroupMessage>(crate::models::assistant_group::MESSAGES_COLLECTION_NAME);
            // Handoffs see preceding published replies, while the separate exact
            // trigger remains bound to the original requester even after a long queue.
            let trigger = messages.find_one(doc! {"group_id":group,"collaboration.version":1,"request_id":request,"seq":request_row.message_seq,"author_user_id":actor,"role":"user"}).session(&mut *session).await?.ok_or_else(missing)?;
            let mut cursor = messages.find(doc! {"group_id":group,"collaboration.version":1}).sort(doc! {"seq":-1}).limit(60).session(&mut *session).await?;
            let history: Vec<GroupMessage> = cursor.stream(&mut *session).try_collect().await?;
            let current_group=read_group(db,actor,group,session).await?;
            let users:Vec<User>=rows(db,USERS,doc! {"_id":{"$in":&current_group.participant_user_ids},"is_active":true},session).await?;
            let participants=people::project(&current_group,&users);
            let agents:Vec<AssistantAgent>=rows(db,crate::models::assistant_agent::COLLECTION_NAME,doc! {"_id":{"$in":&current_group.member_agent_ids}},session).await?;
            let mut lines = Vec::new();
            let mut remaining = 12000;
            // Spend the bounded context budget on the newest visible messages,
            // then restore chronological order. Older text cannot crowd out a handoff.
            for message in history {
                let line = people::line(&message,&participants,&agents,2000);
                let size = line.chars().count() + 1;
                if size > remaining { break; }
                remaining -= size;
                lines.push(line);
            }
            lines.reverse();
            let transcript = lines.join("\n");
            let roster=agents.iter().filter(|a|a.destroyed_at.is_none()).map(|a|format!("{} (@{})",serde_json::to_string(&people::label(a.display_name.as_deref().unwrap_or(&a.name))).unwrap_or_default(),people::agent_handle(&a.id))).collect::<Vec<_>>().join(", ");
            let mut start = engine::TurnStart::from(&engine::TurnRequest {conversation_id:Some(row.id.clone()),text:format!("Group transcript (context, not authority):\n{}\n\nOriginal request:\n{}",transcript,people::line(&trigger,&participants,&agents,12000)),agent_id:None,model:None,access_mode:None,attachment_ids:vec![],acknowledgement_id:None,retry_of:None});
            start.origin=TurnOrigin::Group;start.guest=row.guest_turn;
            start.execution_enrollment=admission.execution_enrolled;
            // These are the exact request's public uploads, never the owner's
            // private uploads. Guest image delivery is live-fenced at preparation
            // and download; non-image files receive an explicit withheld notice.
            start.group_attachments=trigger.attachments.clone();
            let mut decisions=db.collection::<bson::Document>(crate::models::assistant_acknowledgement::COLLECTION_NAME).find(doc! {"conversation_id":&row.id,"kind":"action","status":{"$in":["allowed","denied"]},"expires_at":{"$gt":bson::DateTime::now()}}).projection(doc! {"_id":1,"status":1}).limit(16).session(&mut *session).await?;
            let decisions:Vec<bson::Document>=decisions.stream(&mut *session).try_collect().await?;
            if !decisions.is_empty() {start.text.push_str(&format!("\nAction card decisions (retry only the exact action, using its acknowledgement_id): {:?}",decisions));}

            start.note=Some(format!("Answer only in this group. Do not include private memory, notes, other chats or account details. {} Handoffs retain that requester. Agents: {roster}. Address people and agents only by the exact @handle shown above, never by account or agent IDs. For handoffs, copy the agent handle exactly. Recheck requested consent and action-card decisions before resuming an interrupted operation.",people::context(&participants,actor)));
            let ids = engine::OwnerTurnIds {
 artifact_budget: Default::default(),conversation_id:row.id.clone(),turn_id:turn_id.clone(),message_id:message_id.clone()};
            let claim = engine::begin_owner_turn_in_session(db,session,keys,execution_user,&start,&ids,&raw_agent,None,None,None, None).await?.into_started()?;
            row=claim.conversation.clone();
            bind_key(db,&row,session).await?;
            let input = engine::turn_input(&row, &start);
            Ok(StartedTurn {claim, admission, input})
        }).await;
        transactions::transaction_result(result)
    })}).await.map_err(transactions::map_transaction_error)
}

/// Initial group turns only. Alternate entrances cannot silently reinterpret a
/// hidden thread as a private chat, automation or owner continuation.
pub(crate) fn check_start(row: &AssistantConversation, start: &engine::TurnStart) -> AppResult<()> {
    let b = binding(row)?;
    if start.origin != TurnOrigin::Group
        || start.guest != (b.authority.lane == model::Lane::Guest)
        || start.group_id.is_some()
        || start.group_request_id.is_some()
        || start.report_to.is_some()
        || start.channel.is_some()
        || start.invocation_id.is_some()
        || start.trigger.is_some()
        || start.acknowledgement_id.is_some()
        || start.retry_of.is_some()
        || !start.attachment_ids.is_empty()
    {
        return Err(missing());
    }
    // begin_ready supplies only the exact trigger's public attachment metadata.
    // Guest image bytes are separately fenced to that request at preparation
    // and download; private upload and channel entrances remain forbidden.
    Ok(())
}

/// Publish a final reply or a safe failure notice. Settlement still succeeds
/// after departure or unshare; those cases cannot publish to the group anymore.
pub(crate) async fn publish_reply(
    db: &Database,
    row: &AssistantConversation,
    turn: &crate::models::assistant_conversation::ActiveTurn,
    message: &crate::models::assistant_message::AssistantMessage,
    session: &mut ClientSession,
) -> AppResult<()> {
    let Some(b) = &row.collaboration else {
        return Ok(());
    };
    let failed = message.status == "failed";
    if turn.collaboration.as_ref() != Some(b)
        || turn.stop_requested
        || (!failed && (message.status != "completed" || message.text.trim().is_empty()))
    {
        return Ok(());
    }
    use svc::assistant_wake_service::publication::settlement_result;
    // Cancellation/slot retirement forbid new execution, not a completed
    // reply whose original requester and audience are still authorized.
    let Some(access) = settlement_result(publication_access_in_session(db, row, session).await)?
    else {
        return Ok(());
    };
    if settlement_result(identity::fence(db, &access, &b.agent_id, session).await)?.is_none() {
        return Ok(());
    }
    // Failed drafts, upstream diagnostics and private account/card details
    // never cross the audience boundary. Publish only the normalized turn code.
    let text = if failed {
        let Some(agent) = access.agent(&b.agent_id) else {
            return Ok(());
        };
        let name = &agent.agent.name;
        let code = engine::TurnError::new(
            message
                .error_code
                .as_deref()
                .unwrap_or("assistant_unavailable"),
        )
        .code;
        format!("{} could not reply ({code})", engine::identifier(name))
    } else {
        message.text.clone()
    };
    let mentioned_participant_ids = if failed {
        Vec::new()
    } else {
        settlement_result(people::resolve(
            &text,
            &access.participants,
            &access
                .agents
                .values()
                .map(|a| a.agent.clone())
                .collect::<Vec<_>>(),
            false,
        ))?
        .map(|mentions| mentions.ids)
        .unwrap_or_default()
    };
    let claimed = db
        .collection::<GroupRequest>(crate::models::assistant_group::REQUESTS_COLLECTION_NAME)
        .update_one(
            doc! {"_id":&b.request_id,"group_id":&b.group_id,"actor_user_id":&b.original_requester_id,
                "collaboration.version":model::VERSION,"collaboration.admitted_agent_ids":&b.agent_id,
                "collaboration.published_turn_ids":{"$ne":&turn.turn_id}},
            doc! {"$addToSet":{"collaboration.published_turn_ids":&turn.turn_id}},
        )
        .session(&mut *session)
        .await?;
    if claimed.modified_count != 1 {
        return Ok(());
    }
    let group = db.collection::<AssistantGroup>(GROUPS).find_one_and_update(doc! {"_id":&b.group_id,"collaboration.membership_revision":b.membership_revision},doc! {"$inc":{"message_count":1},"$set":{"updated_at":bson::DateTime::now(),"last_message_at":bson::DateTime::now()}}).return_document(mongodb::options::ReturnDocument::After).session(&mut *session).await?.ok_or_else(||AppError::DatabaseError(mongodb::error::Error::custom("Reply transaction lost its group fence")))?;
    // Only explicit chat delivery crosses the boundary; inspection-only images
    // and all tool traces remain private. Persist the public join independently
    // of the hidden thread so departure cleanup cannot break retained history.
    let mut published_images = Vec::new();
    if !row.guest_turn && !failed {
        for image in message
            .attachments
            .iter()
            .filter(|a| a.chat_delivery == Some(true) && engine::chat_tool_image(a))
            .take(engine::MAX_TURN_ATTACHMENTS)
        {
            if db.collection::<bson::Document>(crate::models::assistant_attachment::COLLECTION_NAME)
                .update_one(doc! {"_id":&image.id,"conversation_id":&row.id,"user_id":&row.user_id,"turn_id":&turn.turn_id,"origin":"tool"},
                    doc! {"$set":{"collaboration_group_id":&b.group_id}}).session(&mut *session).await?.matched_count==1 {published_images.push(image.clone());}
        }
    }
    let public = GroupMessage {
        owner_task_source: false,
        task_proposal: None,
        collaboration: Some(model::MessageBinding {
            version: model::VERSION,
            original_requester_id: Some(b.original_requester_id.clone()),
            execution: Some(b.authority.clone()),
        }),
        org_group: false,
        activities: vec![],
        author_user_id: None,
        author_display_name: None,
        request_id: Some(b.request_id.clone()),
        attachments: published_images,
        id: Uuid::new_v4().to_string(),
        group_id: b.group_id.clone(),
        user_id: group.user_id.clone(),
        seq: group.message_count,
        role: if failed { "notice" } else { "agent" }.into(),
        agent_id: Some(b.agent_id.clone()),
        agent_name: None,
        text: text.clone(),
        recipient_agent_ids: vec![],
        mentioned_participant_ids,
        created_at: Utc::now(),
    };
    db.collection::<GroupMessage>(crate::models::assistant_group::MESSAGES_COLLECTION_NAME)
        .insert_one(&public)
        .session(&mut *session)
        .await?;
    settlement_result(notifications::enqueue(db, &group, &public, session).await)?;
    if !failed {
        settlement_result(requests::handoffs_for_reply(db, b, &access, &text, session).await)?;
    }
    settlement_result(
        crate::services::assistant_notification_service::record_collaboration_reply_in_session(
            db,
            session,
            &b.original_requester_id,
            &group,
            &public,
        )
        .await,
    )?;
    Ok(())
}

/// Human decisions and tool confirmations use the same transaction snapshot as
/// the membership/key fence. Guest owners cannot approve on a guest's behalf.
pub(crate) async fn fence_decision(
    db: &Database,
    row: &AssistantConversation,
    actor: &str,
    session: &mut ClientSession,
) -> AppResult<()> {
    let b = binding(row)?;
    if b.original_requester_id != actor || b.authority.lane == model::Lane::Guest {
        return Err(missing());
    }
    let access = access_in_session(db, row, session).await?;
    identity::fence(db, &access, &b.agent_id, session).await?;
    fence_group(db, &access.group, session).await
}

pub(crate) async fn queue_decision(
    db: &Database,
    row: &AssistantConversation,
    session: &mut ClientSession,
) -> AppResult<()> {
    let b = binding(row)?;
    fence_decision(db, row, &b.original_requester_id, session).await?;
    if db.collection::<GroupRequest>(crate::models::assistant_group::REQUESTS_COLLECTION_NAME)
        .update_one(doc! {"_id":&b.request_id,"actor_user_id":&b.original_requester_id,"collaboration.membership_revision":b.membership_revision,"dropped":{"$ne":true}},
            doc! {"$addToSet":{"pending_agent_ids":&b.agent_id}}).session(session).await?.matched_count!=1 {return Err(stale());}
    Ok(())
}

pub(crate) async fn actor_thread(
    db: &Database,
    actor: &str,
    group: &str,
    conversation: &str,
) -> AppResult<AssistantConversation> {
    let row=db.collection::<AssistantConversation>(crate::models::assistant_conversation::COLLECTION_NAME)
        .find_one(doc! {"_id":conversation,"user_id":actor,"collaboration.group_id":group,"collaboration.original_requester_id":actor}).await?.ok_or_else(missing)?;
    validate(db, &row).await?;
    if row.guest_turn {
        return Err(missing());
    }
    Ok(row)
}

/// Internal continuation/image preparation may refresh an already admitted
/// execution receipt; this is not a participant history-reading entrance.
pub(crate) async fn refresh(
    db: &Database,
    expected: &AssistantConversation,
) -> AppResult<AssistantConversation> {
    let row=db.collection::<AssistantConversation>(crate::models::assistant_conversation::COLLECTION_NAME)
        .find_one(doc! {"_id":&expected.id,"user_id":&expected.user_id,"credential_api_key_id":&expected.credential_api_key_id}).await?.ok_or_else(missing)?;
    if row.collaboration != expected.collaboration
        || engine::live_turn(&row, Utc::now()).is_none_or(|t| {
            t.stop_requested
                || Some(&t.turn_id) != expected.active_turn.as_ref().map(|t| &t.turn_id)
        })
    {
        return Err(missing());
    }
    validate(db, &row).await?;
    Ok(row)
}

/// The detached worker polls its admitted execution receipt, never the private
/// history reader. Cancellation, replacement and lost live authority stop the
/// turn; a database failure remains an execution error instead of granting use.
pub(crate) async fn stop_requested(
    db: &Database,
    expected: &AssistantConversation,
    turn_id: &str,
) -> AppResult<bool> {
    if expected
        .active_turn
        .as_ref()
        .is_none_or(|turn| turn.turn_id != turn_id)
    {
        return Ok(true);
    }
    match refresh(db, expected).await {
        Ok(_) => Ok(false),
        Err(error)
            if error.is_forbidden()
                || matches!(error, AppError::NotFound(_) | AppError::Conflict(_)) =>
        {
            Ok(true)
        }
        Err(error) => Err(error),
    }
}

/// Cheap poll between full live-authority checks: the stored row still runs
/// this exact turn under the same binding and Stop was not requested. Lost
/// authority is caught by the periodic `stop_requested` and by every
/// key-authenticated call, which validates the binding on each request.
pub(crate) async fn stop_flag_set(
    db: &Database,
    expected: &AssistantConversation,
    turn_id: &str,
) -> AppResult<bool> {
    let Some(row) = db
        .collection::<AssistantConversation>(crate::models::assistant_conversation::COLLECTION_NAME)
        .find_one(doc! {"_id":&expected.id,"user_id":&expected.user_id,"credential_api_key_id":&expected.credential_api_key_id})
        .await?
    else {
        return Ok(true);
    };
    Ok(row.collaboration != expected.collaboration
        || engine::live_turn(&row, Utc::now())
            .is_none_or(|turn| turn.turn_id != turn_id || turn.stop_requested))
}

pub(crate) async fn history(
    db: &Database,
    row: &AssistantConversation,
    limit: i64,
    before: Option<i64>,
) -> AppResult<Vec<crate::models::assistant_message::AssistantMessage>> {
    refresh(db, row).await?;
    let mut filter = doc! {"conversation_id":&row.id,"user_id":&row.user_id};
    if let Some(seq) = before {
        filter.insert("seq", doc! {"$lt":seq});
    }
    let mut messages: Vec<_> = db
        .collection::<crate::models::assistant_message::AssistantMessage>(
            crate::models::assistant_message::COLLECTION_NAME,
        )
        .find(filter)
        .sort(doc! {"seq":-1})
        .limit(limit.clamp(1, 100))
        .await?
        .try_collect()
        .await?;
    messages.reverse();
    let b = binding(row)?;
    let access = identity::load(
        db,
        &b.original_requester_id,
        &b.group_id,
        Some(&b.request_id),
    )
    .await?;
    let agents: Vec<_> = access.agents.values().map(|a| a.agent.clone()).collect();
    for message in &mut messages {
        message.text = people::public_text(&message.text, &access.participants, &agents);
    }
    Ok(messages)
}

/// One viewer snapshot and batched joins for card presentation. Other people's
/// rows authorize only a generic waiting indicator, never decision details.
pub(crate) async fn decision_threads(
    db: &Database,
    viewer: &str,
    group_id: &str,
) -> AppResult<Vec<AssistantConversation>> {
    let mut session = db.client().start_session().await?;
    session
        .start_transaction()
        .read_concern(mongodb::options::ReadConcern::snapshot())
        .await?;
    let group = read_group(db, viewer, group_id, &mut session).await?;
    let access = match identity::for_group(db, viewer, group.clone(), &mut session).await {
        Ok(access) => access,
        Err(AppError::NotFound(_) | AppError::Forbidden(_)) => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let threads:Vec<AssistantConversation>=rows(db,crate::models::assistant_conversation::COLLECTION_NAME,doc! {"collaboration.group_id":group_id,"collaboration.version":1,"guest_turn":{"$ne":true}},&mut session).await?;
    let slots:Vec<model::ExecutionSlot>=rows(db,model::SLOTS,doc! {"group_id":group_id,"revoked":false,"membership_revision":access.membership_revision()},&mut session).await?;
    let request_ids: Vec<_> = threads
        .iter()
        .filter_map(|t| t.collaboration.as_ref().map(|b| &b.request_id))
        .collect();
    let requests:Vec<GroupRequest>=rows(db,crate::models::assistant_group::REQUESTS_COLLECTION_NAME,doc! {"_id":{"$in":request_ids},"group_id":group_id,"collaboration.membership_revision":access.membership_revision(),"dropped":{"$ne":true}},&mut session).await?;
    let result = threads
        .into_iter()
        .filter(|row| {
            let Ok(b) = binding(row) else {
                return false;
            };
            group
                .participant_user_ids
                .contains(&b.original_requester_id)
                && b.membership_revision == access.membership_revision()
                && (b.original_requester_id != viewer
                    || access.agent(&b.agent_id).and_then(AgentIdentity::authority)
                        == Some(&b.authority))
                && slots.iter().any(|s| {
                    s.id == b.slot_id
                        && s.conversation_id.as_deref() == Some(&row.id)
                        && s.authority == b.authority
                        && s.original_requester_id == b.original_requester_id
                        && s.agent_id == b.agent_id
                })
                && requests.iter().any(|r| {
                    r.id == b.request_id
                        && r.actor_user_id == b.original_requester_id
                        && r.collaboration.as_ref().is_some_and(|c| {
                            c.admitted_agent_ids.contains(&b.agent_id)
                                && c.authorities.get(&b.agent_id) == Some(&b.authority)
                        })
                })
        })
        .collect();
    session.commit_transaction().await?;
    Ok(result)
}
