use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

pub const COLLECTION_NAME: &str = "assistant_group_tasks";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Assigned,
    AwaitingReview,
    ChangesRequested,
    Completed,
    Cancelled,
    Stalled,
}

impl TaskStatus {
    pub fn terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeadlineDisposition {
    CoordinatorAdmitted,
    BudgetExhausted,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalActor {
    Owner,
    Reviewer,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Assignment {
    pub agent_id: String,
    pub delivery_message_id: Option<String>,
    pub(crate) binding: Option<TurnBinding>,
}

impl Assignment {
    pub fn new(agent_id: String) -> Self {
        Self {
            agent_id,
            delivery_message_id: None,
            binding: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnBinding {
    pub thread_id: String,
    pub turn_id: String,
}

/// Immutable identity of a committed call. Text remains in the group message;
/// this bounded task-local metadata permits an exact retry after bindings clear.
#[derive(Clone, Serialize, Deserialize)]
pub struct CommittedReceipt {
    pub agent_id: String,
    pub api_key_id: String,
    pub binding: TurnBinding,
    pub request_digest: String,
    pub message_id: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct GroupTask {
    #[serde(rename = "_id")]
    pub id: String,
    pub user_id: String,
    pub group_id: String,
    pub coordinator_agent_id: String,
    pub assignees: Vec<Assignment>,
    pub reviewer_agent_id: String,
    pub deliverables: Vec<String>,
    pub completion_criteria: String,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub due_at: DateTime<Utc>,
    pub timezone: String,
    pub status: TaskStatus,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")]
    pub updated_at: DateTime<Utc>,
    pub source_message_id: String,
    pub review_message_id: Option<String>,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub deadline_checked_at: Option<DateTime<Utc>>,
    pub deadline_disposition: Option<DeadlineDisposition>,
    pub terminal_actor: Option<TerminalActor>,
    pub terminal_message_id: Option<String>,
    #[serde(default, with = "crate::models::bson_datetime::optional")]
    pub expires_at: Option<DateTime<Utc>>,
    pub(crate) create_digest: String,
    pub(crate) round: i32,
    #[serde(default)]
    pub(crate) handoffs_used: i32,
    pub(crate) deadline_revision: i32,
    pub(crate) review_binding: Option<TurnBinding>,
    #[serde(default)]
    pub(crate) committed_receipts: Vec<CommittedReceipt>,
}
