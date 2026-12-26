//! Only known limit names cross the page, transcript and model boundaries.
//! Neither the service detail nor a future name is safe to echo.
use guild_client::{
    Error,
    contract::{ask::StopReason, error::ErrorCode},
};

const LIMITS: &[(StopReason, &str, &str)] = &[
    (
        StopReason::Depth,
        "limit_depth",
        "The plan reached its depth limit.",
    ),
    (
        StopReason::Children,
        "limit_children",
        "This work item has too many direct parts.",
    ),
    (
        StopReason::Descendants,
        "limit_descendants",
        "The plan reached its limit on work items.",
    ),
    (
        StopReason::Handoffs,
        "limit_handoffs",
        "The handoff limit was reached.",
    ),
    (
        StopReason::Revisions,
        "limit_revisions",
        "The revision limit was reached.",
    ),
    (
        StopReason::Attempts,
        "limit_attempts",
        "The attempt limit was reached.",
    ),
    (
        StopReason::Returns,
        "limit_returns",
        "The return limit was reached.",
    ),
    (
        StopReason::Unclaimed,
        "limit_unclaimed",
        "No one picked up this work.",
    ),
    (
        StopReason::RunsPerPeriod,
        "limit_runs_per_period",
        "The run limit for this period was reached.",
    ),
    (
        StopReason::SpendPerPeriod,
        "limit_spend_per_period",
        "The spending limit for this period was reached.",
    ),
    (
        StopReason::SpendPerRoot,
        "limit_spend_per_root",
        "The spending limit for this work was reached.",
    ),
    (
        StopReason::Messages,
        "limit_messages",
        "Agents have sent all the messages allowed for this goal.",
    ),
    (
        StopReason::Asks,
        "limit_asks",
        "Agents have asked all the questions allowed for this goal.",
    ),
    (
        StopReason::OpenAsks,
        "limit_open_asks",
        "Too many questions are open. Answer or withdraw one first.",
    ),
    (
        StopReason::FollowUps,
        "limit_follow_ups",
        "This goal has reached its limit on follow-up work.",
    ),
    (
        StopReason::RequestsPerWorkspace,
        "limit_requests_per_workspace",
        "Too many requests to this workspace. Try again later.",
    ),
    (
        StopReason::RequestsPerCaller,
        "limit_requests_per_caller",
        "You sent too many requests. Try again later.",
    ),
    (
        StopReason::RequestsPerDeployment,
        "limit_requests_per_deployment",
        "The workspace service is busy. Try again later.",
    ),
    (
        StopReason::RequestsPerTrigger,
        "limit_requests_per_trigger",
        "This trigger received too many requests. Try again later.",
    ),
    (
        StopReason::OpenStreams,
        "limit_open_streams",
        "Too many live connections are open. Close one first.",
    ),
    (
        StopReason::WorkspacesPerOwner,
        "limit_workspaces_per_owner",
        "This owner has reached the limit on active workspaces. Archive one first.",
    ),
    (
        StopReason::RuntimesPerPerson,
        "limit_runtimes_per_person",
        "You have reached the limit on private runners.",
    ),
    (
        StopReason::AgentsPerWorkspace,
        "limit_agents_per_workspace",
        "This workspace has reached its agent limit. Archive an agent first.",
    ),
    (
        StopReason::MembersPerWorkspace,
        "limit_members_per_workspace",
        "This workspace has reached its member limit.",
    ),
    (
        StopReason::DepartmentsPerWorkspace,
        "limit_departments_per_workspace",
        "This workspace has reached its department limit. Archive a department first.",
    ),
    (
        StopReason::ProjectsPerWorkspace,
        "limit_projects_per_workspace",
        "This workspace has reached its project limit. Archive a project first.",
    ),
    (
        StopReason::InvitationsPerWorkspace,
        "limit_invitations_per_workspace",
        "This workspace has 50 open invitation links. Revoke one or wait for one to expire.",
    ),
    (
        StopReason::TriggersPerWorkspace,
        "limit_triggers_per_workspace",
        "This workspace has 200 triggers. Delete one first.",
    ),
    (
        StopReason::CommentsPerWorkItem,
        "limit_comments_per_work_item",
        "This work item has reached its limit of 10,000 comments.",
    ),
    (
        StopReason::ArtifactsPerWorkItem,
        "limit_artifacts_per_work_item",
        "This work item has reached its limit of 1,000 artifacts.",
    ),
    (
        StopReason::BlockersPerWorkItem,
        "limit_blockers_per_work_item",
        "This work already depends on 50 items. Remove a dependency first.",
    ),
    (
        StopReason::KeysPerAgent,
        "limit_keys_per_agent",
        "This agent already has 10 keys. Remove a key first.",
    ),
    (
        StopReason::SigningSecrets,
        "limit_signing_secrets",
        "Five signing secrets are still active. Wait for one to expire.",
    ),
    (
        StopReason::RunLog,
        "limit_run_log",
        "The log is full. The run continues.",
    ),
    (
        StopReason::RunsPerDay,
        "limit_runs_per_day",
        "This workspace has reached its daily run limit.",
    ),
    (
        StopReason::SpendPerDay,
        "limit_spend_per_day",
        "This workspace has reached its daily spending limit.",
    ),
];

pub(crate) fn code(limit: Option<StopReason>) -> &'static str {
    LIMITS
        .iter()
        .find(|entry| Some(entry.0) == limit)
        .map_or("limit_reached", |entry| entry.1)
}

pub(crate) fn remote(error: &Error) -> Option<&'static str> {
    match error {
        Error::Refused(e) if e.problem.code == ErrorCode::LimitReached => {
            Some(code(e.problem.limit))
        }
        _ => None,
    }
}

pub(crate) fn message(code: &str) -> Option<&'static str> {
    LIMITS
        .iter()
        .find(|entry| entry.1 == code)
        .map(|entry| entry.2)
}
