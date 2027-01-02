//! The pinned client's high-level methods collect the entire reply (including errors).
//! Use its operation table, IDs, input types and pages with a streaming size limit.
use std::time::Duration;

use guild_client::contract::{
    ask::{Answer, AnswerAsk, AskBody, AskState, Choice, Verdict},
    common::{
        Actor, Assignee, Fence, Leader, Limits, Page, Party, Revision, Timestamp, UpdateLimits,
        UpdateWorkspaceLimits, WorkspaceLimits,
    },
    ids::{
        AgentId, AskId, CommentId, ContractId, DepartmentId, GuidanceId, MemberId, RunId,
        RuntimeId, WorkItemId, WorkspaceId,
    },
    lifecycle::Status,
    operation::{EventOrder, Method, OPERATIONS, Repeat},
    org::{
        CreateDepartment, CreateWorkspace, FindWorkspaces, Lifecycle, OrganizationAccess, Owner,
        Role, Routing, UpdateDepartment, UpdateWorkspace,
    },
    runtime::{
        AgentAccess, AgentOwner, AgentRemoval, AgentState, ArchiveAgentQuery, DeliveryState,
        MayStart, Scope, StartFor,
    },
    work::{
        Assign, Close, CloseAs, CreateComment, CreateWorkItem, Hold, Resume, ReviewPolicy,
        RunState, UpdateWorkItem,
    },
};
use reqwest::{RequestBuilder, StatusCode, header};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use super::{
    AppState, Person, Uuid,
    spending::{Credits, Spend},
};
use crate::errors::AppError;

pub(super) mod actions;
mod activity;
pub(crate) mod cma;
mod computer;
mod connection;
pub(super) mod contract;
pub(crate) mod cost;
pub(crate) mod delegated;
pub(crate) mod erasure;
mod guidance;
mod invitations;
mod leadership;
mod leave;
mod map;
pub(crate) mod needs;
pub(crate) mod panel;
pub(super) mod provision;
pub(crate) mod recurring;
pub(super) mod roles;
mod search;
pub(super) mod starts;
mod switches;
mod workflows;
pub(crate) use search::Search;

const PAGE_SIZE: usize = 30;
pub(super) const MAX_REPLY: usize = 2 * 1024 * 1024;

#[derive(Debug, PartialEq)]
pub(crate) enum Error {
    Reason(StatusCode, &'static str),
    RetryAfter(StatusCode, &'static str, Duration),
    Invalid,
    SpendCeiling(Option<u64>),
    RequestBody {
        path: String,
        reason: &'static str,
        expected: Value,
    },
    Plan {
        path: String,
        reason: &'static str,
        hint: Option<String>,
    },
    Refused,
    Missing,
    Conflict,
    Changed,
    Busy,
    Unavailable,
}

impl From<AppError> for Error {
    fn from(error: AppError) -> Self {
        match error {
            AppError::Forbidden(_) => Self::Refused,
            _ => Self::Unavailable,
        }
    }
}

#[derive(Clone, Copy)]
enum ResponseContext {
    Workflow,
    Answer,
    WorkStats,
    SetReview,
    Copy,
}

impl Error {
    // The remote detail is developer text. Only public problem codes may reach the UI.
    fn problem(status: StatusCode, bytes: &[u8], context: Option<ResponseContext>) -> Self {
        #[derive(Deserialize)]
        struct Problem {
            code: String,
            limit: Option<guild_client::contract::ask::StopReason>,
            #[serde(default)]
            current: Value,
            #[serde(default)]
            errors: Vec<guild_client::contract::error::FieldError>,
            conflict: Option<guild_client::contract::error::Conflict>,
        }
        let fallback = Self::status(status);
        let Ok(problem) = parse::<Problem>(bytes) else {
            return fallback;
        };
        if status == StatusCode::CONFLICT
            && problem.code == "not_independent"
            && matches!(context, Some(ResponseContext::Workflow))
            && let Some(field) = problem
                .errors
                .iter()
                .find(|e| e.field.starts_with("/roles/") && workflows::field(&e.field))
        {
            return Self::RequestBody {
                path: field.field.clone(),
                reason: "not_independent",
                expected: Value::Null,
            };
        }
        if matches!(status.as_u16(), 400 | 422)
            && let Some(field) = problem.errors.iter().find(|e| match context {
                Some(ResponseContext::Workflow) => workflows::field(&e.field),
                Some(ResponseContext::Answer) => {
                    matches!(e.field.as_str(), "/answer/text" | "/answer/note")
                }
                _ => false,
            })
        {
            return Self::RequestBody {
                path: field.field.clone(),
                reason: "invalid_value",
                expected: Value::Null,
            };
        }
        if matches!(status.as_u16(), 400 | 422)
            && let Some(e) = problem
                .errors
                .iter()
                .find(|e| e.field == "/limits/max_spend_micros_per_period")
        {
            // Guild supplies no structured maximum on refusal. Accept only
            // its bounded integer suffix, never forward arbitrary field text.
            let maximum = e
                .message
                .strip_prefix(
                    "is over what this deployment allows a workspace in this period, which is ",
                )
                .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|s| s.parse::<u64>().ok())
                .filter(|n| *n <= guild_client::contract::common::HIGHEST);
            return Self::SpendCeiling(maximum);
        }
        if matches!(status.as_u16(), 400 | 422)
            && let Some(source) = context
            && problem
                .errors
                .iter()
                .any(|e| e.field == "/review" || e.field.starts_with("/review/"))
        {
            return match source {
                ResponseContext::WorkStats
                | ResponseContext::Workflow
                | ResponseContext::Answer => fallback,
                ResponseContext::SetReview => Self::Reason(status, "reviewer_unavailable"),
                ResponseContext::Copy => {
                    Self::Reason(StatusCode::BAD_REQUEST, "copy_reviewer_unavailable")
                }
            };
        }
        let reason = match (status.as_u16(), problem.code.as_str()) {
            (400 | 422, _) if problem.errors.iter().any(|e| e.field == "/source/cron") => {
                "schedule_cron"
            }
            (400 | 422, _)
                if problem
                    .errors
                    .iter()
                    .any(|e| e.field == "/source/time_zone") =>
            {
                "schedule_zone"
            }
            (422, "range_too_large") if matches!(context, Some(ResponseContext::WorkStats)) => {
                "range_too_large"
            }
            (409, "stale_fence") => return Self::Changed,
            (409, "already_answered") => "already_answered",
            (409, "open_children") => "open_children",
            (409, "invalid_state")
                if crate::services::guild::stopped(
                    problem.conflict.as_ref(),
                    Some(&problem.current),
                ) =>
            {
                "workspace_stopped"
            }
            (409, "invalid_state") => "invalid_state",
            (409, "idempotency_conflict") => "idempotency_conflict",
            (409, "idempotency_in_flight") => "idempotency_in_flight",
            (409, "already_exists") => "already_exists",
            (403, "person_required") => "person_required",
            (403 | 409, "not_independent") => "not_independent",
            (429, "rate_limited") if problem.limit.is_some() => {
                crate::services::guild::refusals::code(problem.limit)
            }
            (409 | 429, "limit_reached") => crate::services::guild::refusals::code(problem.limit),
            _ => return fallback,
        };
        Self::Reason(status, reason)
    }

    /// The reply says nothing about whether Guild saved the change.
    fn uncertain(&self) -> bool {
        matches!(
            self,
            Self::Unavailable | Self::RetryAfter(StatusCode::SERVICE_UNAVAILABLE, ..)
        )
    }

    pub(super) fn status(status: StatusCode) -> Self {
        match status.as_u16() {
            400 | 422 => Self::Invalid,
            // A rejected downstream token is not a denial of the browser session.
            401 => Self::Unavailable,
            403 => Self::Refused,
            404 => Self::Missing,
            409 => Self::Conflict,
            412 => Self::Changed,
            429 => Self::Busy,
            _ => Self::Unavailable,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum View {
    Computer,
    AgentKeys,
    Recurring,
    GithubIssues,
    GithubConnections,
    Roles,
    StartLimit,
    WorkspaceAction,
    Leave,
    Activity,
    Usage,
    WorkStats,
    PeriodUse,
    Mine,
    Workspace,
    Identity,
    Agents,
    Departments,
    Connections,
    Members,
    Work,
    Team,
    WorkTree,
    Waits,
    Item,
    Parts,
    Runs,
    Comments,
    Messages,
    Questions,
    Invitations,
    #[serde(untagged)]
    Workflow(workflows::View),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Read {
    contract: Option<ContractId>,
    number: Option<u32>,
    q: Option<String>,
    status: Option<Status>,
    from_comment_id: Option<CommentId>,
    ask: Option<AskId>,
    proposal: Option<String>,
    view: View,
    may_start_for: Option<StartFor>,
    workspace: Option<WorkspaceId>,
    item: Option<WorkItemId>,
    cursor: Option<String>,
    agent: Option<AgentId>,
    root: Option<WorkItemId>,
    kind: Option<activity::Kind>,
    by: Option<guild_client::contract::usage::UsageBy>,
    from: Option<guild_client::contract::usage::Date>,
    to: Option<guild_client::contract::usage::Date>,
    all: Option<bool>,
    limit: Option<u32>,
    department: Option<DepartmentId>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Change {
    workspace: Option<WorkspaceId>,
    key: Uuid,
    action: Action,
}

impl Change {
    pub(crate) fn with_route(
        mut self,
        policy: Option<crate::services::billing::route_inventory::BillingRoutePolicy>,
    ) -> Self {
        if let Action::Recurring(request) = &mut self.action {
            request.permit = crate::services::billing::route_inventory::enforce_billing_exempt_egress_classification(policy).ok();
        }
        self
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Workflow {
        command: Box<workflows::Command>,
    },
    LinkAgentKey {
        agent: AgentId,
        key_id: Uuid,
    },
    RemoveAgentKey {
        agent: AgentId,
        key_id: Uuid,
    },
    AddComputer {
        name: Option<String>,
        heca_key: Option<Uuid>,
        proposal: Option<String>,
    },
    Recurring(recurring::ChangeRequest),
    ConfirmAnswer {
        conversation: String,
        code: String,
    },
    #[serde(rename = "workspace_action")]
    ReviewProposal {
        proposal: String,
        expected: String,
        assignee: Option<Assignment>,
        due_at: Option<Timestamp>,
    },
    Copy {
        item: WorkItemId,
        revision: Revision,
        assignee: Assignment,
        due_at: Option<Timestamp>,
        goal: Option<String>,
    },
    Archive {
        revision: Revision,
    },
    Restore {
        revision: Revision,
    },
    ChangeRole(roles::ChangeRole),
    StartLimit {
        proposal: String,
    },
    Leave {
        proposal: Option<String>,
        review: String,
        new_owner: Option<MemberId>,
        #[serde(default)]
        archive: bool,
    },
    SwitchAgent {
        agent: AgentId,
        revision: Revision,
        enabled: bool,
    },
    NewWorkspace {
        starts: Option<u32>,
        name: String,
        key_prefix: String,
        organization: Option<Uuid>,
        access: Option<Access>,
    },
    GrantCreation {
        agent: AgentId,
        department: Option<DepartmentId>,
        grant: String,
    },
    Settings {
        coordinator: Option<CoordinatorChange>,
        starts: Option<u32>,
        max_depth: Option<u32>,
        max_children: Option<u32>,
        #[serde(default)]
        goal_credits: Credits,
        #[serde(default)]
        period_credits: Credits,
        name: String,
        revision: Revision,
        access: Option<Access>,
    },
    CreateDepartment {
        grant: Option<String>,
        fields: DepartmentFields,
    },
    EditDepartment {
        grant: Option<String>,
        department: DepartmentId,
        revision: Revision,
        fields: DepartmentFields,
    },
    ArchiveDepartment {
        department: DepartmentId,
        revision: Revision,
    },
    Create {
        title: String,
        goal: String,
        assignee: Option<Assignment>,
    },
    Comment {
        item: WorkItemId,
        #[serde(default)]
        mentioned_agents: Vec<AgentId>,
        text: String,
    },
    Guidance {
        item: WorkItemId,
        run: RunId,
        text: String,
    },
    Answer {
        ask: AskId,
        text: String,
        note: Option<String>,
    },
    Review {
        ask: AskId,
        approve: bool,
        feedback: String,
    },
    EditWork(EditWork),
    SetReview {
        item: WorkItemId,
        revision: Revision,
        reviewer: Reviewer,
    },
    Assign {
        item: WorkItemId,
        assignee: Assignment,
        #[serde(default)]
        revision: Option<Revision>,
    },
    Start {
        item: WorkItemId,
        #[serde(default)]
        revision: Option<Revision>,
    },
    Route {
        ask: AskId,
        assignee: AgentId,
    },
    Decide {
        ask: AskId,
        choice: Choice,
        assignee: Option<Assignment>,
    },
    ConnectNyxid {},
    CreateInvitation {
        role: Role,
    },
    RevokeInvitation {
        invitation: invitations::Id,
    },
    PreviewInvitation {
        invitation: invitations::Id,
        token: zeroize::Zeroizing<String>,
    },
    AcceptInvitation {
        invitation: invitations::Id,
        token: zeroize::Zeroizing<String>,
    },
    ContinueNow {
        item: WorkItemId,
        revision: Revision,
    },
    Resume {
        #[serde(default)]
        revision: Option<Revision>,
        item: WorkItemId,
        run: RunId,
    },
    Cancel {
        item: WorkItemId,
        reason: String,
        #[serde(default)]
        revision: Option<Revision>,
    },
    RemoveAgent {
        agent: AgentId,
        revision: Revision,
    },
    RestoreAgent {
        agent: AgentId,
        revision: Revision,
    },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Reviewer {
    Agent { id: AgentId },
    Me {},
    None {},
}

// Keep the original string form. Contract IDs have disjoint, validated prefixes.
#[derive(Deserialize)]
#[serde(untagged)]
enum Assignment {
    Agent(AgentId),
    Department(DepartmentId),
}

impl From<Assignment> for Assignee {
    fn from(value: Assignment) -> Self {
        match value {
            Assignment::Agent(id) => Self::Agent(id),
            Assignment::Department(id) => Self::from(id),
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum CoordinatorChange {
    Appoint {
        agent: AgentId,
        reads_all: bool,
        grant: Option<String>,
    },
    Remove {},
}

// Only the fields this page can change. Omitted fields survive an edit.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DepartmentFields {
    name: Option<String>,
    instructions: Option<String>,
    description: Option<String>,
    leader: Option<AgentId>,
    members: Option<Vec<AgentId>>,
    routing: Option<Routing>,
}

impl DepartmentFields {
    fn update(self) -> Result<UpdateDepartment> {
        if self
            .description
            .as_ref()
            .is_some_and(|s| s.chars().count() > 2000)
            || self
                .instructions
                .as_deref()
                .is_some_and(|text| !super::setup::schema::valid_department_text(text, 20_000))
            || self
                .members
                .as_ref()
                .is_some_and(|members| members.len() > 200)
            || self.routing == Some(Routing::Unknown)
        {
            return Err(Error::Invalid);
        }
        let update = UpdateDepartment {
            name: self.name.map(|name| name_text(name, 100)).transpose()?,
            description: self.description,
            instructions: self.instructions,
            leader: self.leader.map(Leader::Agent),
            members: self
                .members
                .map(|ids| ids.into_iter().map(Party::Agent).collect()),
            routing: self.routing,
            ..Default::default()
        };
        if update == UpdateDepartment::default() {
            return Err(Error::Invalid);
        }
        Ok(update)
    }

    fn create(self) -> Result<CreateDepartment> {
        let fields = self.update()?;
        Ok(CreateDepartment {
            roles: vec![],
            external_id: None,
            name: fields.name.ok_or(Error::Invalid)?,
            description: fields.description.unwrap_or_default(),
            leader: fields.leader.ok_or(Error::Invalid)?,
            members: fields.members.unwrap_or_default(),
            routing: fields.routing.ok_or(Error::Invalid)?,
            instructions: fields.instructions.unwrap_or_default(),
            max_concurrent_runs: None,
            limits: Default::default(),
            extensions: Default::default(),
        })
    }
}

// Positive projections only. Do not serialize resources, runtime URLs, key IDs,
// arbitrary output, input, extensions, or authorization links.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Access {
    Members,
    InviteOnly,
}

impl From<Access> for OrganizationAccess {
    fn from(value: Access) -> Self {
        match value {
            Access::Members => Self::Members,
            Access::InviteOnly => Self::InviteOnly,
        }
    }
}

#[derive(Deserialize)]
struct Me {
    #[serde(default)]
    partial: bool,
    subject: String,
    #[serde(default)]
    person_present: bool,
    memberships: Vec<Membership>,
}

#[derive(Deserialize)]
struct Membership {
    workspace_id: WorkspaceId,
    member_id: MemberId,
    #[serde(default)]
    role: Option<Role>,
}

#[derive(Deserialize)]
struct Found {
    #[serde(default)]
    partial: bool,
    workspaces: Vec<Place>,
    can_create_for: Vec<String>,
}

#[derive(Deserialize, Serialize)]
struct Place {
    id: WorkspaceId,
    name: String,
    owner: Owner,
    state: Lifecycle,
    role: Role,
    entered: bool,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    needs_you: Option<usize>,
}

#[derive(Deserialize, Serialize)]
struct Workspace {
    #[serde(skip_serializing_if = "Option::is_none")]
    coordinator: Option<AgentId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stopped: Option<guild_client::contract::org::Stopped>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limits: Option<activity::Ceilings>,
    id: WorkspaceId,
    name: String,
    owner: Owner,
    state: Lifecycle,
    revision: Revision,
    organization_access: Option<OrganizationAccess>,
    #[serde(skip_serializing_if = "Option::is_none")]
    escalation_contact: Option<MemberId>,
    spend_unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    created_at: Option<Timestamp>,
    #[serde(skip_deserializing)]
    nyxid_runtime: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct SkillName {
    name: String,
}

#[derive(Deserialize, Serialize)]
struct Switch {
    reason: guild_client::contract::common::OffReason,
}

#[derive(Deserialize, Serialize)]
struct Agent {
    #[serde(default, skip_serializing)]
    supports: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    removed: Option<AgentRemoval>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<Revision>,
    #[serde(skip_serializing_if = "Option::is_none")]
    switched_off: Option<Switch>,
    #[serde(skip_serializing_if = "Option::is_none")]
    may_start: Option<MayStart>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_seen_at: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    skills: Vec<SkillName>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    description: String,
    id: AgentId,
    name: String,
    runtime_id: RuntimeId,
    owner: AgentOwner,
    access: AgentAccess,
    state: AgentState,
    enabled: bool,
}

#[derive(Deserialize, Serialize)]
struct Department {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    instructions: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    limits: Option<activity::Ceilings>,
    id: DepartmentId,
    revision: Revision,
    name: String,
    description: String,
    leader: Option<Leader>,
    members: Vec<Party>,
    routing: Routing,
    state: Lifecycle,
}

#[derive(Deserialize, Serialize)]
struct Member {
    #[serde(skip_serializing_if = "Option::is_none")]
    effective_role: Option<Role>,
    id: MemberId,
    display_name: String,
    active: bool,
}

#[derive(Deserialize, Serialize)]
struct Connection {
    runtime_id: RuntimeId,
    delivery_state: DeliveryState,
    scopes: Vec<Scope>,
}

fn known_priority<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<guild_client::contract::work::Priority>, D::Error> {
    Ok(serde_json::from_value(Value::deserialize(d)?).ok())
}

#[derive(Deserialize, Serialize)]
struct Item {
    #[serde(skip_serializing_if = "Option::is_none")]
    contract: Option<guild_client::contract::contracts::WorkItemContract>,
    #[serde(skip_serializing_if = "Option::is_none")]
    step: Option<guild_client::contract::contracts::WorkItemStep>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unclaimed_until: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    comment_count: Option<u64>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "activity::held"
    )]
    used_up_limit: Option<guild_client::contract::work::UsedUpLimit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<Revision>,
    #[serde(skip_serializing_if = "Option::is_none")]
    due_at: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    not_before: Option<Timestamp>,
    #[serde(
        default,
        deserialize_with = "known_priority",
        skip_serializing_if = "Option::is_none"
    )]
    priority: Option<guild_client::contract::work::Priority>,
    #[serde(skip_serializing_if = "Option::is_none")]
    created_at: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    updated_at: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    first_agent_started_at: Option<Timestamp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    closed_at: Option<Timestamp>,
    #[serde(default, skip_serializing)]
    extensions: std::collections::BTreeMap<String, Value>,
    #[serde(skip_serializing)]
    usage: Option<guild_client::contract::common::Used>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limits: Option<activity::Ceilings>,
    id: WorkItemId,
    key: String,
    title: String,
    goal: String,
    status: Status,
    originator: MemberId,
    #[serde(skip_serializing_if = "Option::is_none")]
    root_id: Option<WorkItemId>,
    parent_id: Option<WorkItemId>,
    department_id: Option<DepartmentId>,
    #[serde(skip_deserializing)]
    leader: Option<Leader>,
    #[serde(skip_deserializing)]
    parent_open: Option<bool>,
    assignee: Option<Assignee>,
    waiting_for: Option<Waiting>,
    #[serde(skip_serializing)]
    fence: Option<Fence>,
    #[serde(skip_serializing)]
    run_id: Option<RunId>,
    #[serde(skip_serializing)]
    paused_run_id: Option<RunId>,
    #[serde(skip_deserializing)]
    can_continue_now: bool,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    guidance: Option<guidance::Target>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    accepts_guidance: Option<bool>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    resume_run: Option<RunId>,
    holds: Vec<Hold>,
    blocked_by: Vec<WorkItemId>,
    #[serde(flatten)]
    review: ItemReview,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    expected_values: Vec<guild_client::contract::values::ExpectedValue>,
    acceptance_criteria: Vec<String>,
    result: Option<Submission>,
    failure: Option<Failure>,
}

pub(crate) enum Continuation<'a> {
    Resume(&'a RunId),
    ClearStart,
}

pub(crate) fn continuation(
    status: Status,
    time_pause: bool,
    paused_run: Option<&RunId>,
    not_before: Option<Timestamp>,
    now: i64,
) -> Option<Continuation<'_>> {
    match status {
        Status::Waiting if time_pause => paused_run.map(Continuation::Resume),
        Status::Queued if not_before.is_some_and(|at| at.0.as_millisecond() > now) => {
            Some(Continuation::ClearStart)
        }
        _ => None,
    }
}

impl Item {
    fn continuation(&self) -> Option<Continuation<'_>> {
        if self.revision.is_none() || self.closed_at.is_some() {
            return None;
        }
        continuation(
            self.status,
            self.waiting_for.as_ref().is_some_and(|w| w.kind == "time"),
            self.paused_run_id.as_ref(),
            self.not_before,
            chrono::Utc::now().timestamp_millis(),
        )
    }
}

#[derive(Deserialize)]
struct ItemReview {
    #[serde(default)]
    review: guild_client::contract::work::ReviewPolicy,
    #[serde(default)]
    revisions_requested: u32,
}

impl Serialize for ItemReview {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        use guild_client::contract::work::ReviewPolicy;
        match &self.review {
            ReviewPolicy::None => json!({}),
            ReviewPolicy::Unknown => json!({"unknown_review":true}),
            ReviewPolicy::Leader { .. } => {
                json!({"leader_review":true,"revisions_requested":self.revisions_requested})
            }
            ReviewPolicy::Reviewer { reviewer } => {
                json!({"reviewer":reviewer,"revisions_requested":self.revisions_requested})
            }
        }
        .serialize(serializer)
    }
}

#[derive(Deserialize, Serialize)]
struct Waiting {
    #[serde(rename = "type")]
    kind: String,
    reason: Option<String>,
    until: Option<Timestamp>,
}

#[derive(Deserialize, Serialize)]
struct Submission {
    summary: String,
    #[serde(
        default,
        rename(deserialize = "output"),
        deserialize_with = "result_values",
        skip_serializing_if = "Option::is_none"
    )]
    values: Option<Value>,
}

// Only the named values belong on the page. Other output is opaque.
fn result_values<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<Value>, D::Error> {
    let mut output = Value::deserialize(d)?;
    Ok(output
        .get_mut("values")
        .filter(|v| v.is_object())
        .map(Value::take))
}

fn public_failure_code<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<String>, D::Error> {
    Ok(Option::<String>::deserialize(d)?
        .filter(|s| matches!(s.as_str(), "cannot_complete" | "delivery_timeout")))
}

#[derive(Deserialize, Serialize)]
struct Failure {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "public_failure_code"
    )]
    code: Option<String>,
    message: String,
}

#[derive(Deserialize, Serialize)]
struct Run {
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    id: RunId,
    state: RunState,
    holder: Party,
    started_at: Timestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    ended_at: Option<Timestamp>,
    progress: Option<Progress>,
    note: Option<String>,
    result: Option<Submission>,
    failure: Option<Failure>,
}

#[derive(Deserialize, Serialize)]
struct Progress {
    message: String,
    percent: Option<u8>,
}

#[derive(Deserialize, Serialize)]
struct Comment {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    mentioned_agents: Vec<AgentId>,
    id: CommentId,
    author: Actor,
    text: String,
    created_at: Timestamp,
}

#[derive(Deserialize, Serialize)]
struct Message {
    id: GuidanceId,
    from: Actor,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recipient: Option<Party>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    to: Option<AgentId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<guild_client::contract::work::GuidanceState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    taken_by: Option<RunId>,
    text: String,
    created_at: Timestamp,
}

#[derive(Deserialize, Serialize)]
struct Question {
    id: AskId,
    from: Actor,
    to: Party,
    state: AskState,
    body: AskBody,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pass_reason: Option<guild_client::contract::ask::PassReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pass_note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    escalated_from: Option<Party>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    created_at: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    escalates_at: Option<Timestamp>,
    answer: Option<Answer>,
}

#[derive(Deserialize, Serialize)]
struct Created<T> {
    id: T,
}

type Result<T> = std::result::Result<T, Error>;

fn value(body: impl Serialize) -> Result<Value> {
    serde_json::to_value(body).map_err(|_| Error::Unavailable)
}

fn page<T: DeserializeOwned + Serialize>(bytes: &[u8]) -> Result<Value> {
    value(checked_page::<T>(bytes)?)
}

fn checked_page<T: DeserializeOwned>(bytes: &[u8]) -> Result<Page<T>> {
    let page: Page<T> = parse(bytes)?;
    if page.items.len() > PAGE_SIZE || page.next_cursor.as_ref().is_some_and(|v| v.len() > 512) {
        return Err(Error::Unavailable);
    }
    Ok(page)
}

fn parse<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|_| Error::Unavailable)
}

fn name_text(input: String, limit: usize) -> Result<String> {
    if guild_client::contract::common::name_problem(&input).is_some() {
        return Err(Error::Invalid);
    }
    text(input, limit)
}

fn text(input: String, limit: usize) -> Result<String> {
    if input.trim().is_empty() || input.chars().count() > limit {
        Err(Error::Invalid)
    } else {
        Ok(input)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct EditWork {
    item: WorkItemId,
    revision: Revision,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    goal: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    acceptance_criteria: Option<Vec<String>>,
    #[serde(default)]
    restart: bool,
}

impl EditWork {
    fn patch(&self) -> Result<UpdateWorkItem> {
        if self.title.is_none() && self.goal.is_none() && self.acceptance_criteria.is_none() {
            return Err(Error::Invalid);
        }
        let criteria = self
            .acceptance_criteria
            .clone()
            .map(|list| {
                if list.len() > 50 {
                    return Err(Error::Invalid);
                }
                list.into_iter()
                    .map(|c| text(c, 1000))
                    .collect::<Result<Vec<_>>>()
            })
            .transpose()?;
        Ok(UpdateWorkItem {
            title: self.title.clone().map(|s| name_text(s, 200)).transpose()?,
            goal: self.goal.clone().map(|s| text(s, 20_000)).transpose()?,
            acceptance_criteria: criteria,
            ..Default::default()
        })
    }

    /// A model wrote this text and a person confirms it. Refuse credentials
    /// and characters that hide or reorder what the person sees. Criteria that
    /// the item already has are nothing new.
    fn visible(&self, criteria: &[String]) -> Result<()> {
        use super::setup::schema::{issue, visible_text};
        let check = |field: String, text: &str| {
            visible_text(text, usize::MAX)
                .then_some(())
                .ok_or_else(|| issue(field, "invalid_value"))
        };
        for (field, text) in [("title", &self.title), ("goal", &self.goal)] {
            if let Some(text) = text {
                check(field.into(), text)?;
            }
        }
        for (i, text) in self.acceptance_criteria.iter().flatten().enumerate() {
            if !criteria.contains(text) {
                check(format!("acceptance_criteria[{i}]"), text)?;
            }
        }
        Ok(())
    }

    async fn save(
        self,
        state: &AppState,
        person: Person,
        ws: &WorkspaceId,
        key: Uuid,
    ) -> Result<Value> {
        let mut req = call(
            state,
            "updateWorkItem",
            Some(ws),
            Some(Resource::Item(&self.item)),
        )?
        .at_revision(self.revision)?;
        req.request = req
            .request
            .header(
                "Idempotency-Key",
                Uuid::new_v5(&key, b"updateWorkItem").to_string(),
            )
            .json(&self.patch()?);
        let bearer = person.bearer(state).await?;
        let bytes = req.send_with(bearer.clone()).await?;
        let agent = match parse::<guidance::Saved>(&bytes) {
            Ok(saved) if saved.id == self.item => {
                let Some(run) = saved.run_id.clone().or_else(|| saved.paused_run_id.clone()) else {
                    return Ok(json!({"ok":true,"agent":"none"}));
                };
                let note = guidance::Note::Edit {
                    saved,
                    restart: self.restart,
                };
                match guidance::send(
                    state,
                    person,
                    ws,
                    (self.item, run),
                    note,
                    Uuid::new_v5(&key, b"sendGuidance"),
                    Some(bearer),
                )
                .await
                {
                    Ok(sent) => {
                        let mut result = json!({"ok":true,"agent":"told"});
                        if let Some(effect) = sent.get("effect") {
                            result["effect"] = effect.clone();
                        }
                        return Ok(result);
                    }
                    Err(Error::Reason(_, "cannot_hear")) => {
                        return Ok(json!({"ok":true,"agent":"not_told","reason":"cannot_hear"}));
                    }
                    // No agent works on the old text. The next one reads the new.
                    Err(Error::Reason(_, "guidance_ended")) => "none",
                    Err(_) => "not_told",
                }
            }
            _ => "not_told",
        };
        Ok(json!({"ok":true,"agent":agent}))
    }
}

pub(super) struct Call {
    pub name: &'static str,
    pub request: RequestBuilder,
    pub success: u16,
}

enum Reply {
    Whole(Vec<u8>),
    TooLarge,
    /// The connection ended before the whole reply arrived.
    Broken {
        reason: &'static str,
        refused: bool,
    },
}

// Fixed words only. A transport error may name an address or an ID.
fn transport_reason(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "timeout"
    } else if error.is_connect() {
        "connect"
    } else if error.is_body() || error.is_decode() {
        "incomplete_reply"
    } else {
        "connection_lost"
    }
}

pub(super) enum Resource<'a> {
    Contract(&'a ContractId, Option<u32>),
    Trigger(&'a guild_client::contract::ids::TriggerId),
    Subject(Uuid),
    Erasure(&'a guild_client::contract::ids::ErasureId),
    Agent(&'a AgentId),
    Item(&'a WorkItemId),
    Run(&'a RunId),
    ItemKey(&'a str),
    Ask(&'a AskId),
    Department(&'a DepartmentId),
    Runtime(&'a RuntimeId),
    Registration(&'a RuntimeId, &'a Uuid),
    Key(&'a AgentId, &'a Uuid),
    AgentRegistration(&'a RuntimeId, &'a str),
}

// Only the configured base supplies the origin. The contract supplies the
// path and each substituted segment is a validated ID of the required kind.
pub(super) fn call(
    state: &AppState,
    name: &'static str,
    ws: Option<&WorkspaceId>,
    resource: Option<Resource<'_>>,
) -> Result<Call> {
    let config = state.workspaces.as_ref().ok_or(Error::Refused)?;
    let op = OPERATIONS
        .iter()
        .find(|o| o.id == name)
        .ok_or(Error::Unavailable)?;
    let mut url = reqwest::Url::parse(&config.base).map_err(|_| Error::Unavailable)?;
    {
        let mut segments = url.path_segments_mut().map_err(|_| Error::Unavailable)?;
        segments.pop_if_empty();
        for part in op.path.trim_start_matches('/').split('/') {
            let segment = match (part, &resource) {
                ("{contract_id}", Some(Resource::Contract(id, _))) => id.as_str(),
                ("{number}", Some(Resource::Contract(_, Some(number)))) if *number > 0 => {
                    segments.push(&number.to_string());
                    continue;
                }
                ("{erasure_id}", Some(Resource::Erasure(id))) => id.as_str(),
                ("{workspace_id}", _) => ws.ok_or(Error::Invalid)?.as_str(),
                ("{work_item_id}", Some(Resource::Item(id))) => id.as_str(),
                ("{run_id}", Some(Resource::Run(id))) => id.as_str(),
                ("{work_item_id}", Some(Resource::ItemKey(key)))
                    if (1..=100).contains(&key.len())
                        && key
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b)) =>
                {
                    key
                }
                ("{trigger_id}", Some(Resource::Trigger(id))) => id.as_str(),
                ("{ask_id}", Some(Resource::Ask(id))) => id.as_str(),
                ("{department_id}", Some(Resource::Department(id))) => id.as_str(),
                (
                    "{runtime_id}",
                    Some(
                        Resource::Runtime(id)
                        | Resource::Registration(id, _)
                        | Resource::AgentRegistration(id, _),
                    ),
                ) => id.as_str(),
                ("{agent_id}", Some(Resource::Agent(id) | Resource::Key(id, _))) => id.as_str(),
                ("{subject}", Some(Resource::Subject(subject))) => {
                    segments.push(&subject.to_string());
                    continue;
                }
                ("{external_id}", Some(Resource::Registration(_, id)))
                | ("{key_id}", Some(Resource::Key(_, id))) => {
                    segments.push(&id.to_string());
                    continue;
                }
                ("{external_id}", Some(Resource::AgentRegistration(_, id)))
                    if !matches!(*id, "" | "." | "..") =>
                {
                    *id
                }
                _ if part.contains('{') => return Err(Error::Invalid),
                _ => part,
            };
            segments.push(segment);
        }
    }
    // Fail closed on any change to the shared contract’s repeat requirements.
    let request = match (op.method, op.repeat) {
        (Method::Delete, Repeat::Natural)
            if matches!(
                name,
                "removeMember"
                    | "deleteTrigger"
                    | "removeAgentKey"
                    | "archiveAgent"
                    | "revokeContractApproval"
            ) =>
        {
            config.http.delete(url)
        }
        (Method::Get, Repeat::Safe) => config.http.get(url),
        (Method::Post, Repeat::Key) => config.http.post(url),
        (Method::Post, Repeat::KeyAndRevision) if name == "restoreAgent" => config.http.post(url),
        (Method::Post, Repeat::Natural)
            if matches!(name, "findWorkspaces" | "findPersonRecords") =>
        {
            config.http.post(url)
        }
        (Method::Put, Repeat::Natural)
            if matches!(
                name,
                "putMember" | "putConnection" | "putAgent" | "putAgentKey" | "approveContract"
            ) =>
        {
            config.http.put(url)
        }
        (Method::Patch, Repeat::KeyAndRevision)
            if matches!(
                name,
                "updateWorkspace"
                    | "updateDepartment"
                    | "updateAgent"
                    | "updateTrigger"
                    | "updateWorkItem"
            ) =>
        {
            config.http.patch(url)
        }
        _ => return Err(Error::Unavailable),
    };
    Ok(Call {
        name,
        request,
        success: op.success(),
    })
}

impl Call {
    async fn viewed(self, state: &AppState, revision: Option<Revision>) -> Result<Self> {
        if let Some(revision) = revision
            && contract::changes(state).await
        {
            return self.at_revision(revision);
        }
        Ok(self)
    }

    fn at_revision(mut self, revision: Revision) -> Result<Self> {
        if !(1..=9_007_199_254_740_991).contains(&revision.0) {
            return Err(Error::Invalid);
        }
        self.request = self
            .request
            .header(header::IF_MATCH, format!("\"{}\"", revision.0));
        Ok(self)
    }

    async fn send(self, state: &AppState, person: Person) -> Result<Vec<u8>> {
        self.send_with(person.bearer(state).await?).await
    }

    async fn send_for_setup(
        self,
        state: &AppState,
        person: Person,
        ticket: &super::setup::apply::Ticket,
    ) -> Result<Vec<u8>> {
        let bearer = person.bearer(state).await?;
        ticket.check_dispatch(state).await?;
        self.send_with(bearer).await
    }

    pub(super) async fn send_with(self, bearer: header::HeaderValue) -> Result<Vec<u8>> {
        self.send_checked(bearer, None, None).await
    }

    async fn send_directory(self, token: &DirectoryToken) -> Result<Vec<u8>> {
        if token.invalid.load(std::sync::atomic::Ordering::Acquire) {
            return Err(Error::Unavailable);
        }
        self.send_checked(token.header.clone(), Some(&token.invalid), None)
            .await
    }

    async fn send_checked(
        self,
        bearer: header::HeaderValue,
        invalid: Option<&std::sync::atomic::AtomicBool>,
        context: Option<ResponseContext>,
    ) -> Result<Vec<u8>> {
        let (mut client, request) = self
            .request
            .header(header::AUTHORIZATION, bearer.clone())
            .build_split();
        let mut request = request.map_err(|_| Error::Unavailable)?;
        // Guild stops *after* the record that crosses its byte target. A
        // valid page may exceed our response bound, even with a cursor.
        // Only a list GET can shrink. Keep its position, filters, authority
        // and the original time budget over all attempts.
        let name = self.name;
        let mut reconnect = true;
        let mut timeout_reason = "timeout";
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let retry = (request.method() == reqwest::Method::GET)
                    .then(|| request.try_clone())
                    .flatten();
                let send = client.execute(request);
                let response = if retry.is_some() && reconnect {
                    // Allow the three-second connection budget plus a second for
                    // headers. A second attempt gets the remaining time.
                    timeout_reason = "first_read_no_headers";
                    tokio::time::timeout(Duration::from_secs(4), send)
                        .await
                        .ok()
                } else {
                    if retry.is_some() {
                        timeout_reason = "second_read_no_headers";
                    }
                    Some(send.await)
                };
                let reason = match response {
                    None => timeout_reason,
                    Some(Err(error)) if error.is_timeout() => timeout_reason,
                    Some(Err(error)) => transport_reason(&error),
                    Some(Ok(response)) => {
                        timeout_reason = "timeout";
                        let status = response.status();
                        // An older or disabled report answers 503.
                        let expected = status == StatusCode::SERVICE_UNAVAILABLE
                            && matches!(context, Some(ResponseContext::WorkStats));
                        if status.is_server_error() && !expected {
                            tracing::warn!(
                                operation = name,
                                status = status.as_u16(),
                                "Workspaces answered with a server error"
                            );
                        }
                        match Self::bounded(response, self.success, &bearer, invalid, context).await
                        {
                            Err(_)
                                if status == StatusCode::SERVICE_UNAVAILABLE
                                    && !expected
                                    && reconnect
                                    && retry.is_some() =>
                            {
                                tokio::time::sleep(Duration::from_millis(300)).await;
                                "service_unavailable"
                            }
                            Err(error) => return Err(error),
                            Ok(Reply::Whole(bytes)) => return Ok(bytes),
                            Ok(Reply::Broken { reason, refused }) => {
                                // Without its text a refusal says too little to act on.
                                reconnect &= !refused;
                                reason
                            }
                            Ok(Reply::TooLarge) => {
                                request = retry.ok_or(Error::Unavailable)?;
                                let mut query: Vec<_> =
                                    request.url().query_pairs().into_owned().collect();
                                let (_, value) = query
                                    .iter_mut()
                                    .find(|(name, _)| name == "limit")
                                    .ok_or(Error::Unavailable)?;
                                let n = value.parse::<u32>().map_err(|_| Error::Unavailable)?;
                                if n < 2 {
                                    return Err(Error::Unavailable);
                                }
                                *value = (n / 2).to_string();
                                request
                                    .url_mut()
                                    .query_pairs_mut()
                                    .clear()
                                    .extend_pairs(query);
                                continue;
                            }
                        }
                    }
                };
                // Another request may have found out that this credential is refused.
                let usable =
                    invalid.is_none_or(|flag| !flag.load(std::sync::atomic::Ordering::Acquire));
                if reason != "timeout"
                    && usable
                    && std::mem::take(&mut reconnect)
                    && let Some(again) = retry
                {
                    tracing::info!(operation = name, reason, "Workspaces read is repeated");
                    // A cloned client shares its connection pool, including HTTP/2.
                    client = super::Config::http_client().map_err(|_| Error::Unavailable)?;
                    request = again;
                    continue;
                }
                tracing::warn!(operation = name, reason, "Workspaces did not answer");
                return Err(Error::Unavailable);
            }
        })
        .await
        .map_err(|_| {
            tracing::warn!(
                operation = name,
                reason = timeout_reason,
                "Workspaces did not answer"
            );
            Error::Unavailable
        })?
    }

    async fn bounded(
        mut response: reqwest::Response,
        success: u16,
        bearer: &header::HeaderValue,
        invalid: Option<&std::sync::atomic::AtomicBool>,
        context: Option<ResponseContext>,
    ) -> Result<Reply> {
        let status = response.status();
        if matches!(context, Some(ResponseContext::WorkStats))
            && matches!(status.as_u16(), 404 | 503)
        {
            return Err(Error::Reason(status, "unavailable"));
        }
        if status == StatusCode::UNAUTHORIZED
            && let Some(invalid) = invalid
        {
            invalid.store(true, std::sync::atomic::Ordering::Release);
        }
        let failure = status.as_u16() != success;
        let limit = if failure { 64 * 1024 } else { MAX_REPLY };
        let oversized = || {
            if failure {
                Err(Error::Unavailable)
            } else {
                Ok(Reply::TooLarge)
            }
        };
        if response.content_length().is_some_and(|n| n > limit as u64) {
            return oversized();
        }
        let mut bytes = Vec::new();
        loop {
            let chunk = match response.chunk().await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(error) => {
                    return Ok(Reply::Broken {
                        reason: transport_reason(&error),
                        refused: failure,
                    });
                }
            };
            if bytes.len() + chunk.len() > limit {
                return oversized();
            }
            bytes.extend_from_slice(&chunk);
        }
        if failure {
            let error = Error::problem(status, &bytes, context);
            if status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error() {
                let delay = crate::services::pool_failover::parse_retry_after(
                    response.headers(),
                    chrono::Utc::now(),
                )
                .unwrap_or_default();
                if status == StatusCode::TOO_MANY_REQUESTS {
                    let reason = match error {
                        Error::Reason(_, code) => code,
                        _ => "busy",
                    };
                    return Err(Error::RetryAfter(status, reason, delay));
                }
                if !delay.is_zero() {
                    return Err(Error::RetryAfter(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "unavailable",
                        delay,
                    ));
                }
            }
            return Err(error);
        }
        // Reject even a nominal success that echoes the request credential.
        let token = &bearer.as_bytes()[7..];
        if bytes.windows(token.len()).any(|part| part == token) {
            return Err(Error::Unavailable);
        }
        Ok(Reply::Whole(bytes))
    }
}

// The directory and self-removal use only the authenticated subject.
async fn directory(state: &AppState, person: Person) -> Result<Value> {
    directory_for(state, DirectoryCaller::Page(person), true, None).await
}

enum DirectoryCaller<'a> {
    Page(Person),
    Setup(super::setup::Actor<'a>),
}
impl DirectoryCaller<'_> {
    async fn check(&self, state: &AppState) -> Result<()> {
        match self {
            Self::Page(person) => {
                person.check(state).await?;
            }
            Self::Setup(actor) => actor.check(state, false).await?,
        }
        Ok(())
    }
}

pub(super) async fn setup_directory(
    state: &AppState,
    actor: super::setup::Actor<'_>,
    include_personal: bool,
) -> Result<Value> {
    tokio::time::timeout(
        Duration::from_secs(15),
        directory_for(state, DirectoryCaller::Setup(actor), include_personal, None),
    )
    .await
    .map_err(|_| Error::Unavailable)?
}

pub(super) async fn setup_status(
    state: &AppState,
    actor: super::setup::Actor<'_>,
    workspace: WorkspaceId,
) -> Result<Value> {
    tokio::time::timeout(
        Duration::from_secs(15),
        directory_for(state, DirectoryCaller::Setup(actor), true, Some(workspace)),
    )
    .await
    .map_err(|_| Error::Unavailable)?
}

struct DirectoryToken {
    header: header::HeaderValue,
    invalid: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

async fn directory_token(state: &AppState) -> Result<DirectoryToken> {
    // Both addresses come from the one Guild file.
    state.guild.as_ref().ok_or(Error::Refused)?;
    let (token, invalid) = crate::services::guild::directory_credential(state)
        .await
        .ok_or(Error::Unavailable)?;
    Ok(DirectoryToken {
        header: super::secret_header(token)?,
        invalid,
    })
}

// The pinned client requires a known priority on every row. Only retry an
// unreadable list with the same agent, workspace and query.
pub(crate) async fn agent_work_page(
    state: &AppState,
    workspace: &WorkspaceId,
    agent: &AgentId,
    query: &guild_client::contract::work::WorkItemQuery,
) -> Result<Page<Value>> {
    let config = state.guild.as_ref().ok_or(Error::Refused)?;
    let op = OPERATIONS
        .iter()
        .find(|op| op.id == "listWorkItems")
        .ok_or(Error::Unavailable)?;
    let path = op.path.replace("{workspace_id}", workspace.as_str());
    let url = format!("{}{path}", config.url.as_str().trim_end_matches('/'));
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| Error::Unavailable)?;
    let request = Call {
        name: op.id,
        request: http
            .get(url)
            .header("acting-as", agent.as_str())
            .query(query),
        success: op.success(),
    };
    let token = directory_token(state).await?;
    parse(&request.send_directory(&token).await?)
}

async fn directory_for(
    state: &AppState,
    person: DirectoryCaller<'_>,
    include_personal: bool,
    target: Option<WorkspaceId>,
) -> Result<Value> {
    use crate::services::organization_directory::{self, Audience};
    use std::collections::{HashMap, HashSet};

    person.check(state).await?;
    let account = state.guild.as_ref().ok_or(Error::Refused)?;
    let subject = match person {
        DirectoryCaller::Page(p) => p.user.to_string(),
        DirectoryCaller::Setup(actor) => actor.owner(),
    };
    let memberships = organization_directory::lookup(
        &state.db,
        bson::doc! {"member_user_id":&subject},
        Audience::Userinfo { names: true },
    )
    .await?;
    let ids: Vec<_> = memberships
        .iter()
        .map(|row| row.org_user_id.as_str())
        .collect();
    if ids.is_empty() && !include_personal {
        return Ok(json!({"can_create_for":[]}));
    }
    let bearer = directory_token(state).await?;
    let mut workspaces = vec![];
    let mut seen = HashSet::new();
    let mut allowed = HashSet::new();
    let mut total = 0;
    let mut partial = false;
    // A subject with no organizations can still have personal memberships.
    for start in (0..ids.len().max(1)).step_by(100) {
        let organization_ids = &ids[start..ids.len().min(start + 100)];
        person.check(state).await?;
        let mut request = call(state, "findWorkspaces", None, None)?;
        request.request = request.request.json(&FindWorkspaces {
            subject: subject.clone(),
            organization_ids: organization_ids.iter().map(|id| (*id).to_owned()).collect(),
        });
        let bytes = request.send_directory(&bearer).await?;
        total += bytes.len();
        if total > MAX_REPLY {
            return Err(Error::Unavailable);
        }
        let found: Found = parse(&bytes)?;
        partial |= found.partial;
        for id in found.can_create_for {
            if !organization_ids.contains(&id.as_str()) {
                return Err(Error::Unavailable);
            }
            allowed.insert(id);
        }
        for place in found.workspaces {
            if seen.insert(place.id.clone()) {
                workspaces.push(place);
            }
        }
    }
    person.check(state).await?;
    if let Some(ws) = target {
        // Chat has no browser session. Only look up an explicit destination
        // visible to this owner and readable by the connected runtime.
        if !seen.contains(&ws) {
            return Err(if partial {
                Error::Unavailable
            } else {
                Error::Refused
            });
        }
        let mut request = call(state, "getWorkspace", Some(&ws), None)?;
        request.request = request.request.header("Acting-As", &account.runtime_id);
        let place: Workspace = parse(&request.send_directory(&bearer).await?)?;
        person.check(state).await?;
        if place.id != ws {
            return Err(Error::Unavailable);
        }
        return Ok(json!({"workspace_id":ws,"stopped":place.stopped.is_some(),
            "reason":place.stopped.map(|s|s.reason)}));
    }
    let can_create_for: Vec<_> = memberships
        .iter()
        .filter(|row| allowed.contains(&row.org_user_id))
        .map(|row| json!({"id":row.org_user_id,"name":row.name}))
        .collect();
    let organizations: HashMap<_, _> = memberships
        .iter()
        .filter(|row| {
            workspaces
                .iter()
                .any(|w| matches!(&w.owner, Owner::Organization(id) if *id == row.org_user_id))
        })
        .map(|row| (&row.org_user_id, &row.name))
        .collect();
    let mut needs_partial = false;
    if let DirectoryCaller::Page(viewer) = person
        && workspaces
            .iter()
            .any(|p| p.entered && p.state == Lifecycle::Active)
        && needs::enabled(state, &subject).await.unwrap_or(false)
    {
        needs_partial = !matches!(
            tokio::time::timeout(
                Duration::from_secs(3),
                Box::pin(needs::counts(state, viewer, &mut workspaces))
            )
            .await,
            Ok(Ok(false))
        );
        person.check(state).await?;
    }
    let mut result = json!({"workspaces":workspaces,"can_create_for":can_create_for,"organizations":organizations});
    if needs_partial {
        result["needs_partial"] = json!(true);
    }
    if partial {
        result["partial"] = json!(true);
    }
    if serde_json::to_vec(&result)
        .map_err(|_| Error::Unavailable)?
        .len()
        > MAX_REPLY
    {
        return Err(Error::Unavailable);
    }
    Ok(result)
}

// Only a person viewing this exact item can learn the paused run. Never
// accept an early resume against a running turn, or infer a pause from text.
async fn detail(state: &AppState, ws: &WorkspaceId, id: &WorkItemId, bytes: &[u8]) -> Result<Item> {
    let mut item = parse::<Item>(bytes)?;
    if &item.id != id {
        return Err(Error::Unavailable);
    }
    if item.status == Status::Waiting
        && item
            .waiting_for
            .as_ref()
            .is_some_and(|w| w.kind == "authorization")
        && let Some(fence) = item.fence.and_then(|f| i64::try_from(f.0).ok())
    {
        let row = state
            .db
            .collection::<bson::Document>(crate::models::guild_run::COLLECTION_NAME)
            .find_one(
                bson::doc! {"workspace_id":ws.as_str(),"item":id.as_str(),"fence":fence,
                "restart_pause":true},
            )
            .projection(bson::doc! {"run_id":1})
            .await
            .map_err(|_| Error::Unavailable)?;
        item.resume_run = row.and_then(|d| d.get_str("run_id").ok()?.to_owned().try_into().ok());
    }
    Ok(item)
}

pub(crate) async fn read(state: &AppState, person: Person, query: Read) -> Result<Value> {
    person.admit(state).await?;
    if query
        .cursor
        .as_ref()
        .is_some_and(|c| c.is_empty() || c.len() > 512)
    {
        return Err(Error::Invalid);
    }
    if let View::Workflow(view) = query.view {
        return Box::pin(workflows::read(state, person, view, query)).await;
    }
    if query.contract.is_some() || query.number.is_some() {
        return Err(Error::Invalid);
    }
    let discussion = matches!(query.view, View::Comments) && query.item.is_some();
    if (query.from_comment_id.is_some() && !discussion)
        || (query.q.is_some()
            && !discussion
            && (!matches!(query.view, View::Work) || query.item.is_some()))
    {
        return Err(Error::Invalid);
    }
    // The board reads each status on its own, so finished work never hides
    // older work that is still open.
    if query.status.is_some()
        && (!matches!(query.view, View::Work)
            || query.item.is_some()
            || query.q.is_some()
            || query.status == Some(Status::Unknown))
    {
        return Err(Error::Invalid);
    }
    if query.ask.is_some() && !matches!(query.view, View::Questions) {
        return Err(Error::Invalid);
    }
    if matches!(query.view, View::Computer | View::AgentKeys) {
        return Box::pin(computer::read(state, person, query)).await;
    }
    if query.proposal.is_some()
        && !matches!(
            query.view,
            View::Leave | View::Recurring | View::StartLimit | View::WorkspaceAction | View::Roles
        )
    {
        return Err(Error::Invalid);
    }
    if query.may_start_for.is_some() && !matches!(query.view, View::Agents) {
        return Err(Error::Invalid);
    }
    if matches!(
        query.view,
        View::Activity | View::Usage | View::WorkStats | View::PeriodUse
    ) {
        return Box::pin(activity::read(state, person, query)).await;
    }
    let Read {
        contract: None,
        number: None,
        q,
        status,
        from_comment_id,
        ask,
        proposal,
        view,
        may_start_for,
        workspace,
        item,
        cursor,
        agent: None,
        root: None,
        department: None,
        by: None,
        from: None,
        to: None,
        all: None,
        limit: None,
        kind: None,
    } = query
    else {
        return Err(Error::Invalid);
    };
    // A chat link can point past the first page. Read just that ask as
    // the signed-in person and verify the exact item or workspace scope.
    if let Some(id) = ask {
        if cursor.is_some() || workspace.is_none() {
            return Err(Error::Invalid);
        }
        let bytes = call(
            state,
            "getAsk",
            workspace.as_ref(),
            Some(Resource::Ask(&id)),
        )?
        .send(state, person)
        .await?;
        #[derive(Deserialize)]
        struct Linked {
            work_item_id: Option<WorkItemId>,
            #[serde(flatten)]
            question: Question,
        }
        let result: Linked = parse(&bytes)?;
        if result.work_item_id != item
            || result.question.id != id
            || (item.is_none() && !matches!(result.question.body, AskBody::Question { .. }))
        {
            return Err(Error::Unavailable);
        }
        return Ok(json!({"items":[result.question]}));
    }
    if discussion && (q.is_some() || from_comment_id.is_some()) {
        return Box::pin(search::comments(
            state,
            person,
            workspace.as_ref().ok_or(Error::Invalid)?,
            item.as_ref().ok_or(Error::Invalid)?,
            q,
            from_comment_id,
            cursor,
        ))
        .await;
    }
    if let Some(q) = q {
        return Box::pin(search::board(
            state,
            person,
            workspace.as_ref().ok_or(Error::Invalid)?,
            &q,
            cursor,
        ))
        .await;
    }
    let name = match view {
        View::GithubConnections => {
            if item.is_some() || cursor.is_some() {
                return Err(Error::Invalid);
            }
            return Box::pin(recurring::connections(state, person)).await;
        }
        View::Recurring | View::GithubIssues => {
            if item.is_some() {
                return Err(Error::Invalid);
            }
            return Box::pin(recurring::read(
                state,
                person,
                workspace.ok_or(Error::Invalid)?,
                cursor,
                proposal,
                matches!(view, View::GithubIssues),
            ))
            .await;
        }
        View::WorkspaceAction => {
            if workspace.is_some() || item.is_some() || cursor.is_some() {
                return Err(Error::Invalid);
            }
            return Box::pin(actions::review(
                state,
                person,
                &proposal.ok_or(Error::Invalid)?,
                None,
            ))
            .await;
        }
        View::StartLimit => {
            if workspace.is_some() || item.is_some() || cursor.is_some() {
                return Err(Error::Invalid);
            }
            return Box::pin(starts::review(
                state,
                person,
                &proposal.ok_or(Error::Invalid)?,
                None,
            ))
            .await;
        }
        View::Roles => {
            if item.is_some() || cursor.is_some() {
                return Err(Error::Invalid);
            }
            return Box::pin(roles::review(state, person, workspace, proposal, None)).await;
        }
        View::Leave => {
            if item.is_some() || cursor.is_some() {
                return Err(Error::Invalid);
            }
            return Box::pin(leave::review(state, person, workspace, proposal, None)).await;
        }
        View::Workflow(_)
        | View::Computer
        | View::AgentKeys
        | View::Activity
        | View::Usage
        | View::WorkStats
        | View::PeriodUse => {
            return Err(Error::Invalid);
        }
        View::Invitations => {
            if item.is_some() {
                return Err(Error::Invalid);
            }
            return invitations::list(state, person, workspace.ok_or(Error::Invalid)?, cursor)
                .await;
        }
        View::Mine => {
            if workspace.is_some() || item.is_some() || cursor.is_some() {
                return Err(Error::Invalid);
            }
            return tokio::time::timeout(Duration::from_secs(15), directory(state, person))
                .await
                .map_err(|_| Error::Unavailable)?;
        }
        View::Team if item.is_none() => "getTeam",
        View::WorkTree if item.is_some() => "getWorkTree",
        View::Waits if item.is_none() => "listAsks",
        View::Team | View::WorkTree | View::Waits => return Err(Error::Invalid),
        View::Identity => "getMe",
        View::Workspace => "getWorkspace",
        View::Agents => "listAgents",
        View::Departments if item.is_none() => "listDepartments",
        View::Departments => return Err(Error::Invalid),
        View::Members => "listMembers",
        View::Connections => "listConnections",
        View::Work | View::Parts => "listWorkItems",
        View::Item => "getWorkItem",
        View::Runs => "listRuns",
        View::Comments => "listComments",
        View::Messages => "listGuidance",
        View::Questions => "listAsks",
    };
    let mut request = call(
        state,
        name,
        workspace.as_ref(),
        item.as_ref().map(Resource::Item),
    )?;
    if !matches!(view, View::Identity | View::Workspace | View::Item) {
        request.request = request.request.query(&[("limit", PAGE_SIZE)]);
        // The team view needs the service's explicit offline obstacle.
        // It has no specific assignment to make and needs no second read.
        if matches!(view, View::Team) {
            request.request = request.request.query(&[("may_start_for", StartFor::New)]);
        } else if let Some(work) = may_start_for {
            request.request = request.request.query(&[("may_start_for", work)]);
        }
        if matches!(view, View::Waits) {
            request.request = request.request.query(&[("state", AskState::Open)]);
        }
        // The first page must have the new work, however much is finished.
        if matches!(view, View::Work | View::Questions) {
            request.request = request.request.query(&[("order", EventOrder::Newest)]);
        }
        if let Some(status) = status {
            request.request = request.request.query(&[("status", status)]);
        }
        if let Some(cursor) = cursor.as_ref() {
            request.request = request.request.query(&[("cursor", cursor)]);
        }
        if matches!(view, View::Questions | View::Parts) {
            let field = if matches!(view, View::Questions) {
                "work_item_id"
            } else {
                "parent_id"
            };
            request.request = request
                .request
                .query(&[(field, item.as_ref().ok_or(Error::Invalid)?)]);
        }
    }
    let bytes = request.send(state, person).await?;
    use crate::services::guild::capacity::{Surface, annotate};
    let surface = match view {
        View::Work | View::Parts | View::WorkTree => Some(Surface::Items),
        View::Agents => Some(Surface::Agents),
        View::Team => Some(Surface::Team),
        View::Item => Some(Surface::Item),
        View::Questions => Some(Surface::Questions),
        _ => None,
    };
    let mut page = match view {
        View::Workflow(_)
        | View::Computer
        | View::AgentKeys
        | View::Activity
        | View::Usage
        | View::WorkStats
        | View::PeriodUse
        | View::Mine
        | View::Invitations
        | View::Recurring
        | View::GithubIssues
        | View::GithubConnections
        | View::StartLimit
        | View::WorkspaceAction
        | View::Roles
        | View::Leave => Err(Error::Invalid),
        View::Identity => {
            let me: Me = parse(&bytes)?;
            if me.subject != person.user.to_string() {
                return Err(Error::Refused);
            }
            let id = workspace.as_ref().ok_or(Error::Invalid)?;
            let member = me.memberships.into_iter().find(|m| &m.workspace_id == id);
            if member.is_none() && me.partial {
                return Err(Error::Reason(StatusCode::CONFLICT, "partial"));
            }
            value(member.map(|m| m.member_id))
        }
        View::Workspace => {
            let mut place: Workspace = parse(&bytes)?;
            place.nyxid_runtime = state.guild.as_ref().map(|config| config.runtime_id.clone());
            if Some(&place.id) != workspace.as_ref() {
                return Err(Error::Unavailable);
            }
            let limits = place.limits.get_or_insert_default();
            let spend = Spend::effective(limits.goal, limits.period);
            limits.goal = spend.goal.0;
            limits.period = spend.period.0;
            let defaults = WorkspaceLimits::DEFAULTS;
            limits.max_runs_per_period = limits
                .max_runs_per_period
                .or(defaults.ceilings.max_runs_per_period);
            limits.period_seconds = limits.period_seconds.or(defaults.period_seconds);
            limits.max_depth = limits.max_depth.or(defaults.ceilings.max_depth);
            limits.max_children = limits.max_children.or(defaults.ceilings.max_children);
            let mut result = value(&place)?;
            result["agent_limits"] = starts::agent_limits();
            if actions::agent_changes(state, &person.user.to_string())
                .await
                .unwrap_or(false)
            {
                result["agent_changes"] = json!(true);
            }
            if place.stopped.is_none()
                && place.state == Lifecycle::Active
                && let Ok(Ok((computers, private))) = tokio::time::timeout(
                    Duration::from_secs(3),
                    Box::pin(computer::available(state, person)),
                )
                .await
            {
                result["key_runtimes"] = json!(private);
                if place.spend_unit.as_deref() == Some("credit")
                    && super::setup::runner_client(state).is_ok()
                {
                    result["computer_runtimes"] = json!(computers);
                }
            }
            if place.stopped.is_none()
                && place.state == Lifecycle::Active
                && let Ok(issues) = Box::pin(crate::services::guild::sharing::board(
                    state,
                    &person.user.to_string(),
                    place.id.as_str(),
                ))
                .await
            {
                let mut issues = issues;
                if let Owner::Organization(org) = &place.owner
                    && let Ok(Ok(extra)) = tokio::time::timeout(
                        Duration::from_secs(2),
                        Box::pin(crate::services::guild::sharing::organization_issues(
                            state,
                            &person.user.to_string(),
                            place.id.as_str(),
                            org,
                        )),
                    )
                    .await
                {
                    issues.extend(extra);
                }
                if !issues.is_empty() {
                    result["sharing_issues"] = json!(issues);
                }
            }
            Ok(result)
        }
        View::Agents => {
            Box::pin(leadership::agents(
                state,
                person,
                workspace.as_ref().ok_or(Error::Invalid)?,
                &bytes,
            ))
            .await
        }
        View::Departments => page::<Department>(&bytes),
        View::Members => page::<Member>(&bytes),
        View::Connections => Box::pin(computer::connections(state, person, &bytes)).await,
        View::Work | View::Parts => {
            let mut page = checked_page::<Item>(&bytes)?;
            for item in &mut page.items {
                item.can_continue_now = item.continuation().is_some();
            }
            value(page)
        }
        View::Item => {
            let mut detail = detail(
                state,
                workspace.as_ref().ok_or(Error::Invalid)?,
                item.as_ref().ok_or(Error::Invalid)?,
                &bytes,
            )
            .await?;
            if let Some(id) = &detail.department_id {
                detail.leader =
                    leader(state, person, workspace.as_ref().ok_or(Error::Invalid)?, id)
                        .await
                        .ok()
                        .flatten();
            }
            let mut edit_work = if detail.run_id.is_some() {
                "active"
            } else if detail.paused_run_id.is_some() {
                "paused"
            } else {
                "idle"
            };
            if detail.status == Status::Working
                && let Some(run) = &detail.run_id
                && let Ok(bearer) = person.bearer(state).await
            {
                // The run may be beyond the first page of history. A missing
                // or unreadable capability must not block the rest of the item.
                let listener = Box::pin(guidance::listener(
                    state,
                    bearer,
                    workspace.as_ref().ok_or(Error::Invalid)?,
                    &detail.id,
                    run,
                ))
                .await;
                match listener {
                    Ok(guidance::Listener::Ready(target)) => {
                        detail.guidance = Some(target);
                        detail.accepts_guidance = Some(true);
                    }
                    Ok(guidance::Listener::CannotHear) => detail.accepts_guidance = Some(false),
                    Ok(guidance::Listener::Paused) => edit_work = "paused",
                    Ok(guidance::Listener::Gone) => edit_work = "idle",
                    Err(_) => {}
                }
            }
            if matches!(detail.status, Status::Failed)
                && let Some(parent) = &detail.parent_id
            {
                detail.parent_open = parent_open(
                    state,
                    person,
                    workspace.as_ref().ok_or(Error::Invalid)?,
                    parent,
                )
                .await
                .ok();
            }
            detail.can_continue_now = detail.continuation().is_some();
            let mut row = value(&detail)?;
            if detail.contract.as_ref().is_some_and(|c| {
                c.state == guild_client::contract::contracts::ContractRunState::Stopped
            }) && detail.result.is_some()
                && workflows::require_access(state, person).await.is_ok()
            {
                let raw: Value = parse(&bytes)?;
                workflows::stopped_result(&mut row["result"], &raw["result"]["output"]);
            }
            row["edit_work"] = json!(edit_work);
            if contract::available(state).await {
                row["can_mention_agents"] = json!(true);
            }
            if let Some(link) = Box::pin(actions::source_link(
                state,
                person,
                workspace.as_ref().ok_or(Error::Invalid)?,
                &detail,
            ))
            .await
            {
                row["started_from"] = link;
            }
            if let (Some(usage), Some(root)) = (detail.usage, detail.root_id.as_ref()) {
                row["cost"] = Box::pin(cost::Reader::Page(state, person).detail(
                    workspace.as_ref().ok_or(Error::Invalid)?,
                    root,
                    &detail.id,
                    usage,
                ))
                .await;
                person.check(state).await?;
            }
            Ok(row)
        }
        View::Runs => page::<Run>(&bytes),
        View::Comments => page::<Comment>(&bytes),
        View::Messages => {
            let mut page = page::<Message>(&bytes)?;
            for m in page["items"].as_array_mut().into_iter().flatten() {
                if !m["recipient"].is_null() {
                    m["to"] = if m["recipient"]["type"] == "agent" {
                        m["recipient"]["id"].clone()
                    } else {
                        Value::Null
                    };
                }
            }
            Ok(page)
        }
        View::Questions => page::<Question>(&bytes),
        View::Waits => {
            let mut result = map::waits(&bytes, cursor.as_deref())?;
            if cursor.is_none()
                && needs::enabled(state, &person.user.to_string())
                    .await
                    .unwrap_or(false)
            {
                let ws = workspace.as_ref().ok_or(Error::Invalid)?;
                let read = Box::pin(needs::page(state, person, ws, &bytes));
                result["needs_you"] = match tokio::time::timeout(Duration::from_secs(5), read).await
                {
                    Ok(Ok(list)) => list,
                    _ => json!({"partial":true,"items":[]}),
                };
                person.check(state).await?;
            }
            Ok(result)
        }
        View::Team | View::WorkTree => {
            let ws = workspace.as_ref().ok_or(Error::Invalid)?;
            map::snapshot(state, person, ws, item.is_some(), cursor.as_deref(), &bytes).await
        }
    }?;
    if let (Some(surface), Some(ws)) = (surface, workspace) {
        Box::pin(annotate(
            state,
            ws.as_str(),
            Some(&person.user.to_string()),
            surface,
            &mut page,
        ))
        .await?;
    }
    Ok(page)
}

// Optional planning facts. An unavailable lookup hides the corresponding
// control without hiding the work item or guessing at a person's authority.
async fn leader(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    id: &DepartmentId,
) -> Result<Option<Leader>> {
    #[derive(Deserialize)]
    struct Department {
        leader: Option<Leader>,
        state: Lifecycle,
    }
    let bytes = call(
        state,
        "getDepartment",
        Some(ws),
        Some(Resource::Department(id)),
    )?
    .send(state, person)
    .await?;
    let department: Department = parse(&bytes)?;
    Ok(matches!(department.state, Lifecycle::Active)
        .then_some(department.leader)
        .flatten())
}

async fn parent_open(
    state: &AppState,
    person: Person,
    ws: &WorkspaceId,
    id: &WorkItemId,
) -> Result<bool> {
    #[derive(Deserialize)]
    struct Parent {
        closed_at: Option<Timestamp>,
        status: Status,
    }
    let bytes = call(state, "getWorkItem", Some(ws), Some(Resource::Item(id)))?
        .send(state, person)
        .await?;
    let parent = parse::<Parent>(&bytes)?;
    Ok(parent.closed_at.is_none() && !parent.status.is_terminal())
}

pub(crate) async fn change(state: &AppState, person: Person, change: Change) -> Result<Value> {
    person.admit(state).await?;
    let Change {
        workspace,
        key,
        action,
    } = change;
    let ws = workspace.as_ref();
    let answered = match &action {
        Action::Route { ask, .. }
        | Action::Decide { ask, .. }
        | Action::Answer { ask, .. }
        | Action::Review { ask, .. } => Some(ask.clone()),
        _ => None,
    };
    let new_workspace = matches!(action, Action::NewWorkspace { .. });
    if !matches!(
        action,
        Action::Leave { .. }
            | Action::ChangeRole(_)
            | Action::AddComputer { .. }
            | Action::StartLimit { .. }
            | Action::ReviewProposal { .. }
            | Action::ConfirmAnswer { .. }
    ) && new_workspace != ws.is_none()
    {
        return Err(Error::Invalid);
    }
    let conditional = matches!(
        &action,
        Action::Assign {
            revision: Some(_),
            ..
        } | Action::Cancel {
            revision: Some(_),
            ..
        } | Action::Resume {
            revision: Some(_),
            ..
        }
    );
    let directed =
        matches!(&action,Action::Comment{mentioned_agents,..} if !mentioned_agents.is_empty());
    let creating = matches!(action, Action::Create { .. });
    let review = match action {
        Action::SetReview { .. } => Some(ResponseContext::SetReview),
        Action::Answer { .. } => Some(ResponseContext::Answer),
        _ => None,
    };
    let restore = matches!(action, Action::RestoreAgent { .. });
    let coordinator = matches!(
        action,
        Action::Settings {
            coordinator: Some(_),
            ..
        }
    );
    let (mut request, body) = match action {
        Action::Workflow { command } => {
            return Box::pin(workflows::change(
                state,
                person,
                ws.ok_or(Error::Invalid)?,
                key,
                *command,
            ))
            .await;
        }
        Action::LinkAgentKey { agent, key_id } => {
            return Box::pin(computer::keys::change(
                state,
                person,
                ws.ok_or(Error::Invalid)?,
                agent,
                key_id,
                true,
            ))
            .await;
        }
        Action::RemoveAgentKey { agent, key_id } => {
            return Box::pin(computer::keys::change(
                state,
                person,
                ws.ok_or(Error::Invalid)?,
                agent,
                key_id,
                false,
            ))
            .await;
        }
        Action::AddComputer {
            name,
            heca_key,
            proposal,
        } => {
            return Box::pin(computer::add(
                state, person, workspace, key, name, heca_key, proposal,
            ))
            .await;
        }
        Action::Recurring(change) => {
            return Box::pin(recurring::change(
                state,
                person,
                ws.ok_or(Error::Invalid)?,
                key,
                change,
            ))
            .await;
        }
        Action::ConfirmAnswer { conversation, code } => {
            if ws.is_some() {
                return Err(Error::Invalid);
            }
            return Box::pin(super::setup::answer::button(
                state,
                person,
                &conversation,
                &code,
            ))
            .await;
        }
        Action::ReviewProposal {
            proposal,
            expected,
            assignee,
            due_at,
        } => {
            if ws.is_some() {
                return Err(Error::Invalid);
            }
            return Box::pin(actions::review(
                state,
                person,
                &proposal,
                Some(actions::Decision {
                    key,
                    expected,
                    assignee,
                    due_at,
                }),
            ))
            .await;
        }
        Action::RemoveAgent { agent, revision } | Action::RestoreAgent { agent, revision } => {
            return Box::pin(actions::change_agent(
                state,
                person,
                ws.ok_or(Error::Invalid)?,
                actions::AgentChoice {
                    agent,
                    revision,
                    restore,
                },
                key,
            ))
            .await;
        }
        Action::Copy {
            item,
            revision,
            assignee,
            due_at,
            goal,
        } => {
            return Box::pin(actions::copy(
                state,
                person,
                ws.ok_or(Error::Invalid)?,
                item,
                revision,
                actions::NewWork {
                    assignee,
                    due_at,
                    goal,
                },
                key,
            ))
            .await;
        }
        Action::Archive { revision } | Action::Restore { revision } => {
            return Box::pin(actions::lifecycle(
                state,
                person,
                ws.ok_or(Error::Invalid)?,
                revision,
                matches!(action, Action::Archive { .. }),
                key,
            ))
            .await;
        }
        Action::ChangeRole(change) => {
            return Box::pin(roles::review(state, person, workspace, None, Some(change))).await;
        }
        Action::StartLimit { proposal } => {
            if ws.is_some() {
                return Err(Error::Invalid);
            }
            return Box::pin(starts::review(state, person, &proposal, Some(key))).await;
        }
        Action::Leave {
            proposal,
            review,
            new_owner,
            archive,
        } => {
            return Box::pin(leave::review(
                state,
                person,
                workspace,
                proposal,
                Some((review, new_owner, archive.then_some(key))),
            ))
            .await;
        }
        Action::SwitchAgent {
            agent,
            revision,
            enabled,
        } => {
            return Box::pin(switches::change(
                state,
                person,
                ws.ok_or(Error::Invalid)?,
                agent,
                revision,
                enabled,
                key,
            ))
            .await;
        }
        Action::ConnectNyxid {} => {
            return tokio::time::timeout(
                Duration::from_secs(15),
                connection::connect(state, person, ws.ok_or(Error::Invalid)?),
            )
            .await
            .map_err(|_| Error::Unavailable)?;
        }
        Action::CreateInvitation { .. }
        | Action::RevokeInvitation { .. }
        | Action::PreviewInvitation { .. }
        | Action::AcceptInvitation { .. } => {
            return invitations::change(state, person, ws.ok_or(Error::Invalid)?, key, action)
                .await;
        }
        Action::GrantCreation {
            agent,
            department,
            grant,
        } => {
            Box::pin(leadership::ensure(
                state,
                person,
                ws.ok_or(Error::Invalid)?,
                &agent,
                Some(&grant),
                leadership::RoleChange::Repair(department.as_ref()),
            ))
            .await?;
            return Ok(json!({"ok":true}));
        }
        Action::CreateDepartment { fields, grant } => {
            let body = fields.create()?;
            let leader = body.leader.agent().ok_or(Error::Invalid)?;
            Box::pin(leadership::ensure(
                state,
                person,
                ws.ok_or(Error::Invalid)?,
                leader,
                grant.as_deref(),
                leadership::RoleChange::Create,
            ))
            .await?;
            (call(state, "createDepartment", ws, None)?, value(body)?)
        }
        Action::EditDepartment {
            department,
            revision,
            fields,
            grant,
        } => {
            let body = fields.update()?;
            if let Some(Leader::Agent(leader)) = &body.leader {
                Box::pin(leadership::ensure(
                    state,
                    person,
                    ws.ok_or(Error::Invalid)?,
                    leader,
                    grant.as_deref(),
                    leadership::RoleChange::Edit(&department, revision),
                ))
                .await?;
            } else if grant.is_some() {
                return Err(Error::Invalid);
            }
            (
                call(
                    state,
                    "updateDepartment",
                    ws,
                    Some(Resource::Department(&department)),
                )?
                .at_revision(revision)?,
                value(body)?,
            )
        }
        Action::ArchiveDepartment {
            department,
            revision,
        } => (
            call(
                state,
                "updateDepartment",
                ws,
                Some(Resource::Department(&department)),
            )?
            .at_revision(revision)?,
            value(UpdateDepartment {
                state: Some(Lifecycle::Archived),
                ..Default::default()
            })?,
        ),
        Action::Start { item, revision } => {
            let mut start = call(state, "startWorkItem", ws, Some(Resource::Item(&item)))?
                .viewed(state, revision)
                .await?;
            start.request = start.request.header("Idempotency-Key", key.to_string());
            contract::checked(state, start.send(state, person).await).await?;
            return Ok(json!({"ok":true}));
        }
        Action::EditWork(edit) => {
            return Box::pin(edit.save(state, person, ws.ok_or(Error::Invalid)?, key)).await;
        }
        Action::SetReview {
            item,
            revision,
            reviewer,
        } => {
            let policy = match reviewer {
                Reviewer::Agent { id } => ReviewPolicy::Reviewer {
                    reviewer: Party::Agent(id),
                },
                Reviewer::Me {} => {
                    let me = leave::membership(state, person, ws.ok_or(Error::Invalid)?)
                        .await?
                        .ok_or(Error::Refused)?;
                    ReviewPolicy::Reviewer {
                        reviewer: Party::Member(me.member_id),
                    }
                }
                Reviewer::None {} => ReviewPolicy::None,
            };
            (
                call(state, "updateWorkItem", ws, Some(Resource::Item(&item)))?
                    .at_revision(revision)?,
                value(UpdateWorkItem {
                    review: Some(policy),
                    ..Default::default()
                })?,
            )
        }
        Action::Assign {
            item,
            assignee,
            revision,
        } => {
            let request = call(state, "assignWorkItem", ws, Some(Resource::Item(&item)))?
                .viewed(state, revision)
                .await?;
            (
                request,
                value(Assign {
                    assignee: Some(assignee.into()),
                    note: String::new(),
                })?,
            )
        }
        Action::Route { ask, assignee } => (
            call(state, "answerAsk", ws, Some(Resource::Ask(&ask)))?,
            value(AnswerAsk {
                answer: Answer::Routing {
                    assignee: Assignee::Agent(assignee),
                    note: String::new(),
                },
                usage: None,
            })?,
        ),
        Action::Decide {
            ask,
            choice,
            assignee,
        } => {
            if matches!(choice, Choice::Unknown)
                || matches!(choice, Choice::Reassign) != assignee.is_some()
            {
                return Err(Error::Invalid);
            }
            (
                call(state, "answerAsk", ws, Some(Resource::Ask(&ask)))?,
                value(AnswerAsk {
                    answer: Answer::Decision {
                        choice,
                        assignee: assignee.map(Into::into),
                        note: String::new(),
                    },
                    usage: None,
                })?,
            )
        }
        Action::NewWorkspace {
            starts,
            name,
            key_prefix,
            organization,
            access,
        } => {
            if starts.is_some_and(|count| !super::setup::schema::valid_starts(count))
                || !(2..=10).contains(&key_prefix.len())
                || !key_prefix.as_bytes()[0].is_ascii_uppercase()
                || !key_prefix
                    .bytes()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
                || (access.is_some() && organization.is_none())
            {
                return Err(Error::Invalid);
            }
            let owner = match organization {
                Some(id) => Owner::Organization(id.to_string()),
                None => Owner::Person(person.user.to_string()),
            };
            let body = value(CreateWorkspace {
                questions_to_people: None,
                external_id: None,
                organization_access: access.map(Into::into),
                owner,
                name: name_text(name, 100)?,
                key_prefix,
                spend_unit: Some("credit".into()),
                limits: WorkspaceLimits {
                    period_seconds: Some(86_400),
                    ceilings: Limits {
                        max_runs_per_period: Some(
                            starts.unwrap_or(super::setup::DEFAULT_DAILY_STARTS),
                        ),
                        max_depth: Some(crate::services::guild::MAX_DEPTH),
                        ..Default::default()
                    },
                },
                extensions: Default::default(),
            })?;
            (call(state, "createWorkspace", None, None)?, body)
        }
        Action::Settings {
            goal_credits,
            period_credits,
            max_depth,
            max_children,
            name,
            starts,
            revision,
            access,
            coordinator,
        } => {
            let request = call(state, "updateWorkspace", ws, None)?.at_revision(revision)?;
            let name = name_text(name, 100)?;
            let spend = Spend {
                goal: goal_credits,
                period: period_credits,
            };
            let limits = starts::update(starts, spend, max_depth, max_children)?;
            if spend != Spend::default() {
                let info = Box::pin(starts::current(
                    state,
                    person,
                    ws.ok_or(Error::Invalid)?,
                    None,
                ))
                .await?;
                if info.revision != revision {
                    return Err(Error::Changed);
                }
                if info.spend_unit.as_deref() != Some("credit") {
                    return Err(Error::Invalid);
                }
            }
            let coordinator = match coordinator {
                Some(CoordinatorChange::Appoint {
                    agent,
                    reads_all: true,
                    grant,
                }) => {
                    Box::pin(leadership::ensure(
                        state,
                        person,
                        ws.ok_or(Error::Invalid)?,
                        &agent,
                        grant.as_deref(),
                        leadership::RoleChange::Coordinator(revision),
                    ))
                    .await?;
                    Some(Some(agent))
                }
                Some(CoordinatorChange::Appoint { .. }) => return Err(Error::Invalid),
                Some(CoordinatorChange::Remove {}) => Some(None),
                None => None,
            };
            let body = value(UpdateWorkspace {
                coordinator_reads_all: matches!(coordinator, Some(Some(_))),
                coordinator,
                organization_access: access.map(Into::into),
                name: Some(name),
                limits,
                ..Default::default()
            })?;
            (request, body)
        }
        Action::Create {
            title,
            goal,
            assignee,
        } => {
            let body: CreateWorkItem = serde_json::from_value(json!({
                "title": name_text(crate::services::guild::one_line(&title), 200)?,
                "goal": text(goal, 20000)?,
                "assignee": assignee.map(Assignee::from),
            }))
            .map_err(|_| Error::Invalid)?;
            (call(state, "createWorkItem", ws, None)?, value(body)?)
        }
        Action::Guidance {
            item,
            run,
            text: message,
        } => {
            return Box::pin(guidance::send(
                state,
                person,
                ws.ok_or(Error::Invalid)?,
                (item, run),
                guidance::Note::Direct(text(message, 8000)?),
                key,
                None,
            ))
            .await;
        }
        Action::Comment {
            item,
            text: message,
            mentioned_agents,
        } => {
            if mentioned_agents.len() > 20
                || mentioned_agents
                    .iter()
                    .enumerate()
                    .any(|(i, a)| mentioned_agents[..i].contains(a))
            {
                return Err(Error::Invalid);
            }
            if directed && !contract::available(state).await {
                return Err(Error::Changed);
            }
            (
                call(state, "createComment", ws, Some(Resource::Item(&item)))?,
                value(CreateComment {
                    text: text(message, 20000)?,
                    reply_to: None,
                    mentions: vec![],
                    mentioned_agents,
                })?,
            )
        }
        Action::ContinueNow { item, revision } => {
            let ws = ws.ok_or(Error::Invalid)?;
            let bytes = call(state, "getWorkItem", Some(ws), Some(Resource::Item(&item)))?
                .send(state, person)
                .await?;
            let current: Item = parse(&bytes)?;
            if current.id != item {
                return Err(Error::Unavailable);
            }
            if current.revision != Some(revision) {
                return Err(Error::Changed);
            }
            let (mut request, body) = match current.continuation().ok_or(Error::Changed)? {
                Continuation::Resume(run) => (
                    call(
                        state,
                        "resumeWorkItem",
                        Some(ws),
                        Some(Resource::Item(&item)),
                    )?,
                    value(Resume {
                        run_id: Some(run.clone()),
                        note: String::new(),
                    })?,
                ),
                Continuation::ClearStart => (
                    call(
                        state,
                        "updateWorkItem",
                        Some(ws),
                        Some(Resource::Item(&item)),
                    )?
                    .at_revision(revision)?,
                    json!({"not_before":null}),
                ),
            };
            request.request = request
                .request
                .header("Idempotency-Key", key.to_string())
                .json(&body);
            let mut updated: Item = parse(&request.send(state, person).await?)?;
            if updated.id != item {
                return Err(Error::Unavailable);
            }
            updated.can_continue_now = updated.continuation().is_some();
            return Ok(json!({"ok":true,"item":updated}));
        }
        Action::Resume {
            item,
            run,
            revision,
        } => {
            let bytes = call(state, "getWorkItem", ws, Some(Resource::Item(&item)))?
                .send(state, person)
                .await?;
            let current = detail(state, ws.ok_or(Error::Invalid)?, &item, &bytes).await?;
            if current.resume_run.as_ref() != Some(&run)
                || (revision.is_some() && revision != current.revision)
            {
                return Err(Error::Changed);
            }
            (
                call(state, "resumeWorkItem", ws, Some(Resource::Item(&item)))?
                    .viewed(state, revision)
                    .await?,
                value(Resume {
                    run_id: Some(run),
                    note: String::new(),
                })?,
            )
        }
        Action::Cancel {
            item,
            reason,
            revision,
        } => {
            let request = call(state, "closeWorkItem", ws, Some(Resource::Item(&item)))?
                .viewed(state, revision)
                .await?;
            (
                request,
                value(Close {
                    outcome: CloseAs::Canceled,
                    reason: text(reason, 2000)?,
                })?,
            )
        }
        Action::Answer {
            ask,
            text: message,
            note,
        } => {
            let note = note
                .filter(|s| !s.trim().is_empty())
                .map(|s| text(s, 2000))
                .transpose()?;
            if note.is_some() {
                workflows::require_access(state, person).await?;
            }
            (
                call(state, "answerAsk", ws, Some(Resource::Ask(&ask)))?,
                value(AnswerAsk {
                    answer: Answer::Question {
                        text: text(message, 20000)?,
                        note,
                    },
                    usage: None,
                })?,
            )
        }
        Action::Review {
            ask,
            approve,
            feedback,
        } => {
            let verdict = if approve {
                Verdict::Approve
            } else {
                Verdict::RequestChanges
            };
            let feedback = if approve && feedback.is_empty() {
                feedback
            } else {
                text(feedback, 20000)?
            };
            (
                call(state, "answerAsk", ws, Some(Resource::Ask(&ask)))?,
                value(AnswerAsk {
                    answer: Answer::Review { verdict, feedback },
                    usage: None,
                })?,
            )
        }
    };
    request.request = request
        .request
        .header("Idempotency-Key", key.to_string())
        .json(&body);
    let answer = request
        .send_checked(person.bearer(state).await?, None, review)
        .await;
    // Also after a lost reply, because Guild may have saved the change.
    if coordinator
        && answer.as_ref().map_or_else(Error::uncertain, |_| true)
        && let Some(ws) = ws
    {
        crate::services::guild::coordinator_changed(state, ws.as_str()).await;
    }
    let bytes = if directed || conditional {
        contract::checked(state, answer).await?
    } else {
        answer?
    };
    if let (Some(ws), Some(ask)) = (ws, answered) {
        crate::services::guild::notices::answered(&state.db, &person.user.to_string(), ws, &ask)
            .await;
    }
    if new_workspace {
        value(parse::<Created<WorkspaceId>>(&bytes)?)
    } else if creating {
        value(parse::<Created<WorkItemId>>(&bytes)?)
    } else {
        Ok(json!({"ok": true}))
    }
}

#[cfg(test)]
mod contract_tests {
    use super::*;

    // Hold each connection independently so a late reply on the first
    // cannot serve the second request.
    async fn delayed_read(
        method: reqwest::Method,
        headers: [u64; 2],
        body: u64,
        invalidate: bool,
    ) -> (Result<Vec<u8>>, usize, Duration) {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        };
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/items?limit=7", listener.local_addr().unwrap());
        let seen = Arc::new(AtomicUsize::new(0));
        let invalid = Arc::new(AtomicBool::new(false));
        let count = seen.clone();
        let flag = invalid.clone();
        let server = tokio::spawn(async move {
            let mut replies = tokio::task::JoinSet::new();
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut head = Vec::new();
                while !head.windows(4).any(|part| part == b"\r\n\r\n") {
                    if stream.read_buf(&mut head).await.unwrap_or(0) == 0 {
                        break;
                    }
                }
                let attempt = count.fetch_add(1, Ordering::SeqCst);
                if invalidate {
                    flag.store(true, Ordering::Release);
                }
                replies.spawn(async move {
                    tokio::time::sleep(Duration::from_secs(headers[attempt])).await;
                    let _ = stream
                        .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 1\r\n\r\n")
                        .await;
                    tokio::time::sleep(Duration::from_secs(body)).await;
                    let _ = stream.write_all(&[b'1' + attempt as u8]).await;
                });
            }
        });
        let call = Call {
            name: "test",
            request: super::super::Config::http_client()
                .unwrap()
                .request(method, url),
            success: 200,
        };
        let start = tokio::time::Instant::now();
        let result = call
            .send_checked(
                header::HeaderValue::from_static("Bearer private-test-value"),
                Some(&invalid),
                None,
            )
            .await;
        server.abort();
        (result, seen.load(Ordering::SeqCst), start.elapsed())
    }

    #[tokio::test]
    async fn repeat_a_read_that_gets_no_answer() {
        let (reply, count, _) = delayed_read(reqwest::Method::GET, [30, 0], 0, false).await;
        assert_eq!(reply.unwrap(), b"2");
        assert_eq!(count, 2);
    }

    #[tokio::test]
    async fn two_reads_without_headers_share_one_deadline() {
        let (reply, count, elapsed) = delayed_read(reqwest::Method::GET, [30, 30], 0, false).await;
        assert_eq!(reply, Err(Error::Unavailable));
        assert_eq!(count, 2);
        assert!((Duration::from_secs(9)..Duration::from_secs(12)).contains(&elapsed));
    }

    #[tokio::test]
    async fn a_late_first_answer_cannot_replace_the_second() {
        let (reply, count, _) = delayed_read(reqwest::Method::GET, [5, 2], 0, false).await;
        assert_eq!(reply.unwrap(), b"2");
        assert_eq!(count, 2);
    }

    #[tokio::test]
    async fn a_second_503_a_change_and_a_503_after_silence_keep_the_refusal() {
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::any};
        let server = MockServer::start().await;
        for (method, silent, calls) in [
            (reqwest::Method::GET, false, 2),
            (reqwest::Method::POST, false, 1),
            (reqwest::Method::GET, true, 2),
        ] {
            server.reset().await;
            if silent {
                Mock::given(any())
                    .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(30)))
                    .up_to_n_times(1)
                    .mount(&server)
                    .await;
            }
            Mock::given(any())
                .respond_with(ResponseTemplate::new(503).insert_header("Retry-After", "7"))
                .mount(&server)
                .await;
            let reply = Call {
                name: "test",
                request: super::super::Config::http_client()
                    .unwrap()
                    .request(method, server.uri()),
                success: 200,
            }
            .send_with(header::HeaderValue::from_static(
                "Bearer private-test-value",
            ))
            .await;
            assert_eq!(
                reply,
                Err(Error::RetryAfter(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    Duration::from_secs(7)
                ))
            );
            assert_eq!(server.received_requests().await.unwrap().len(), calls);
        }
    }

    #[tokio::test]
    async fn late_bodies_changes_and_refused_credentials_do_not_repeat() {
        let (body, change, refused) = tokio::join!(
            delayed_read(reqwest::Method::GET, [0, 0], 5, false),
            delayed_read(reqwest::Method::POST, [5, 0], 0, false),
            delayed_read(reqwest::Method::GET, [30, 0], 0, true),
        );
        for (reply, count, _) in [body, change] {
            assert_eq!(reply.unwrap(), b"1");
            assert_eq!(count, 1);
        }
        assert_eq!(refused.0, Err(Error::Unavailable));
        assert_eq!(refused.1, 1);
    }

    /// Hangs up on the first `lost` requests, before or in the middle of the
    /// reply, and answers the later ones.
    async fn unsteady(
        lost: usize,
        half: bool,
        status: &'static str,
    ) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::atomic::Ordering;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut head = Vec::new();
                while !head.windows(4).any(|part| part == b"\r\n\r\n") {
                    if stream.read_buf(&mut head).await.unwrap_or(0) == 0 {
                        break;
                    }
                }
                let head = |status| {
                    format!("HTTP/1.1 {status}\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{{")
                };
                let reply = if count.fetch_add(1, Ordering::SeqCst) >= lost {
                    head("200 OK") + "}"
                } else if half {
                    head(status)
                } else {
                    continue;
                };
                let _ = stream.write_all(reply.as_bytes()).await;
            }
        });
        (url, seen)
    }

    #[tokio::test]
    async fn only_a_read_is_repeated_once_after_a_lost_connection() {
        use std::sync::atomic::Ordering;
        for (method, lost, half, refused, answered, requests) in [
            (reqwest::Method::GET, 1, false, false, true, 2),
            (reqwest::Method::GET, 1, true, false, true, 2),
            (reqwest::Method::GET, 9, false, false, false, 2),
            (reqwest::Method::GET, 9, true, false, false, 2),
            // Another request learned meanwhile that the credential is refused.
            (reqwest::Method::GET, 1, false, true, false, 1),
            (reqwest::Method::POST, 1, false, false, false, 1),
            (reqwest::Method::POST, 1, true, false, false, 1),
        ] {
            let (url, seen) = unsteady(lost, half, "200 OK").await;
            let http = reqwest::Client::builder().no_proxy().build().unwrap();
            let invalid = std::sync::atomic::AtomicBool::new(refused);
            let reply = Call {
                name: "test",
                request: http.request(method, url),
                success: 200,
            }
            .send_checked(
                header::HeaderValue::from_static("Bearer private-test-value"),
                Some(&invalid),
                None,
            )
            .await;
            if answered {
                assert_eq!(reply.unwrap(), b"{}");
            } else {
                assert_eq!(reply.unwrap_err(), Error::Unavailable);
            }
            assert_eq!(seen.load(Ordering::SeqCst), requests);
        }
    }

    #[tokio::test]
    async fn a_refusal_that_breaks_off_is_unknown_and_never_repeated() {
        use std::sync::atomic::Ordering;
        for method in [reqwest::Method::GET, reqwest::Method::POST] {
            for status in [
                "401 Unauthorized",
                "409 Conflict",
                "429 Too Many Requests\r\nretry-after: 60",
                "500 Internal Server Error",
                "503 Service Unavailable\r\nretry-after: 60",
            ] {
                let (url, seen) = unsteady(1, true, status).await;
                let http = reqwest::Client::builder().no_proxy().build().unwrap();
                let reply = Call {
                    name: "test",
                    request: http.request(method.clone(), url),
                    success: 200,
                }
                .send_with(header::HeaderValue::from_static(
                    "Bearer private-test-value",
                ))
                .await;
                assert_eq!(reply.unwrap_err(), Error::Unavailable, "{method} {status}");
                assert_eq!(seen.load(Ordering::SeqCst), 1, "{method} {status}");
            }
        }
    }

    #[test]
    fn board_work_preserves_priority_for_the_queue() {
        let item: Item = serde_json::from_value(json!({
            "id":"wrk_00000000000000000000000001","key":"T-1","title":"Read","goal":"Read",
            "originator":"mem_00000000000000000000000001","status":"queued","priority":"high",
            "holds":["capacity"],"blocked_by":[],"acceptance_criteria":[]
        }))
        .unwrap();
        assert_eq!(json!(item)["priority"], "high");
    }

    #[test]
    fn board_work_omits_unfamiliar_priority_without_losing_the_page() {
        let item = json!({
            "id":"wrk_00000000000000000000000001","key":"T-1","title":"Read","goal":"Read",
            "originator":"mem_00000000000000000000000001","status":"queued","priority":"future_kind",
            "holds":["capacity"],"blocked_by":[],"acceptance_criteria":[]
        });
        let bytes = serde_json::to_vec(&json!({"items":[item]})).unwrap();
        let page = page::<Item>(&bytes).unwrap();
        assert_eq!(page["items"][0]["key"], "T-1");
        assert!(page["items"][0].get("priority").is_none());
    }

    #[test]
    fn workspace_conflicts_and_named_limits_use_only_known_fields() {
        let read =
            |v: Value| Error::problem(StatusCode::CONFLICT, &serde_json::to_vec(&v).unwrap(), None);
        let reason = |key| Error::Reason(StatusCode::CONFLICT, key);
        for body in [
            json!({"code":"invalid_state","current":"stopped"}),
            json!({"code":"invalid_state","conflict":{"stopped":true}}),
        ] {
            assert_eq!(read(body), reason("workspace_stopped"));
        }
        assert_eq!(
            read(json!({"code":"invalid_state","conflict":{"stopped":false},"current":"stopped"})),
            reason("invalid_state")
        );
        for (limit, code) in [
            ("members_per_workspace", "limit_members_per_workspace"),
            (
                "invitations_per_workspace",
                "limit_invitations_per_workspace",
            ),
            ("run_log", "limit_run_log"),
            ("future", "limit_reached"),
        ] {
            assert_eq!(
                read(json!({"code":"limit_reached","limit":limit,"detail":"do not show"})),
                reason(code)
            );
        }
        assert!(
            crate::services::guild::refusals::message("limit_invitations_per_workspace")
                .unwrap()
                .contains("50")
        );
        assert!(name_text("A\u{2028}B".into(), 100).is_err());
    }

    #[test]
    fn spending_refusals_only_project_a_bounded_maximum() {
        for (suffix, expected) in [
            ("0", Some(0)),
            ("120000001", Some(120000001)),
            ("1200 secret", None),
            ("9007199254740992", None),
        ] {
            let problem = json!({"code":"invalid","errors":[{"field":"/limits/max_spend_micros_per_period",
                "message":format!("is over what this deployment allows a workspace in this period, which is {suffix}")}]});
            assert_eq!(
                Error::problem(
                    StatusCode::BAD_REQUEST,
                    &serde_json::to_vec(&problem).unwrap(),
                    None
                ),
                Error::SpendCeiling(expected)
            );
        }
    }

    #[test]
    fn work_page_reads_only_named_result_values() {
        let item: Item=serde_json::from_value(json!({"id":format!("wrk_{:026}",1),"key":"P-1","title":"Title","goal":"Goal","status":"completed",
            "originator":format!("mem_{:026}",1),"holds":[],"blocked_by":[],"acceptance_criteria":[],
            "expected_values":[{"name":"arrived","type":"future","description":"Arrival date"}],
            "result":{"summary":"Done","output":{"other":"private","values":{"arrived":"Today","price":0,"late":false}}}})).unwrap();
        let view = json!(item);
        assert_eq!(view["expected_values"][0]["description"], "Arrival date");
        assert_eq!(
            view["result"]["values"],
            json!({"arrived":"Today","price":0,"late":false})
        );
        assert!(!view.to_string().contains("private"));
        for output in [json!(42), json!({"values":[1]}), Value::Null] {
            let result: Submission =
                serde_json::from_value(json!({"summary":"Done","output":output})).unwrap();
            assert!(result.values.is_none());
        }
    }

    #[test]
    fn unknown_review_policy_is_visible_without_copying_the_reviewer() {
        let mut w = json!({"id":format!("wrk_{:026}",1),"key":"P-1","title":"Title","goal":"Goal","status":"working",
          "originator":format!("mem_{:026}",1),"holds":[],"blocked_by":[],"acceptance_criteria":[]});
        let reviewer = json!({"type":"agent","id":format!("agt_{:026}",2)});
        w["review"] = json!({"type":"reviewer","reviewer":reviewer,"private":"hidden"});
        w["revisions_requested"] = json!(2);
        let view = json!(serde_json::from_value::<Item>(w.clone()).unwrap());
        assert_eq!(view["reviewer"], reviewer);
        assert_eq!(view["revisions_requested"], 2);
        assert!(!view.to_string().contains("hidden"));
        w["review"] = json!({"type":"future","reviewer":"private"});
        let item: Item = serde_json::from_value(w).unwrap();
        let view = json!(item);
        assert_eq!(view["unknown_review"], true);
        assert!(!view.to_string().contains("private"));
    }
}
