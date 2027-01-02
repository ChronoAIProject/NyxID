mod asks;
pub(crate) mod assignment;
pub(crate) mod capacity;
mod card;
pub(crate) mod notices;
pub(crate) use card::{profile_label, published_skills};
mod config;
pub(crate) mod credit;
mod directory;
pub(crate) use directory::agent_spend;
pub(super) use directory::directory_credential;
pub(crate) mod ingress;
mod limits;
pub(crate) mod organization;
pub(crate) mod owners;
// Consent support is advertised only by builds with the publication and
// review handlers. Unknown capabilities fail closed on this reader.
pub const ORG_CONSENT_READINESS: &str = "assistant:workspace-org-consent-v1";
pub const ORG_EXECUTION_READINESS: &str = "assistant:workspace-org-execution-v1";
mod receipts;
pub(crate) mod record;
pub(crate) mod refusals;
pub(crate) mod registration;
pub(crate) mod requester;
mod routing;
pub(crate) mod sharing;
mod sync;
#[cfg(test)]
pub(crate) use sync::{
    replay,
    tests::{Stub, serve},
};
pub(crate) mod worker;

pub use config::Config;
#[cfg(test)]
pub(crate) use config::tests::configured;
pub(crate) use limits::{MAX_DEPTH, MAX_LIVE_INPUTS, MAX_NOTE_CHARS, MAX_PUSH_BYTES, PUSH_TIMEOUT};
pub(crate) use sync::{coordinator_changed, spawn};

pub(crate) const CHILDREN_PER_PARENT: u32 = limits::CHILDREN_PER_PARENT;

#[cfg(test)]
pub(crate) fn configure_for_setup_tests(state: &crate::AppState) {
    organization::configure(&state.guild.as_ref().unwrap().runtime_id);
}

#[cfg(test)]
pub(crate) async fn publish_one(state: &crate::AppState) -> crate::errors::AppResult<bool> {
    sync::one(state, &state.guild.as_ref().unwrap().runtime_id).await
}

pub(crate) async fn ensure_indexes(db: &mongodb::Database) -> mongodb::error::Result<()> {
    asks::ensure_indexes(db).await?;
    requester::ensure_indexes(db).await?;
    receipts::ensure_indexes(db).await?;
    worker::ensure_indexes(db).await?;
    registration::ensure_indexes(db).await
}

use crate::models::assistant_conversation::AssistantConversation;

use guild_client::contract::{
    common::{Leader, Party},
    ids::AgentId,
    view::TeamDepartment,
};

/// The timestamp covers future states. Keep known terminal states for
/// snapshots from older senders that omitted it.
pub(crate) fn work_over(item: &guild_client::contract::work::WorkItem) -> bool {
    item.is_over() || item.status.is_terminal()
}

pub(crate) fn stopped(
    conflict: Option<&guild_client::contract::error::Conflict>,
    legacy: Option<&serde_json::Value>,
) -> bool {
    conflict.map_or_else(
        || legacy.and_then(serde_json::Value::as_str) == Some("stopped"),
        |c| c.stopped,
    )
}

// Only a missing recipient permits fallback to the legacy agent ID.
// No recipient in either form means the current worker.
pub(crate) fn recipient(recipient: &Option<Party>, to: &Option<AgentId>) -> Option<Party> {
    recipient.clone().or_else(|| to.clone().map(Party::Agent))
}

pub(crate) fn team_leader(d: &TeamDepartment) -> Option<Leader> {
    d.led_by
        .clone()
        .or_else(|| d.leader.clone().map(Leader::Agent))
}

/// A workspace refuses line breaks and other control characters in a title.
pub(crate) fn one_line(title: &str) -> String {
    title
        .split(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

pub const ASSIGNMENT_READINESS: &str = "assistant:workspace-assignment-v1";
pub const LIVE_READINESS: &str = "assistant:workspace-live-v1";
pub const GOALS_READINESS: &str = "assistant:guild-goals-v1";
pub const REQUESTER_READINESS: &str = "assistant:guild-requester-v1";

/// Reading organization ownership does not enable publication or execution.
pub const ORG_STORAGE_READINESS: &str = "assistant:workspace-org-storage-v1";

/// Request-local only. A report has no assignment, tools or approval path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Authority {
    Worker(crate::models::guild_turn::Execution),
    Report,
}

#[derive(Clone)]
pub(crate) enum Start {
    Worker(Box<worker::ClaimInput>),
    Return(Box<requester::Admission>),
    Reconnect(Box<crate::services::assistant_workspaces::setup::reconnect::Resume>),
}

pub const MULTI_SHARE_READINESS: &str = "assistant:workspace-multi-share-v1";
pub const VALUES_READINESS: &str = "assistant:workspace-expected-values-v1";
pub const PART_REVISIONS_READINESS: &str = "assistant:workspace-part-revisions-v1";
pub const PART_OPTIONS_READINESS: &str = "assistant:workspace-part-options-v1";
pub const JOB_CONTINUATION_READINESS: &str = "assistant:workspace-job-continuation-v1";
pub const SERVICE_JOBS_READINESS: &str = "assistant:workspace-service-jobs-v1";
pub const RESULT_CORRECTION_READINESS: &str = "assistant:workspace-result-correction-v1";
pub const TOOL_CHECK_READINESS: &str = "assistant:workspace-tool-check-v1";
pub const REPLAY_READINESS: &str = "assistant:workspace-replay-v1";
pub const CARD_READINESS: &str = "assistant:workspace-agent-card-v1";
pub const READINESS: &str = "assistant:guild-v1";
pub const ANSWERS_READINESS: &str = "assistant:guild-answers-v1";
pub const ROUTING_RETRY_READINESS: &str = "assistant:workspace-routing-retry-v1";
pub const ARGUMENTS_READINESS: &str = "assistant:guild-action-arguments-v1";
pub const MODES_READINESS: &str = "assistant:guild-modes-v1";
pub const PERSON_QUESTION_READINESS: &str = "assistant:guild-person-question-v1";
pub const HOLDER_QUESTION_READINESS: &str = "assistant:guild-person-question-v2";
pub const RECOVERY_READINESS: &str = "assistant:guild-recovery-v1";
pub const OPEN_GOALS_READINESS: &str = "assistant:workspace-open-goals-v1";

pub(super) fn execution_thread(row: &AssistantConversation) -> bool {
    row.guild_run_id.is_some()
        || row
            .active_turn
            .as_ref()
            .is_some_and(|turn| turn.guild.is_some())
}

/// Fail closed even for an idle key or a stale execution. Queued input and
/// prior continuation history alone do not change ordinary chat authority.
pub(super) fn requires_authority(row: &AssistantConversation) -> bool {
    execution_thread(row)
        || row
            .active_turn
            .as_ref()
            .is_some_and(|turn| turn.events.iter().any(|event| event.guild_input.is_some()))
}
