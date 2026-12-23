mod config;
pub(crate) mod ingress;
mod limits;
mod receipts;

pub use config::Config;
#[cfg(test)]
pub(crate) use config::tests::configured;
pub(crate) use limits::{MAX_PUSH_BYTES, PUSH_TIMEOUT};
pub(crate) use receipts::ensure_indexes;

use crate::models::assistant_conversation::AssistantConversation;

pub const READINESS: &str = "assistant:guild-v1";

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
