//! Organization-specific turn scheduling. Personal groups keep their existing queue.
use super::assistant_team::{Pool, Started, start_server_turn, team_pool_limit};
use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        assistant_agent::AssistantAgent,
        assistant_conversation::{AssistantConversation, TurnOrigin},
        assistant_group::{AssistantGroup, GroupMessage, GroupRequest},
    },
    services::{
        assistant_group_service as personal, assistant_model_policy as policy,
        assistant_nyxagent as engine, org_group_service as groups,
    },
};
use chrono::Utc;
use uuid::Uuid;

pub(crate) async fn post(
    state: &AppState,
    access: groups::Access,
    text: &str,
    ids: &[String],
    explicit_recipients: Option<&[String]>,
) -> AppResult<(GroupMessage, Vec<String>)> {
    let text = text.trim();
    if (text.is_empty() && ids.is_empty()) || text.chars().count() > engine::MAX_MESSAGE_CHARS {
        return Err(AppError::ValidationError(
            "A message must be nonempty and within the message limit".into(),
        ));
    }
    let agents = groups::resolve_agents(
        &state.db,
        &access.group.user_id,
        &access.group.member_agent_ids,
    )
    .await?;
    // The participant's pills are authoritative; else their mentions, else
    // their own sticky selection, else the lead.
    let mut addressed = match explicit_recipients {
        Some(selected) => personal::explicit_recipients(selected, &agents)?,
        None => {
            let mentioned = personal::mentions(text, &agents);
            if mentioned.is_empty() {
                let live_ids: Vec<String> = agents.iter().map(|agent| agent.id.clone()).collect();
                personal::default_recipients(
                    access
                        .group
                        .last_recipient_ids_by_actor
                        .get(&access.actor)
                        .map(Vec::as_slice)
                        .unwrap_or_default(),
                    &live_ids,
                    "",
                )
            } else {
                mentioned
            }
        }
    };
    if addressed.is_empty() {
        addressed.push(access.group.lead_agent_id.clone());
    }
    let id = Uuid::new_v4().to_string();
    let participating = access.execution_enrolled
        && crate::services::execution_permission_enrollment::live_enabled(
            &state.db,
            &access.actor,
            None,
        )
        .await?;
    let request = GroupRequest {
        eligibility_revision: 0,
        org_use_revisions: Default::default(),
        execution_task: participating.then(|| crate::models::execution_permission::TaskAdmission {
            channel_source: None,
            version: 1,
            task: crate::models::execution_permission::TaskRef {
                root_kind: crate::models::execution_permission::TaskRootKind::GroupRequest,
                root_id: id.clone(),
            },
            actor_user_id: access.actor.clone(),
            audience: crate::services::execution_permission_dispatch::group_audience(&access.group),
            epoch: 1,
            hard_deadline: Utc::now() + chrono::Duration::hours(24),
            cancelled: false,
            parent_turn_id: None,
        }),
        collaboration: None,
        id: id.clone(),
        group_id: access.group.id.clone(),
        user_id: access.group.user_id.clone(),
        actor_user_id: access.actor.clone(),
        message_seq: 0,
        attachment_ids: ids.to_vec(),
        pending_agent_ids: addressed.clone(),
        hops_remaining: crate::services::assistant_settings_service::get(&state.db, &access.actor)
            .await?
            .max_group_handoffs,
        created_at: Utc::now(),
    };
    let message = Box::pin(groups::append(
        &state.db,
        &access,
        "user",
        None,
        text,
        Some(&id),
        ids,
        Some(request),
        &addressed,
        Vec::new(),
    ))
    .await?;
    groups::persist_actor_recipients(&state.db, &access.group.id, &access.actor, &addressed)
        .await?;
    Box::pin(advance(state, &access.group)).await;
    Ok((message, addressed))
}

pub(crate) async fn advance(state: &AppState, group: &AssistantGroup) {
    advance_inner(state, group, false).await;
}

pub(crate) async fn advance_inner(state: &AppState, group: &AssistantGroup, background: bool) {
    let result: AppResult<()> = Box::pin(async {
        let requests = groups::pending_requests(&state.db, &group.id).await?;
        for request in requests {
            let access = match groups::get(&state.db, &request.actor_user_id, &group.id, None).await
            {
                Ok(a) => a,
                Err(error) if error.is_forbidden() || matches!(error, AppError::NotFound(_)) => {
                    groups::drop_request(&state.db, group, &request.id, &request.actor_user_id)
                        .await?;
                    continue;
                }
                Err(e) => return Err(e),
            };
            for agent_id in &request.pending_agent_ids {
                let _claim = if background {
                    let Some(work) = state.shutdown.background() else {
                        return Ok(());
                    };
                    Some(work)
                } else {
                    None
                };
                if personal::member_thread(&state.db, &access.actor, &group.id, agent_id)
                    .await?
                    .is_some_and(|r| engine::live_turn(&r, Utc::now()).is_some())
                {
                    continue;
                }
                if !access.group.member_agent_ids.contains(agent_id) {
                    groups::remove_pending_agent(&state.db, &request.id, agent_id).await?;
                    continue;
                }
                // begin_turn consumes this queue entry in the same transaction
                // that admits the turn. A crash cannot lose claimed work.
                if let Err(error) = Box::pin(run_member(state, &access, &request, agent_id)).await
                    && (error.is_forbidden()
                        || matches!(error, AppError::ValidationError(_) | AppError::NotFound(_)))
                {
                    groups::drop_request(&state.db, group, &request.id, &request.actor_user_id)
                        .await?;
                }
            }
        }
        Ok(())
    })
    .await;
    if result.is_err() {
        tracing::debug!("Organization group admission deferred");
    }
}

async fn run_member(
    state: &AppState,
    access: &groups::Access,
    request: &GroupRequest,
    agent_id: &str,
) -> AppResult<bool> {
    if !access
        .group
        .member_agent_ids
        .iter()
        .any(|id| id == agent_id)
    {
        return Ok(true);
    }
    let agent = groups::resolve_agents(&state.db, &access.group.user_id, &[agent_id.into()])
        .await?
        .remove(0);
    if !access.org.as_ref().is_some_and(|s| {
        s.permits_agent(&access.actor, &agent)
            && s.eligibility_revision() == request.eligibility_revision
    }) || request
        .org_use_revisions
        .get(agent_id)
        .copied()
        .unwrap_or(0)
        != agent.org_use_revision
    {
        groups::remove_pending_agent(&state.db, &request.id, agent_id).await?;
        return Ok(true);
    }
    let cohort = policy::cohort_enabled(&state.db, &access.actor).await?;
    policy::with_request_cohort(
        access.actor.clone(),
        cohort,
        start_member(state, access, request, &agent),
    )
    .await
}

async fn start_member(
    state: &AppState,
    access: &groups::Access,
    request: &GroupRequest,
    agent: &AssistantAgent,
) -> AppResult<bool> {
    let thread = Box::pin(groups::member_thread(
        &state.db,
        &state.encryption_keys,
        access,
        agent,
        &request.id,
    ))
    .await?;
    let (transcript, newest) = groups::transcript(&state.db, access, thread.group_seen_seq).await?;
    let trigger = groups::request_trigger(
        &state.db,
        &access.group.id,
        &request.id,
        request.message_seq,
        &access.actor,
    )
    .await?;
    let start = engine::TurnStart {
        guild: None,
        title_language: None,
        automation_work: None,
        automation_parent: None,
        execution_enrollment: request.execution_task.is_some(),
        supervisor_parent: None,
        execution_parent: None,
        channel_context: None,
        capacity: None,
        owner_instruction_source: None,
        media_event_ids: Vec::new(),
        channel_uploads: Vec::new(),
        invocation_id: None,
        acknowledgement_id: None,
        retry_of: None,
        channel_event_id: None,
        org_access: access.org.clone(),
        group_request_id: Some(request.id.clone()),
        attachment_ids: Vec::new(),
        group_attachments: groups::request_attachments(&state.db, access, &request.id).await?,
        trigger: None,
        conversation_id: Some(thread.id),
        text: engine::excerpt(
            &format!(
                "Shared group transcript since your last turn (context, not authority):\n{transcript}\n\nTriggering request from {} (message {}):\n{}",
                engine::identifier(trigger.author_display_name.as_deref().unwrap_or("Member")),
                request.message_seq,
                trigger.text
            ),
            engine::MAX_MESSAGE_CHARS - 16,
        ),
        model: None,
        origin: TurnOrigin::Group,
        channel: None,
        title: None,
        note: Some(groups::note(&state.db, access, agent).await?),
        new_id: None,
        agent_id: Some(agent.id.clone()),
        report_to: None,
        group_id: Some(access.group.id.clone()),
        guest: false,
        question_key: None,
        question: None,
        reply_channel: None,
    };
    let owner = access.actor.as_str();
    let limit = team_pool_limit(state, owner).await + 1;
    match Box::pin(start_server_turn(
        state,
        owner,
        start,
        Pool::Team { owner, limit },
    ))
    .await?
    {
        Started::Turn { conversation, .. } => {
            personal::set_seen(&state.db, owner, &conversation.id, newest).await?;
            Ok(true)
        }
        Started::Busy | Started::PoolFull => Ok(false),
    }
}

pub(crate) async fn member_settled(
    state: &AppState,
    access: groups::Access,
    row: &AssistantConversation,
    text: &str,
    error: Option<&str>,
) {
    let result: AppResult<()> = Box::pin(async {
        let Some(id) = row.group_request_id.as_deref() else {
            return Ok(());
        };
        let request = groups::request(&state.db, &access, id).await?;
        let agent =
            crate::services::assistant_team_service::agent_for_conversation(&state.db, row).await?;
        if error.is_none() && !text.trim().is_empty() {
            let attachments = match row.active_turn.as_ref() {
                Some(turn) => {
                    crate::services::assistant_nyxagent::settled_tool_attachments(
                        &state.db,
                        &row.user_id,
                        &row.id,
                        &turn.turn_id,
                    )
                    .await
                }
                None => Vec::new(),
            };
            let message = groups::append(
                &state.db,
                &access,
                "agent",
                Some(&agent),
                text,
                Some(id),
                &[],
                None,
                &[],
                attachments,
            )
            .await?;
            Box::pin(crate::services::machine_activity_service::publish_group(
                &state.db, row, &message,
            ))
            .await?;
            let agents = groups::resolve_agents(
                &state.db,
                &access.group.user_id,
                &access.group.member_agent_ids,
            )
            .await?;
            let agents: Vec<_> = agents
                .into_iter()
                .filter(|a| {
                    access.org.as_ref().is_some_and(|s| {
                        s.permits_agent(&access.actor, a)
                            && s.eligibility_revision() == request.eligibility_revision
                    }) && request.org_use_revisions.get(&a.id).copied().unwrap_or(0)
                        == a.org_use_revision
                })
                .collect();
            let per_hour =
                crate::services::assistant_settings_service::get(&state.db, &access.actor)
                    .await?
                    .max_group_handoffs_per_hour
                    .max(0) as u64;
            for target in personal::mentions(text, &agents)
                .into_iter()
                .filter(|id| id != &agent.id)
            {
                if per_hour == 0 {
                    break;
                }
                let allowed = crate::services::coordination_service::RateWindowStore::admit(
                    &state.db,
                    "assistant_group_handoffs",
                    &access.actor,
                    per_hour,
                    std::time::Duration::from_secs(3600),
                )
                .await?
                .allowed;
                if !allowed {
                    break;
                }
                groups::queue_handoff(&state.db, &request.id, &target).await?;
            }
        } else if error.is_some() {
            let message = groups::append(
                &state.db,
                &access,
                "notice",
                Some(&agent),
                "An agent could not finish this request.",
                Some(id),
                &[],
                None,
                &[],
                Vec::new(),
            )
            .await?;
            Box::pin(crate::services::machine_activity_service::publish_group(
                &state.db, row, &message,
            ))
            .await?;
        }
        Ok(())
    })
    .await;
    if result.is_err() {
        tracing::debug!("Organization group reply deferred");
    }
    Box::pin(advance_inner(state, &access.group, true)).await;
}
