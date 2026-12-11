use serde::{Deserialize, Serialize};

/// Per-person feed rows have the AssistantNotification shape. Older workers must
/// never try to resolve or purge their new Grants source as a missing conversation.
pub const COLLECTION_NAME: &str = "assistant_guest_approval_notifications";

/// The parent agent and map key identify the specialist and its service grant.
#[derive(Clone, Serialize, Deserialize)]
pub struct GuestApprovalRefusal {
    pub service_name: String,
    pub method: String,
    pub path_template: Option<String>,
    pub reason: String,
    pub last_refused_at: bson::DateTime,
    pub last_signal_at: bson::DateTime,
}
