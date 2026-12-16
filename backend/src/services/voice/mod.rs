//! Realtime voice coordination; provider input never grants execution authority.
pub mod access;
pub mod announcements;
pub mod application;
pub mod binding;
pub mod catalog;
pub mod client_key;
#[cfg(test)]
mod client_key_tests;
pub mod confirmation;
#[cfg(test)]
mod confirmation_tests;
mod control;
#[cfg(test)]
mod credential_tests;
pub mod credentials;
pub mod diagnostics;
pub mod dictation;
mod echo;
pub mod execution;
pub mod grok;
pub mod grok_runtime;
#[cfg(test)]
mod grok_runtime_tests;
mod hangup_command;
#[cfg(test)]
mod hangup_session_tests;
mod link_handles;
pub(crate) mod links;
pub mod openai;
#[cfg(test)]
mod openai_tests;
#[cfg(test)]
mod playback_tests;
pub mod progress;
pub mod receipt;
mod responses;
pub(crate) use responses::{RESPONSE_USAGE_LIMIT, recorded_usage as recorded_response_usage};
pub mod runtime;
pub mod session;
mod speech;
#[cfg(test)]
mod startup_tests;
#[cfg(test)]
mod tests;
mod tokens;
mod tools;
pub mod transcript;
mod transport;

/// Coalesced in-process wake-up; the existing sweep remains the durable backstop.
static DISPATCH: std::sync::LazyLock<tokio::sync::Notify> =
    std::sync::LazyLock::new(tokio::sync::Notify::new);
pub fn wake_dispatch() {
    DISPATCH.notify_one();
}
pub async fn dispatch_wakeup() {
    DISPATCH.notified().await;
}

/// Only compiled, vetted adapters may consume metadata. Models/voices come solely from catalog.
pub fn supported_metadata(voice: &crate::models::downstream_service::VoiceInference) -> bool {
    matches!(
        voice.protocol,
        crate::models::downstream_service::VoiceProtocol::OpenaiLive
            | crate::models::downstream_service::VoiceProtocol::XaiRealtime
    ) && super::inference_voice::validate(voice).is_ok()
}

/// Recheck catalog choices at admission and on every live credential revalidation.
pub fn selected_voice(
    metadata: &crate::models::downstream_service::VoiceInference,
    model: &str,
    voice: Option<&str>,
) -> crate::errors::AppResult<String> {
    if !supported_metadata(metadata) || !metadata.models.iter().any(|m| m.id == model) {
        return Err(crate::errors::AppError::VoiceProviderUnavailable);
    }
    voice
        .or_else(|| metadata.voices.first().map(|v| v.id.as_str()))
        .filter(|id| metadata.voices.iter().any(|v| v.id == *id))
        .map(str::to_owned)
        .ok_or(crate::errors::AppError::VoiceProviderUnavailable)
}

pub(crate) mod shared;

#[cfg(test)]
pub(crate) use tokens::context as token_billing_context_for_test;
