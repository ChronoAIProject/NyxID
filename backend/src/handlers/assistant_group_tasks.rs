//! First-party owner controls for a personal group's deadline tasks.
use axum::{
    Json,
    extract::{Path, State},
};
use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::{
    AppState,
    errors::AppResult,
    models::assistant_group_task::{DeadlineDisposition, GroupTask, TaskStatus, TerminalActor},
    mw::auth::AuthUser,
    services::{assistant_group_task as tasks, assistant_nyxagent},
};

#[derive(Serialize)]
pub struct AssigneeResponse {
    agent_id: String,
    delivery_message_id: Option<String>,
}

#[derive(Serialize)]
pub struct ProposalMemberResponse {
    id: String,
    name: String,
}

#[derive(Serialize)]
pub struct ProposalResponse {
    can_approve: bool,
    unavailable_reason: Option<&'static str>,
    id: String,
    intent_digest: String,
    assignees: Vec<ProposalMemberResponse>,
    reviewer: ProposalMemberResponse,
    deliverables: Vec<String>,
    completion_criteria: String,
    due_at: DateTime<Utc>,
    timezone: String,
    status: String,
    task_id: Option<String>,
    created_at: DateTime<Utc>,
    decided_at: Option<DateTime<Utc>>,
}

impl From<crate::models::assistant_group_task::TaskProposal> for ProposalResponse {
    fn from(proposal: crate::models::assistant_group_task::TaskProposal) -> Self {
        let member =
            |member: crate::models::assistant_group_task::ProposalMember| ProposalMemberResponse {
                id: member.id,
                name: member.name,
            };
        let deadline_passed = proposal.contract.due_at <= Utc::now();
        Self {
            can_approve: proposal.status == "pending" && !deadline_passed,
            unavailable_reason: (proposal.status == "pending" && deadline_passed)
                .then_some("deadline_passed"),
            id: proposal.id,
            intent_digest: proposal.intent_digest,
            assignees: proposal.assignees.into_iter().map(member).collect(),
            reviewer: member(proposal.reviewer),
            deliverables: proposal.contract.deliverables,
            completion_criteria: proposal.contract.completion_criteria,
            due_at: proposal.contract.due_at,
            timezone: proposal.contract.timezone,
            status: proposal.status,
            task_id: proposal.task_id,
            created_at: proposal.created_at,
            decided_at: proposal.decided_at,
        }
    }
}

pub async fn decide_proposal(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((group, source)): Path<(String, String)>,
    Json(input): Json<tasks::proposal::Decision>,
) -> AppResult<Json<ProposalResponse>> {
    let owner = owner(&state, &auth).await?;
    let proposal = tasks::proposal::decide(&state.db, &owner, &group, &source, input).await?;
    Ok(Json(proposal.into()))
}

#[derive(Serialize)]
pub struct TaskResponse {
    id: String,
    group_id: String,
    coordinator_agent_id: String,
    reviewer_agent_id: String,
    assignees: Vec<AssigneeResponse>,
    deliverables: Vec<String>,
    completion_criteria: String,
    due_at: DateTime<Utc>,
    timezone: String,
    status: TaskStatus,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    source_message_id: String,
    review_message_id: Option<String>,
    deadline_checked_at: Option<DateTime<Utc>>,
    deadline_disposition: Option<DeadlineDisposition>,
    terminal_actor: Option<TerminalActor>,
    terminal_message_id: Option<String>,
}

impl From<GroupTask> for TaskResponse {
    fn from(task: GroupTask) -> Self {
        Self {
            id: task.id,
            group_id: task.group_id,
            coordinator_agent_id: task.coordinator_agent_id,
            reviewer_agent_id: task.reviewer_agent_id,
            assignees: task
                .assignees
                .into_iter()
                .map(|assignee| AssigneeResponse {
                    agent_id: assignee.agent_id,
                    delivery_message_id: assignee.delivery_message_id,
                })
                .collect(),
            deliverables: task.deliverables,
            completion_criteria: task.completion_criteria,
            due_at: task.due_at,
            timezone: task.timezone,
            status: task.status,
            created_at: task.created_at,
            updated_at: task.updated_at,
            source_message_id: task.source_message_id,
            review_message_id: task.review_message_id,
            deadline_checked_at: task.deadline_checked_at,
            deadline_disposition: task.deadline_disposition,
            terminal_actor: task.terminal_actor,
            terminal_message_id: task.terminal_message_id,
        }
    }
}

async fn owner(state: &AppState, auth: &AuthUser) -> AppResult<String> {
    super::login_client_context::require_first_party_human(auth)?;
    let owner = auth.user_id.to_string();
    assistant_nyxagent::require_enabled(&state.db, &owner).await?;
    Ok(owner)
}

#[derive(Serialize)]
pub struct TaskList {
    tasks: Vec<TaskResponse>,
}

pub async fn list(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(group): Path<String>,
) -> AppResult<Json<TaskList>> {
    let owner = owner(&state, &auth).await?;
    let rows = tasks::list(&state.db, &owner, &group).await?;
    Ok(Json(TaskList {
        tasks: rows.into_iter().map(TaskResponse::from).collect(),
    }))
}

pub async fn get(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((group, task)): Path<(String, String)>,
) -> AppResult<Json<TaskResponse>> {
    let owner = owner(&state, &auth).await?;
    Ok(Json(
        tasks::get(&state.db, &owner, &group, &task).await?.into(),
    ))
}

pub async fn create(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(group): Path<String>,
    Json(body): Json<tasks::CreateTask>,
) -> AppResult<Json<TaskResponse>> {
    let owner = owner(&state, &auth).await?;
    Ok(Json(
        tasks::create(&state.db, &owner, &group, body).await?.into(),
    ))
}

pub async fn update(
    State(state): State<AppState>,
    auth: AuthUser,
    Path((group, task)): Path<(String, String)>,
    Json(body): Json<tasks::UpdateTask>,
) -> AppResult<Json<TaskResponse>> {
    let owner = owner(&state, &auth).await?;
    Ok(Json(
        tasks::update(&state.db, &owner, &group, &task, body)
            .await?
            .into(),
    ))
}
