use bson::Document;
use chrono::Utc;

use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::assistant_conversation::TurnOrigin,
    services::{
        assistant_group_service as groups,
        assistant_group_task::{self as tasks, DeadlineDisposition, Job, JobRole},
        assistant_nyxagent::{MAX_MESSAGE_CHARS, TurnStart, excerpt},
        assistant_team_service as team, trigger_schedule as schedules,
    },
};

use super::assistant_team::{Pool, Started, start_server_turn, team_pool_limit};

pub(super) async fn run(state: &AppState, document: &Document) -> AppResult<()> {
    let job = Job::new(document)?;
    let Some(task) = job.pending(&state.db).await? else {
        return schedules::reschedule(&state.db, document, None).await;
    };
    if job.expired(Utc::now()) {
        return tasks::refuse(&state.db, &job, DeadlineDisposition::Unavailable).await;
    }
    let deadline = job.role == JobRole::Deadline;
    let (conversation_id, group_id) = if deadline {
        let agent = match team::agent(&state.db, &job.owner, &job.agent).await {
            Ok(agent) if agent.user_id == job.owner && agent.destroyed_at.is_none() => agent,
            Ok(_) | Err(AppError::NotFound(_) | AppError::Forbidden(_)) => {
                return tasks::refuse(&state.db, &job, DeadlineDisposition::Unavailable).await;
            }
            Err(error) => return Err(error),
        };
        let home = team::home_thread(&state.db, &state.encryption_keys, &agent).await?;
        (Some(home.id), None)
    } else {
        let member = groups::member_thread(&state.db, &job.owner, &job.group, &job.agent).await?;
        (member.map(|row| row.id), Some(job.group.clone()))
    };

    let prompt = tasks::prompt(&state.db, &job, &task).await?;
    let start = TurnStart {
        guild: None,
        title_language: None,
        automation_work: None,
        automation_parent: None,
        execution_enrollment: false,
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
        org_access: None,
        attachment_ids: Vec::new(),
        group_request_id: None,
        group_attachments: Vec::new(),
        trigger: None,
        conversation_id,
        text: excerpt(&prompt, MAX_MESSAGE_CHARS - 16),
        model: None,
        origin: if deadline {
            TurnOrigin::Orchestrator
        } else {
            TurnOrigin::Group
        },
        channel: None,
        title: Some("Group task".into()),
        note: None,
        new_id: None,
        agent_id: Some(job.agent.clone()),
        report_to: None,
        group_id,
        guest: false,
        question_key: None,
        question: None,
        reply_channel: None,
    };
    let limit = team_pool_limit(state, &job.owner).await
        + u32::from(deadline || job.agent == task.coordinator_agent_id);
    let attempt = start_server_turn(
        state,
        &job.owner,
        start,
        Pool::Team {
            owner: &job.owner,
            limit,
        },
    );
    match Box::pin(tasks::with_job(job.clone(), attempt)).await {
        Ok(Started::Turn { .. }) => Ok(()), // The admission transaction consumed this job.
        Ok(Started::Busy | Started::PoolFull) | Err(AppError::AssistantTurnActive) => {
            schedules::reschedule(&state.db, document, Some(job.retry_at(Utc::now()))).await
        }
        Err(AppError::TriggerRateLimited) => {
            tasks::refuse(&state.db, &job, DeadlineDisposition::BudgetExhausted).await
        }
        Err(
            AppError::AssistantTurnRequired
            | AppError::NotFound(_)
            | AppError::Forbidden(_)
            | AppError::ValidationError(_)
            | AppError::BadRequest(_),
        ) => tasks::refuse(&state.db, &job, DeadlineDisposition::Unavailable).await,
        Err(error) => Err(error),
    }
}
