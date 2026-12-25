//! Shared post-parse channel routing and callback dispatch.

use super::channel_guest_access::relay as guest_relay;
use super::channel_inbound_diagnostics::{self as diagnostics, Outcome};
use super::channel_platform::{InboundMessage, PlatformAdapter};
use crate::AppState;
use crate::errors::AppError;
use crate::models::{channel_bot::ChannelBot, channel_message::ChannelMessage};
use crate::services::{channel_relay_service, channel_routing_service};
use crate::telemetry::{
    TelemetryClient, TelemetryContext, TelemetryEvent, emit_event, should_sample_event,
};
use futures::future::BoxFuture;
use std::sync::Arc;

pub(crate) struct InboundDeps<'a> {
    pub(crate) db: &'a crate::db::DbHandle,
    pub(crate) config: &'a crate::config::AppConfig,
    pub(crate) billing: &'a super::billing::BillingService,
    pub(crate) jwt_keys: &'a crate::crypto::jwt::JwtKeys,
    pub(crate) http_client: &'a reqwest::Client,
    pub(crate) encryption_keys: &'a crate::crypto::aes::EncryptionKeys,
    pub(crate) token_exchange_cache:
        &'a std::sync::Arc<crate::services::provider_token_exchange_service::TokenExchangeCache>,
    pub(crate) telemetry: Option<&'a TelemetryClient>,
}

impl<'a> From<&'a AppState> for InboundDeps<'a> {
    fn from(value: &'a AppState) -> Self {
        Self {
            db: &value.db,
            config: &value.config,
            billing: &value.billing,
            jwt_keys: &value.jwt_keys,
            http_client: &value.http_client,
            encryption_keys: value.encryption_keys.as_ref(),
            token_exchange_cache: &value.token_exchange_cache,
            telemetry: value.telemetry.as_deref(),
        }
    }
}

/// Truncated SHA-256 of a platform conversation ID, for use in telemetry
/// properties where raw conversation IDs must not be emitted. Returns the
/// first 16 hex chars (8 bytes) of the digest — enough entropy for
/// per-conversation cardinality analysis, short enough to stay ergonomic.
pub(crate) fn hash_conversation_id(id: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(id.as_bytes());
    let digest = hasher.finalize();
    hex::encode(&digest[..8])
}

/// The authenticated receive path, never inferred from a registration snapshot.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum InboundSource {
    Webhook,
    Poll,
    DiscordGateway,
}

impl InboundSource {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Webhook => "webhook",
            Self::Poll => "poll",
            Self::DiscordGateway => "discord_gateway",
        }
    }
}

pub(crate) async fn process_inbound_messages(
    source: InboundSource,
    state: InboundDeps<'_>,
    bot: &crate::models::channel_bot::ChannelBot,
    adapter: &dyn crate::services::channel_platform::PlatformAdapter,
    messages: &[crate::services::channel_platform::InboundMessage],
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    process_messages(source, state, bot, adapter, messages, None, None, None).await
}

struct ManagerAdmission {
    claim: super::coordination_service::EventDedupClaim,
    admitted: tokio::sync::oneshot::Sender<()>,
    dispatch: tokio::sync::oneshot::Receiver<()>,
}

#[cfg(test)]
tokio::task_local! {
    pub(crate) static MANAGER_TEST: ManagerTest;
}

#[cfg(test)]
#[derive(Clone)]
pub(crate) enum ManagerTest {
    Refused,
    Readiness,
    Interrupt,
    Hold(
        std::sync::Arc<tokio::sync::Notify>,
        std::sync::Arc<tokio::sync::Notify>,
    ),
}

pub(crate) enum ManagerDelivery {
    Complete,
    Pending,
    Admitted(futures::future::BoxFuture<'static, ()>),
}

/// Retrying a deterministic refusal would block later updates in the chat.
pub(crate) fn manager_retryable(error: &AppError) -> bool {
    use axum::http::StatusCode;
    use mongodb::error::{ErrorKind, WriteFailure};
    let AppError::DatabaseError(error) = error else {
        return matches!(
            error.status_code(),
            StatusCode::SERVICE_UNAVAILABLE | StatusCode::TOO_MANY_REQUESTS
        );
    };
    if [
        "TransientTransactionError",
        "UnknownTransactionCommitResult",
        "RetryableWriteError",
    ]
    .iter()
    .any(|label| error.contains_label(label))
    {
        return true;
    }
    let code = match error.kind.as_ref() {
        ErrorKind::Io(_)
        | ErrorKind::ConnectionPoolCleared { .. }
        | ErrorKind::ServerSelection { .. }
        | ErrorKind::DnsResolve { .. }
        | ErrorKind::Write(WriteFailure::WriteConcernError(_)) => return true,
        ErrorKind::Command(command) => command.code,
        ErrorKind::Write(WriteFailure::WriteError(write)) => write.code,
        _ => return false,
    };
    // Network, timeout, write concern, write conflict and primary changes.
    matches!(
        code,
        6 | 7 | 50 | 64 | 89 | 91 | 112 | 189 | 262 | 9001 | 10107 | 11600 | 11602 | 13435 | 13436
    )
}

/// Drive the ordinary manager pipeline inline up to its transaction boundary.
/// Only the returned future can continue to the callback.
pub(crate) async fn admit_manager_message(
    state: AppState,
    bot: crate::models::channel_bot::ChannelBot,
    update: serde_json::Value,
) -> crate::errors::AppResult<ManagerDelivery> {
    use super::coordination_service::{EventDedupClaimResult, EventDedupStore};
    use std::time::Duration;
    const NAMESPACE: &str = "telegram-manager-update";
    let manager = bot.platform_bot_id.clone();
    let event = channel_relay_service::native_event_id(&bot.platform, &update)
        .ok_or_else(|| AppError::ValidationError("Missing Telegram update identity".into()))?;
    let db = super::transaction_service::durable_database(&state.db);
    let claim =
        match EventDedupStore::claim(&db, NAMESPACE, &manager, &event, Duration::from_secs(30))
            .await?
        {
            EventDedupClaimResult::Claimed(claim) => claim,
            EventDedupClaimResult::Duplicate => {
                return if EventDedupStore::is_committed(&db, NAMESPACE, &manager, &event).await? {
                    Ok(ManagerDelivery::Complete)
                } else {
                    Ok(ManagerDelivery::Pending)
                };
            }
        };
    let (admitted, ready) = tokio::sync::oneshot::channel();
    let (start, dispatch) = tokio::sync::oneshot::channel();
    let admission = ManagerAdmission {
        claim: claim.clone(),
        admitted,
        dispatch,
    };
    let mut work = Box::pin(async move {
        let adapter =
            super::channel_adapters::resolve_adapter(&bot.platform, &state.token_exchange_cache)?;
        let messages = adapter.parse_inbound(&serde_json::to_vec(&update)?).await?;
        if messages.is_empty() {
            tracing::warn!(bot_id = %bot.id, "Telegram manager update has no relay message");
        }
        process_messages(
            InboundSource::Webhook,
            (&state).into(),
            &bot,
            adapter.as_ref(),
            &messages,
            None,
            Some(admission),
            None,
        )
        .await
    });
    tokio::select! {
        Ok(()) = ready => Ok(ManagerDelivery::Admitted(Box::pin(async move {
            let _ = start.send(());
            if !matches!(work.await, Ok(true)) {
                tracing::warn!("Telegram manager callback processing failed");
            }
        }))),
        result = &mut work => {
            if let Err(error) = result {
                if let Ok(error) = error.downcast::<AppError>()
                    && manager_retryable(&error)
                {
                    let _ = EventDedupStore::release(&db, &claim).await;
                    return Err(*error);
                }
                tracing::warn!(manager, event, "Telegram manager update refused");
            }
            // Terminal refusal or no route. The exact lease must still be
            // live, or the transaction must already have committed a receipt.
            let ttl = Duration::from_secs(super::channel_admission_service::MANAGER_RECEIPT_DAYS as u64 * 86400);
            match EventDedupStore::commit(&db, &claim, ttl).await {
                Ok(true) => Ok(ManagerDelivery::Complete),
                Ok(false) if EventDedupStore::is_committed(&db, NAMESPACE, &manager, &event).await? => Ok(ManagerDelivery::Complete),
                Ok(false) => Ok(ManagerDelivery::Pending),
                Err(error) => {
                    let _ = EventDedupStore::release(&db, &claim).await;
                    Err(error)
                }
            }
        }
    }
}

pub(crate) async fn process_discord_gateway_message(
    state: &AppState,
    bot: &crate::models::channel_bot::ChannelBot,
    adapter: &dyn super::channel_platform::PlatformAdapter,
    inbound: &super::channel_platform::InboundMessage,
    fence: &super::discord_gateway::Fence,
    facts: &crate::models::channel_thread::ChannelThreadFacts,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    if bot.id != fence.bot.id
        || bot.user_id != fence.bot.user_id
        || !super::channel_thread_service::valid_facts(facts, inbound)
        || facts
            .discord_gateway
            .as_ref()
            .is_none_or(|d| d.version != 1 || d.bot_id != bot.platform_bot_id)
    {
        return Err(Box::new(crate::errors::AppError::ValidationError(
            "Discord Gateway facts do not match the source".into(),
        )));
    }
    process_messages(
        InboundSource::DiscordGateway,
        InboundDeps::from(state),
        bot,
        adapter,
        std::slice::from_ref(inbound),
        Some((fence, facts)),
        None,
        None,
    )
    .await
}

/// Only the worker that admitted an event owns its continuation. Never
/// reconstruct this list from storage, including on partial batch failures.
#[derive(Default)]
pub(crate) struct WebhookBatch {
    work: Vec<BoxFuture<'static, ()>>,
    pub(crate) forward:
        Option<tokio::task::JoinHandle<Result<(), super::channel_forwarding::Failed>>>,
}

impl WebhookBatch {
    pub(crate) fn defer(&mut self, work: impl Future<Output = ()> + Send + 'static) {
        self.work.push(Box::pin(work));
    }

    pub(crate) async fn dispatch(self) {
        for work in self.work {
            work.await;
        }
    }
}

#[cfg(test)]
#[derive(Clone)]
pub(crate) enum WebhookTest {
    Stop,
    Drained(Arc<tokio::sync::Notify>),
    Hold(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>),
    BeforeSend(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>),
}

#[cfg(test)]
tokio::task_local! {
    pub(crate) static WEBHOOK_TEST: WebhookTest;
}

#[cfg(test)]
pub(super) async fn pause_after_claim() {
    if let Ok(WebhookTest::Hold(entered, release)) = WEBHOOK_TEST.try_with(Clone::clone) {
        entered.notify_one();
        release.notified().await;
    }
}

struct Webhook<'a> {
    state: &'a AppState,
    adapter: Arc<dyn PlatformAdapter>,
    batch: &'a mut WebhookBatch,
}

impl Webhook<'_> {
    fn defer(&mut self, bot: &ChannelBot, inbound: &InboundMessage, delivery: Option<Delivery>) {
        let state = self.state.clone();
        let adapter = self.adapter.clone();
        let bot = bot.clone();
        let inbound = inbound.clone();
        self.batch.defer(async move {
            let deps = InboundDeps::from(&state);
            if let Some(delivery) = delivery {
                if !matches!(
                    delivery
                        .send(&deps, &bot, adapter.as_ref(), &inbound, None, Some(&state.shutdown))
                        .await,
                    Ok(true)
                ) {
                    tracing::warn!(bot_id=%bot.id, platform=%bot.platform,"Channel webhook callback incomplete");
                }
            } else {
                super::telegram_media_notice::reconcile(&deps, &bot, adapter.as_ref(), &inbound)
                    .await;
            }
        });
    }
}

pub(crate) async fn admit_webhook(
    state: &AppState,
    bot: &ChannelBot,
    adapter: Arc<dyn PlatformAdapter>,
    messages: &[InboundMessage],
    batch: &mut WebhookBatch,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    process_messages(
        InboundSource::Webhook,
        state.into(),
        bot,
        adapter.as_ref(),
        messages,
        None,
        None,
        Some(Webhook {
            state,
            adapter: adapter.clone(),
            batch,
        }),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn process_messages(
    source: InboundSource,
    state: InboundDeps<'_>,
    bot: &crate::models::channel_bot::ChannelBot,
    adapter: &dyn super::channel_platform::PlatformAdapter,
    messages: &[super::channel_platform::InboundMessage],
    gateway: Option<(
        &super::discord_gateway::Fence,
        &crate::models::channel_thread::ChannelThreadFacts,
    )>,
    mut manager: Option<ManagerAdmission>,
    mut webhook: Option<Webhook<'_>>,
) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
    if messages.is_empty() {
        return Ok(true);
    }

    // Parse bot owner UUID once (used for relay token generation per-message)
    let bot_owner_uuid = diagnostics::checked(
        state.db,
        bot,
        Outcome::AuthorityChanged,
        bot.user_id
            .parse::<uuid::Uuid>()
            .map_err(|_| AppError::ValidationError("Invalid channel bot owner".into())),
    )
    .await?;

    let mut complete = true;
    let mut selector_failed = false;
    let mut stamped = false;
    for inbound in messages {
        let authorization = adapter
            .authorize_inbound(
                state.db,
                state.http_client,
                state.encryption_keys,
                bot,
                inbound,
            )
            .await;
        #[cfg(test)]
        let authorization = if matches!(
            MANAGER_TEST.try_with(Clone::clone),
            Ok(ManagerTest::Refused)
        ) {
            Err(AppError::Forbidden("Admission refused".into()))
        } else {
            authorization
        };
        if let Err(error) = authorization {
            let transient = super::channel_adapters::meta::is_meta(&bot.platform)
                && (matches!(
                    error,
                    AppError::RateLimited | AppError::RateLimitedWithRetry { .. }
                ) || super::channel_adapters::meta::is_transient_read_error(&error));
            diagnostics::record(
                state.db,
                bot,
                if transient {
                    Outcome::MetaControlUnavailable
                } else {
                    Outcome::AdmissionRefused
                },
            )
            .await;
            if manager.is_some() {
                return Err(Box::new(error));
            }
            if webhook.is_some()
                && (transient
                    || matches!(
                        error,
                        AppError::DatabaseError(_) | AppError::Internal(_) | AppError::Conflict(_)
                    )
                    || manager_retryable(&error))
            {
                complete = false;
            }
            continue;
        }
        let activity = adapter.activity_metadata(inbound);
        let notification = activity
            .as_ref()
            .is_some_and(|value| !value.reply_supported);
        if activity
            .as_ref()
            .is_some_and(|value| value.kind == "encrypted_chat")
        {
            diagnostics::record(state.db, bot, Outcome::EncryptedChatUnsupported).await;
        } else if notification {
            diagnostics::record(state.db, bot, Outcome::NotificationOnly).await;
        } else if inbound
            .text
            .as_deref()
            .is_none_or(|text| text.trim().is_empty())
            && inbound.attachments.is_empty()
        {
            diagnostics::record(state.db, bot, Outcome::EmptyContent).await;
        }
        if let Some(billing) = super::channel_billing_service::ChannelBilling::for_bot(
            state.db,
            state.billing,
            bot,
            None,
        ) && let Err(error) = if activity
            .as_ref()
            .is_some_and(|value| value.kind == "encrypted_chat")
        {
            billing.received_chat(&inbound.platform_message_id).await
        } else if super::channel_adapters::x::is_public_conversation(&inbound.conversation_id) {
            billing.received_post(&inbound.platform_message_id).await
        } else {
            billing.received(&inbound.platform_message_id).await
        } {
            diagnostics::record(state.db, bot, Outcome::BillingRefused).await;
            tracing::warn!(bot_id = %bot.id, stage = "billing", error_code = error.error_code(), "channel webhook billing admission failed");
            if super::channel_billing_service::blocks_channel(&error)
                && super::channel_billing_service::suspend(&state, bot, adapter)
                    .await
                    .is_err()
            {
                tracing::warn!(bot_id = %bot.id, "X billing suspension cleanup will retry");
            }
            return Err(Box::new(error));
        }
        // Liveness is stamped once per batch, only after billing admitted the
        // delivery; a diagnostics write failure never blocks processing.
        if !stamped {
            if let Some((fence, _)) = gateway {
                fence.record_inbound(state.db).await?;
            } else {
                super::channel_bot_service::record_inbound_success(state.db, bot, source).await;
            }
            stamped = true;
        }
        if adapter.dedup_inbound_by_platform_message_id()
            && !adapter.atomic_inbound_admission()
            && diagnostics::checked(
                state.db,
                bot,
                Outcome::StorageUnavailable,
                channel_relay_service::inbound_platform_message_exists(
                    state.db,
                    &bot.id,
                    &bot.platform,
                    &inbound.platform_message_id,
                )
                .await,
            )
            .await?
        {
            diagnostics::record(state.db, bot, Outcome::Duplicate).await;
            continue;
        }
        // Resolve which agent should handle this message
        let route = match channel_routing_service::resolve_agent(
            state.db,
            &bot.id,
            &inbound.conversation_id,
            Some(&inbound.sender_platform_id),
            &bot.user_id,
        )
        .await
        {
            Ok(Some(r)) => r,
            Ok(None) => {
                diagnostics::record(state.db, bot, Outcome::NoRoute).await;
                super::channel_bot_service::record_inbound_route(state.db, bot, "no_route").await;
                if bot.platform == "x" {
                    tracing::warn!(bot_id = %bot.id, stage = "routing", "X webhook has no eligible agent route");
                }
                tracing::debug!(
                    bot_id = %bot.id,
                    conversation_id = %inbound.conversation_id,
                    "no agent route found, skipping message"
                );
                continue;
            }
            Err(e) => {
                diagnostics::record(state.db, bot, Outcome::RouteUnavailable).await;
                super::channel_bot_service::record_inbound_route(state.db, bot, "unavailable")
                    .await;
                tracing::warn!(
                    bot_id = %bot.id,
                    error_code = e.error_code(),
                    "agent resolution failed"
                );
                if manager.is_some() {
                    return Err(Box::new(e));
                }
                complete = false;
                continue;
            }
        };

        if route.conversation.user_id != bot.user_id {
            diagnostics::record(state.db, bot, Outcome::AuthorityChanged).await;
            super::channel_bot_service::record_inbound_route(state.db, bot, "unavailable").await;
            if webhook.is_none() {
                complete = false;
            }
            continue;
        }
        diagnostics::checked(
            state.db,
            bot,
            Outcome::AuthorityChanged,
            super::ownership_transfer_service::require_current_bot(state.db, bot).await,
        )
        .await?;
        super::channel_bot_service::record_inbound_route(state.db, bot, "matched").await;

        let mut metadata = channel_relay_service::inbound_metadata(
            &bot.id,
            &route.conversation.id,
            &bot.user_id,
            &bot.platform,
            inbound,
            &route.api_key_id,
            &uuid::Uuid::new_v4().to_string(),
        );
        metadata.telegram_media_callback =
            super::telegram_media_notice::source_proof(bot, inbound, &route.callback_url);
        let media = metadata.telegram_media_callback.is_some();
        metadata.activity = activity.clone();
        if super::channel_adapters::meta::is_meta(&bot.platform) {
            metadata.meta_authority = Some(super::channel_adapters::meta::authority(
                bot,
                inbound,
                state.config.jwt_relay_reply_ttl_secs,
            )?);
        }
        // Socket-derived Discord facts accompany every admitted route. Other
        // adapters retain the existing flag-gated direct NyxBot projection.
        let mut telegram = None;
        if let Some((_, facts)) = gateway {
            metadata.thread_context = Some(facts.clone());
        } else if !notification {
            match super::channel_thread_service::inbound_context(
                state.db,
                bot,
                &route.api_key_id,
                Some(&route.conversation.id),
                adapter,
                inbound,
            )
            .await
            {
                Ok(context) => {
                    metadata.thread_context = context.thread;
                    telegram = context.telegram_group;
                }
                Err(_) => {
                    tracing::debug!(bot_id = %bot.id, "Channel thread facts unavailable")
                }
            }
        }
        if notification {
            metadata.attachments.clear();
            metadata.thread_id = None;
            metadata.content_type = "unknown".into();
        }
        let matched = diagnostics::Matched {
            db: state.db,
            bot,
            telegram,
            route_id: &route.conversation.id,
        };
        // Guest admission can suppress an earlier attempt from the source
        // row. Require the same majority evidence as the committed marker.
        let durable = webhook
            .as_ref()
            .map(|_| super::transaction_service::durable_database(state.db));
        let authority = guest_relay::prepare(
            durable.as_ref().unwrap_or(state.db),
            state.encryption_keys,
            bot,
            &route.conversation,
            inbound,
            &mut metadata,
        )
        .await;
        #[cfg(test)]
        let authority = if matches!(
            MANAGER_TEST.try_with(Clone::clone),
            Ok(ManagerTest::Readiness)
        ) {
            Err(AppError::SecurityReadinessUnavailable)
        } else {
            authority
        };
        match authority {
            Ok(true) => {}
            Ok(false) => {
                if media {
                    if let Some(webhook) = &mut webhook {
                        webhook.defer(bot, inbound, None);
                    } else {
                        super::telegram_media_notice::reconcile(&state, bot, adapter, inbound)
                            .await;
                    }
                }
                matched.record(Outcome::Duplicate).await;
                continue;
            }
            Err(
                AppError::Forbidden(_)
                | AppError::ValidationError(_)
                | AppError::ChannelConversationNotReachable(_),
            ) if webhook.is_some() => {
                matched.record(Outcome::AdmissionRefused).await;
                continue;
            }
            Err(error) => {
                matched.record(Outcome::StorageUnavailable).await;
                tracing::warn!(bot_id = %bot.id, error_code = error.error_code(), "channel ingress authority unavailable");
                if manager.is_some() {
                    return Err(Box::new(error));
                }
                selector_failed |= matches!(error, AppError::SecurityReadinessUnavailable);
                complete = false;
                continue;
            }
        }
        let mut earlier = super::channel_admission_service::Predecessors::default();
        let stored = if webhook.is_some() {
            super::channel_admission_service::store_webhook(
                adapter,
                state.db,
                metadata,
                inbound,
                telegram.is_some(),
                &mut earlier,
            )
            .await
        } else if let Some((fence, _)) = gateway {
            super::channel_admission_service::store_gateway(adapter, state.db, metadata, fence)
                .await
        } else if source == InboundSource::Poll && adapter.atomic_inbound_admission() {
            super::channel_admission_service::store_confirmed(
                adapter,
                state.db,
                metadata,
                source,
                &mut earlier,
            )
            .await
        } else if adapter.atomic_inbound_admission()
            || (adapter.supports_verified_forwarding() && bot.forward_url_encrypted.is_some())
        {
            super::channel_admission_service::store_atomic(adapter, state.db, metadata).await
        } else {
            super::channel_admission_service::store_owner_message(
                state.db,
                metadata,
                manager.as_ref().map(|admission| admission.claim.clone()),
                None,
                telegram.is_some() || manager.is_some(),
            )
            .await
        };
        let stored_message = match stored {
            Ok(Some(message)) => message,
            Ok(None) => {
                if media {
                    if let Some(webhook) = &mut webhook {
                        webhook.defer(bot, inbound, None);
                    } else {
                        super::telegram_media_notice::reconcile(&state, bot, adapter, inbound)
                            .await;
                    }
                }
                if !matches!(bot.platform.as_str(), "x" | "whatsapp")
                    && !super::channel_adapters::meta::is_meta(&bot.platform)
                {
                    continue;
                }
                let collection = if notification {
                    crate::models::channel_activity::NOTIFICATIONS_COLLECTION
                } else {
                    crate::models::channel_message::COLLECTION_NAME
                };
                let existing = state
                    .db
                    .collection::<bson::Document>(collection)
                    .find_one(bson::doc! {
                        "channel_bot_id":&bot.id,"user_id":&bot.user_id,"platform":&bot.platform,
                        "direction":"inbound","platform_message_id":&inbound.platform_message_id,
                    })
                    .projection(bson::doc! {"_id":1})
                    .await;
                let outcome = match existing {
                    Ok(Some(_)) => Outcome::Duplicate,
                    Ok(None) => Outcome::AdmissionRefused,
                    Err(_) => Outcome::StorageUnavailable,
                };
                matched.record(outcome).await;
                continue;
            }
            Err(
                AppError::Forbidden(_)
                | AppError::ValidationError(_)
                | AppError::ChannelConversationNotReachable(_),
            ) if webhook.is_some() => {
                matched.record(Outcome::AdmissionRefused).await;
                continue;
            }
            Err(error) => {
                matched.record(Outcome::StorageUnavailable).await;
                tracing::error!(bot_id = %bot.id, stage = "storage", error_code = error.error_code(), "failed to admit inbound message");
                if manager.is_some() {
                    return Err(Box::new(error));
                }
                complete = false;
                continue;
            }
        };
        if let Some(admission) = manager.take() {
            let _ = admission.admitted.send(());
            if admission.dispatch.await.is_err() {
                return Ok(true);
            }
        }
        let delivery = Delivery {
            earlier,
            route,
            stored_message,
            telegram,
            bot_owner_uuid,
        };
        if let Some(webhook) = &mut webhook {
            webhook.defer(bot, inbound, Some(delivery));
        } else if !delivery
            .send(&state, bot, adapter, inbound, gateway.map(|(f, _)| f), None)
            .await?
        {
            complete = false;
            if gateway.is_some() {
                return Ok(false);
            }
        }
    }

    if selector_failed {
        return Err(Box::new(AppError::SecurityReadinessUnavailable));
    }
    Ok(complete)
}

struct Delivery {
    earlier: super::channel_admission_service::Predecessors,
    route: channel_routing_service::AgentRoute,
    stored_message: ChannelMessage,
    telegram: Option<diagnostics::TelegramRoute>,
    bot_owner_uuid: uuid::Uuid,
}

impl Delivery {
    async fn send(
        self,
        state: &InboundDeps<'_>,
        bot: &ChannelBot,
        adapter: &dyn PlatformAdapter,
        inbound: &InboundMessage,
        gateway: Option<&super::discord_gateway::Fence>,
        shutdown: Option<&super::shutdown::Runtime>,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        // Normal drain awaits the tracked worker. Only final shutdown cleanup
        // interrupts it. Distinguish queued work from an uncertain send.
        let mut reason = "callback_preparation_failed";
        let result = {
            let work = self.send_inner(state, bot, adapter, inbound, gateway, &mut reason);
            if let Some(shutdown) = shutdown {
                tokio::select! {
                    biased;
                    () = shutdown.interrupted() => None,
                    result = work => Some(result),
                }
            } else {
                Some(work.await)
            }
        };
        let Some(result) = result else {
            let message = &self.stored_message;
            if reason == super::channel_bot_health::HANDOFF_INTERRUPTED {
                super::channel_activity_service::interrupted(
                    state.db,
                    super::channel_activity_service::collection(message),
                    &message.id,
                )
                .await;
            } else {
                super::channel_activity_service::fail_unsent(
                    state.db,
                    message,
                    "shutdown_before_callback",
                )
                .await;
            }
            return Ok(false);
        };
        if !matches!(result, Ok(true)) {
            super::channel_activity_service::fail_unsent(state.db, &self.stored_message, reason)
                .await;
        }
        result
    }

    async fn send_inner(
        &self,
        state: &InboundDeps<'_>,
        bot: &ChannelBot,
        adapter: &dyn PlatformAdapter,
        inbound: &InboundMessage,
        gateway: Option<&super::discord_gateway::Fence>,
        reason: &mut &'static str,
    ) -> Result<bool, Box<dyn std::error::Error + Send + Sync>> {
        let Self {
            route,
            stored_message,
            telegram,
            bot_owner_uuid,
            earlier,
        } = self;
        #[cfg(test)]
        if let Ok(WebhookTest::BeforeSend(entered, release)) = WEBHOOK_TEST.try_with(Clone::clone) {
            entered.notify_one();
            release.notified().await;
        }
        earlier
            .wait(state.db, state.config.channel_relay_callback_timeout_secs)
            .await;
        let matched = diagnostics::Matched {
            db: state.db,
            bot,
            telegram: *telegram,
            route_id: &route.conversation.id,
        };
        let media = stored_message.telegram_media_callback.is_some();
        let activity = &stored_message.activity;
        let notification = super::channel_activity_service::notification_only(stored_message);
        if bot.platform == "x" {
            tracing::info!(bot_id = %bot.id, message_id = %stored_message.id,
                kind = activity.as_ref().map(|value| value.kind.as_str()),
                "X webhook activity recorded");
        }

        // Telemetry: channel.message_received is sampled at 10% per
        // docs/TELEMETRY.md §6.5. Sampling key is the conversation hash,
        // NOT the user id: hashing on user_id would make each owner either
        // 100% in or 100% out of the sample and skew the funnel toward
        // whichever high-volume owner happens to hash in. Conversation-
        // keyed sampling gives ~10% of messages per conversation, which
        // averages to ~10% across owners. Webhook ingress has no AuthUser /
        // TelemetryContext — use default context and None for api_key_id.
        let distinct_id = bot.user_id.clone();
        let conversation_hash = hash_conversation_id(&route.conversation.platform_conversation_id);
        if should_sample_event("channel.message_received", &conversation_hash, 10) {
            emit_event(
                state.telemetry,
                &distinct_id,
                None,
                &TelemetryContext::default(),
                TelemetryEvent::ChannelMessageReceived {
                    platform: bot.platform.clone(),
                    conversation_id_hash: conversation_hash,
                },
            )
            .await;
        }

        // Look up the API key for signing and name attribution
        let retained_key = match channel_routing_service::load_retained_callback_key(
            state.db,
            route,
            &bot.user_id,
        )
        .await
        {
            Ok(k) if route.conversation.platform == bot.platform => k,
            _ => {
                matched.record(Outcome::CallbackKeyUnavailable).await;
                tracing::warn!(
                    api_key_id = %route.api_key_id,
                    "API key not found for callback signing"
                );
                super::channel_activity_service::fail_unsent(
                    state.db,
                    stored_message,
                    "callback_key_unavailable",
                )
                .await;
                return Ok(true);
            }
        };
        let api_key = &retained_key.key;

        let extended = activity.as_ref().is_some_and(|value| {
            super::channel_activity_callback_service::supports(
                &route.conversation,
                api_key,
                &value.kind,
            )
        });
        if notification && !extended {
            matched
                .checked(
                    Outcome::StorageUnavailable,
                    super::channel_activity_service::update_callback_status(
                        state.db,
                        stored_message,
                        "not_enabled",
                    )
                    .await,
                )
                .await?;
            return Ok(true);
        }

        // Public posts and manager setup messages do not prove the sender's
        // NyxID identity. Their agents receive reply authority only.
        let user_access_token = if notification
            || super::channel_adapters::meta::is_meta(&bot.platform)
            || stored_message.guest_relay.is_some()
            || stored_message.hosted_guest_selector_unavailable
            || bot.credential_source == "telegram_manager"
            || (bot.platform == "x"
                && super::channel_adapters::x::is_public_conversation(&inbound.conversation_id))
            || matched
                .checked(
                    Outcome::StorageUnavailable,
                    channel_relay_service::is_linked_org_nyxbot_route(
                        state.db,
                        &bot.id,
                        &api_key.id,
                    )
                    .await,
                )
                .await?
        {
            None
        } else {
            let scope = crate::services::token_service::FIRST_PARTY_ACCESS_SCOPES;
            let rbac_data =
                crate::services::rbac_helpers::build_rbac_claim_data(state.db, &bot.user_id, scope)
                    .await
                    .ok();
            let agent_scope = crate::crypto::jwt::RelayAgentScope {
                api_key_id: api_key.id.clone(),
                api_key_name: api_key.name.clone(),
                allowed_service_ids: matched
                    .checked(
                        Outcome::StorageUnavailable,
                        crate::services::key_service::effective_allowed_service_ids(
                            state.db, api_key,
                        )
                        .await,
                    )
                    .await?,
                allowed_node_ids: api_key.allowed_node_ids.clone(),
                allow_all_services: api_key.allow_all_services,
                allow_all_nodes: api_key.allow_all_nodes,
            };
            retained_key
                .mint_ordinary_bearer(
                    state.db,
                    state.jwt_keys,
                    state.config,
                    bot_owner_uuid,
                    &route.conversation,
                    scope,
                    rbac_data.as_ref(),
                    &agent_scope,
                )
                .await
                .ok()
        };

        let reply_token = if notification {
            None
        } else {
            match guest_relay::reply_token(
                state.jwt_keys,
                state.config,
                stored_message,
                &route.conversation,
            ) {
                Ok(token) => Some(token),
                Err(e) => {
                    matched.record(Outcome::ReplyTokenUnavailable).await;
                    tracing::error!(
                        message_id = %stored_message.id,
                        error_code = e.error_code(),
                        "failed to generate relay reply token"
                    );
                    super::channel_activity_service::fail_unsent(
                        state.db,
                        stored_message,
                        "reply_token_unavailable",
                    )
                    .await;
                    return Ok(true);
                }
            }
        };

        // Build the callback payload
        let mut payload = channel_relay_service::build_callback_payload(
            stored_message,
            &route.conversation,
            &route.api_key_id,
            &api_key.name,
            inbound,
            reply_token,
            &state.config.base_url,
        );
        *reason = "guest_token_unavailable";
        payload.guest_access_token = guest_relay::guest_data_token(
            state.jwt_keys,
            state.config,
            stored_message,
            &route.conversation,
        )?;

        if extended {
            payload.activity = activity.as_ref().map(|value| {
                super::channel_activity_service::CallbackActivity::new(
                    value,
                    &inbound.platform_message_id,
                )
            });
            if stored_message.guest_relay.is_none() {
                payload.conversation.conversation_type = inbound.conversation_type.clone();
            }
            if notification {
                payload.raw_platform_data = None;
                payload.content.text = None;
                payload.content.attachments.clear();
                payload.content.content_type = "unknown".into();
                payload.thread_id = None;
                payload.reply_to_message_id = None;
                payload.reply_to_platform_message_id = None;
            }
        }

        if super::channel_adapters::meta::is_meta(&bot.platform)
            && super::channel_adapters::meta::require_ingress(
                state.db,
                bot,
                &inbound.conversation_id,
            )
            .await
            .is_err()
        {
            diagnostics::record(state.db, bot, Outcome::AdmissionRefused).await;
            super::channel_activity_service::fail_unsent(
                state.db,
                stored_message,
                "meta_ingress_refused",
            )
            .await;
            return Ok(true);
        }
        *reason = "callback_route_unavailable";
        // Forward to the agent's callback URL
        let key_is_current =
            channel_routing_service::load_callback_key(state.db, route, &bot.user_id)
                .await
                .is_ok_and(|current| {
                    current.state_version == api_key.state_version
                        && current.key_hash == api_key.key_hash
                });
        let current_route = matched.checked(Outcome::StorageUnavailable,
            state.db.collection::<crate::models::channel_conversation::ChannelConversation>(crate::models::channel_conversation::COLLECTION_NAME)
            .find_one(bson::doc! {"_id": &route.conversation.id, "user_id": &bot.user_id, "is_active": true, "agent_api_key_id": &api_key.id, "retired_by_transfer": {"$ne": true}}).await).await?;
        let route_is_current = current_route.as_ref().is_some_and(|current| {
            !extended
                || activity.as_ref().is_some_and(|value| {
                    super::channel_activity_callback_service::supports(
                        current,
                        api_key,
                        &value.kind,
                    )
                })
        });
        if !key_is_current || !route_is_current {
            matched.record(Outcome::AuthorityChanged).await;
            super::channel_activity_service::fail_unsent(
                state.db,
                stored_message,
                "callback_authority_changed",
            )
            .await;
            return Ok(true);
        }
        *reason = "callback_authority_changed";
        matched
            .checked(
                Outcome::AuthorityChanged,
                super::ownership_transfer_service::require_current_bot(state.db, bot).await,
            )
            .await?;
        *reason = "gateway_fence_unavailable";
        if let Some(fence) = gateway
            && !fence.current(state.db).await?
        {
            return Ok(false);
        }
        if stored_message.guest_relay.is_some()
            && let Err(error) = guest_relay::revalidate_delivery(
                state.db,
                stored_message,
                &route.conversation,
                bot,
                &api_key.id,
                None,
            )
            .await
        {
            matched.record(Outcome::AuthorityChanged).await;
            *reason = "guest_authority_unavailable";
            tracing::warn!(bot_id = %bot.id, error_code = error.error_code(), "guest callback authority unavailable");
            return Ok(false);
        }
        if !notification
            && (inbound
                .text
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty())
                || !inbound.attachments.is_empty())
        {
            matched.record(Outcome::CallbackPending).await;
        }
        let request = channel_relay_service::callback_request_for_source(
            state.db,
            state.config,
            Some(&bot.id),
            &api_key.id,
            &route.callback_url,
            stored_message
                .hosted_guest_selector_unavailable
                .then_some(route.conversation.id.as_str()),
        )
        .await;
        *reason = super::channel_bot_health::HANDOFF_INTERRUPTED;
        let delivery = channel_relay_service::forward_to_agent(
            request,
            state.config,
            state.jwt_keys,
            payload,
            &api_key.id,
            &api_key.key_hash,
            user_access_token.as_deref(),
        )
        .await;

        if let Some(disposition) = &delivery.disposition
            && let Err(error) = channel_relay_service::record_callback_disposition(
                state.db,
                &stored_message.id,
                disposition,
            )
            .await
        {
            tracing::debug!(
                message_id = %stored_message.id,
                %error,
                "callback disposition update deferred"
            );
        }

        // Sync 200+body replies are no longer supported (per ADR-013 / NyxID#221
        // comment 2). Agents must return 202 and post replies asynchronously
        // via POST /api/v1/channel-relay/reply. The callback status only
        // reflects delivery of the webhook to the agent's callback URL.
        match delivery.result {
            Ok(()) => {
                let outcome = if matches!(
                    delivery.disposition,
                    Some(crate::models::channel_message::CallbackDisposition::Refused { .. })
                ) {
                    Outcome::CallbackRefused
                } else {
                    Outcome::CallbackAccepted
                };
                matched.record(outcome).await;
                let _ = super::channel_activity_service::update_callback_status(
                    state.db,
                    stored_message,
                    "delivered",
                )
                .await;
            }
            Err(e) => {
                matched.record(Outcome::CallbackFailed).await;
                tracing::warn!(
                    message_id = %stored_message.id,
                    upstream_status = ?delivery.http_status,
                    error_code = e.error_code(),
                    "callback delivery failed"
                );
                let _ = super::channel_activity_service::record_callback_failure(
                    state.db,
                    stored_message,
                    delivery.http_status,
                    &e,
                )
                .await;
            }
        }

        if media
            && matches!(
                delivery.disposition,
                Some(crate::models::channel_message::CallbackDisposition::Refused { .. })
            )
        {
            super::telegram_media_notice::reconcile(state, bot, adapter, inbound).await;
        }

        // Touch conversation last_message_at timestamp
        if !notification {
            let _ =
                channel_routing_service::touch_conversation(state.db, &route.conversation.id).await;
        }
        Ok(true)
    }
}
