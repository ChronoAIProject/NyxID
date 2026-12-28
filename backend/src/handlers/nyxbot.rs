#![allow(dead_code)]

//! NyxBot as the agent behind the owner's channel bots.
//!
//! Telegram bots go through the Agent Event Gateway (catalog slug `cmaeg`):
//! NyxID creates the gateway channel with the owner's delegated creator bearer and
//! answers as the gateway's `nyxbot` provider (Agent Card, bindings,
//! conversations, Responses SSE, event context). Platforms the gateway relay
//! does not support yet (Lark, Feishu, Discord, Slack, WhatsApp, ...) use
//! NyxID's own relay directly. Both paths use the receiving bot's linked agent
//! or live chat override. Verified owners and admitted human guests retain
//! their existing authority. Exactly addressed native bots are bounded guests;
//! they cannot become owners, approve cards or queue owner work.
use crate::models::nyxbot_gateway_release::ReleaseReason;
use crate::services::assistant_links::AssistantPage;
use crate::services::channel_inbound_diagnostics::{self as x_diagnostics, Outcome as XOutcome};
use crate::services::job_health::mongo::DbJob;
use crate::services::nyxbot_channel_key as channel_key;
use crate::services::nyxbot_dispatch_identity as dispatch_identity;
use crate::services::nyxbot_event_record as event_record;
use crate::services::nyxbot_gateway_release_service as releases;
use crate::services::org_channel_service::OrgAccess;
use axum::{
    Json,
    body::{Body, Bytes},
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::{Duration as ChronoDuration, Utc};
use futures::TryStreamExt;
use mongodb::bson::{self, doc};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{convert::Infallible, time::Duration};
use subtle::ConstantTimeEq;
use tokio::sync::broadcast;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        api_key::ApiKey,
        assistant_conversation::{ChannelOrigin, TurnOrigin},
        channel_bot::ChannelBot,
        nyxbot_channel::{
            COLLECTION_NAME as CHANNELS, EVENTS_COLLECTION_NAME as EVENTS, LINK_CODE_TTL_HOURS,
            NoticeLanguage, NyxbotChannel, NyxbotEvent, NyxbotThread, NyxbotWatch,
            THREADS_COLLECTION_NAME as THREADS, WATCHES_COLLECTION_NAME as WATCHES,
        },
        nyxbot_event_binding::{COLLECTION_NAME as EVENT_BINDINGS, NyxbotEventBinding},
        nyxbot_response_read::NoticeKind,
    },
    services::{
        assistant_nyxagent::{self as engine, TurnStart, excerpt, identifier},
        channel_bot_service, channel_routing_service, feature_flag_service, key_service,
    },
};

use super::assistant_team::{Pool, Started, start_server_turn};
use crate::services::channel_notices::Notice;

#[path = "nyxbot_provider_refusal.rs"]
mod provider_refusal;

pub const GATEWAY_SLUG: &str = "cmaeg";
pub const PROVIDER_SLUG: &str = "nyxbot";
pub const EVENT_RETENTION_HOURS: i64 = 24;

#[cfg(test)]
use crate::services::nyxbot_channel_connection_service::{
    CONNECT_INSERT_GATE, ConnectInsertGate, RESTORE_CONNECT_FAIL_STAGE, gateway_flag,
    known_owner_senders, link_url,
};
use crate::services::nyxbot_channel_connection_service::{
    bot_creator, connect_direct, create_gateway_agent_key, gateway_diagnostic_audit,
    gateway_enabled, record_setup_diagnostic,
};

fn canonical_platform(platform: &str) -> &str {
    crate::services::channel_platform::canonical_platform(platform)
}

/// A gateway refusal of a newly enabled platform is not retried sooner than
/// this (the sweep tries daily).
const GATEWAY_RETRY_HOURS: i64 = 23;

/// Who owns the channel bot (and its route and route key): the org for an
/// org bot, else the channel's owner.
pub(crate) fn bot_owner(row: &NyxbotChannel) -> &str {
    row.bot_owner_id.as_deref().unwrap_or(&row.user_id)
}

/// Whether `owner` may link and manage `bot`: their own bot, or a bot of an
/// organization they administer (the rule for managing org bots).
pub(crate) async fn manages_bot_owner(
    state: &AppState,
    owner: &str,
    bot_owner: &str,
) -> AppResult<bool> {
    crate::services::nyxbot_channel_setup_service::manages_bot_owner(state, owner, bot_owner).await
}

/// A channel bot the owner may link: theirs or one of an org they
/// administer. Anything else is not-found-shaped.
pub(crate) async fn accessible_bot(
    state: &AppState,
    owner: &str,
    bot_id: &str,
) -> AppResult<ChannelBot> {
    crate::services::nyxbot_channel_setup_service::accessible_bot(state, owner, bot_id).await
}

/// A bot named by id or by its label (case-insensitive) among the owner's
/// bots and those of the orgs they administer.
pub(crate) async fn resolve_bot_ref(
    state: &AppState,
    owner: &str,
    reference: &str,
) -> AppResult<ChannelBot> {
    let reference = reference.trim();
    // Only the canonical hyphenated form can be a stored `_id`.
    if reference.len() == 36 && Uuid::parse_str(reference).is_ok() {
        return accessible_bot(state, owner, reference).await;
    }
    let wanted = reference.to_lowercase();
    let bots = channel_bot_service::list_all_bots(&state.db, owner).await?;
    let matches: Vec<&ChannelBot> = bots
        .iter()
        .filter(|bot| bot.label.trim().to_lowercase() == wanted)
        .collect();
    match matches.as_slice() {
        [bot] => Ok((*bot).clone()),
        [] => Err(AppError::NotFound(format!(
            "No channel bot is labelled '{}'. Available: {}",
            excerpt(reference, 60),
            bots.iter()
                .take(20)
                .map(|bot| format!(
                    "{} ({}, {})",
                    excerpt(bot.label.trim(), 40),
                    bot.platform,
                    bot.id
                ))
                .collect::<Vec<_>>()
                .join("; ")
        ))),
        several => Err(AppError::ValidationError(format!(
            "Several channel bots are labelled '{}'; use one of their ids: {}",
            excerpt(reference, 60),
            several
                .iter()
                .map(|bot| format!("{} ({})", bot.id, bot.platform))
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// Check durable authority before rollout availability, so a paused binding is
/// still released promptly on real revocation. Database errors are never loss.
pub(crate) async fn org_access(state: &AppState, row: &NyxbotChannel) -> AppResult<OrgAccess> {
    org_access_with(state, row, None).await
}

async fn org_access_with(
    state: &AppState,
    row: &NyxbotChannel,
    checked: Option<&crate::services::platform_bot_authority::PersonalRouteCheck>,
) -> AppResult<OrgAccess> {
    crate::services::nyxbot_channel_setup_service::org_access_with(state, row, checked).await
}

/// Result of the bounded pre-#2288 restoration gate. `Unavailable` is a
/// readiness/flag dependency and must not consume a retry attempt.
#[derive(Debug)]
pub(crate) enum OrgRestoreOutcome {
    Restored(Box<NyxbotChannel>),
    Disqualified(&'static str),
    Unavailable(&'static str),
}

/// `org_access_lost` is the established public error code emitted by the
/// org-channel admission contract (`require_org_access` and its callers).
pub(crate) fn is_org_access_lost_error(error: &AppError) -> bool {
    matches!(error, AppError::Forbidden(code) if code == "org_access_lost")
}

async fn cleanup_org_restore_provisional(
    state: &AppState,
    predecessor: &NyxbotChannel,
    claim_id: &str,
) -> AppResult<()> {
    let Some(provisional) = state
        .db
        .collection::<NyxbotChannel>(CHANNELS)
        .find_one(doc! {
            "_id": {"$ne": &predecessor.id},
            "user_id": &predecessor.user_id,
            "channel_bot_id": &predecessor.channel_bot_id,
            "org_restored_at": {"$ne": null},
            "status": {"$in": ["pending", "failed"]},
            "org_restore_claim_id": claim_id,
        })
        .sort(doc! {"created_at": -1, "_id": -1})
        .await?
    else {
        return Ok(());
    };
    let ids = releases::retire_connection(
        state,
        &provisional,
        ReleaseReason::SetupFailed,
        "failed",
        Some("restoration_interrupted"),
    )
    .await?;
    releases::try_inline(state, &ids).await;
    // The release record retains any remote cleanup obligation.  Once the
    // restoration-owned keys and route have been handed to that release path,
    // remove the provisional channel document itself so a failed rebuild can
    // never appear as a second connection or block the next retry.  The claim
    // fence excludes a person's simultaneous manual connection.
    state
        .db
        .collection::<bson::Document>(CHANNELS)
        .delete_one(doc! {
            "_id": &provisional.id,
            "org_restore_claim_id": claim_id,
            "org_restored_at": {"$ne": null},
            "status": {"$ne": "active"},
        })
        .await?;
    Ok(())
}

/// Rebuild one retired organization binding through the exact human connect
/// path. This is called only by the leased gateway maintenance worker; it does
/// no tool/watch/onboarding work because the source conversation is absent.
pub(crate) async fn restore_org_channel(
    state: AppState,
    row: NyxbotChannel,
    claim_id: &str,
) -> AppResult<OrgRestoreOutcome> {
    let Some(binding) = row.org_specialist.as_ref() else {
        return Ok(OrgRestoreOutcome::Disqualified("binding_missing"));
    };
    if row.status != "failed"
        || row.last_error.as_deref() != Some("org_access_lost")
        || binding.version != 1
        || row.bot_owner_id.as_ref() != Some(&binding.org_id)
        || row.agent_id.is_none()
    {
        return Ok(OrgRestoreOutcome::Disqualified("binding_changed"));
    }
    // A release or setup obligation owns cleanup of the old transport. Wait
    // for that existing worker rather than creating a second remote identity.
    if row.gateway_setup_release_id.is_some()
        || row.pending_agent_api_key_id.is_some()
        || row.pending_route_api_key_id.is_some()
        || state
            .db
            .collection::<bson::Document>(crate::models::nyxbot_gateway_release::COLLECTION_NAME)
            .find_one(doc! {"channel_bot_id": &row.channel_bot_id, "state": {"$ne": "settled"}})
            .await?
            .is_some()
    {
        return Ok(OrgRestoreOutcome::Unavailable("gateway_release_pending"));
    }
    let org_live = state
        .db
        .collection::<bson::Document>(crate::models::user::COLLECTION_NAME)
        .find_one(doc! {"_id":&binding.org_id,"user_type":"org","is_active":true})
        .await?
        .is_some();
    let person_live = state
        .db
        .collection::<bson::Document>(crate::models::user::COLLECTION_NAME)
        .find_one(doc! {"_id":&row.user_id,"user_type":{"$ne":"org"},"is_active":true})
        .await?
        .is_some();
    let admin_live = state
        .db
        .collection::<bson::Document>(crate::models::org_membership::COLLECTION_NAME)
        .find_one(
            doc! {"org_user_id":&binding.org_id,"member_user_id":&row.user_id,
            "role":"admin","revoked_at":null},
        )
        .await?
        .is_some();
    let bot_live = state
        .db
        .collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
        .find_one(doc! {"_id":&row.channel_bot_id,"user_id":&binding.org_id,
        "is_active":true,"status":"active"})
        .await?
        .is_some();
    let specialist = state
        .db
        .collection::<bson::Document>(crate::models::assistant_agent::COLLECTION_NAME)
        .find_one(doc! {"_id":&row.agent_id,"user_id":&binding.org_id,
        "kind":"specialist","destroyed_at":null})
        .await?;
    if !(org_live && person_live && admin_live && bot_live && specialist.is_some()) {
        return Ok(OrgRestoreOutcome::Disqualified("live_authority_changed"));
    }
    if state
        .db
        .collection::<NyxbotChannel>(CHANNELS)
        .find_one(
            doc! {"channel_bot_id":&row.channel_bot_id,"_id":{"$ne":&row.id},
            "status":{"$in":["pending","active"]}},
        )
        .await?
        .is_some()
        || state
            .db
            .collection::<bson::Document>(crate::models::channel_conversation::COLLECTION_NAME)
            .find_one(doc! {"channel_bot_id":&row.channel_bot_id,"is_active":true})
            .await?
            .is_some()
    {
        return Ok(OrgRestoreOutcome::Disqualified("live_binding_or_route"));
    }
    match org_access(&state, &row).await? {
        OrgAccess::Lost => {
            return Ok(OrgRestoreOutcome::Disqualified("live_authority_changed"));
        }
        OrgAccess::Unavailable => {
            return Ok(OrgRestoreOutcome::Unavailable("readiness_unavailable"));
        }
        OrgAccess::Holds => {}
    }
    let agent: crate::models::assistant_agent::AssistantAgent =
        bson::from_document(specialist.ok_or_else(|| AppError::NotFound("specialist".into()))?)
            .map_err(|_| AppError::Internal("Specialist unavailable".into()))?;
    let rebuilt = Box::pin(connect_inner(
        &state,
        &row.user_id,
        None,
        &row.channel_bot_id,
        &agent,
        false,
        true,
        Some(claim_id),
    ))
    .await;
    let (mut restored, _) = match rebuilt {
        Ok(result) => result,
        Err(error) => {
            cleanup_org_restore_provisional(&state, &row, claim_id).await?;
            if is_org_access_lost_error(&error) {
                return Ok(OrgRestoreOutcome::Disqualified("live_authority_changed"));
            }
            return Err(error);
        }
    };
    // Organization bindings deliberately do not use the ordinary continuity
    // carry-over (which would revive sender links).  Keep only the predecessor
    // id as a tombstone so an old member can be told to verify again.
    state
        .db
        .collection::<bson::Document>(CHANNELS)
        .update_one(
            doc! {"_id": &restored.id, "org_restore_claim_id": claim_id},
            doc! {"$set": {
                "continuity_from_channel_id": &row.id,
                "continuity_restored_at": bson::DateTime::now(),
            }},
        )
        .await?;
    restored.continuity_from_channel_id = Some(row.id.clone());
    restored.continuity_restored_at = Some(Utc::now());
    Ok(OrgRestoreOutcome::Restored(Box::new(restored)))
}

pub(crate) fn org_restore_error_reason(error: &AppError) -> &'static str {
    // These ValidationError strings are the established gateway transport
    // codes emitted by connect_gateway; the fallback is the only new local
    // classification. `org_access_lost` is the existing typed admission
    // contract handled by is_org_access_lost_error above.
    match error {
        AppError::SecurityReadinessUnavailable => "readiness_unavailable",
        AppError::ValidationError(code) if code.len() <= 64 => match code.as_str() {
            "gateway_unavailable" => "gateway_unavailable",
            "gateway_configuration_required" => "gateway_configuration_required",
            "gateway_not_authenticated" => "gateway_not_authenticated",
            "gateway_permission_required" => "gateway_permission_required",
            "gateway_rejected_request" => "gateway_rejected_request",
            "gateway_provider_not_registered" => "gateway_provider_not_registered",
            "gateway_invalid_response" => "gateway_invalid_response",
            "creator_unavailable" => "creator_unavailable",
            _ => "rebuild_failed",
        },
        AppError::Conflict(_) => "concurrent_change",
        _ => "rebuild_failed",
    }
}

async fn require_org_access(state: &AppState, row: &NyxbotChannel) -> AppResult<()> {
    require_org_access_with(state, row, None).await
}

async fn require_org_access_with(
    state: &AppState,
    row: &NyxbotChannel,
    checked: Option<&crate::services::platform_bot_authority::PersonalRouteCheck>,
) -> AppResult<()> {
    match org_access_with(state, row, checked).await? {
        OrgAccess::Holds => Ok(()),
        OrgAccess::Lost => {
            Box::pin(release_org_channel(state, row)).await?;
            Err(AppError::Forbidden("org_access_lost".into()))
        }
        OrgAccess::Unavailable => Err(AppError::SecurityReadinessUnavailable),
    }
}

/// The owner no longer administers the org that owns the channel's bot:
/// fail the link once and remove its org-owned route and route key, so the
/// org's bot is free for its admins and no traffic reaches this agent.
pub(crate) async fn release_org_channel(state: &AppState, row: &NyxbotChannel) -> AppResult<()> {
    crate::services::nyxbot_channel_setup_service::release_org_channel(state, row).await
}
fn sha256_hex(value: impl AsRef<[u8]>) -> String {
    hex::encode(Sha256::digest(value.as_ref()))
}

// ---------------------------------------------------------------------------
// Gateway client (server-to-server, the owner's delegated creator bearer)
// ---------------------------------------------------------------------------

pub(crate) use crate::services::nyxbot_gateway_service::cleanup_platform_gateway;
/// The gateway's `/v1` base from the `cmaeg` catalog row: no new environment
/// variable, and the same origin the NyxID proxy already uses.
use crate::services::nyxbot_gateway_service::{
    GatewayResponse, creator_bearer, gateway_base, gateway_call,
};

/// Stable, prose-free code for a failed gateway call.
fn gateway_error_code(response: &GatewayResponse) -> &'static str {
    match response.status {
        401 => "gateway_not_authenticated",
        403 => "gateway_permission_required",
        400 if unknown_nyxbot_provider(&response.body) => "gateway_provider_not_registered",
        400 => "gateway_rejected_request",
        409 => "gateway_conflict",
        502 => "gateway_provider_rejected",
        _ => "gateway_unavailable",
    }
}

use crate::services::nyxbot_gateway_service::unknown_nyxbot_provider;

fn gateway_problem_code(body: &Value) -> Option<&str> {
    body["code"].as_str().filter(|code| {
        !code.is_empty()
            && code.len() <= 64
            && code
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_.-".contains(&b))
    })
}

/// Keep rejection diagnostics bound to the preparation that received them.
/// An old HTTP response must not overwrite a newer attempt's status.
async fn record_gateway_rejection(
    state: &AppState,
    row: &NyxbotChannel,
    release_id: &str,
    response: &GatewayResponse,
    operation: &'static str,
) -> Result<(), &'static str> {
    record_setup_diagnostic(state, row, Some(release_id), operation, Some(response))
        .await
        .map_err(|_| "storage_unavailable")?;
    if operation == "create"
        && canonical_platform(&row.platform) == "telegram"
        && response.status == 400
        && unknown_nyxbot_provider(&response.body)
    {
        releases::record_provider_refusal(&state.db, row, release_id)
            .await
            .map_err(|_| "storage_unavailable")?;
    }
    if row.gateway_source.is_none() {
        return Ok(());
    }
    record_gateway_failure_inner(
        state,
        row,
        release_id,
        gateway_error_code(response),
        gateway_problem_code(&response.body),
        operation,
    )
    .await
}

async fn record_gateway_failure(
    state: &AppState,
    row: &NyxbotChannel,
    release_id: &str,
    code: &'static str,
    detail: Option<&str>,
    operation: &'static str,
) -> Result<(), &'static str> {
    if code == "gateway_unavailable" {
        record_setup_diagnostic(state, row, Some(release_id), operation, None)
            .await
            .map_err(|_| "storage_unavailable")?;
    }
    record_gateway_failure_inner(state, row, release_id, code, detail, operation).await
}

async fn record_gateway_failure_inner(
    state: &AppState,
    row: &NyxbotChannel,
    release_id: &str,
    code: &'static str,
    detail: Option<&str>,
    operation: &'static str,
) -> Result<(), &'static str> {
    if row.gateway_source.is_none() {
        return Ok(());
    }
    let result = state.db.collection::<NyxbotChannel>(CHANNELS).update_one(
        doc! {"_id":&row.id,"gateway_setup_release_id":release_id,"gateway_source":bson::to_bson(&row.gateway_source).map_err(|_|"storage_unavailable")?},
        doc! {"$set":{"gateway_native_activation":code,"gateway_native_activation_detail":detail,"gateway_native_activation_operation":operation}},
    ).await.map_err(|_|"storage_unavailable")?;
    if result.matched_count == 1 {
        tracing::info!(channel_agent_id = %row.id, code, operation, gateway_native_activation_detail = detail,
            "NyxBot native gateway activation rejected");
    }
    Ok(())
}

/// Telegram keeps post-reservation and unknown 400s for record-based recovery.
/// Other transports retain their established definitive-refusal/fallback contract.
fn gateway_create_refused(platform: &str, response: &GatewayResponse) -> bool {
    if canonical_platform(platform) != "telegram" {
        return matches!(response.status, 400 | 401 | 403 | 422);
    }
    if matches!(response.status, 401 | 403) {
        return true;
    }
    response.status == 400
        && response.body["code"] == "invalid_request"
        && matches!(
            response.body["detail"].as_str(),
            Some(
                "/name: must contain 1..=80 bytes"
                    | "/profile/metadata/name: must contain at most 80 bytes"
                    | "/sources/0/issuer: must be an HTTPS origin"
                    | "request does not match the channel schema"
                    | "/routing: not accepted in channel create or full update; use PUT /v1/channels/{channel_id}/routing with {expected_version,routing} after creation"
            )
        )
}

// ---------------------------------------------------------------------------
// Connect, list, disconnect
// ---------------------------------------------------------------------------

#[derive(Serialize)]
pub struct ChannelAgentResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    org_specialist: Option<serde_json::Value>,
    guest_access_description: &'static str,
    guest_readiness: Option<crate::services::assistant_service_execution::GuestReadiness>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gateway_source: Option<crate::models::nyxbot_channel::GatewaySource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gateway_native_phase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gateway_native_activation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gateway_native_activation_detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gateway_native_activation_operation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gateway_native_delivery: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gateway_next_retry_at: Option<chrono::DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gateway_retry_available_at: Option<chrono::DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gateway_fallback_reason: Option<String>,
    /// Admission ships separately; gateway follow also needs a negotiated version.
    follow_readiness: &'static str,
    id: String,
    channel_bot_id: String,
    platform: String,
    bot_label: String,
    bot_username: Option<String>,
    transport: String,
    status: String,
    last_error: Option<String>,
    owner_linked: bool,
    /// The agent this bot reaches; `None` means the owner's NyxBot.
    agent_id: Option<String>,
    /// The organization that owns the bot; `None` for the owner's own bot.
    org_id: Option<String>,
    /// Who may talk to the agent in private chats: `owner` or `everyone`.
    private_chats: String,
    private_chat_posts: bool,
    listen_only: bool,
    /// `ok` or `failing` once a message has been judged; `None` before.
    delivery_status: Option<String>,
    /// Stable code of the newest lost message (see `delivery_reason`).
    delivery_error: Option<String>,
    /// Plain words for `delivery_error`.
    delivery_reason: Option<String>,
    delivery_failed_at: Option<chrono::DateTime<Utc>>,
    created_at: chrono::DateTime<Utc>,
}
impl ChannelAgentResponse {
    fn with_org_amounts(mut self, row: &NyxbotChannel) -> Self {
        if let (Some(binding), Some(view)) = (&row.org_specialist, self.org_specialist.as_mut()) {
            view["daily_credits"] = json!(binding.guests.daily_credits);
            view["default_daily_credits"] = json!(
                crate::services::org_channel_service::management::default_daily_credits()
                    .to_string()
            );
        }
        self
    }
}
impl From<&NyxbotChannel> for ChannelAgentResponse {
    fn from(row: &NyxbotChannel) -> Self {
        Self {
            org_specialist: row.org_specialist.as_ref().map(|b| json!({
                "org_id": b.org_id, "guest_enabled": b.guests.enabled,
                "delegated_service_ids": b.guests.service_ids, "guest_revision": b.guests.revision,
            })),
            guest_access_description: if row.org_specialist.is_some() {
                crate::services::org_channel_service::management::ORG_GUEST_EXPLANATION
            } else {
                crate::services::org_channel_service::management::PERSONAL_GUEST_EXPLANATION
            },
            guest_readiness: None,
            gateway_source: row.gateway_source.clone(),
            gateway_native_phase: row.gateway_native_phase.clone(),
            gateway_native_activation: row.gateway_native_activation.clone(),
            gateway_native_activation_detail: row.gateway_native_activation_detail.clone(),
            gateway_native_activation_operation: row.gateway_native_activation_operation.clone(),
            gateway_native_delivery: row.gateway_native_delivery.clone(),
            gateway_next_retry_at: gateway_retry::next_automatic_retry(row),
            gateway_retry_available_at: row
                .gateway_attempted_at
                .map(|at| at + ChronoDuration::minutes(gateway_retry::RETRY_MINUTES)),
            gateway_fallback_reason: gateway_retry::fallback_reason(row),
            follow_readiness: "unavailable",
            id: row.id.clone(),
            channel_bot_id: row.channel_bot_id.clone(),
            platform: row.platform.clone(),
            bot_label: row.bot_label.clone(),
            bot_username: row.bot_username.clone(),
            transport: row.transport.clone(),
            status: row.status.clone(),
            last_error: row.last_error.clone(),
            owner_linked: !row.owner_sender_ids.is_empty(),
            agent_id: row.agent_id.clone(),
            org_id: row.bot_owner_id.clone(),
            private_chats: row.private_chats.clone().unwrap_or_else(|| "owner".into()),
            private_chat_posts: row.private_chat_posts.unwrap_or(false),
            listen_only: row.listen_only.unwrap_or(false),
            delivery_status: row.delivery_status.clone(),
            delivery_error: row.delivery_error.clone(),
            delivery_reason: row
                .delivery_error
                .as_deref()
                .map(|code| status::failure_reason(code, &row.transport)),
            delivery_failed_at: row.delivery_failed_at,
            created_at: row.created_at,
        }
    }
}

/// A fresh one-time code the owner sends from the chat app to prove the
/// sender account is theirs.
pub use crate::services::nyxbot_channel_connection_service::LinkInstructions;

pub(super) fn new_link_code() -> Zeroizing<String> {
    crate::services::assistant_wake_service::watch::new_link_code()
}

pub(super) async fn load_channel(
    state: &AppState,
    owner: &str,
    id: &str,
) -> AppResult<NyxbotChannel> {
    crate::services::nyxbot_channel_setup_service::load_channel(state, owner, id).await
}

async fn active_for_bot(
    state: &AppState,
    owner: &str,
    bot_id: &str,
) -> AppResult<Option<NyxbotChannel>> {
    crate::services::nyxbot_channel_query_service::active_for_bot(&state.db, owner, bot_id).await
}

/// Link one of the owner's channel bots to an agent (NyxBot or a specialist).
/// Idempotent: an active connection is relinked to `agent` if needed and
/// returns itself with a fresh link code.
pub async fn connect(
    state: &AppState,
    owner: &str,
    source_conversation_id: Option<&str>,
    bot_id: &str,
    agent: &crate::models::assistant_agent::AssistantAgent,
) -> AppResult<(NyxbotChannel, LinkInstructions)> {
    connect_inner(
        state,
        owner,
        source_conversation_id,
        bot_id,
        agent,
        true,
        false,
        None,
    )
    .await
    .map_err(present_gateway_error)
}

#[allow(clippy::too_many_arguments)]
async fn connect_inner(
    state: &AppState,
    owner: &str,
    source_conversation_id: Option<&str>,
    bot_id: &str,
    agent: &crate::models::assistant_agent::AssistantAgent,
    allow_existing: bool,
    restoration: bool,
    restoration_claim_id: Option<&str>,
) -> AppResult<(NyxbotChannel, LinkInstructions)> {
    crate::services::nyxbot_channel_connection_service::connect(
        state,
        crate::services::nyxbot_channel_connection_service::ConnectionRequest {
            owner,
            source_conversation_id,
            bot_id,
            agent,
            allow_existing,
            restoration,
            restoration_claim_id,
            repair_channel: None,
        },
        &GatewayConnection,
    )
    .await
}

pub(crate) struct GatewayConnection;
#[async_trait::async_trait]
impl crate::services::nyxbot_channel_connection_service::ConnectionTransport for GatewayConnection {
    async fn connect_gateway(
        &self,
        state: &AppState,
        row: &NyxbotChannel,
        bot: &ChannelBot,
        agent_key: &str,
        route_key: &str,
    ) -> Result<String, &'static str> {
        connect_gateway(state, row, bot, agent_key, route_key).await
    }
    async fn fall_back_to_direct(
        &self,
        state: &AppState,
        row: &NyxbotChannel,
        bot: &ChannelBot,
        callback: &str,
    ) -> Result<String, &'static str> {
        fall_back_to_direct(state, row, bot, callback).await
    }
    async fn sync_gateway_groups(
        &self,
        state: &AppState,
        row: &NyxbotChannel,
        force: bool,
    ) -> AppResult<Option<&'static str>> {
        chats::sync_gateway_groups(state, row, force).await
    }
}
/// Gateway group admission unless one of the channel's chats answers every
/// message (see `chats::sync_gateway_groups`).
pub(crate) const GATEWAY_GROUPS_DEFAULT: &str = "mention_or_reply_to_bot";

fn gateway_policy(
    state: &AppState,
    row: &NyxbotChannel,
    bot: &ChannelBot,
    route_ids: &[String],
    groups: &str,
) -> Value {
    let username = bot.platform_bot_username.trim_start_matches('@');
    let platform = canonical_platform(&row.platform);
    let mut source = json!({
        "type": "nyxid_relay",
        "issuer": state.config.jwt_issuer,
        "key_id": row.route_api_key_id,
        "route_ids": route_ids,
        "platform": platform,
        "admission": {"type": "scoped", "senders": {"type": "open"},
            "chats": {"type": "open"}, "groups": groups},
    });
    // Telegram recognises mentions by username; other platforms by the bot's
    // own user ID, when NyxID could look it up.
    if platform == "telegram" {
        let valid_username = (5..=32).contains(&username.len())
            && username
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_');
        if valid_username {
            source["bot_username"] = json!(username);
        }
    } else if let Some(bot_id) = row.gateway_bot_id.as_deref() {
        source["bot_id"] = json!(bot_id);
    }
    if gateway_bot_mentions::desired(row, bot) {
        source["admission"]["bot_messages"] = json!("native_mentions");
        if platform == "telegram" {
            source["bot_id"] = json!(bot.platform_bot_id);
        }
    }
    // CMAEG bounds both channel name and profile.metadata.name to 80 UTF-8
    // bytes. Keep the historical 60-character display cap as well.
    let mut name: String = format!("NyxBot {}", row.bot_label)
        .chars()
        .take(60)
        .collect();
    let end = name.floor_char_boundary(80.min(name.len()));
    name.truncate(end);
    let mut policy = json!({
        "schema_version": 1,
        "name": name,
        "profile": {
            "schema_version": 1,
            "metadata": {"name": name, "description": "NyxBot, the owner's NyxID assistant",
                "owner": {"subject": row.user_id, "kind": "human"}, "provider": PROVIDER_SLUG},
            "model": {"access": "managed", "service": engine::SERVICE_SLUG,
                "api_type": "responses", "model": engine::DEFAULT_MODEL,
                "thinking_effort": "medium"},
            "permission": {"action_mode": "autonomous", "service_scope": []},
            "context": {"system_prompt": "", "skills": [], "mcp_servers": []},
        },
        "provider": {"slug": PROVIDER_SLUG},
        "sources": [source],
        "partition": {"version": 1, "key": "conversation_and_sender"},
        "reply": {"auto_final": true, "ack_after_ms": 0, "sinks": [{"type": "source"}]},
    });
    if row.gateway_threads.version == Some(1) {
        policy["reply"]["thread_contract"] = gateway_threads::policy(&row.gateway_threads);
    }
    crate::services::nyxbot_gateway_source::apply_policy(row, &mut policy);
    policy
}

/// Create the gateway channel, point the route key at it, create the route,
/// then attach the route. Returns the route ID or a stable error code.
async fn connect_gateway(
    state: &AppState,
    row: &NyxbotChannel,
    bot: &ChannelBot,
    agent_key: &str,
    route_key: &str,
) -> Result<String, &'static str> {
    if !(state.config.jwt_issuer.starts_with("https://")
        || state.config.jwt_issuer.starts_with("http://localhost"))
    {
        return Err("issuer_unsupported");
    }
    let creator = creator_bearer(state, &row.user_id).map_err(|_| "creator_unavailable")?;
    let creator = creator.as_str();
    // Other platforms pin the bot's own user ID so mentions of it are known.
    let mut row = row.clone();
    row.gateway_source = crate::services::nyxbot_gateway_source::select(state, &row, bot)
        .await
        .map_err(crate::services::nyxbot_gateway_source::selection_error_code)?;
    if row.gateway_source.is_some() {
        state.db.collection::<NyxbotChannel>(CHANNELS).update_one(doc! {"_id":&row.id,"status":"pending"},
            doc! {"$inc":{"execution_policy_revision":1_i64},"$set":{"gateway_source":bson::to_bson(&row.gateway_source).map_err(|_|"storage_unavailable")?,"gateway_native_phase":"preparing","gateway_native_activation_detail":bson::Bson::Null,"gateway_native_activation_operation":bson::Bson::Null}}).await.map_err(|_|"storage_unavailable")?;
    }
    if row.platform != "telegram"
        && let Some(bot_id) = match crate::services::nyxbot_gateway_source::verified_bot_id(
            row.gateway_source.as_ref(),
        ) {
            Some(id) => Some(id.to_owned()),
            None => bot_user_id(state, bot).await,
        }
    {
        let _ = state
            .db
            .collection::<NyxbotChannel>(CHANNELS)
            .update_one(
                doc! {"_id": &row.id},
                doc! {"$set": {"gateway_bot_id": &bot_id}},
            )
            .await;
        row.gateway_bot_id = Some(bot_id);
    }
    let release=releases::reserve(state,&row,doc! {"_id":&row.id,"status":"pending","route_api_key_id":&row.route_api_key_id,"agent_api_key_id":&row.agent_api_key_id})
        .await.map_err(|_|"storage_unavailable")?;
    let record_id = release.record_id.as_deref().ok_or("storage_unavailable")?;
    let row = &row;
    let policy = gateway_policy(state, row, bot, &[], GATEWAY_GROUPS_DEFAULT);
    let mut body = crate::services::nyxbot_gateway_policy::channel_request(&policy);
    body["record_id"] = json!(record_id);
    body["credentials"] =
        crate::services::nyxbot_gateway_source::credentials(state, row, bot, agent_key, route_key)
            .await
            .map_err(|_| "gateway_credentials_unavailable")?;
    releases::continue_setup(state, &release)
        .await
        .map_err(|_| "storage_unavailable")?;
    releases::dispatch(&state.db, &release)
        .await
        .map_err(|_| "storage_unavailable")?;
    let created = crate::services::nyxbot_gateway_service::gateway_call_at_base(
        &release.gateway_base_url,
        reqwest::Method::POST,
        "/channels",
        creator,
        Some(&body),
        Some(record_id),
    )
    .await;
    let created = match created {
        Ok(response) => response,
        Err(_) => {
            record_gateway_failure(
                state,
                row,
                &release.id,
                "gateway_unavailable",
                None,
                "create",
            )
            .await?;
            return Err("gateway_unavailable");
        }
    };
    if created.status != 201 && created.status != 200 {
        record_gateway_rejection(state, row, &release.id, &created, "create").await?;
        if gateway_create_refused(&row.platform, &created) {
            releases::not_created(&state.db, &release)
                .await
                .map_err(|_| "storage_unavailable")?;
        }
        return Err(gateway_error_code(&created));
    }
    let (channel_id, callback, version) = releases::validate_create(&release, &created.body)
        .map_err(|_| "gateway_invalid_response")?;
    crate::services::nyxbot_gateway_source::validate_created(row, &created.body)
        .map_err(|_| "gateway_invalid_response")?;
    if matches!(
        row.gateway_source.as_ref(),
        Some(crate::models::nyxbot_channel::GatewaySource::WhatsApp { .. })
    ) {
        let Some(webhook_url) = created.body["endpoints"]["whatsapp_webhook_url"].as_str() else {
            return Err("gateway_invalid_response");
        };
        crate::services::whatsapp_native::activate_gateway(
            &state.db,
            &state.encryption_keys,
            bot,
            &channel_id,
            webhook_url,
            &crate::services::channel_bot_service::webhook_url(&state.config.base_url, bot),
        )
        .await
        .map_err(|_| "native_whatsapp_callback_unverified")?;
    }
    let callback = native_callback(state, row, callback);
    crate::services::nyxbot_gateway_source::record_activation(&state.db, row, &created.body)
        .await
        .map_err(|_| "storage_unavailable")?;
    releases::record_ack(&state.db, &release, &channel_id, version)
        .await
        .map_err(|_| "storage_unavailable")?;
    let version =
        configure_gateway_routing(state, row, &release, creator, &channel_id, version, &policy)
            .await?;
    let db = &state.db;
    if db.collection::<NyxbotChannel>(CHANNELS).update_one(doc! {"_id":&row.id,"status":"pending","gateway_setup_release_id":&release.id},
        doc! {"$inc":{"execution_policy_revision":1_i64},"$set":{"gateway_channel_id":&channel_id,"gateway_record_id":record_id,"gateway_version":version,"binding_id":&release.binding_id,"gateway_no_progress":false}})
        .await.map_err(|_|"storage_unavailable")?.matched_count!=1 {return Err("channel_changed");}
    if key_service::update_api_key_scope_with_scope_authorization(
        db,
        bot_owner(row),
        None,
        &row.route_api_key_id,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        Some(Some(&callback)),
        None,
    )
    .await
    .is_err()
    {
        return Err("route_key_update_failed");
    }
    let route = match channel_routing_service::create_conversation(
        db,
        bot_owner(row),
        Some(&bot.id),
        &bot.platform,
        "*",
        "private",
        None,
        &row.route_api_key_id,
        true,
        false,
    )
    .await
    {
        Ok(route) => route,
        Err(_) => return Err("route_create_failed"),
    };
    let mut update = gateway_policy(
        state,
        row,
        bot,
        std::slice::from_ref(&route.id),
        GATEWAY_GROUPS_DEFAULT,
    );
    update["expected_version"] = json!(version);
    releases::continue_setup(state, &release)
        .await
        .map_err(|_| "storage_unavailable")?;
    let attached = crate::services::nyxbot_gateway_service::gateway_call_at_base(
        &release.gateway_base_url,
        reqwest::Method::PUT,
        &format!("/channels/{}", urlencode(&channel_id)),
        creator,
        Some(&crate::services::nyxbot_gateway_policy::channel_request(
            &update,
        )),
        None,
    )
    .await;
    match attached {
        Ok(response) if response.status == 200 => {
            if row.gateway_source.is_some()
                && (!chats::gateway_policy_acknowledged(&response.body, &update)
                    || crate::services::nyxbot_gateway_policy::committed_version(
                        &response.body,
                        version,
                    )
                    .is_none())
            {
                record_gateway_failure(
                    state,
                    row,
                    &release.id,
                    "gateway_invalid_response",
                    Some("policy_not_acknowledged"),
                    "channel_update",
                )
                .await?;
                return Err("gateway_invalid_response");
            }
            let Some(version) = response.body["version"].as_i64().filter(|value| *value > 0) else {
                return Err("gateway_invalid_response");
            };
            releases::record_ack(db, &release, &channel_id, version)
                .await
                .map_err(|_| "storage_unavailable")?;
            if db.collection::<NyxbotChannel>(CHANNELS).update_one(
                doc! {"_id":&row.id,"status":"pending","gateway_setup_release_id":&release.id},
                doc! {"$set":{"gateway_version":version,"gateway_no_progress":false},"$unset":{"gateway_groups":""}})
                .await.map_err(|_|"storage_unavailable")?.matched_count!=1 {return Err("channel_changed");}
            Ok(route.id)
        }
        Ok(response) => {
            record_gateway_rejection(state, row, &release.id, &response, "channel_update").await?;
            Err(gateway_error_code(&response))
        }
        Err(_) => {
            record_gateway_failure(
                state,
                row,
                &release.id,
                "gateway_unavailable",
                None,
                "channel_update",
            )
            .await?;
            Err("gateway_unavailable")
        }
    }
}

/// Keep every acknowledged version in the provisional release before another
/// effect. Neither initial setup nor a direct transport handoff can pass this
/// gate with CMAEG's default-only routing or an uncertain policy response.
async fn configure_gateway_routing(
    state: &AppState,
    row: &NyxbotChannel,
    release: &crate::models::nyxbot_gateway_release::NyxbotGatewayRelease,
    creator: &str,
    channel_id: &str,
    version: i64,
    desired: &Value,
) -> Result<i64, &'static str> {
    let Some(routing) = desired.get("routing") else {
        return Ok(version);
    };
    releases::continue_setup(state, release)
        .await
        .map_err(|_| "storage_unavailable")?;
    let response = crate::services::nyxbot_gateway_policy::put_routing_at_base(
        &release.gateway_base_url,
        creator,
        channel_id,
        version,
        routing,
    )
    .await;
    let response = match response {
        Ok(response) => response,
        Err(_) => {
            record_gateway_rejection(
                state,
                row,
                &release.id,
                &GatewayResponse {
                    status: 503,
                    body: Value::Null,
                },
                "routing_update",
            )
            .await?;
            return Err("gateway_unavailable");
        }
    };
    if response.status != 200 {
        record_gateway_rejection(state, row, &release.id, &response, "routing_update").await?;
        // Retirement observes this provisional channel using its captured
        // version; drift requires review. A 409 never authorizes a new write.
        return Err(gateway_error_code(&response));
    }
    let acknowledged_version =
        crate::services::nyxbot_gateway_policy::next_version(&response.body, version);
    if !chats::gateway_policy_acknowledged(&response.body, desired)
        || acknowledged_version.is_none()
    {
        record_gateway_failure(
            state,
            row,
            &release.id,
            "gateway_invalid_response",
            Some("policy_not_acknowledged"),
            "routing_update",
        )
        .await?;
        return Err("gateway_invalid_response");
    }
    let version = acknowledged_version.ok_or("gateway_invalid_response")?;
    releases::record_ack(&state.db, release, channel_id, version)
        .await
        .map_err(|_| "storage_unavailable")?;
    Ok(version)
}

/// Tests: bots' own user IDs by bot ID, instead of asking the platform.
#[cfg(test)]
pub(crate) static TEST_BOT_USER_IDS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, String>>,
> = std::sync::LazyLock::new(Default::default);

/// Bots' own user IDs by bot and app, kept an hour (a failed lookup five
/// minutes). Keyed by app too, so a bot switched to another Lark app is
/// looked up again. A cache only: the platform is the source.
type OwnUserIds = std::collections::HashMap<(String, String), (Option<String>, std::time::Instant)>;
static OWN_USER_IDS: std::sync::LazyLock<std::sync::Mutex<OwnUserIds>> =
    std::sync::LazyLock::new(Default::default);

/// The bot's own user ID on Lark / Feishu (its `open_id`), so group messages
/// that mention someone else are not taken as addressed to the bot. `None`
/// (the lookup failed) provides no positive native addressing evidence.
async fn own_user_id(state: &AppState, bot: &ChannelBot) -> Option<String> {
    if !matches!(canonical_platform(&bot.platform), "lark" | "feishu") {
        return None;
    }
    let key = (bot.id.clone(), bot.app_id.clone().unwrap_or_default());
    if let Some((known, at)) = OWN_USER_IDS
        .lock()
        .ok()
        .and_then(|ids| ids.get(&key).cloned())
    {
        let keep = if known.is_some() { 3600 } else { 300 };
        if at.elapsed() < Duration::from_secs(keep) {
            return known;
        }
    }
    let found = bot_user_id(state, bot).await;
    if found.is_none() {
        tracing::warn!(
            platform = %bot.platform,
            "NyxBot could not look up the bot's own ID; native mention identity is unknown for five minutes"
        );
    }
    if let Ok(mut ids) = OWN_USER_IDS.lock() {
        ids.insert(key, (found.clone(), std::time::Instant::now()));
    }
    found
}

/// The bot's own user ID on its platform (best effort).
async fn bot_user_id(state: &AppState, bot: &ChannelBot) -> Option<String> {
    if bot.platform == "discord" {
        return crate::services::discord_gateway::valid_message_id(&bot.platform_bot_id)
            .then(|| bot.platform_bot_id.clone());
    }
    #[cfg(test)]
    if let Some(id) = TEST_BOT_USER_IDS
        .lock()
        .ok()
        .and_then(|ids| ids.get(&bot.id).cloned())
    {
        return Some(id);
    }
    let lookup = async {
        let adapter = crate::services::channel_adapters::resolve_adapter(
            &bot.platform,
            &state.token_exchange_cache,
        )?;
        let token = crate::services::channel_credentials::resolve_bot_token(
            &state.db,
            &state.encryption_keys,
            adapter.as_ref(),
            bot,
        )
        .await?;
        adapter
            .bot_user_id(
                &state.http_client,
                &crate::services::channel_platform::BotCredentials {
                    billing: None,
                    token: &token,
                    platform_bot_id: Some(&bot.platform_bot_id),
                    platform_secrets: None,
                },
            )
            .await
    };
    match tokio::time::timeout(Duration::from_secs(5), lookup).await {
        Ok(Ok(id)) => id,
        _ => None,
    }
}

/// A bot in the middle of answering, or whose owner does not have the
/// platform's gateway flag on, is looked at again this much later (not
/// counted as a refusal).
const MOVE_RECHECK_MINUTES: i64 = 10;

/// Reconcile personal and org bots with their linking person's gateway flag,
/// at most one move per sweep per replica. Gateway moves require owner
/// verification and retry refusals daily; flag-off returns retry in ten
/// minutes. Both directions wait for active answers and build beside the
/// working route before swapping. Telegram always uses the gateway.
pub(crate) async fn switch_to_gateway(state: &AppState) -> AppResult<()> {
    Box::pin(transport::reconcile(state)).await
}

/// Whether a thread answering into this channel has a turn running.
async fn channel_answering(state: &AppState, row: &NyxbotChannel) -> AppResult<bool> {
    let mut filter = doc! {
        // A turn whose fence expired (a crashed replica) holds nothing up.
        "active_turn.started_at": {"$gt": bson::DateTime::from_chrono(Utc::now()
            - ChronoDuration::seconds(crate::services::assistant_nyxagent::ACTIVE_TURN_TTL_SECS))},
        "$or": [{"channel.nyxbot_channel_id": &row.id},
            {"reply_channel.nyxbot_channel_id": &row.id}]
    };
    if let Some(binding) = &row.org_specialist {
        // Member homes and guest lanes belong to their execution actors, not
        // the transport admin. Only this binding's origins hold up its move.
        filter.insert(
            "$or",
            vec![
                doc! {"channel.nyxbot_channel_id":&row.id,
                "channel.org_execution.org_id":&binding.org_id,
                "channel.org_execution.revision":&binding.revision},
                doc! {"reply_channel.nyxbot_channel_id":&row.id,
                "reply_channel.org_execution.org_id":&binding.org_id,
                "reply_channel.org_execution.revision":&binding.revision},
            ],
        );
    } else {
        filter.insert("user_id", &row.user_id);
    }
    Ok(state
        .db
        .collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
        .count_documents(filter)
        .limit(1)
        .await?
        > 0)
}

/// Turn a channel whose gateway setup failed into a NyxID relay channel: a
/// fresh route key (the gateway may have seen the first one) calls NyxID,
/// the gateway agent key goes.
async fn fall_back_to_direct(
    state: &AppState,
    row: &NyxbotChannel,
    bot: &ChannelBot,
    callback: &str,
) -> Result<String, &'static str> {
    transport::authority(state, row).await?;
    let key_owner = bot_owner(row);
    let route_key = new_route_key(state, key_owner, &row.bot_label, callback)
        .await
        .map_err(|_| "route_key_create_failed")?;
    let ids = releases::fallback(state, row, &route_key.id)
        .await
        .map_err(|_| "storage_unavailable")?;
    releases::try_inline(state, &ids).await;
    let direct = load_channel(state, &row.user_id, &row.id)
        .await
        .map_err(|_| "storage_unavailable")?;
    connect_direct(state, &direct, bot).await
}

/// A channel route key: the agent key the bot's route calls back with.
async fn new_route_key(
    state: &AppState,
    key_owner: &str,
    label: &str,
    callback: &str,
) -> AppResult<key_service::CreatedApiKey> {
    key_service::create_api_key(
        &state.db,
        key_owner,
        &engine::bot_key_name("NyxBot channel route", label),
        "read proxy",
        crate::services::api_key_validation::NewKeyExpiry::NeverExpires(
            crate::services::api_key_validation::NonExpiringReason::ManagedNyxbot,
        ),
        Some("NyxBot channel route key. Managed by NyxBot; disconnect NyxBot to remove."),
        Some(&[]),
        Some(&[]),
        Some(false),
        Some(false),
        Some(false),
        None,
        None,
        Some("generic"),
        Some(callback),
    )
    .await
}

/// Build beside the working direct route: reserve cleanup before POST, then
/// adopt the provisional gateway in the swap transaction. Failure retires only
/// that attempt, preserving the working direct route.
async fn move_to_gateway(state: &AppState, row: &NyxbotChannel) -> Result<(), &'static str> {
    if row.transport != "direct" {
        return Err("not_movable");
    }
    transport::authority(state, row).await?;
    let route_id = row.route_id.clone().ok_or("route_missing")?;
    let bot = channel_bot_service::get_bot(&state.db, &row.channel_bot_id)
        .await
        .map_err(|_| "bot_unavailable")?;
    if !bot.is_active {
        return Err("bot_inactive");
    }
    if !(state.config.jwt_issuer.starts_with("https://")
        || state.config.jwt_issuer.starts_with("http://localhost"))
    {
        return Err("issuer_unsupported");
    }
    let source = crate::services::nyxbot_gateway_source::select(state, row, &bot)
        .await
        .map_err(crate::services::nyxbot_gateway_source::selection_error_code)?;
    // Mentions of the bot are recognised exactly by its own user ID when
    // NyxID can look it up (without it the gateway counts any mention).
    let bot_id = if let Some(id) =
        crate::services::nyxbot_gateway_source::verified_bot_id(source.as_ref())
    {
        Some(id.to_owned())
    } else if row.platform == "telegram" {
        None
    } else {
        bot_user_id(state, &bot).await
    };
    let base = gateway_base(state)
        .await
        .map_err(|error| crate::services::nyxbot_gateway_service::availability_code(&error))?;
    let creator = creator_bearer(state, &row.user_id).map_err(|_| "creator_unavailable")?;
    let owner = row.user_id.as_str();
    let key_owner = bot_owner(row);
    let channels = state.db.collection::<NyxbotChannel>(CHANNELS);
    let route_key = new_route_key(
        state,
        key_owner,
        &row.bot_label,
        &format!("{base}/callbacks/pending"),
    )
    .await
    .map_err(|_| "route_key_create_failed")?;
    let agent = match create_gateway_agent_key(state, owner, &row.bot_label).await {
        Ok(agent) => agent,
        Err(_) => {
            let _ = key_service::delete_api_key(&state.db, key_owner, &route_key.id).await;
            return Err("agent_key_create_failed");
        }
    };
    // The gateway's provider binding (made while it creates the channel)
    // authenticates with the new agent key.
    match channels
        .update_one(
            doc! {"_id": &row.id, "status": "active", "transport": "direct",
            "route_api_key_id": &row.route_api_key_id, "pending_agent_api_key_id": null, "pending_route_api_key_id": null},
            doc! {"$inc":{"execution_policy_revision":1_i64},"$set": {"pending_agent_api_key_id": &agent.id,
            "pending_route_api_key_id": &route_key.id, "gateway_no_progress": false,
            "gateway_source":bson::to_bson(&source).map_err(|_|"storage_unavailable")?,
            "gateway_native_phase":source.as_ref().map(|_|"preparing"),"gateway_native_activation_detail":bson::Bson::Null,"gateway_native_activation_operation":bson::Bson::Null},
            "$unset": {"binding_id": ""}},
        )
        .await
    {
        Ok(result) if result.matched_count == 1 => {}
        Ok(_) => {
            let _ = key_service::delete_api_key(&state.db, key_owner, &route_key.id).await;
            let _ = key_service::delete_api_key(&state.db, owner, &agent.id).await;
            return Err("channel_changed");
        }
        Err(_) => return Err("storage_unavailable"),
    }
    let outcome = async {
    let mut next = row.clone();
    next.gateway_source = source;
    next.route_api_key_id = route_key.id.clone();
    next.gateway_bot_id = bot_id;
    next.agent_api_key_id = Some(agent.id.clone());
    let release=releases::reserve(state,&next,doc! {"_id":&row.id,"status":"active","transport":"direct","route_api_key_id":&row.route_api_key_id,
        "pending_agent_api_key_id":&agent.id,"pending_route_api_key_id":&route_key.id}).await.map_err(|_|"storage_unavailable")?;
    let record_id = release.record_id.as_deref().ok_or("storage_unavailable")?;
    let discard = async |code: &'static str| {
        if releases::retire_attempt(state, &release.id, ReleaseReason::SetupFailed)
            .await
            .is_ok()
        {
            releases::try_inline(state, std::slice::from_ref(&release.id)).await;
        }
        code
    };
    let policy = gateway_policy(state, &next, &bot, &[], GATEWAY_GROUPS_DEFAULT);
    let mut body = crate::services::nyxbot_gateway_policy::channel_request(&policy);
    body["record_id"] = json!(record_id);
    body["credentials"] = crate::services::nyxbot_gateway_source::credentials(
        state,
        &next,
        &bot,
        &agent.full_key,
        &route_key.full_key,
    )
    .await
    .map_err(|_| "gateway_credentials_unavailable")?;
    releases::continue_setup(state, &release)
        .await
        .map_err(|_| "storage_unavailable")?;
    releases::dispatch(&state.db, &release)
        .await
        .map_err(|_| "storage_unavailable")?;
    let created = match crate::services::nyxbot_gateway_service::gateway_call_at_base(
        &release.gateway_base_url,
        reqwest::Method::POST,
        "/channels",
        &creator,
        Some(&body),
        Some(record_id),
    )
    .await
    {
        Ok(created) if matches!(created.status, 200 | 201) => created,
        Ok(refused) => {
            if let Err(code) =
                record_gateway_rejection(state, &next, &release.id, &refused, "create").await
            {
                return Err(discard(code).await);
            }
            if gateway_create_refused(&next.platform, &refused) {
                releases::not_created(&state.db, &release)
                    .await
                    .map_err(|_| "storage_unavailable")?;
            }
            return Err(discard(gateway_error_code(&refused)).await);
        }
        Err(_) => {
            if let Err(code) = record_gateway_failure(
                state,
                &next,
                &release.id,
                "gateway_unavailable",
                None,
                "create",
            )
            .await
            {
                return Err(discard(code).await);
            }
            return Err(discard("gateway_unavailable").await);
        }
    };
    let (channel_id, callback, version) = match releases::validate_create(&release, &created.body) {
        Ok(found) => found,
        Err(_) => return Err(discard("gateway_invalid_response").await),
    };
    releases::record_ack(&state.db, &release, &channel_id, version)
        .await
        .map_err(|_| "storage_unavailable")?;
    if crate::services::nyxbot_gateway_source::validate_created(&next, &created.body).is_err() {
        return Err(discard("gateway_invalid_response").await);
    }
    if matches!(
        next.gateway_source.as_ref(),
        Some(crate::models::nyxbot_channel::GatewaySource::WhatsApp { .. })
    ) {
        let Some(webhook_url) = created.body["endpoints"]["whatsapp_webhook_url"].as_str() else {
            return Err(discard("gateway_invalid_response").await);
        };
        if crate::services::whatsapp_native::activate_gateway(
            &state.db,
            &state.encryption_keys,
            &bot,
            &channel_id,
            webhook_url,
            &crate::services::channel_bot_service::webhook_url(&state.config.base_url, &bot),
        )
        .await
        .is_err()
        {
            return Err(discard("native_whatsapp_callback_unverified").await);
        }
    }
    let callback = native_callback(state, &next, callback);
    crate::services::nyxbot_gateway_source::record_activation(&state.db, &next, &created.body)
        .await
        .map_err(|_| "storage_unavailable")?;
    let version = match configure_gateway_routing(
        state,
        &next,
        &release,
        &creator,
        &channel_id,
        version,
        &policy,
    )
    .await
    {
        Ok(version) => version,
        Err(code) => return Err(discard(code).await),
    };
    // The new route key calls the gateway, then the route is attached.
    if key_service::update_api_key_scope_with_scope_authorization(
        &state.db,
        key_owner,
        None,
        &route_key.id,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        Some(Some(&callback)),
        None,
    )
    .await
    .is_err()
    {
        return Err(discard("route_key_update_failed").await);
    }
    let mut update = gateway_policy(
        state,
        &next,
        &bot,
        std::slice::from_ref(&route_id),
        GATEWAY_GROUPS_DEFAULT,
    );
    update["expected_version"] = json!(version);
    releases::continue_setup(state, &release)
        .await
        .map_err(|_| "storage_unavailable")?;
    let version = match crate::services::nyxbot_gateway_service::gateway_call_at_base(
        &release.gateway_base_url,
        reqwest::Method::PUT,
        &format!("/channels/{}", urlencode(&channel_id)),
        &creator,
        Some(&crate::services::nyxbot_gateway_policy::channel_request(
            &update,
        )),
        None,
    )
    .await
    {
        Ok(response) if response.status == 200 => {
            if next.gateway_source.is_some()
                && (!chats::gateway_policy_acknowledged(&response.body, &update)
                    || crate::services::nyxbot_gateway_policy::committed_version(
                        &response.body,
                        version,
                    )
                    .is_none())
            {
                record_gateway_failure(
                    state,
                    &next,
                    &release.id,
                    "gateway_invalid_response",
                    Some("policy_not_acknowledged"),
                    "channel_update",
                )
                .await?;
                return Err(discard("gateway_invalid_response").await);
            }
            match response.body["version"].as_i64().filter(|value| *value > 0) {
                Some(version) => version,
                None => return Err(discard("gateway_invalid_response").await),
            }
        }
        Ok(response) => {
            if let Err(code) =
                record_gateway_rejection(state, &next, &release.id, &response, "channel_update")
                    .await
            {
                return Err(discard(code).await);
            }
            return Err(discard(gateway_error_code(&response)).await);
        }
        Err(_) => {
            if let Err(code) = record_gateway_failure(
                state,
                &next,
                &release.id,
                "gateway_unavailable",
                None,
                "channel_update",
            )
            .await
            {
                return Err(discard(code).await);
            }
            return Err(discard("gateway_unavailable").await);
        }
    };
    releases::record_ack(&state.db, &release, &channel_id, version)
        .await
        .map_err(|_| "storage_unavailable")?;
    let Ok(ciphertext) = channel_key::seal(&state.encryption_keys, &row.id, owner, &agent.id, &agent.full_key).await
    else {
        return Err(discard("encryption_unavailable").await);
    };
    if let Err(code) = transport::ready_to_swap(state, row, true).await {
        return Err(discard(code).await);
    }
    // Swap the channel record (only if nobody changed it meanwhile) and its
    // route together.
    let mut set = doc! {"transport": "gateway", "route_api_key_id": &route_key.id,
    "agent_api_key_id": &agent.id,
    "agent_key_ciphertext": bson::Binary {
        subtype: bson::spec::BinarySubtype::Generic, bytes: ciphertext },
    "gateway_channel_id": &channel_id, "gateway_record_id": record_id,
    "gateway_version": version, "gateway_no_progress": false, "gateway_groups_retry_at":bson::DateTime::now(), "updated_at": bson::DateTime::now()};
    if next.gateway_source.is_some() {
        set.insert("gateway_native_phase", "ready");
    }
    if let Some(binding_id) = created.body["provider"]["binding_id"].as_str() {
        set.insert("binding_id", binding_id);
    }
    if let Some(bot_id) = next.gateway_bot_id.as_deref() {
        set.insert("gateway_bot_id", bot_id);
    }
    let mut unset = doc! {"pending_agent_api_key_id": "", "pending_route_api_key_id": "",
        "gateway_groups": "", "gateway_fallback_at": "", "relay_attempted_at": ""};
    if state.encryption_keys.contextual_record_writes() {
        set.insert(channel_key::VERSION_PATH, 3);
    } else {
        unset.insert(channel_key::VERSION_PATH, "");
    }
    let swap = doc! {"$set": set, "$unset": unset};
    let fence = doc! {"_id": &row.id, "user_id":owner, "status": "active", "transport": "direct",
        "route_api_key_id": &row.route_api_key_id, "pending_agent_api_key_id": &agent.id,
        "pending_route_api_key_id": &route_key.id, "gateway_setup_release_id": &release.id};
    let swapped = transport::swap_route(state, row, &route_key.id, fence, swap).await;
    match swapped {
        Ok(true) => {}
        Ok(false) => return Err(discard("channel_changed").await),
        Err(_) => {
            // The commit may have landed even though its answer was lost.
            match load_channel(state, owner, &row.id).await {
                Ok(now) if now.route_api_key_id == route_key.id && now.transport == "gateway" => {}
                Ok(_) => return Err(discard("swap_failed").await),
                Err(_) => return Err("storage_unavailable"),
            }
        }
    }
    let _ = key_service::delete_api_key(&state.db, key_owner, &row.route_api_key_id).await;
    // Group chats that answer everything need every group message.
    if let Ok(moved) = load_channel(state, owner, &row.id).await
        && let Ok(Some(code)) = chats::sync_gateway_groups(state, &moved, true).await
    {
        tracing::debug!(code, "NyxBot gateway group admission pending after move");
    }
    Ok(())
    }.await;
    if outcome.is_err() {
        // Includes early `?` failures before/after reservation. Keep uncertain
        // remote effects fenced; cleanup only this attempt's temporary keys.
        if let Err(error) = releases::retire_failed_move(state, row, &agent.id, &route_key.id).await
        {
            tracing::warn!(channel_agent_id = %row.id, %error, "Discord/native setup cleanup deferred to sweep");
        }
    }
    outcome
}

fn urlencode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
}

async fn decrypt_agent_key(
    state: &AppState,
    row: &NyxbotChannel,
) -> AppResult<Option<Zeroizing<String>>> {
    channel_key::open(&state.encryption_keys, row).await
}

/// Stop NyxBot answering a bot: delete the gateway channel (gateway path),
/// the route and both keys. Chats stay in the owner's history.
pub async fn disconnect(state: &AppState, owner: &str, id: &str) -> AppResult<Value> {
    crate::services::nyxbot_channel_setup_service::disconnect(state, owner, id).await
}
pub async fn list(state: &AppState, owner: &str) -> AppResult<Vec<NyxbotChannel>> {
    let mut rows =
        crate::services::nyxbot_channel_query_service::list_current(&state.db, owner).await?;
    let memberships =
        crate::services::org_service::list_memberships_for_member(&state.db, owner, false).await?;
    let orgs: Vec<_> = memberships
        .iter()
        .filter(|m| m.role.can_proxy())
        .map(|m| &m.org_user_id)
        .collect();
    if !orgs.is_empty() {
        let extra:Vec<NyxbotChannel>=state.db.collection(CHANNELS).find(doc!{"user_id":{"$ne":owner},"org_specialist.org_id":{"$in":orgs},"org_specialist.version":1,"status":"active"}).limit(50).await?.try_collect().await?;
        rows.extend(extra);
    }
    Ok(rows)
}

fn link_json(row: &NyxbotChannel, link: &LinkInstructions) -> Value {
    if row.org_specialist.is_some() {
        return json!({"code":"","url":null,"expires_at":link.expires_at,
            "instructions":"Each organization member must open this bot in NyxID, request their own verification code, send it in a private chat with the bot, then confirm that account in their own NyxID session. Guest access and budget are shown in Who can talk to this bot; only organization admins can change them."});
    }
    json!({
        "code": link.code.as_str(),
        "url": link.url,
        "expires_at": link.expires_at,
        "instructions": match &link.url {
            Some(_) => "Open the link on the phone or computer where you use Telegram and \
                press Start. That links your Telegram account as NyxBot's owner.".to_owned(),
            None => format!("Send this code to the bot once from your own {} account: {}",
                row.platform, link.code.as_str()),
        },
    })
}

pub(crate) async fn connect_tool(
    state: &AppState,
    owner: &str,
    source_conversation_id: &str,
    bot_id: &str,
    agent: &crate::models::assistant_agent::AssistantAgent,
) -> AppResult<(Value, bool)> {
    connect_tool_inner(state, owner, source_conversation_id, bot_id, agent, true)
        .await
        .map_err(present_gateway_error)
}

async fn connect_tool_inner(
    state: &AppState,
    owner: &str,
    source_conversation_id: &str,
    bot_id: &str,
    agent: &crate::models::assistant_agent::AssistantAgent,
    allow_existing: bool,
) -> AppResult<(Value, bool)> {
    let (row, link) = connect_inner(
        state,
        owner,
        Some(source_conversation_id),
        bot_id,
        agent,
        allow_existing,
        false,
        None,
    )
    .await?;
    // Linking an existing bot answers a setup link this chat handed out for
    // the same platform: it is no longer waiting for a new bot.
    state
        .db
        .collection::<NyxbotWatch>(WATCHES)
        .update_many(
            doc! {"user_id": owner, "kind": "channel_bot", "conversation_id": source_conversation_id,
            "platform": &row.platform, "status": "pending", "connect_link_id":bson::Bson::Null},
            doc! {"$set": {"status": "done", "channel_bot_id": &row.channel_bot_id}},
        )
        .await?;
    let mut value = json!({
        "channel_agent": ChannelAgentResponse::from(&row).with_org_amounts(&row),
        "agent": agent.name,
        "link": link_json(&row, &link),
        "note": if row.org_specialist.is_some() {
            "Each organization member verifies their own chat account. Guest access follows the saved audience settings; the organization pays for guest messages and tool use."
        } else if row.owner_sender_ids.is_empty() {
            "Give the user the link (or code). Until they use it, the bot answers nobody."
        } else {
            "The user's linked account already reaches the bot; the link adds another."
        },
    });
    if matches!(
        crate::services::channel_guest_access::select_mode(&state.db, &row.channel_bot_id).await,
        Ok(crate::services::channel_guest_access::GuestMode::AddOn { .. })
    ) {
        value["guest_experience"] = json!({
            "url": format!(
                "{}/channel-bots/{}#guest-experience",
                state.config.frontend_url.trim_end_matches('/'),
                row.channel_bot_id,
            ),
            "note": "Ask the owner to review Guest experience. Connecting the bot does not apply a guest-data policy."
        });
    }
    // The same app registered as two NyxID bots: its events reach only one.
    if let Some(twin) = status::twin_bot(state, &row).await? {
        value["duplicate_bot"] = json!({"id": twin.id, "label": excerpt(twin.label.trim(), 60)});
        let point = if status::manual_webhook(&row.platform) {
            format!(
                "point the app's event subscription at this bot ({}) and publish a new app version",
                status::webhook_url(state, &row)
            )
        } else {
            "keep only one of them".to_owned()
        };
        value["duplicate_bot_note"] = json!(format!(
            "Another NyxID bot, {} ({}), is registered for the same app, and the app delivers \
            events to only one of them. Either {point}, or link the agent to that bot instead \
            and delete the duplicate.",
            engine::bot_reference(&twin.label, Some(&twin.platform_bot_username), &twin.id),
            twin.id,
        ));
    }
    // Chat-specific routes win over NyxBot's default route: say so now,
    // instead of the owner's messages silently going elsewhere.
    let others = other_routes(state, &row).await?;
    if others > 0 {
        value["other_routes"] = json!(others);
        value["other_routes_note"] = json!(format!(
            "This bot also has {others} chat-specific route(s) to other agents from an earlier \
            setup. Messages from those chats go there, not to {}; if one is the user's own chat \
            with the bot, list them with nyxid__list_channel_routes and, with the user's OK, \
            remove it with nyxid__delete_channel_route.",
            identifier(&agent.name)
        ));
    }
    Ok((value, false))
}

/// Active routes on the channel's bot other than its own: they take the
/// chats they name before NyxBot's default route sees them.
async fn other_routes(state: &AppState, row: &NyxbotChannel) -> AppResult<u64> {
    let mut filter = doc! {"user_id": bot_owner(row), "channel_bot_id": &row.channel_bot_id,
    "is_active": true};
    if let Some(route_id) = row.route_id.as_deref() {
        filter.insert("_id", doc! {"$ne": route_id});
    }
    Ok(state
        .db
        .collection::<bson::Document>(crate::models::channel_conversation::COLLECTION_NAME)
        .count_documents(filter)
        .await?)
}

/// A pending setup link stays usable this long.
const SETUP_WATCH_TTL_MINUTES: i64 = 120;
/// A connect link can finish this long after it expires (OAuth finalization).
const CONNECT_WATCH_GRACE_MINUTES: i64 = 30;

/// The onboarding page for a platform the owner can register now. Telegram
/// prefers creation inside Telegram (`telegram-new`) when an administrator has
/// configured it, else the bot-token form.
async fn setup_platform(
    state: &AppState,
    actor: &str,
    requested: &str,
) -> AppResult<(String, String)> {
    crate::services::channel_adapters::meta_managed::require_enrollment(
        &state.db,
        actor,
        &requested.trim().to_ascii_lowercase(),
    )
    .await?;
    let entries = crate::services::channel_platform_catalog_service::list(
        &state.db,
        &state.token_exchange_cache,
    )
    .await?;
    let available =
        |entry: &crate::services::channel_platform_catalog_service::PlatformCatalogEntry| {
            entry.registration.enabled
                && entry
                    .platform_credentials
                    .as_ref()
                    .is_none_or(|(_, configured)| *configured)
        };
    let requested = requested.trim().to_ascii_lowercase();
    let candidates: Vec<&str> = match requested.as_str() {
        "telegram" => vec!["telegram-new", "telegram"],
        other => vec![other],
    };
    for candidate in candidates {
        if let Some(entry) = entries
            .iter()
            .find(|entry| entry.platform == candidate && available(entry))
        {
            return Ok((entry.platform.clone(), entry.display_name.clone()));
        }
    }
    let names: Vec<&str> = entries
        .iter()
        .filter(|entry| available(entry))
        .map(|entry| canonical_platform(&entry.platform))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    Err(AppError::ValidationError(format!(
        "That channel is not available. Available: {}",
        names.join(", ")
    )))
}

/// Start creating a channel bot: the owner opens NyxID's onboarding page (bot
/// secrets never pass through chat), and the new bot is linked to `agent`
/// automatically once it exists.
pub(crate) async fn setup_link_tool(
    state: &AppState,
    owner: &str,
    source_conversation_id: &str,
    platform: &str,
    label: Option<&str>,
    agent: &crate::models::assistant_agent::AssistantAgent,
    provenance: crate::services::nyxbot_watch_service::ReportProvenance,
) -> AppResult<(Value, bool)> {
    if agent.user_id != owner {
        return Err(AppError::organization_agent_channel_unsupported());
    }
    if agent.destroyed_at.is_some() {
        return Err(AppError::Conflict("That agent was destroyed".into()));
    }
    let (platform, display_name) = setup_platform(state, owner, platform).await?;
    let label = label
        .map(|label| setup_label(label.trim()))
        .filter(|label| !label.is_empty());
    let callback_url = engine::setup_return_target(&state.db, owner, source_conversation_id)
        .await?
        .map(|conversation| {
            crate::services::assistant_links::AssistantPage::Conversation {
                conversation: &conversation,
            }
            .url(&state.config.frontend_url)
        });
    // Hosted requests bind both the receiving owner and the browser actor.
    // The caller's personal authority must not depend on whichever account
    // happens to be signed into the browser opening this link.
    let created = crate::services::channel_connect_link_service::create(
        &state.db,
        &state.encryption_keys,
        crate::services::channel_connect_link_service::CreateInput {
            owner: owner.into(),
            actor: owner.into(),
            platform: platform.clone(),
            label: label.clone().unwrap_or_else(|| setup_label(&agent.name)),
            requested_by: Some("Your NyxBot".into()),
            app_id: None,
            callback_url,
            webhook_url: None,
            expires_in: Some(SETUP_WATCH_TTL_MINUTES * 60),
        },
    )
    .await?;
    let url = zeroize::Zeroizing::new(format!(
        "{}/connect/bot/{}",
        state.config.frontend_url.trim_end_matches('/'),
        created.token.as_str()
    ));
    let now = Utc::now();
    let family = canonical_platform(&platform).to_owned();
    let mut set = provenance.fields();
    set.insert("source_turn_id", provenance.source_turn_id.clone());
    set.insert("agent_id", agent.id.clone());
    set.insert("conversation_id", source_conversation_id);
    set.insert("connect_link_id", &created.link.id);
    set.insert("source_connect_link_id", &created.link.id);
    set.insert("created_at", bson::DateTime::from_chrono(now));
    set.insert(
        "expires_at",
        bson::DateTime::from_chrono(
            created.link.expires_at + ChronoDuration::minutes(CONNECT_WATCH_GRACE_MINUTES),
        ),
    );
    crate::services::nyxbot_watch_service::upsert(
        &state.db,
        owner,
        provenance.invocation_id.as_deref(),
        doc! {"user_id":owner,"kind":"channel_bot","platform":&family,"status":"pending"},
        doc! {"$set":set,"$setOnInsert":{"_id":Uuid::new_v4().to_string()}},
    )
    .await?;
    let steps = if platform == "telegram-new" {
        "Open the link, check the bot name, and press Continue in Telegram. Telegram creates \
        the bot; no token to copy."
    } else if platform == "telegram" {
        "Create a bot with @BotFather in Telegram, then open the link and paste its token there \
        (never in this chat)."
    } else {
        "Open the link and follow the steps on that page. Enter any keys or secrets there, \
        never in this chat."
    };
    Ok((
        json!({
            "url": url.as_str(),
            "platform": display_name,
            "steps": steps,
            "links_to": agent.name,
            "expires_in_minutes": (created.link.expires_at - created.link.created_at).num_minutes(),
            "expires_at": created.link.expires_at,
            "note": "Give the user this link and end your turn. Do not ask them to reply when \
                done: once the bot exists NyxID links it and wakes you with the \
                owner-verification step to pass on. Keep unanswered onboarding questions pending; creating or linking a bot does not answer them or authorize opening to customers. A new bot stays owner-only.",
        }),
        false,
    ))
}

fn setup_label(label: &str) -> String {
    let mut end = label.len().min(128);
    while !label.is_char_boundary(end) {
        end -= 1;
    }
    label[..end].chars().take(60).collect()
}

/// Watch a hosted connect link a chat minted, so the chat resumes by itself
/// when the user finishes (or declines) instead of waiting for "connected".
pub(crate) async fn watch_connect_link(
    db: &mongodb::Database,
    owner: &str,
    conversation_id: &str,
    connect_link_id: &str,
    provenance: crate::services::nyxbot_watch_service::ReportProvenance,
) -> AppResult<()> {
    let link = db
        .collection::<crate::models::connect_link::ConnectLink>(
            crate::models::connect_link::COLLECTION_NAME,
        )
        .find_one(doc! {"_id": connect_link_id, "user_id": owner})
        .await?
        .ok_or_else(|| AppError::NotFound("Connect link not found".into()))?;
    let now = Utc::now();
    let invocation_id = provenance.invocation_id.clone();
    let watch = NyxbotWatch {
        wake_claim: None,
        source_connect_link_id: None,
        source_turn_id: None,
        invocation_id: provenance.invocation_id.clone(),
        trigger_prefill: None,
        trigger_id: None,
        id: Uuid::new_v4().to_string(),
        user_id: owner.into(),
        kind: "connect_link".into(),
        conversation_id: conversation_id.into(),
        status: "pending".into(),
        platform: None,
        agent_id: None,
        channel_bot_id: None,
        connect_link_id: Some(connect_link_id.into()),
        last_error: None,
        report_to: provenance.report_to,
        report_provenance: provenance.version,
        checked_at: None,
        created_at: now,
        expires_at: link.expires_at.max(now) + ChronoDuration::minutes(CONNECT_WATCH_GRACE_MINUTES),
    };
    crate::services::nyxbot_watch_service::upsert(db,owner,invocation_id.as_deref(),
        doc!{"_id":&watch.id,"user_id":owner},
        doc!{"$setOnInsert":bson::to_document(&watch).map_err(|_|AppError::Internal("Invalid watch".into()))?},
    ).await?;
    Ok(())
}

fn watch_snapshot(watch: &NyxbotWatch) -> bson::Document {
    crate::services::assistant_wake_service::watch::snapshot(watch)
}

async fn claim(
    state: &AppState,
    watch: &NyxbotWatch,
    extra: bson::Document,
) -> AppResult<Option<NyxbotWatch>> {
    if watch.invocation_id.is_none()
        && crate::services::assistant_wake_service::enabled(&state.db).await?
    {
        return crate::services::assistant_wake_service::watch::claim(&state.db, watch, extra)
            .await;
    }
    let mut set = doc! {"status":"claimed"};
    set.extend(extra);
    let mut filter = watch_snapshot(watch);
    filter.insert("status", "pending");
    Ok(state
        .db
        .collection::<NyxbotWatch>(WATCHES)
        .find_one_and_update(filter, doc! {"$set":set,"$unset":{"wake_claim":""}})
        .return_document(mongodb::options::ReturnDocument::After)
        .await?)
}

async fn settle(state: &AppState, watch: &NyxbotWatch, error: Option<&'static str>) {
    let mut filter = watch_snapshot(watch);
    filter.insert("status", watch.status.clone());
    if let Some(claim) = &watch.wake_claim {
        filter.insert("wake_claim.id", claim.id.clone());
    }
    let _ = state
        .db
        .collection::<NyxbotWatch>(WATCHES)
        .update_one(
            filter,
            doc! {"$set": {"status": if error.is_some() { "failed" } else { "done" },
            "last_error": error}},
        )
        .await;
}

async fn settle_and_wake(
    state: &AppState,
    watch: &NyxbotWatch,
    kind: &str,
    text: String,
    error: Option<&'static str>,
    notice: Option<Box<crate::models::assistant_conversation::ChannelBotNotice>>,
) -> AppResult<()> {
    let mut event = crate::services::nyxbot_watch_service::watch_event(watch, kind, text);
    event.channel_bot = notice;
    if watch.invocation_id.is_some() {
        if crate::services::machine_service::settle_watch_event(&state.db, watch, event, error)
            .await?
        {
            Box::pin(super::assistant_team::wake(
                state,
                &watch.user_id,
                &watch.conversation_id,
            ))
            .await;
        }
    } else if watch.wake_claim.is_some() {
        if crate::services::assistant_wake_service::watch::settle(
            &state.db,
            watch,
            kind,
            error,
            Some(&state.config.base_url),
        )
        .await?
        {
            #[cfg(test)]
            crate::services::durable_wake_tests::after("watch_settled").await;
            Box::pin(super::assistant_team::wake(
                state,
                &watch.user_id,
                &watch.conversation_id,
            ))
            .await;
        }
    } else {
        settle(state, watch, error).await;
        #[cfg(test)]
        crate::services::durable_wake_tests::after("watch_settled").await;
        // A notification can start a complete assistant turn. Box its future
        // so watch dispatch does not keep that turn's storage on its poll stack.
        Box::pin(super::assistant_team::notify(
            state,
            &watch.user_id,
            &watch.conversation_id,
            vec![event],
        ))
        .await;
    }
    Ok(())
}

#[path = "nyxbot_watch_page.rs"]
mod watch_page;

/// Resolve pending watches: link bots created from setup links, and report
/// finished connect links, waking the thread that is waiting.
pub(crate) async fn process_watches(state: &AppState) -> AppResult<()> {
    let page: Vec<bson::Document> = state
        .db
        .collection(WATCHES)
        .find(doc! {"status": "pending", "expires_at": {"$gt": bson::DateTime::now()}})
        .sort(doc! {"checked_at": 1, "created_at": 1})
        .limit(100)
        .await?
        .try_collect()
        .await?;
    if page.is_empty() {
        return Ok(());
    }
    let ids: Vec<_> = page
        .iter()
        .filter_map(|row| row.get("_id").cloned())
        .collect();
    let watches: Vec<NyxbotWatch> = page
        .into_iter()
        .filter_map(|row| {
            bson::from_document(row)
                .map_err(|_| tracing::warn!("Skipping unreadable watch"))
                .ok()
        })
        .collect();
    let selected = match watch_page::candidates(&state.db, &watches).await {
        Ok(selected) => Some(selected),
        Err(_) => {
            tracing::warn!("Watch page selection failed, checking watches individually");
            None
        }
    };
    state
        .db
        .collection::<NyxbotWatch>(WATCHES)
        .update_many(
            doc! {"_id": {"$in": ids}},
            doc! {"$set": {"checked_at": bson::DateTime::now()}},
        )
        .await?;
    for watch in watches {
        if selected
            .as_ref()
            .is_some_and(|ids| !ids.contains(&watch.id))
        {
            continue;
        }
        let Some(_claim) = state.shutdown.background() else {
            break;
        };
        resolve(state, &watch).await;
    }
    Ok(())
}

fn resolve<'a>(state: &'a AppState, watch: &'a NyxbotWatch) -> futures::future::BoxFuture<'a, ()> {
    // Both sweep and live dispatch share this bounded allocation boundary.
    Box::pin(async move {
        let result = match watch.kind.as_str() {
            "channel_bot" => channel_bot_watch(state, watch).await,
            "connect_link" => connect_link_watch(state, watch).await,
            "machine_update" => machine_update_watch(state, watch).await,
            "machine_setup" => machine_setup_watch(state, watch).await,
            "machine_control" => machine_control_watch(state, watch).await,
            "trigger_created" => trigger_created_watch(state, watch).await,
            _ => Ok(()),
        };
        if let Err(error) = result {
            tracing::debug!(%error, "NyxBot watch deferred");
        }
    })
}

/// React to live changes at once instead of on the next sweep: a watched
/// connect link that finished, or a new (or reactivated) bot for an owner
/// with a pending setup link. The 15-second sweep remains the backstop.
pub fn spawn_live_dispatch(state: AppState) {
    use crate::services::assistant_live::LiveEvent;
    let mut events = state.assistant_live.subscribe();
    let shutdown = state.shutdown.clone();
    shutdown.spawn_recurring(DbJob::WatchEvents, async move {
        loop {
            let received = tokio::select! {
                () = state.shutdown.intake_stopped() => break,
                result = events.recv() => result,
            };
            let Some(_work) = state.shutdown.background() else {
                break;
            };
            let event = match received {
                Ok(event) => event,
                Err(broadcast::error::RecvError::Lagged(_)) => LiveEvent::Resync,
                Err(broadcast::error::RecvError::Closed) => break,
            };
            if let LiveEvent::Machine { ref id, .. } = event {
                let state = state.clone();
                let id = id.clone();
                state.shutdown.clone().spawn(async move {
                    if let Ok(Some(node)) =
                        crate::services::node_service::get_node_by_id(&state.db, &id).await
                    {
                        let _ = crate::services::machine_update_service::observe(
                            &state.db, &node, None,
                        )
                        .await;
                    }
                });
            }
            let filter = match event {
                LiveEvent::MachineUpdate { id, user_id } => {
                    doc! {"kind":"machine_update","connect_link_id":id,"user_id":user_id}
                }
                LiveEvent::MachineDesktop { id, user_id } => {
                    doc! {"kind":"machine_control","connect_link_id":id,"user_id":user_id}
                }
                LiveEvent::Machine { id, .. } | LiveEvent::MachineSetup { id, .. } => {
                    doc! {"kind":"machine_setup","connect_link_id":id}
                }
                LiveEvent::ConnectLink {
                    id,
                    user_id,
                    status,
                } if status != "pending" => {
                    doc! {"user_id": user_id, "kind": "connect_link", "connect_link_id": id}
                }
                LiveEvent::ChannelBotConnection { id, user_id } => {
                    doc! {"user_id":user_id,"kind":"channel_bot","connect_link_id":id}
                }
                LiveEvent::ChannelBot {
                    user_id,
                    active: true,
                    ..
                } => doc! {"user_id": user_id, "kind": "channel_bot"},
                LiveEvent::TriggerCreated { user_id, watch_id } => {
                    doc! {"_id":watch_id,"user_id":user_id,"kind":"trigger_created"}
                }
                LiveEvent::Resync => {
                    let state = state.clone();
                    state.shutdown.clone().spawn(async move {
                        if let Err(error) = process_watches(&state).await {
                            tracing::debug!(%error, "NyxBot watch resync deferred");
                        }
                    });
                    continue;
                }
                _ => continue,
            };
            // Linking may call the gateway: never hold up the next event.
            let state = state.clone();
            state.shutdown.clone().spawn(async move {
                if let Err(error) = resolve_matching(&state, filter).await {
                    tracing::debug!(%error, "NyxBot live watch deferred");
                }
            });
        }
    });
}

/// Resolve the pending watches matching `filter` now. Claims are atomic,
/// so replicas reacting to the same change never act twice.
async fn resolve_matching(state: &AppState, mut filter: bson::Document) -> AppResult<()> {
    filter.insert("status", "pending");
    filter.insert("expires_at", doc! {"$gt": bson::DateTime::now()});
    let watches: Vec<NyxbotWatch> = state
        .db
        .collection::<NyxbotWatch>(WATCHES)
        .find(filter)
        .sort(doc! {"created_at": 1})
        .limit(20)
        .await?
        .try_collect()
        .await?;
    for watch in watches {
        resolve(state, &watch).await;
    }
    Ok(())
}

async fn channel_bot_watch(state: &AppState, watch: &NyxbotWatch) -> AppResult<()> {
    let (Some(platform), Some(agent_id)) = (watch.platform.as_deref(), watch.agent_id.as_deref())
    else {
        return Ok(());
    };
    let owner = watch.user_id.as_str();
    let candidate = if let Some(link_id) = watch.connect_link_id.as_deref() {
        use crate::models::channel_connect_link::{
            COLLECTION_NAME as LINKS, ChannelConnectLink, LinkStatus,
        };
        let Some(link) = state
            .db
            .collection::<ChannelConnectLink>(LINKS)
            .find_one(doc! {"_id":link_id,"user_id":owner,"created_by_user_id":owner})
            .await?
        else {
            return Ok(());
        };
        if canonical_platform(&link.platform) != platform {
            return Ok(());
        }
        crate::services::channel_connect_link_service::reconcile(&state.db, &link).await?;
        let link = crate::services::channel_connect_link_service::get(&state.db, link_id).await?;
        if link.user_id != owner
            || link.created_by_user_id != owner
            || canonical_platform(&link.platform) != platform
        {
            return Ok(());
        }
        if matches!(link.status, LinkStatus::Cancelled | LinkStatus::Expired) {
            if let Some(watch) = claim(state, watch, doc! {}).await? {
                let (code, text) = if link.status == LinkStatus::Cancelled {
                    (
                        "cancelled",
                        "The user declined this bot creation request. No bot was linked by this request.",
                    )
                } else {
                    (
                        "expired",
                        "This bot creation request expired. No bot was linked by this request. Offer a new setup link if the user wants to continue.",
                    )
                };
                settle_and_wake(
                    state,
                    &watch,
                    "channel_bot_setup_finished",
                    text.into(),
                    Some(code),
                    None,
                )
                .await?;
            }
            return Ok(());
        }
        if link.status != LinkStatus::Completed {
            return Ok(());
        }
        let Some(bot_id) = link.bot_id else {
            return Ok(());
        };
        state.db.collection::<ChannelBot>(crate::models::channel_bot::COLLECTION_NAME)
            .find_one(doc! {"_id":bot_id,"user_id":owner,"is_active":true,"platform_profile_id":bson::Bson::Null})
            .await?.filter(|bot| canonical_platform(&bot.platform) == platform)
    } else {
        // Only old watches lack an exact hosted request. Preserve their upgrade behavior.
        let mut candidate = None;
        for bot in channel_bot_service::list_bots(&state.db, owner).await? {
            // Newest first; only bots created after the link was issued.
            if bot.created_at < watch.created_at - ChronoDuration::seconds(5) {
                break;
            }
            if canonical_platform(&bot.platform) == platform
                && active_for_bot(state, owner, &bot.id).await?.is_none()
            {
                candidate = Some(bot);
                break;
            }
        }
        candidate
    };
    let Some(bot) = candidate else {
        return Ok(());
    };
    let Some(watch) = claim(state, watch, doc! {"channel_bot_id": &bot.id}).await? else {
        return Ok(());
    };
    let outcome =
        crate::services::assistant_wake_service::watch::during(&state.db, &watch, async {
            match crate::services::assistant_team_service::agent(&state.db, owner, agent_id).await {
                Ok(agent) => {
                    connect_tool_inner(state, owner, &watch.conversation_id, &bot.id, &agent, false)
                        .await
                        .map(|(value, _)| (agent, value))
                }
                Err(error) => Err(error),
            }
        })
        .await;
    let context = if watch.wake_claim.is_none() {
        crate::services::nyxbot_watch_service::onboarding_context(&state.db, &watch).await?
    } else {
        String::new()
    };
    let reference = engine::bot_reference(&bot.label, Some(&bot.platform_bot_username), &bot.id);
    let notice = engine::channel_bot_notice(
        if outcome.is_ok() {
            "channel_bot_linked"
        } else {
            "channel_bot_link_failed"
        },
        &bot.platform,
        &bot.label,
        Some(&bot.platform_bot_username),
        outcome.as_ref().ok().map(|(agent, _)| agent.name.as_str()),
    );
    let mut text = match &outcome {
        // Created in Telegram through NyxID: the account that created it is
        // already the owner's, so nothing is left to verify.
        Ok((agent, value)) if value["channel_agent"]["owner_linked"] == true => format!(
            "The {} channel bot {} the user just created is now linked to {}. Their \
            account there is already verified. Tell them to open the bot and press Start (or \
            send a message) to check the first reply. A reply has not been verified yet. Only if they chat from a different account, \
            give them this verification step: {}",
            identifier(&bot.platform),
            reference,
            identifier(&agent.name),
            value["link"]
        ),
        Ok((agent, value)) => format!(
            "The {} channel bot {} the user just created is now linked to {}. Give the user \
            its owner-verification step: {}",
            identifier(&bot.platform),
            reference,
            identifier(&agent.name),
            value["link"]
        ),
        Err(error) => format!(
            "The {} channel bot {} was created but could not be linked ({}). {} Try \
            nyxid__connect_channel_bot with bot_id {}.",
            identifier(&bot.platform),
            reference,
            error_code(error),
            gateway_error_guidance(error_code(error)),
            bot.id
        ),
    };
    if let Ok((_, value)) = &outcome
        && let Some(url) = value["guest_experience"]["url"].as_str()
    {
        text.push_str(&format!(
            " Share this Guest experience setting with the owner to finish or resume their access choices: {url}"
        ));
    }
    settle_and_wake(
        state,
        &watch,
        "channel_bot_linked",
        format!("{}\n{context}", text.chars().take(1200).collect::<String>()),
        outcome.as_ref().err().map(error_code),
        Some(notice),
    )
    .await?;
    Ok(())
}

async fn connect_link_watch(state: &AppState, watch: &NyxbotWatch) -> AppResult<()> {
    use crate::models::connect_link::{COLLECTION_NAME as LINKS, ConnectLink, ConnectLinkStatus};
    let Some(link_id) = watch.connect_link_id.as_deref() else {
        return Ok(());
    };
    let Some(link) = state
        .db
        .collection::<ConnectLink>(LINKS)
        .find_one(doc! {"_id": link_id, "user_id": &watch.user_id})
        .await?
    else {
        settle(state, watch, Some("not_found")).await;
        return Ok(());
    };
    let text = match link.status {
        ConnectLinkStatus::Pending => return Ok(()),
        ConnectLinkStatus::Completed => format!(
            "The user finished connecting {} (connect_link_id {link_id}). Continue the task \
            that needed it now; do not ask them to confirm.",
            identifier(&link.service_slug)
        ),
        ConnectLinkStatus::Cancelled => format!(
            "The user declined connecting {} (connect_link_id {link_id}).",
            identifier(&link.service_slug)
        ),
        // An unused link that ran out needs no reply from anyone.
        ConnectLinkStatus::Expired => {
            settle(state, watch, Some("expired")).await;
            return Ok(());
        }
    };
    let Some(watch) = claim(state, watch, doc! {}).await? else {
        return Ok(());
    };
    settle_and_wake(state, &watch, "connection_finished", text, None, None).await?;
    Ok(())
}

/// Human-facing HTTP/tool boundaries retain the stable diagnostic code and add
/// bounded guidance. Internal watch/row paths continue to classify bare codes.
fn present_gateway_error(error: AppError) -> AppError {
    let code = error_code(&error);
    let guidance = gateway_error_guidance(code);
    if guidance.is_empty() {
        error
    } else {
        AppError::ValidationError(format!("{code}: {guidance}"))
    }
}

fn gateway_error_guidance(code: &str) -> &'static str {
    crate::services::assistant_wake_service::text::gateway_error_guidance(code)
}

/// Stable code for an error, never its prose.
fn error_code(error: &AppError) -> &'static str {
    match error {
        AppError::NotFound(_) => "not_found",
        AppError::Conflict(_) => "conflict",
        AppError::ValidationError(code) => match code.as_str() {
            "gateway_rejected_request" => "gateway_rejected_request",
            "gateway_provider_not_registered" => "gateway_provider_not_registered",
            "gateway_configuration_required" => "gateway_configuration_required",
            "gateway_not_authenticated" => "gateway_not_authenticated",
            "gateway_permission_required" => "gateway_permission_required",
            "gateway_unavailable" => "gateway_unavailable",
            _ => "invalid",
        },
        _ => "unavailable",
    }
}

/// Point a connected bot at another agent. Existing chats keep their history
/// with the previous agent; new messages start threads with the new one.
pub async fn link(
    state: &AppState,
    owner: &str,
    channel_id: &str,
    agent: &crate::models::assistant_agent::AssistantAgent,
) -> AppResult<Value> {
    crate::services::nyxbot_channel_setup_service::link(state, owner, channel_id, agent).await
}

pub(crate) async fn list_tool(state: &AppState, owner: &str) -> AppResult<Value> {
    channel_listing(state, owner, true).await
}

pub(super) async fn prepare_guest_model(
    state: &AppState,
    owner: &str,
    agent_id: Option<&str>,
    conversation: Option<&str>,
) -> AppResult<()> {
    crate::services::nyxbot_channel_setup_service::prepare_guest_model(
        state,
        owner,
        agent_id,
        conversation,
    )
    .await
}

fn org_restore_status_text(code: &str) -> &'static str {
    match code {
        "org_access_restoration_waiting_readiness" => {
            "This organization channel is waiting for required safety checks to become available. NyxID will retry automatically; no administrator rights were lost."
        }
        "org_access_restoration_retrying_gateway" => {
            "The channel connection is retrying restoration. The retry schedule can take hours; no administrator rights were lost."
        }
        "org_access_restored" => {
            "This organization channel was restored. Members must verify their chat account again. Guest access is preserved as before."
        }
        _ => {
            "This organization channel is being restored automatically; it normally returns in under a minute. Members must verify their chat account again."
        }
    }
}

async fn channel_listing(state: &AppState, owner: &str, with_readiness: bool) -> AppResult<Value> {
    let mut rows = list(state, owner).await?;
    // Agent details shows one current organization binding per bot. Keep
    // personal listings exactly as list_current returned them; only a manual
    // organization reconnect needs presentation-level predecessor hiding.
    // Completed restoration predecessors also stay hidden after a disconnect.
    let live_org_bots: std::collections::HashSet<_> = rows
        .iter()
        .filter(|row| {
            row.org_specialist.is_some() && matches!(row.status.as_str(), "pending" | "active")
        })
        .map(|row| row.channel_bot_id.clone())
        .collect();
    let mut org_seen = std::collections::HashSet::new();
    rows.retain(|row| {
        row.org_specialist.is_none()
            || (row.org_restore_last_reason.as_deref() != Some("restored")
                && (!live_org_bots.contains(&row.channel_bot_id)
                    || matches!(row.status.as_str(), "pending" | "active"))
                && org_seen.insert(row.channel_bot_id.clone()))
    });
    let discord_ids: Vec<_> = rows
        .iter()
        .filter(|r| r.platform == "discord")
        .map(|r| &r.channel_bot_id)
        .collect();
    let discord_bots: Vec<ChannelBot> = if discord_ids.is_empty() {
        Vec::new()
    } else {
        state
            .db
            .collection(crate::models::channel_bot::COLLECTION_NAME)
            .find(doc! {"_id":{"$in":discord_ids}})
            .await?
            .try_collect()
            .await?
    };
    let intake =
        crate::services::channel_bot_health::discord::load(&state.db, &discord_bots).await?;
    let mut open_chats = std::collections::HashSet::new();
    let mut nyxbot_id = None;
    if with_readiness && !rows.is_empty() {
        let ids: Vec<_> = rows.iter().map(|r| &r.id).collect();
        open_chats = state
            .db
            .collection::<bson::Document>(THREADS)
            .distinct(
                "channel_id",
                doc! {"user_id":owner,"channel_id":{"$in":ids},"kind":{"$ne":"private"},
                "$or":[{"members":"everyone"},{"members":null,"owner_seen":true}]},
            )
            .await?
            .into_iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        if rows.iter().any(|r| r.agent_id.is_none()) {
            nyxbot_id = state
                .db
                .collection::<bson::Document>("assistant_agents")
                .find_one(doc! {"user_id":owner,"kind":"nyxbot"})
                .projection(doc! {"_id":1})
                .await?
                .and_then(|r| r.get_str("_id").ok().map(str::to_owned));
        }
    }
    let mut readiness_by_agent = std::collections::HashMap::new();
    let on = thread_follow::enabled(state, owner).await?;
    let rights = crate::services::org_channel_service::management::channel_page_rights(
        &state.db, owner, &rows,
    )
    .await?;
    let mut channel_agents = Vec::with_capacity(rows.len());
    for row in &rows {
        let response = ChannelAgentResponse::from(row);
        let response = if row
            .org_specialist
            .as_ref()
            .is_some_and(|binding| rights.amount_owners.contains(&binding.org_id))
        {
            response.with_org_amounts(row)
        } else {
            response
        };
        let mut value = serde_json::to_value(response)
            .map_err(|error| AppError::Internal(error.to_string()))?;
        if row.org_specialist.is_some() {
            let can_manage = row
                .agent_id
                .as_ref()
                .is_some_and(|id| rights.manageable_agents.contains(id));
            value["can_manage"] = json!(can_manage);
        }
        if let Some(intake) = intake.get(&row.channel_bot_id) {
            value["discord_intake"] = json!(intake);
            let native_delivery_failure = intake.receiving_side == "native_gateway"
                && row.delivery_error.as_deref().is_some_and(|code| {
                    !crate::services::channel_bot_health::discord::is_intake_code(code)
                });
            if let Some(advice) = crate::services::channel_bot_health::discord::advice(intake)
                && !native_delivery_failure
            {
                value["delivery_status"] = json!(if intake.code
                    == Some(crate::services::channel_bot_health::discord::NATIVE_UNCONFIRMED)
                {
                    "unconfirmed"
                } else {
                    "failing"
                });
                value["delivery_error"] = json!(intake.code);
                value["delivery_reason"] = json!(advice.text);
                if row.transport == "direct"
                    && row.gateway_native_activation.as_deref()
                        != Some(crate::services::nyxbot_gateway_source::MESSAGE_CONTENT_REQUIRED)
                {
                    value["gateway_fallback_reason"] = json!(
                        "NyxID relay selected; intake is not confirmed. Check channel health."
                    );
                }
            } else if row
                .delivery_error
                .as_deref()
                .is_some_and(crate::services::channel_bot_health::discord::is_intake_code)
            {
                // Live evidence wins over an old intake-only diagnostic, e.g.
                // after disabling relay or observing the first native event.
                // The sweep repairs storage; a real delivery error is retained.
                value["delivery_status"] = json!("unknown");
                value["delivery_error"] = Value::Null;
                value["delivery_reason"] = Value::Null;
            }
        }
        if with_readiness
            && row.org_specialist.is_none()
            && (row.private_chats.as_deref() == Some("everyone") || open_chats.contains(&row.id))
        {
            let agent = row.agent_id.as_deref().or(nyxbot_id.as_deref());
            if let std::collections::hash_map::Entry::Vacant(slot) = readiness_by_agent.entry(agent)
            {
                let readiness = crate::services::assistant_service_execution::guest_readiness(
                    &state.db,
                    &state.encryption_keys,
                    owner,
                    agent,
                    None,
                )
                .await?;
                slot.insert(readiness);
            }
            value["guest_readiness"] = json!(readiness_by_agent.get(&agent));
        }
        value["follow_readiness"] = json!(if thread_controls::capabilities(state, row, on, true)
            .thread_follow
        {
            "ready"
        } else {
            "unavailable"
        });
        let restoration_status = if row.status == "failed"
            && row.last_error.as_deref() == Some("org_access_lost")
            && releases::has_old_org_restore_proof(&state.db, &row.id).await?
        {
            let code = match row.org_restore_last_reason.as_deref() {
                Some("readiness_unavailable") => "org_access_restoration_waiting_readiness",
                Some(_)
                    if row
                        .org_restore_next_attempt_at
                        .is_some_and(|next| next > Utc::now()) =>
                {
                    "org_access_restoration_retrying_gateway"
                }
                Some(reason) if reason != "readiness_unavailable" && reason != "restored" => {
                    "org_access_restoration_retrying_gateway"
                }
                Some("restored") => "org_access_restored",
                None if row.org_restore_attempts == 0
                    && row
                        .org_restore_next_attempt_at
                        .is_none_or(|next| next <= Utc::now()) =>
                {
                    "org_access_restoration_pending"
                }
                _ => "org_access_restoration_retrying_gateway",
            };
            Some(code)
        } else {
            None
        };
        // While the owner has not verified, say what NyxID saw from the bot
        // (for an org bot, only while they still administer the org).
        match org_access(state, row).await {
            Ok(OrgAccess::Holds) => {
                if let Some(code) = restoration_status {
                    value["last_error"] = json!(code);
                    value["org_restore_guest_enabled"] = json!(
                        row.org_specialist
                            .as_ref()
                            .is_some_and(|binding| binding.guests.enabled)
                    );
                    value["delivery_status"] = json!("failing");
                    value["delivery_error"] = json!(code);
                    value["delivery_failed_at"] = Value::Null;
                    value["delivery_reason"] = json!(org_restore_status_text(code));
                    value["follow_readiness"] = json!("unavailable");
                }
                if let Some(hint) = status::verification_hint(state, row).await? {
                    value["inbound_hint"] = json!(hint);
                }
            }
            Ok(OrgAccess::Lost) => {}
            Ok(OrgAccess::Unavailable) | Err(_) => {
                if let Some(code) = restoration_status {
                    value["last_error"] = json!(code);
                    value["org_restore_guest_enabled"] = json!(
                        row.org_specialist
                            .as_ref()
                            .is_some_and(|binding| binding.guests.enabled)
                    );
                    value["delivery_status"] = json!("failing");
                    value["delivery_error"] = json!(code);
                    value["delivery_failed_at"] = Value::Null;
                    value["delivery_reason"] = json!(org_restore_status_text(code));
                } else {
                    value["delivery_status"] = json!("failing");
                    value["delivery_error"] = json!("org_access_unavailable");
                    value["delivery_failed_at"] = Value::Null;
                    value["delivery_reason"] =
                        json!("This assistant is temporarily unavailable. Please try again later.");
                }
                value["follow_readiness"] = json!("unavailable");
            }
        }
        channel_agents.push(value);
    }
    Ok(json!({"channel_agents": channel_agents}))
}

pub(crate) async fn audit(state: &AppState, owner: &str, event: &str, data: Value) {
    let _ = crate::services::audit_service::log_actor_event(
        state.db.clone(),
        &crate::services::audit_service::AuditActor {
            user_id: owner.into(),
            ip_address: None,
            user_agent: None,
            api_key_id: None,
            api_key_name: None,
        },
        event,
        Some(data),
    )
    .await;
}

// ---------------------------------------------------------------------------
// Human UI endpoints
// ---------------------------------------------------------------------------

pub async fn list_channels(
    State(state): State<AppState>,
    auth: crate::mw::auth::AuthUser,
) -> AppResult<Json<Value>> {
    crate::handlers::login_client_context::require_first_party_human(&auth)?;
    let owner = auth.user_id.to_string();
    engine::require_enabled(&state.db, &owner).await?;
    Ok(Json(channel_listing(&state, &owner, false).await?))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectRequest {
    bot_id: String,
    /// The agent to reach; the owner's NyxBot by default.
    agent_id: Option<String>,
}

async fn requested_agent(
    state: &AppState,
    owner: &str,
    agent_id: Option<&str>,
) -> AppResult<crate::models::assistant_agent::AssistantAgent> {
    match agent_id {
        Some(id) => crate::services::assistant_team_service::agent(&state.db, owner, id).await,
        None => crate::services::assistant_team_service::ensure_nyxbot(&state.db, owner).await,
    }
}

pub async fn connect_channel(
    State(state): State<AppState>,
    auth: crate::mw::auth::AuthUser,
    Json(body): Json<ConnectRequest>,
) -> AppResult<Json<Value>> {
    crate::handlers::login_client_context::require_first_party_human(&auth)?;
    let owner = auth.user_id.to_string();
    engine::require_enabled(&state.db, &owner).await?;
    let agent = requested_agent(&state, &owner, body.agent_id.as_deref()).await?;
    let (row, link) = connect(&state, &owner, None, &body.bot_id, &agent).await?;
    Ok(Json(json!({
        "channel_agent": ChannelAgentResponse::from(&row).with_org_amounts(&row),
        "link": link_json(&row, &link),
    })))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkRequest {
    /// Move the bot to this agent.
    agent_id: Option<String>,
    /// `owner` or `everyone`: who may talk to the agent in private chats.
    private_chats: Option<String>,
    private_chat_posts: Option<bool>,
    listen_only: Option<bool>,
    #[serde(default)]
    apply_to_existing: bool,
}

pub async fn link_channel(
    State(state): State<AppState>,
    auth: crate::mw::auth::AuthUser,
    Path(id): Path<String>,
    Json(body): Json<LinkRequest>,
) -> AppResult<Json<Value>> {
    crate::handlers::login_client_context::require_first_party_human(&auth)?;
    let owner = auth.user_id.to_string();
    engine::require_enabled(&state.db, &owner).await?;
    if body.agent_id.is_none()
        && body.private_chats.is_none()
        && body.private_chat_posts.is_none()
        && body.listen_only.is_none()
    {
        return Err(AppError::ValidationError(
            "Nothing to change: pass agent_id, private_chats or private_chat_posts".into(),
        ));
    }
    let mut result = json!({"channel_agent_id": &id});
    let settings = crate::services::nyxbot_chat_settings_service::AccessSettings {
        private_chats: body.private_chats,
        private_chat_posts: body.private_chat_posts,
        listen_only: body.listen_only,
        apply_to_existing: body.apply_to_existing,
    };
    let has_settings = settings.private_chats.is_some()
        || settings.private_chat_posts.is_some()
        || settings.listen_only.is_some()
        || settings.apply_to_existing;
    let combined = has_settings && body.agent_id.is_some();
    let mut committed_meta_audience = false;
    if combined {
        (result, committed_meta_audience) =
            crate::services::nyxbot_channel_setup_service::update_assignment_access(
                &state,
                &owner,
                &id,
                body.agent_id.as_deref().expect("combined assignment"),
                &settings,
            )
            .await?;
    } else if has_settings {
        result = chats::update_access(&state, &owner, &id, &settings).await?;
    }
    if let Some(agent_id) = body.agent_id.as_deref() {
        if !combined {
            let agent = requested_agent(&state, &owner, Some(agent_id)).await?;
            let linked = link(&state, &owner, &id, &agent).await?;
            if let (Some(result), Some(linked)) = (result.as_object_mut(), linked.as_object()) {
                result.extend(linked.clone());
            }
        }
        // A combined relink/audience PATCH must describe the final target, not
        // the agent loaded before linking. Diagnostics cannot undo a saved change.
        if settings.private_chats.as_deref() == Some("everyone") && !committed_meta_audience {
            match chats::audience_readiness(&state, &owner, &id).await {
                Ok(facts) => {
                    result["guest_readiness"] = json!(&facts.guest_readiness);
                    result["audience_readiness"] = json!(facts);
                }
                Err(_) => {
                    result["guest_readiness"] = json!({"status":"not_ready","reason":"readiness_unavailable",
                        "fix":"Access and agent were saved. Refresh customer model readiness before relying on replies."});
                    result["audience_readiness"] = json!({"guest_readiness":result["guest_readiness"],"configuration":null,
                        "note":crate::services::assistant_service_execution::readiness::AUDIENCE_READINESS_NOTE});
                }
            }
        }
    }
    Ok(Json(result))
}

pub async fn disconnect_channel(
    State(state): State<AppState>,
    auth: crate::mw::auth::AuthUser,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    crate::handlers::login_client_context::require_first_party_human(&auth)?;
    let owner = auth.user_id.to_string();
    engine::require_enabled(&state.db, &owner).await?;
    Ok(Json(disconnect(&state, &owner, &id).await?))
}

// ---------------------------------------------------------------------------
// Shared channel turn
// ---------------------------------------------------------------------------

/// What an inbound channel message resolved to.
enum Inbound {
    /// The owner: a turn with the linked agent is running.
    Turn(InboundTurn),
    /// A reply without a turn (link confirmation, refusal, busy notice).
    Reply(InboundReply),
    /// Accepted work; its acknowledgement must not clear the original target.
    Queued,
    /// A bounded reason for intentional silence; retained in owner diagnostics.
    Silent(&'static str),
    /// Retry later: this chat's turn is still running or the pool is full.
    Busy,
}

struct InboundTurn {
    receiver: broadcast::Receiver<Value>,
    hosted_reply: Option<late_delivery::HostedReply>,
}

impl InboundTurn {
    fn new(
        conversation: &crate::models::assistant_conversation::AssistantConversation,
        receiver: broadcast::Receiver<Value>,
    ) -> Self {
        Self {
            receiver,
            hosted_reply: late_delivery::HostedReply::new(
                &conversation.id,
                conversation
                    .active_turn
                    .as_ref()
                    .map(|turn| turn.turn_id.as_str()),
            ),
        }
    }
}

struct InboundReply {
    text: String,
    kind: Option<NoticeKind>,
    followed: Option<Box<response_read::SelectedThread>>,
}

impl InboundReply {
    fn fixed(kind: NoticeKind, text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            kind: Some(kind),
            followed: None,
        }
    }
}

impl<T: Into<String>> From<T> for InboundReply {
    fn from(text: T) -> Self {
        Self {
            text: text.into(),
            kind: None,
            followed: None,
        }
    }
}

impl std::ops::Deref for InboundReply {
    type Target = str;

    fn deref(&self) -> &str {
        &self.text
    }
}

#[cfg(test)]
impl std::fmt::Display for InboundReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

#[derive(Clone)]
struct Sender<'a> {
    source_message: Option<crate::models::assistant_conversation::ChannelSourceMessage>,
    truncated_original_bytes: Option<usize>,
    guest_facts: crate::services::channel_guest_access::transport::TransportFacts<'a>,
    guest_mode: Option<crate::services::channel_guest_access::HostedAdmission>,
    native_discord_activity: Option<&'a Value>,
    /// Provider classification before any normalization used by legacy chat.
    /// Only the new execution-source proof uses this distinction.
    original_kind: Option<crate::models::channel_thread::ThreadSenderKind>,
    original_message: bool,
    media: Vec<crate::services::channel_platform::InboundAttachment>,
    kind: crate::models::channel_thread::ThreadSenderKind,
    owner_eligible: bool,
    id: &'a str,
    display_name: Option<&'a str>,
}

impl Sender<'_> {
    fn execution_kind(&self) -> crate::models::channel_thread::ThreadSenderKind {
        self.original_kind.unwrap_or(self.kind)
    }
}

const PRIVATE_REFUSAL: &str = "This bot answers only its owner. If this is your bot, ask NyxBot \
    in NyxID for a link and open it here.";

async fn listen(
    state: &AppState,
    row: &NyxbotChannel,
    chat: &NyxbotThread,
    sender: &Sender<'_>,
    text: &str,
    event: &str,
    attachments: &Value,
) -> AppResult<Inbound> {
    let guest = !(sender.owner_eligible
        && sender.kind == crate::models::channel_thread::ThreadSenderKind::Human
        && row.owner_sender_ids.iter().any(|id| id == sender.id));
    let fallback = chats::unnamed_sender(&row.platform, sender.id);
    let mut line = chats::attributed(Some(sender.display_name.unwrap_or(&fallback)), text, guest);
    line.push_str(&crate::services::channel_listening::attachment_note(
        attachments,
    ));
    let (thread, _) = thread_conversation(state, row, &chat.partition).await?;
    Box::pin(crate::services::channel_listening::append(
        &state.db, row, &thread, event, guest, &line,
    ))
    .await?;
    Ok(Inbound::Silent("listen_only"))
}

/// Decide what an inbound chat message leads to: the owner verifying their
/// account, a turn (as the owner or a guest), a short reply, or nothing.
/// `addressed`: whether the message mentions or replies to the bot, `None`
/// when the platform cannot tell (then only the owner is answered).
#[allow(clippy::too_many_arguments)]
async fn inbound_message(
    state: &AppState,
    row: &NyxbotChannel,
    chat: &NyxbotThread,
    sender: &Sender<'_>,
    text: &str,
    addressed: Option<bool>,
    event_key: &str,
) -> AppResult<Inbound> {
    crate::services::platform_bot_authority::require_personal_routes(
        &state.db,
        &row.channel_bot_id,
    )
    .await?;
    if crate::services::channel_listening::enabled(row, chat) {
        return Box::pin(listen(
            state,
            row,
            chat,
            sender,
            text,
            event_key,
            &Value::Null,
        ))
        .await;
    }
    if row.org_specialist.is_some() {
        return Box::pin(org_channels::inbound(
            state, row, chat, sender, text, addressed, event_key,
        ))
        .await;
    }
    use crate::models::channel_thread::ThreadSenderKind;
    let private = chat.kind.as_deref() == Some("private");
    let is_bot = sender.kind == ThreadSenderKind::Bot;
    if sender.kind == ThreadSenderKind::Unknown {
        return Ok(Inbound::Silent("refused_sender"));
    }
    let mut current_chat = chat.clone();
    let guest = if is_bot {
        // A bot's native ID or link-code text never proves a human owner.
        if !chats::bot_guest_allowed(chat, addressed) {
            return Ok(Inbound::Silent("refused_bot_policy"));
        }
        true
    } else if !sender.owner_eligible {
        // Authenticated channel posts have no user identity. Keep their
        // legacy guest path while excluding owner linking/presence and the
        // human group-hop reset.
        match chats::admission(row, chat, sender.id, addressed) {
            // A channel-post actor is never an owner, even if its synthetic
            // provider ID happens to match an owner sender record.
            chats::Admission::Guest => true,
            chats::Admission::Refuse
            | chats::Admission::Silent
            | chats::Admission::Waiting
            | chats::Admission::Owner => return Ok(Inbound::Silent("refused_members")),
        }
    } else {
        let linked = if crate::services::channel_adapters::meta::is_meta(&row.platform) {
            let grant = crate::services::channel_meta_service::scopes::event_reference(
                &state.db, event_key,
            )
            .await?
            .ok_or_else(crate::services::channel_meta_service::grants::incomplete)?;
            link_owner_with_grant(state, row, sender, text, private, Some(&grant)).await?
        } else {
            link_owner(state, row, sender, text, private).await?
        };
        if let Some(linked) = linked {
            // Linking changes the persisted sender set after record_chat used
            // the pre-link snapshot. Project only the identity actually saved.
            let current = load_channel(state, &row.user_id, &row.id).await?;
            chats::note_owner_presence(state, &current, chat, sender.id).await?;
            return Ok(linked);
        }
        current_chat = chats::note_owner_presence(state, row, chat, sender.id).await?;
        match chats::admission(row, &current_chat, sender.id, addressed) {
            chats::Admission::Owner => false,
            chats::Admission::Guest => true,
            chats::Admission::Refuse => {
                x_diagnostics::for_channel(&state.db, row, XOutcome::PolicyRefused).await;
                return Ok(Inbound::Reply(PRIVATE_REFUSAL.into()));
            }
            chats::Admission::Silent => {
                return Ok(Inbound::Silent(
                    if addressed == Some(false) && chat.reply_mode.as_deref() != Some("all") {
                        "not_addressed"
                    } else {
                        "refused_members"
                    },
                ));
            }
            chats::Admission::Waiting => {
                return Ok(match chats::waiting_hint(state, &current_chat).await? {
                    Some(hint) => Inbound::Reply(hint.into()),
                    None => Inbound::Silent("refused_owner_absent"),
                });
            }
        }
    };
    let chat = &current_chat;
    if !crate::services::channel_bot_turn_service::admit_with_owner_reset(
        &state.db,
        row,
        chat,
        sender.kind,
        sender.owner_eligible,
        event_key,
    )
    .await?
    {
        return Ok(Inbound::Silent("refused_bot_budget"));
    }
    let addressed = chat.kind.as_deref() == Some("private") || addressed == Some(true);
    // Channel admission nests several large futures before claiming the turn.
    // Keep them off the polling stack for both gateway and direct-relay calls.
    let result = Box::pin(start_chat_turn(
        state,
        row,
        chat,
        sender,
        ChatTurnInput {
            text,
            guest,
            addressed,
            binding: None,
            event_key,
        },
    ))
    .await?;
    Ok(if is_bot && matches!(result, Inbound::Busy) {
        Inbound::Silent("refused_busy")
    } else {
        result
    })
}

/// Link the owner's chat-app account: a sender presenting the owner's
/// one-time code, or, in a private chat, the Telegram account that created
/// the bot through NyxID for the owner (no code needed). A verified owner's
/// bare `/start` in a private chat is greeted instead of starting a turn.
async fn link_owner(
    state: &AppState,
    row: &NyxbotChannel,
    sender: &Sender<'_>,
    text: &str,
    private: bool,
) -> AppResult<Option<Inbound>> {
    link_owner_with_grant(state, row, sender, text, private, None).await
}

async fn link_owner_with_grant(
    state: &AppState,
    row: &NyxbotChannel,
    sender: &Sender<'_>,
    text: &str,
    private: bool,
    grant: Option<&crate::models::channel_meta::GrantRef>,
) -> AppResult<Option<Inbound>> {
    if row.org_specialist.is_some()
        || sender.kind != crate::models::channel_thread::ThreadSenderKind::Human
    {
        return Ok(None);
    }
    if !sender.owner_eligible || !sender.original_message {
        return Ok(None);
    }
    let known = row.owner_sender_ids.iter().any(|id| id == sender.id);
    if let (Some(hash), Some(expires_at)) =
        (row.link_code_hash.as_deref(), row.link_code_expires_at)
        && expires_at > Utc::now()
        && text.split_whitespace().any(|word| {
            sha256_hex(word.as_bytes())
                .as_bytes()
                .ct_eq(hash.as_bytes())
                .into()
        })
    {
        let filter = doc! {"_id": &row.id, "link_code_hash": hash};
        let update = doc! {"$inc":{"execution_policy_revision":1_i64},"$addToSet": {"owner_sender_ids": sender.id},
        "$unset": {"link_code_hash": "", "link_code_expires_at": ""},
        "$set": {"updated_at": bson::DateTime::now()}};
        let linked = if crate::services::channel_adapters::meta::is_meta(&row.platform) {
            let grant = grant
                .filter(|grant| grant.bot_id == row.channel_bot_id)
                .ok_or_else(crate::services::channel_meta_service::grants::incomplete)?;
            crate::services::channel_meta_service::scopes::update_record(
                &state.db,
                Some(grant),
                true,
                CHANNELS,
                filter,
                update,
            )
            .await?
        } else {
            state
                .db
                .collection::<NyxbotChannel>(CHANNELS)
                .update_one(filter, update)
                .await?
        };
        if linked.matched_count != 1 {
            return Ok(Some(Inbound::Silent("refused_link_consumed")));
        }
        return Ok(Some(owner_linked(state, row, "link_code").await));
    }
    if !known
        && private
        && !sender.id.is_empty()
        && canonical_platform(&row.platform) == "telegram"
        && bot_creator(state, &row.user_id, &row.channel_bot_id)
            .await
            .as_deref()
            == Some(sender.id)
    {
        state
            .db
            .collection::<NyxbotChannel>(CHANNELS)
            .update_one(
                doc! {"_id": &row.id},
                doc! {"$inc":{"execution_policy_revision":1_i64},"$addToSet": {"owner_sender_ids": sender.id},
                "$set": {"updated_at": bson::DateTime::now()}},
            )
            .await?;
        return Ok(Some(owner_linked(state, row, "bot_creator").await));
    }
    if known && private && text.trim() == "/start" {
        return Ok(Some(Inbound::Reply(
            format!(
                "Hi, I'm {}, your NyxID agent. Send me anything to get started.",
                channel_agent_name(state, row).await
            )
            .into(),
        )));
    }
    Ok(None)
}

async fn channel_agent_name(state: &AppState, row: &NyxbotChannel) -> String {
    match row.agent_id.as_deref() {
        Some(agent_id) => {
            crate::services::assistant_team_service::agent(&state.db, &row.user_id, agent_id)
                .await
                .map(|agent| agent.name)
                .unwrap_or_else(|_| "NyxBot".into())
        }
        None => "NyxBot".into(),
    }
}

/// The owner's account was just linked: audit it, tell the chat that set the
/// bot up, and greet them.
async fn owner_linked(state: &AppState, row: &NyxbotChannel, method: &str) -> Inbound {
    audit(
        state,
        &row.user_id,
        "nyxbot_channel_owner_linked",
        json!({
            "channel_agent_id": &row.id, "platform": &row.platform, "method": method,
        }),
    )
    .await;
    let agent_name = channel_agent_name(state, row).await;
    // The chat that set the bot up hears about it without the user coming
    // back to say so.
    if let Some(source) = row.source_conversation_id.clone() {
        let state = state.clone();
        let owner = row.user_id.clone();
        let text = format!(
            "The user verified their {} account on channel bot {}; it now reaches {} there. \
            No confirmation is needed.",
            identifier(&row.platform),
            engine::bot_reference(
                &row.bot_label,
                row.bot_username.as_deref(),
                &row.channel_bot_id
            ),
            identifier(&agent_name)
        );
        let mut event = crate::services::assistant_team_service::bound_event(
            "channel_owner_verified",
            text,
            None,
            None,
        );
        event.channel_bot = Some(engine::channel_bot_notice(
            "channel_owner_verified",
            &row.platform,
            &row.bot_label,
            row.bot_username.as_deref(),
            Some(&agent_name),
        ));
        crate::services::shutdown::process().spawn(async move {
            super::assistant_team::notify(&state, &owner, &source, vec![event]).await;
        });
    }
    Inbound::Reply(
        format!(
            "Linked. I'm {agent_name}, your NyxID agent: I can use your NyxID services and \
        account here. Send me anything to get started."
        )
        .into(),
    )
}

async fn thread_conversation(
    state: &AppState,
    row: &NyxbotChannel,
    partition: &str,
) -> AppResult<(NyxbotThread, String)> {
    let now = bson::DateTime::now();
    let threads = state.db.collection::<NyxbotThread>(THREADS);
    threads
        .update_one(
            doc! {"channel_id": &row.id, "partition": partition},
            doc! {"$setOnInsert": crate::services::nyxbot_chat_settings_service::placeholder(row, now), "$set": {"updated_at": now}},
        )
        .upsert(true)
        .await?;
    let reserved = format!("nyxa-{}", Uuid::new_v4().simple());
    let thread = threads
        .find_one_and_update(
            doc! {"channel_id": &row.id, "partition": partition,
            "conversation_id": bson::Bson::Null},
            doc! {"$set": {"conversation_id": &reserved}},
        )
        .return_document(mongodb::options::ReturnDocument::After)
        .await?;
    let thread = match thread {
        Some(thread) => thread,
        None => threads
            .find_one(doc! {"channel_id": &row.id, "partition": partition})
            .await?
            .ok_or_else(|| AppError::Internal("Channel thread unavailable".into()))?,
    };
    let conversation_id = thread
        .conversation_id
        .clone()
        .ok_or_else(|| AppError::Internal("Channel thread unavailable".into()))?;
    Ok((thread, conversation_id))
}

/// Apply the owner's yes/no to a pending card of this chat thread, audited
/// like a card decision. Returns whether it confirmed.
async fn reply_decision(
    state: &AppState,
    actor: &str,
    conversation_id: &str,
    text: &str,
    grant: Option<&crate::models::channel_meta::GrantRef>,
) -> AppResult<Option<(bool, bool)>> {
    let Some(decided) = crate::services::assistant_platform_reply_decision::decide_owner_reply(
        &state.db,
        actor,
        conversation_id,
        text,
        grant,
    )
    .await?
    else {
        return Ok(None);
    };
    Ok(Some((
        decided.status == "allowed",
        decided.trigger_run_id.is_some(),
    )))
}

/// The platform's name as people write it.
/// The agent's own thread (its home in NyxID) that the owner's private chats
/// continue: one context across the app and every chat app. Returns the
/// thread and whether it exists yet (a new one becomes the agent's home).
async fn owner_thread(
    state: &AppState,
    row: &NyxbotChannel,
    agent_id: &str,
) -> AppResult<(String, bool)> {
    let agent =
        crate::services::assistant_team_service::agent(&state.db, &row.user_id, agent_id).await?;
    if let Some(home) = agent.home_conversation_id.as_deref() {
        match engine::get(&state.db, &row.user_id, home).await {
            Ok(conversation)
                if conversation.group_id.is_none()
                    && conversation.channel.is_none()
                    && conversation.platform_thread.is_none() =>
            {
                return Ok((home.to_owned(), true));
            }
            // A deleted home, or one that is not the agent's own thread (a
            // group's or someone else's chat): the next thread takes its place.
            Ok(_) | Err(AppError::NotFound(_)) => {
                state
                    .db
                    .collection::<bson::Document>(crate::models::assistant_agent::COLLECTION_NAME)
                    .update_one(
                        doc! {"_id": &agent.id, "user_id": &row.user_id,
                        "home_conversation_id": home},
                        doc! {"$set": {"home_conversation_id": bson::Bson::Null}},
                    )
                    .await?;
            }
            Err(error) => return Err(error),
        }
    }
    Ok((format!("nyxa-{}", Uuid::new_v4().simple()), false))
}

async fn capture_hosted_guest_admission(
    state: &AppState,
    row: &NyxbotChannel,
    event_id: &str,
    checked: Option<&crate::services::platform_bot_authority::PersonalRouteCheck>,
    source_unavailable: bool,
) -> AppResult<()> {
    use crate::services::channel_guest_access::{self as guest, HostedAdmission};
    let admission = if source_unavailable {
        HostedAdmission::Unavailable
    } else {
        HostedAdmission::from_selection(match checked {
            Some(checked) => checked.guest_mode(&state.db).await,
            None => guest::select_mode(&state.db, &row.channel_bot_id).await,
        })
    };
    guest::stamp_hosted_admission(&state.db, event_id, &row.id, admission).await
}

async fn gateway_relay_guest_selector_unavailable(
    db: &mongodb::Database,
    row: &NyxbotChannel,
    activity: &Value,
) -> AppResult<bool> {
    let (Some(route), Some(message)) = (row.route_id.as_deref(), activity["event_id"].as_str())
    else {
        return Ok(false);
    };
    let matched = db
        .collection::<bson::Document>(crate::models::channel_message::COLLECTION_NAME)
        .find_one(doc! {
            "_id": message, "direction": "inbound", "channel_bot_id": &row.channel_bot_id,
            "user_id": bot_owner(row), "conversation_id": route,
            "agent_api_key_id": &row.route_api_key_id, "platform": &row.platform,
            "hosted_guest_selector_unavailable": true,
        })
        .projection(doc! {"platform_conversation_id": 1, "sender_platform_id": 1, "thread_id": 1})
        .await?;
    let Some(matched) = matched else {
        return Ok(false);
    };
    let source = &activity["source"];
    if source["type"] != "nyxid_relay"
        || source["route_id"] != route
        || source["platform"].as_str().is_none_or(|platform| {
            canonical_platform(platform) != canonical_platform(&row.platform)
        })
        || matched.get_str("platform_conversation_id").ok()
            != activity["conversation"]["id"].as_str()
        || matched.get_str("sender_platform_id").ok() != activity["actor"]["id"].as_str()
        || matched.get_str("thread_id").ok() != activity["conversation"]["thread_id"].as_str()
    {
        return Err(AppError::Forbidden(
            "Channel source authority changed".into(),
        ));
    }
    Ok(true)
}

async fn hosted_guest_facts<'a>(
    state: &AppState,
    row: &NyxbotChannel,
    chat: &NyxbotThread,
    sender: &Sender<'a>,
    event_key: &str,
) -> AppResult<crate::services::channel_guest_access::transport::TransportFacts<'a>> {
    use crate::models::channel_message::{COLLECTION_NAME as MESSAGES, ChannelMessage};
    use crate::services::channel_guest_access::transport;
    if sender.guest_facts.sender_id.is_some() {
        return Ok(sender.guest_facts);
    }
    if sender.execution_kind() != crate::models::channel_thread::ThreadSenderKind::Human {
        return Ok(transport::TransportFacts::default());
    }
    if let Some(activity) = sender.native_discord_activity {
        return native_discord::private_guest_facts(state, row, activity).await;
    }
    let event = state
        .db
        .collection::<NyxbotEvent>(EVENTS)
        .find_one(doc! {"_id": event_key, "channel_id": &row.id})
        .await?;
    let Some(source_id) = event.and_then(|event| event.relay_message_id) else {
        return Ok(transport::TransportFacts::default());
    };
    let source = state
        .db
        .collection::<ChannelMessage>(MESSAGES)
        .find_one(
            doc! {"_id": source_id, "channel_bot_id": &row.channel_bot_id, "direction": "inbound",
            "guest_transport_audience": {"$in": ["private", "shared"]}},
        )
        .await?;
    let Some((source, address)) = source.as_ref().zip(chat.platform_chat_id.as_deref()) else {
        return Ok(transport::TransportFacts::default());
    };
    let bot = channel_bot_service::get_bot(&state.db, &row.channel_bot_id).await?;
    Ok(transport::stored_facts(
        &bot,
        source,
        address,
        sender.id,
        chat.platform_thread_id.as_deref(),
    ))
}

struct ChatTurnInput<'a> {
    text: &'a str,
    guest: bool,
    addressed: bool,
    binding: Option<crate::models::channel_thread_follow::ThreadTurnBinding>,
    event_key: &'a str,
}

/// Run the chat's agent on a message from the owner or, as a guest, from
/// someone else the chat lets talk to it. The owner's private chats continue
/// the agent's own thread; groups and other people's chats have their own.
async fn start_chat_turn(
    state: &AppState,
    row: &NyxbotChannel,
    chat: &NyxbotThread,
    sender: &Sender<'_>,
    input: ChatTurnInput<'_>,
) -> AppResult<Inbound> {
    let ChatTurnInput {
        text,
        guest,
        addressed,
        binding,
        event_key,
    } = input;
    crate::services::platform_bot_authority::require_personal_routes(
        &state.db,
        &row.channel_bot_id,
    )
    .await?;
    let meta_grant = if crate::services::channel_adapters::meta::is_meta(&row.platform) {
        Some(
            crate::services::channel_meta_service::scopes::event_reference(&state.db, event_key)
                .await?
                .ok_or_else(crate::services::channel_meta_service::grants::incomplete)?,
        )
    } else {
        None
    };
    let (declared, media_event_ids, media_sent_at) = Box::pin(
        crate::services::channel_media_events::for_turn(&state.db, row, event_key),
    )
    .await?;
    let had_media = declared > 0;
    if text.trim().is_empty() && !had_media {
        return Ok(Inbound::Silent("refused_empty_content"));
    }
    let native = row.transport == "gateway" && row.gateway_source.is_some();
    if native && text.trim().is_empty() && had_media {
        return Ok(Inbound::Reply(
            Notice::MediaUnavailable.text(chat.notice_language).into(),
        ));
    }
    let private = chat.kind.as_deref() == Some("private");
    // An organization's bot never carries the owner's personal thread.
    let shared = private && !guest && (row.bot_owner_id.is_none() || row.org_specialist.is_some());
    let agent_id = match binding
        .as_ref()
        .map(|binding| binding.agent_id.clone())
        .or_else(|| chat.agent_id.clone())
        .or_else(|| row.agent_id.clone())
    {
        Some(agent_id) => agent_id,
        None => {
            crate::services::assistant_team_service::ensure_nyxbot(&state.db, &row.user_id)
                .await?
                .id
        }
    };
    let execution = if row.org_specialist.is_some() {
        let (execution, _) = crate::services::org_channel_service::sender(
            &state.db,
            row,
            sender.id,
            sender.owner_eligible
                && sender.kind == crate::models::channel_thread::ThreadSenderKind::Human,
            &agent_id,
        )
        .await?;
        if execution.guest != guest {
            return Err(crate::services::org_channel_service::denied());
        }
        if !crate::services::org_channel_service::guest_rate(&state.db, &execution, &row.id).await?
        {
            return Ok(Inbound::Reply(
                Notice::SlowDown.text(chat.notice_language).into(),
            ));
        }
        Some(execution)
    } else {
        None
    };
    let actor = execution
        .as_ref()
        .map_or(row.user_id.as_str(), |e| e.actor_id.as_str())
        .to_owned();
    let origin = ChannelOrigin {
        org_execution: execution.clone().map(Box::new),
        native_event_id: native.then(|| event_key.to_owned()),
        thread: binding.map(Box::new),
        nyxbot_channel_id: row.id.clone(),
        partition: chat.partition.clone(),
        platform: row.platform.clone(),
    };
    let org_access = if execution.is_some() {
        Some(
            crate::services::org_channel_service::validate(&state.db, &origin, &actor, &agent_id)
                .await?,
        )
    } else {
        None
    };
    use crate::services::channel_guest_access::{self as guest_runtime, GuestAdmission, GuestMode};
    let channel_guest = if guest {
        let admission = match sender.guest_mode {
            Some(admission) => admission,
            None => guest_runtime::hosted_admission(&state.db, event_key, &row.id).await?,
        };
        let Some(mode) = admission.guest_mode() else {
            return Ok(Inbound::Silent("refused_guest_authority_unavailable"));
        };
        let facts = if matches!(mode, GuestMode::AddOn { .. }) {
            hosted_guest_facts(state, row, chat, sender, event_key).await?
        } else {
            Default::default()
        };
        let destination = guest_runtime::transport::destination(
            chat.platform_chat_id.as_deref().unwrap_or(&chat.partition),
            chat.platform_thread_id.as_deref(),
        );
        match guest_runtime::classify_with_meta(
            &state.db,
            mode,
            guest_runtime::VerifiedGuestInput {
                bot_id: &row.channel_bot_id,
                binding_id: &row.id,
                platform: canonical_platform(&row.platform),
                conversation_id: &destination,
                source_event_id: event_key,
                sender_id: facts.sender_id,
                audience: facts.audience,
                shared_room_verified: facts.shared_room_verified,
                meta_grant_id: meta_grant.as_ref().map(|grant| grant.grant_id.as_str()),
            },
            meta_grant.as_ref(),
        )
        .await
        {
            Ok(GuestAdmission::Legacy) => None,
            Ok(GuestAdmission::AddOn(mut turn)) => {
                turn.hosted_assignment = Some(guest_runtime::assignment::capture(
                    row,
                    chat,
                    origin.thread.as_deref(),
                    &agent_id,
                )?);
                Some(*turn)
            }
            Err(AppError::Forbidden(_)) => return Ok(Inbound::Silent("refused_guest_policy")),
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    let (conversation_id, exists) = if let Some(turn) = &channel_guest {
        let id = turn.hosted_conversation_id();
        let exists = state
            .db
            .collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
            .find_one(doc! {"_id": &id, "user_id": &actor})
            .projection(doc! {"_id": 1})
            .await?
            .is_some();
        (id, exists)
    } else if shared {
        let (id, exists) = if let Some(access) = &org_access {
            let home = Box::pin(crate::services::assistant_team_service::home_thread_for(
                &state.db,
                &state.encryption_keys,
                &actor,
                access
                    .channel()
                    .ok_or_else(crate::services::org_channel_service::denied)?
                    .agent(),
            ))
            .await?;
            (home.id, true)
        } else if meta_grant.is_some() {
            let agent =
                crate::services::assistant_team_service::agent(&state.db, &actor, &agent_id)
                    .await?;
            let home = Box::pin(crate::services::assistant_team_service::home_thread_for(
                &state.db,
                &state.encryption_keys,
                &actor,
                &agent,
            ))
            .await?;
            (home.id, true)
        } else {
            owner_thread(state, row, &agent_id).await?
        };
        // The chat now answers into that thread (asynchronous replies and
        // word confirmations find it there).
        let selected = if let Some(grant) = &meta_grant {
            crate::services::channel_meta_service::scopes::bind_thread_conversation(
                &state.db,
                row,
                grant,
                chat,
                Some(&id),
            )
            .await?
        } else {
            state
                .db
                .collection::<NyxbotThread>(THREADS)
                .update_one(
                    doc! {"_id": &chat.id},
                    doc! {"$set": {"conversation_id": &id}},
                )
                .await?;
            id
        };
        (selected, exists)
    } else if execution.is_some() {
        crate::services::org_channel_service::transcript::lane_for_grant(
            &state.db,
            &origin,
            &actor,
            &agent_id,
            meta_grant.as_ref(),
        )
        .await?
    } else {
        let id = if let Some(grant) = &meta_grant {
            crate::services::channel_meta_service::scopes::bind_thread_conversation(
                &state.db, row, grant, chat, None,
            )
            .await?
        } else {
            thread_conversation(state, row, &chat.partition).await?.1
        };
        let exists = engine::get(&state.db, &actor, &id).await.is_ok();
        (id, exists)
    };
    if origin.thread.is_some() {
        let org_follow_lane;
        let follow_conversation = if channel_guest.is_some() && origin.org_execution.is_some() {
            // Follow metadata owns the ordinary org transcript lane. The
            // enrolled guest executes in its separately fenced hosted context.
            org_follow_lane = crate::services::org_channel_service::transcript::lane_for_grant(
                &state.db,
                &origin,
                &actor,
                &agent_id,
                meta_grant.as_ref(),
            )
            .await?
            .0;
            &org_follow_lane
        } else if channel_guest.is_some() {
            chat.conversation_id
                .as_deref()
                .ok_or_else(crate::services::channel_thread_follow_service::not_found)?
        } else {
            &conversation_id
        };
        crate::services::channel_thread_follow_service::validate_delivery(
            &state.db,
            &actor,
            &origin,
            follow_conversation,
        )
        .await?;
    }
    let question_key = if had_media {
        None
    } else {
        engine::question_key(text)
    };
    {
        use crate::services::assistant_workspaces::setup::answer;
        let personal = exists
            && private
            && !guest
            && !had_media
            && sender.original_message
            && sender.owner_eligible
            && sender.truncated_original_bytes.is_none()
            && sender.execution_kind() == crate::models::channel_thread::ThreadSenderKind::Human
            && execution.is_none()
            && row.org_specialist.is_none()
            && row.bot_owner_id.is_none()
            && origin.org_execution.is_none()
            && origin.thread.is_none();
        let explicit = answer::parse(text);
        let mut anchor = None;
        if personal
            && explicit.is_none()
            && answer::enabled(state)
            && let Some(event) = state
                .db
                .collection::<NyxbotEvent>(EVENTS)
                .find_one(doc! {"_id":event_key,"channel_id":&row.id})
                .await?
            && let Some(id) = event.relay_message_id
            && let Some(target) = chats::inbound_reply_to(state, row, &id).await?
        {
            anchor = answer::replied_to(state, &actor, &conversation_id, &origin, &target).await?;
        }
        if let Some((id, reply)) =
            explicit.or_else(|| anchor.as_deref().map(|id| (id, answer::Reply::Typed(text))))
        {
            if !personal || !answer::enabled(state) {
                return Ok(Inbound::Reply(
                    "This workspace answer is unavailable in this chat.".into(),
                ));
            }
            let result = Box::pin(answer::receive(
                state,
                &actor,
                &conversation_id,
                Some(&origin),
                id,
                reply,
            ))
            .await;
            return Ok(Inbound::Reply(answer::outcome(state, result).into()));
        }
    }
    if crate::services::supervisor_write::parse(text).is_some() {
        if !exists
            || !private
            || guest
            || had_media
            || !sender.original_message
            || !sender.owner_eligible
            || sender.execution_kind() != crate::models::channel_thread::ThreadSenderKind::Human
            || execution.is_some()
            || row.org_specialist.is_some()
            || row.bot_owner_id.is_some()
        {
            return Ok(Inbound::Reply(
                "This ledger-write decision is unavailable in this chat.".into(),
            ));
        }
        return Ok(Inbound::Reply(match crate::services::supervisor_write::decide(&state.db, &actor, &origin, sender.id, text).await {
            Ok(Some(true)) => "Write approval saved for the original waiting request. The specialist must read the record before confirming its final value.".into(),
            Ok(Some(false)) => "Write rejected. This decision authorizes no write.".into(),
            _ => "This ledger-write decision is expired, already used, or unavailable. No new write is authorized.".into(),
        }));
    }
    // A chat app cannot show NyxID's confirmation cards: the verified owner
    // answers one in words (see `decide_reply` for which card it decides).
    // Nobody else can.
    let mut answered = None;
    if exists && !guest && !had_media && sender.original_message {
        match reply_decision(state, &actor, &conversation_id, text, meta_grant.as_ref()).await {
            Ok(Some((_, true))) => {
                return Ok(Inbound::Reply(
                    "Decision saved. The automation will continue in its thread.".into(),
                ));
            }
            Ok(decided) => answered = decided.map(|(allowed, _)| allowed),
            Err(error) => tracing::debug!(%error, "Chat confirmation not applied"),
        }
    }
    let original_bytes = sender.truncated_original_bytes.unwrap_or(text.len());
    let attribution_name = sender.display_name.and_then(chats::plain_name);
    let unnamed = (!private && guest && attribution_name.is_none())
        .then(|| chats::unnamed_sender(&row.platform, sender.id));
    let attributed = (!private).then(|| {
        chats::attributed(
            attribution_name.as_deref().or(unnamed.as_deref()),
            text,
            guest,
        )
    });
    let (message, completeness) = crate::services::channel_turn_context::bounded_message(
        attributed.as_deref().unwrap_or(text),
        engine::MAX_MESSAGE_CHARS,
        original_bytes,
        sender.truncated_original_bytes.is_some(),
    );
    let sender_id = (sender.owner_eligible
        || sender.kind != crate::models::channel_thread::ThreadSenderKind::Human
        || sender.id != "custom-event")
        .then(|| {
            crate::services::channel_turn_context::sender_identity(
                &row.platform,
                &row.channel_bot_id,
                sender.id,
            )
        })
        .flatten();
    let mut source_context = crate::models::assistant_conversation::ChannelTurnContext {
        source_message: sender.source_message.clone(),
        source_attachment_ids: Vec::new(),
        meta_grant,
        text_completeness: Some(completeness),
        channel_guest: channel_guest.clone(),
        org_origin: execution.is_some().then(|| Box::new(origin.clone())),
        sender_id,
        source_event_id: event_key.to_owned(),
        channel_id: row.id.clone(),
        channel_bot_id: row.channel_bot_id.clone(),
        conversation_kind: chats::chat_kind(chat.kind.as_deref().unwrap_or("group")).into(),
        followed: origin.thread.is_some(),
        display_name: sender.display_name.and_then(chats::clean_title),
        conversation_label: chat
            .title
            .as_deref()
            .map(crate::services::channel_turn_context::display),
        sender_kind: sender.kind,
        guest,
        original_message: sender.original_message,
    };
    // Required identity and sender guidance are structured turn-local input,
    // independent of the prose note's length budget and editable display data.
    let media_event_ids = if channel_guest.is_some()
        || (had_media
            && guest
            && (execution.is_some()
                || !crate::services::assistant_channel_media::guest::enabled(
                    &state.db,
                    &row.user_id,
                )
                .await?))
    {
        Vec::new()
    } else {
        media_event_ids
    };
    let mut note = String::new();
    if had_media && guest && media_event_ids.is_empty() {
        note.push(' ');
        note.push_str(crate::services::assistant_channel_media::GUEST_NOTE);
    }
    if had_media && !guest && media_event_ids.is_empty() {
        note.push(' ');
        note.push_str(crate::services::assistant_channel_media::FAILED_NOTE);
    }
    if shared {
        note.push_str(if execution.is_some() {
            " This is the requesting organization member's private thread, which they also reach from the NyxID app. Your reply goes back to this chat."
        } else {
            " This is your own thread with the owner, which they also reach from the NyxID app \
            and their other chat apps; your reply goes back to this chat."
        });
    } else if !private {
        note.push_str(
            " Everyone in the chat sees your reply. Messages there start with their sender's \
            name.",
        );
    }
    if let Some(allow) = answered {
        note.push_str(if execution.is_some() && allow {
            " With this message the verified organization member confirmed their pending action; retry it with its acknowledgement_id."
        } else if execution.is_some() {
            " With this message the verified organization member declined their pending action; do not retry it."
        } else if allow {
            " With this message the owner confirmed the pending action; retry it with its \
            acknowledgement_id."
        } else {
            " With this message the owner declined the pending action; do not retry it."
        });
        if allow {
            note.push(' ');
            note.push_str(
                crate::services::assistant_acknowledgement_service::allowed_card_continuation(),
            );
        }
    }
    let title = if shared {
        None
    } else if crate::services::channel_thread_follow_service::is_child(chat) {
        Some(format!(
            "Thread · {}",
            chat.created_at.format("%Y-%m-%d %H:%M UTC")
        ))
    } else if private {
        Some(chats::private_title(row, sender.id, sender.display_name))
    } else {
        // A new group thread is named after the group when the platform can
        // say (bounded; best effort).
        let looked_up = match chat.title.clone() {
            Some(title) => Some(title),
            None if !exists => chats::look_up_title(state, row, chat).await,
            None => None,
        };
        Some(looked_up.unwrap_or_else(|| {
            format!(
                "{} group",
                crate::services::channel_platform::platform_name(&row.platform)
            )
        }))
    };
    late_delivery::prepare(
        state,
        event_key,
        row,
        &origin,
        sender,
        guest,
        addressed,
        chat.notice_language,
    )
    .await?;
    let telegram_input = if !guest
        && canonical_platform(&row.platform) == "telegram"
        && !sender.media.is_empty()
    {
        match channel_bot_service::get_bot(&state.db, &row.channel_bot_id).await {
            Ok(bot) => {
                crate::services::telegram_input::prepare_uploads(state, &bot, &actor, &sender.media)
                    .await
            }
            Err(_) => crate::services::telegram_input::PreparedInput::failed(sender.media.len(), 2),
        }
    } else {
        Default::default()
    };
    if !telegram_input.note.is_empty() {
        note.push(' ');
        note.push_str(&telegram_input.note);
    }
    source_context.source_attachment_ids = telegram_input
        .uploads
        .iter()
        .take(10)
        .map(|upload| upload.id().to_owned())
        .collect();
    let start = TurnStart {
        guild: None,
        title_language: None,
        automation_work: None,
        automation_parent: None,
        execution_enrollment: crate::services::execution_permission_channel::verified_owner(
            row,
            sender.execution_kind(),
            sender.owner_eligible,
            sender.original_message,
            guest,
        )
            && crate::services::execution_permission_enrollment::snapshot::channel_candidate(
                &state.db, &actor,
            ),
        supervisor_parent: None,
        execution_parent: None,
        channel_context: Some(source_context.clone()),
        capacity: None,
        owner_instruction_source: (!guest && private)
            .then_some(engine::OwnerInstructionSource::VerifiedPrivateChannel),
        media_event_ids: media_event_ids.clone(),
        channel_uploads: telegram_input.uploads,
        invocation_id: None,
        acknowledgement_id: None,
        retry_of: None,
        channel_event_id: Some(event_key.to_owned()),
        org_access,
        attachment_ids: Vec::new(),
        group_request_id: None,
        group_attachments: Vec::new(),
        trigger: None,
        conversation_id: exists.then(|| conversation_id.clone()),
        new_id: (!exists).then(|| conversation_id.clone()),
        text: message,
        model: None,
        origin: TurnOrigin::Channel,
        // The owner's own thread is not a channel thread: it only remembers
        // which chat to answer asynchronously.
        channel: (!shared).then(|| origin.clone()),
        title,
        note: Some(note),
        agent_id: Some(agent_id),
        report_to: None,
        group_id: None,
        guest,
        question_key: question_key.clone(),
        // Both relay and provider ingress retain the original channel text:
        // owner /service selection must precede the shared-chat attribution.
        question: Some(excerpt(text, engine::QUESTION_EXCERPT_CHARS)),
        reply_channel: shared.then(|| origin.clone()),
    };
    if let Some(outcome) = Box::pin(guest_setup_queue::wait(state, row, &start)).await? {
        return Ok(outcome);
    }
    match Box::pin(start_server_turn(
        state,
        &actor,
        start,
        if channel_guest.is_some() {
            Pool::ChannelGuest { owner: &actor }
        } else {
            Pool::Channel { owner: &actor }
        },
    ))
    .await
    {
        Ok(Started::Turn {
            conversation,
            receiver,
        }) => Ok(Inbound::Turn(InboundTurn::new(&conversation, receiver))),
        Ok(Started::Busy | Started::PoolFull) => {
            if let Some(binding) = origin.thread.as_deref() {
                crate::services::channel_thread_follow_service::note_busy(
                    &state.db,
                    binding,
                    true,
                    guest || !exists,
                )
                .await;
            }

            if sender.kind == crate::models::channel_thread::ThreadSenderKind::Bot {
                return Ok(Inbound::Silent("refused_policy"));
            }
            // The same question is never worked on twice: a repeat waits for
            // the answer in progress (sent to this chat too) or already queued.
            if guest
                && channel_guest.is_none()
                && exists
                && origin.thread.is_none()
                && let Some(key) = question_key.as_deref()
                && let Some(reply) = repeated_question(
                    state,
                    row,
                    &conversation_id,
                    key,
                    &origin,
                    chat.notice_language,
                )
                .await?
            {
                return Ok(Inbound::Reply(reply.into()));
            }
            // Someone other than the owner is asked to try again (only when
            // they spoke to the bot): their messages never queue up as the
            // owner's work or use the owner's wake-ups.
            if guest {
                return Ok(if addressed {
                    Inbound::Reply(InboundReply::fixed(
                        NoticeKind::GuestBusy,
                        Notice::GuestBusy.text(chat.notice_language),
                    ))
                } else {
                    Inbound::Silent("refused_busy")
                });
            }
            if !exists {
                return Ok(Inbound::Busy);
            }
            // The chat is busy (or the owner's channel pool is full): queue the
            // message for the agent's next turn instead of bouncing it. Its
            // reply is an asynchronous update delivered back to this chat.
            let (body, completeness) = crate::services::channel_turn_context::bounded_message(
                text,
                engine::MAX_MESSAGE_CHARS,
                original_bytes,
                sender.truncated_original_bytes.is_some(),
            );
            let mut source_context = source_context;
            // Earlier-prepared uploads were dropped with the failed turn start.
            source_context.source_attachment_ids.clear();
            source_context.text_completeness = Some(completeness);
            let mut event = queued_channel_message(&body, original_bytes);
            event.question_key = question_key;
            event.reply_to = vec![origin.clone()];
            event.source_event_ids = vec![event_key.to_owned()];
            event.channel_contexts = vec![source_context];
            event.media_event_ids = media_event_ids;
            event.media_declared = had_media.then_some(declared);
            event.media_sent_at = had_media.then_some(media_sent_at.unwrap_or_else(Utc::now));
            let remember_meta_reply =
                shared && crate::services::channel_adapters::meta::is_meta(&row.platform);
            let queued = crate::services::channel_turn_delivery::enqueue(
                &state.db,
                &actor,
                &conversation_id,
                event,
                row.org_specialist.as_ref().map(|_| text),
                remember_meta_reply,
            )
            .await?;
            if !queued {
                if let Some(binding) = origin.thread.as_deref() {
                    crate::services::channel_thread_follow_service::note_busy(
                        &state.db, binding, false, true,
                    )
                    .await;
                }
                return Ok(Inbound::Busy);
            }
            // This preference is for unrelated future updates. Durable source
            // acceptance already owns this answer and must survive its failure.
            if shared
                && !remember_meta_reply
                && engine::set_reply_channel(&state.db, &actor, &conversation_id, &origin)
                    .await
                    .is_err()
            {
                tracing::warn!("Accepted channel source retained without async reply preference");
            }
            Box::pin(super::assistant_team::wake(state, &actor, &conversation_id)).await;
            Ok(Inbound::Queued)
        }
        // A concurrent first message created the chat: it now exists.
        Err(AppError::Conflict(_)) | Err(AppError::DatabaseError(_)) if !exists => {
            Ok(Inbound::Busy)
        }
        Err(AppError::ServiceSelectionInvalid { reason, message }) => Ok(Inbound::Reply(
            InboundReply::fixed(NoticeKind::ServiceSelection, format!("{reason}: {message}")),
        )),
        Err(error) => Err(error),
    }
}

fn queued_channel_message(
    body: &str,
    original_bytes: usize,
) -> crate::models::assistant_conversation::AgentEvent {
    const PREFIX: &str = "Queued verified channel message; answer it next. The individually verified sources are listed by event_id in this turn's context. Message (JSON quoted data): ";
    let mut event = crate::services::assistant_team_service::bound_event(
        "message",
        format!("{PREFIX}{}", json!(body)),
        None,
        None,
    );
    let limit = engine::event_text_limit(&event);
    if event.text.chars().nth(limit).is_some() {
        // One input character can occupy six characters in a JSON string.
        let (preview, _) = crate::services::channel_turn_context::bounded_message(
            body,
            (limit - PREFIX.len() - 2) / 6,
            original_bytes,
            true,
        );
        let legacy = format!("{PREFIX}{}", json!(preview));
        event.channel_message = Some(std::mem::replace(&mut event.text, legacy));
    }
    event
}

/// When `key` is the question the thread is answering right now, or one
/// already queued there, the reply to a repeat of it (and the chat is added
/// to the running answer's recipients).
async fn repeated_question(
    state: &AppState,
    row: &NyxbotChannel,
    conversation_id: &str,
    key: &str,
    origin: &ChannelOrigin,
    language: Option<NoticeLanguage>,
) -> AppResult<Option<String>> {
    let actor = origin
        .org_execution
        .as_ref()
        .map_or(row.user_id.as_str(), |e| e.actor_id.as_str());
    if origin.thread.is_some() {
        return Box::pin(crate::services::channel_thread_follow_service::coalesce(
            &state.db,
            actor,
            conversation_id,
            key,
            origin,
        ))
        .await
        .map(|queued| {
            queued.map(|queued| {
                if queued {
                    Notice::QueuedThread.text(language).into()
                } else {
                    Notice::WorkingThread.text(language).into()
                }
            })
        });
    }
    let current = engine::get(&state.db, actor, conversation_id).await?;
    if let Some(turn) = current
        .active_turn
        .as_ref()
        .filter(|turn| turn.invocation_id.is_none() && turn.question_key.as_deref() == Some(key))
    {
        if turn.asked_from.as_ref() == Some(origin) {
            return Ok(Some(Notice::Working.text(language).into()));
        }
        let waiting =
            engine::also_deliver(&state.db, actor, conversation_id, &turn.turn_id, origin).await?;
        return Ok(Some(if waiting {
            Notice::WorkingHereToo.text(language).into()
        } else {
            Notice::WorkingNyxid.text(language).into()
        }));
    }
    if current
        .pending_events
        .iter()
        .any(|event| event.invocation_id.is_none() && event.question_key.as_deref() == Some(key))
    {
        if !engine::also_reply_to_queued(&state.db, actor, conversation_id, key, origin).await? {
            // A turn has just taken it: wait for that turn's answer instead,
            // unless the turn already answers this chat.
            let current = engine::get(&state.db, actor, conversation_id).await?;
            let waiting = match current.active_turn.as_ref().filter(|turn| {
                turn.invocation_id.is_none()
                    && turn
                        .events
                        .iter()
                        .any(|event| event.question_key.as_deref() == Some(key))
            }) {
                Some(turn) => {
                    let answered_here = match turn.origin {
                        TurnOrigin::Channel => turn.asked_from.as_ref(),
                        TurnOrigin::Event => {
                            current.channel.as_ref().or(current.reply_channel.as_ref())
                        }
                        _ => None,
                    };
                    answered_here == Some(origin)
                        || engine::also_deliver(
                            &state.db,
                            actor,
                            conversation_id,
                            &turn.turn_id,
                            origin,
                        )
                        .await?
                }
                None => false,
            };
            return Ok(Some(if waiting {
                Notice::WorkingHere.text(language).into()
            } else {
                Notice::Answered.text(language).into()
            }));
        }
        return Ok(Some(Notice::QueuedNext.text(language).into()));
    }
    Ok(None)
}

/// Preserve the settled diagnostic when delivering a failed channel turn.
async fn final_reply(
    mut receiver: broadcast::Receiver<Value>,
) -> Result<String, Box<engine::TurnError>> {
    let mut text = String::new();
    loop {
        match receiver.recv().await {
            Ok(event) => {
                match event["event"].as_str() {
                    Some("block.completed") => {
                        text = event["block"]["text"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned();
                    }
                    Some("turn.completed") => {
                        if let Some(line) = event["turn_metadata"]["channel_credit_notice"].as_str()
                        {
                            return Ok(crate::services::assistant_credit_notice::append(
                                &text, line,
                            ));
                        }
                        return if event["status"] == "completed" {
                            Ok(text)
                        } else if !text.trim().is_empty() {
                            if crate::services::assistant_model_observer::is_policy_failure(
                                event["error"]["code"].as_str().unwrap_or_default(),
                            ) && let Some(message) = event["error"]["message"].as_str()
                            {
                                text.push_str("\n\n");
                                text.push_str(message);
                            }
                            Ok(late_delivery::answer(&text, true))
                        } else {
                            let mut error = engine::TurnError::new(
                                event["error"]["code"]
                                    .as_str()
                                    .unwrap_or("assistant_unavailable"),
                            )
                            .with_model_route_reason(
                                event["turn_metadata"]["failure_reason"]["model_route"]["reason"]
                                    .as_str(),
                            );
                            // This code's message is fixed by NyxID and includes its
                            // AssistantPage URL, never upstream error prose.
                            if crate::services::assistant_model_observer::is_policy_failure(
                                error.code,
                            ) && let Some(message) = event["error"]["message"].as_str()
                            {
                                error.message = message.into();
                            }
                            if error.code == "capacity_exceeded" {
                                error.metadata = Some(Box::new(
                                    crate::models::assistant_message::TurnMetadata {
                                        capacity_wait_ms: event["error"]["capacity_wait_ms"]
                                            .as_u64(),
                                        ..Default::default()
                                    },
                                ));
                            }
                            Err(Box::new(error))
                        };
                    }
                    _ => {}
                }
            }
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => {
                return Err(Box::new(
                    engine::TurnError::new("turn_lost").at_stage("subscriber_closed"),
                ));
            }
        }
    }
}

fn bounded_reply(text: &str) -> String {
    if text.trim().is_empty() {
        String::new()
    } else {
        text.into()
    }
}

// ---------------------------------------------------------------------------
// Gateway provider contract (called by CMAEG with the channel's agent key)
// ---------------------------------------------------------------------------

fn problem(status: StatusCode, code: &str) -> Response {
    provider_refusal::coded(
        (status, Json(json!({"error": {"code": code}, "code": code}))).into_response(),
        code,
    )
}

/// Authenticate the gateway: the bearer is the channel's dedicated agent key.
#[allow(clippy::result_large_err)]
async fn provider_channel(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<(NyxbotChannel, Zeroizing<String>), Response> {
    provider_channel_mode(state, headers, false).await
}

#[allow(clippy::result_large_err)]
async fn provider_channel_mode(
    state: &AppState,
    headers: &HeaderMap,
    observe: bool,
) -> Result<(NyxbotChannel, Zeroizing<String>), Response> {
    provider_channel_classified(state, headers, observe)
        .await
        .map_err(|failure| failure.response)
}

/// Only confirmed transport loss after provider authentication carries a
/// channel. A credential or dependency failure can never expose a lifecycle.
struct ProviderChannelFailure {
    response: Response,
    closed: Option<Box<NyxbotChannel>>,
}

impl From<Response> for ProviderChannelFailure {
    fn from(response: Response) -> Self {
        Self {
            response,
            closed: None,
        }
    }
}

impl ProviderChannelFailure {
    fn closed(row: NyxbotChannel, response: Response) -> Self {
        let closed = (row.org_specialist.is_some()
            && row.gateway_source.is_none()
            && row.binding_id.is_some()
            && crate::services::channel_thread_service::gateway::negotiated(&row))
        .then(|| Box::new(row));
        Self { response, closed }
    }
}

#[allow(clippy::result_large_err)]
async fn provider_channel_classified(
    state: &AppState,
    headers: &HeaderMap,
    observe: bool,
) -> Result<(NyxbotChannel, Zeroizing<String>), ProviderChannelFailure> {
    provider_channel_with_routes(state, headers, observe)
        .await
        .map(|(row, raw, _)| (row, raw))
}

#[allow(clippy::result_large_err)]
async fn provider_channel_with_routes(
    state: &AppState,
    headers: &HeaderMap,
    observe: bool,
) -> Result<
    (
        NyxbotChannel,
        Zeroizing<String>,
        crate::services::platform_bot_authority::PersonalRouteCheck,
    ),
    ProviderChannelFailure,
> {
    use crate::services::platform_bot_authority as authority;
    let raw = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(|value| Zeroizing::new(value.trim().to_owned()))
        .ok_or_else(|| problem(StatusCode::UNAUTHORIZED, "not_authenticated"))?;
    let (owner, key, _): (String, ApiKey, Option<String>) = provider_key(state, &raw, observe)
        .await
        .map_err(|_| problem(StatusCode::UNAUTHORIZED, "not_authenticated"))?;
    provider_refusal::owner(&owner);
    let mut filter = doc! {"user_id": &owner,
    "$or": [{"agent_api_key_id": &key.id}, {"pending_agent_api_key_id": &key.id}]};
    if !observe {
        filter.insert("status", doc! {"$in": ["pending", "active"]});
    }
    let row = state
        .db
        .collection::<NyxbotChannel>(CHANNELS)
        .find_one(filter)
        .await
        .map_err(|_| problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"))?
        .ok_or_else(|| problem(StatusCode::FORBIDDEN, "forbidden"))?;
    provider_refusal::channel(&row.user_id, &row.id);
    if observe && row.status != "active" {
        return Err(problem(StatusCode::NOT_FOUND, "conversation_not_found").into());
    }
    let checked = authority::read_personal_routes(&state.db, &row.channel_bot_id)
        .await
        .map_err(|_| problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"))?;
    if !checked.allows(&row.channel_bot_id) {
        return Err(ProviderChannelFailure::closed(
            row,
            problem(
                StatusCode::FORBIDDEN,
                "shared_entry_requires_native_receipt",
            ),
        ));
    }
    match org_access(state, &row).await {
        Ok(OrgAccess::Holds) => {}
        Ok(OrgAccess::Lost) => {
            if !observe {
                Box::pin(release_org_channel(state, &row))
                    .await
                    .map_err(|_| {
                        problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable")
                    })?;
            }
            return Err(ProviderChannelFailure::closed(
                row,
                problem(StatusCode::FORBIDDEN, "org_access_lost"),
            ));
        }
        Ok(OrgAccess::Unavailable) | Err(_) => {
            return Err(problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable").into());
        }
    }
    Ok((row, raw, checked))
}

async fn provider_key(
    state: &AppState,
    raw: &str,
    observe: bool,
) -> AppResult<(String, ApiKey, Option<String>)> {
    if observe {
        key_service::observe_api_key(&state.db, raw).await
    } else {
        key_service::validate_api_key(&state.db, raw).await
    }
}

/// Authenticate a CMA custom-event provider binding. This resolver is kept
/// separate from `provider_channel`: custom sources have no platform bot and
/// must never match a chat channel's key.
#[allow(clippy::result_large_err)]
async fn provider_event_binding_with_authority(
    state: &AppState,
    headers: &HeaderMap,
    require_authority: bool,
    require_flag: bool,
) -> Result<Option<(NyxbotEventBinding, Zeroizing<String>)>, Response> {
    provider_event_binding_mode(state, headers, require_authority, require_flag, false).await
}

#[allow(clippy::result_large_err)]
async fn provider_event_binding_mode(
    state: &AppState,
    headers: &HeaderMap,
    require_authority: bool,
    require_flag: bool,
    observe: bool,
) -> Result<Option<(NyxbotEventBinding, Zeroizing<String>)>, Response> {
    let Some(raw_value) = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
    else {
        return Ok(None);
    };
    let raw = Zeroizing::new(raw_value.trim().to_owned());
    let (owner, key, _) = provider_key(state, &raw, observe)
        .await
        .map_err(|_| problem(StatusCode::UNAUTHORIZED, "not_authenticated"))?;
    provider_refusal::owner(&owner);
    let Some(row) = state
        .db
        .collection::<NyxbotEventBinding>(EVENT_BINDINGS)
        .find_one(doc! {"user_id": &owner, "provider_api_key_id": &key.id})
        .await
        .map_err(|_| problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"))?
    else {
        return Ok(None);
    };
    if require_flag
        && !feature_flag_service::personal_flag_enabled(
            &state.db,
            &row.user_id,
            feature_flag_service::NYXBOT_CUSTOM_EVENT_GATEWAY_FLAG_KEY,
        )
        .await
        .map_err(|_| problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"))?
    {
        return Err(problem(StatusCode::FORBIDDEN, "gateway_feature_disabled"));
    }
    if require_authority {
        crate::services::nyxbot_event_binding_service::authorize_provider(state, &row)
            .await
            .map_err(provider_refusal::error)?;
    }
    Ok(Some((row, raw)))
}

#[allow(clippy::result_large_err)]
async fn provider_event_binding(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<(NyxbotEventBinding, Zeroizing<String>)>, Response> {
    provider_event_binding_with_authority(state, headers, true, true).await
}

#[allow(clippy::result_large_err)]
async fn provider_event_binding_for_delete(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<(NyxbotEventBinding, Zeroizing<String>)>, Response> {
    // Teardown must remain possible after the target agent or its owner has
    // been removed. The authenticated binding key still proves which local
    // provider row may be retired; no execution is admitted by this path.
    provider_event_binding_with_authority(state, headers, false, false).await
}

fn custom_binding_id_valid(value: &str) -> bool {
    value.len() <= 128
        && !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn custom_event_key(binding_id: &str, event_id: &str) -> String {
    dispatch_identity::custom_event(binding_id, event_id)
}

fn custom_event_partition(event_key: &str) -> String {
    format!("custom:{event_key}")
}

fn custom_provider_context(row: &NyxbotEventBinding, context: &Value) -> bool {
    let activity = &context["activity"];
    let conversation = &activity["conversation"];
    let event_kind = &activity["kind"];
    context["schema_version"] == 1
        && context["channel_id"].as_str() == row.gateway_channel_id.as_deref()
        && context["conversation_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty() && id.len() <= 256)
        && activity["schema_version"] == 1
        && activity["source"]["type"] == "custom"
        && activity["actor"]["kind"] == "system"
        && activity["actor"]["id"]
            .as_str()
            .is_some_and(|id| !id.is_empty() && id.len() <= 4096)
        && conversation["kind"] == "custom"
        // CMA's activity partition identity (for example the CloudEvent
        // subject) is distinct from its sealed provider conversation alias.
        && conversation["id"]
            .as_str()
            .is_some_and(|id| !id.is_empty() && id.len() <= 256)
        && conversation["thread_id"].is_null()
        && event_kind["type"] == "event"
        && event_kind["ce"].is_object()
        && activity["event_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty() && id.len() <= 256)
        && event_kind["ce"]["id"].as_str() == activity["event_id"].as_str()
        && event_kind["ce"]["source"].as_str() == activity["actor"]["id"].as_str()
        && context["event_ref"]
            .as_str()
            .is_some_and(|id| !id.is_empty() && id.len() <= 4096)
}

async fn custom_put_binding(
    state: &AppState,
    row: NyxbotEventBinding,
    raw: Zeroizing<String>,
    binding_id: &str,
    body: &Value,
) -> Response {
    let presented = body["agent_key"].as_str().unwrap_or_default();
    let key_matches: bool = presented.as_bytes().ct_eq(raw.as_bytes()).into();
    let owner_matches = body["profile"]["metadata"]["owner"]["subject"] == json!(row.user_id)
        && body["profile"]["metadata"]["provider"] == json!(PROVIDER_SLUG)
        && body["profile"]["permission"]["action_mode"] == json!("guarded");
    // CMA forwards the channel's provider target at the top level of the
    // binding request. Keep this closed: accepting a target nested in an
    // unrelated profile would allow an old/misbehaving gateway to select a
    // different agent with this provider key.
    let target_matches = body["target"]["type"] == "existing_agent"
        && body["target"]["agent_id"] == json!(row.agent_id);
    if !key_matches || !owner_matches || !target_matches || !custom_binding_id_valid(binding_id) {
        return problem(StatusCode::FORBIDDEN, "forbidden");
    }
    if row
        .provider_binding_id
        .as_deref()
        .is_some_and(|bound| bound != binding_id)
    {
        return problem(StatusCode::CONFLICT, "binding_conflict");
    }
    match state
        .db
        .collection::<NyxbotEventBinding>(EVENT_BINDINGS)
        .update_one(
            doc! {"_id": &row.id, "status": "ready", "$or": [
                {"provider_binding_id": bson::Bson::Null}, {"provider_binding_id": binding_id}
            ]},
            doc! {"$set": {"provider_binding_id": binding_id, "updated_at": bson::DateTime::now()}},
        )
        .await
    {
        Ok(updated) if updated.matched_count == 1 => Json(json!({
            "binding_id": binding_id,
            "level": "l1",
            "honoured": ["metadata", "provider.target", "permission.action_mode"],
            "refused": [{"field": "model", "reason": "NyxBot uses the existing agent profile"}],
        }))
        .into_response(),
        Ok(_) => problem(StatusCode::CONFLICT, "binding_conflict"),
        Err(_) => problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"),
    }
}

pub async fn agent_card() -> Json<Value> {
    Json(json!({
        "name": "NyxBot",
        "description": "The owner's NyxID assistant (orchestrator with subagents).",
        "capabilities": ["streaming"],
        "authentication": {"schemes": ["bearer-agent-key"]},
    }))
}

pub async fn put_binding(
    State(state): State<AppState>,
    Path(binding_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    provider_refusal::scope(
        &state.db,
        provider_refusal::Endpoint::BindingPut,
        put_binding_inner(State(state.clone()), Path(binding_id), headers, Json(body)),
    )
    .await
}

async fn put_binding_inner(
    State(state): State<AppState>,
    Path(binding_id): Path<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    match crate::services::platform_entry_gateway_service::authenticate(&state, &headers).await {
        Ok(Some(authority)) => {
            provider_refusal::owner(authority.owner_id());
            return match crate::services::platform_entry_gateway_service::put_binding(
                &state,
                authority,
                &binding_id,
                &body,
            )
            .await
            {
                Ok(result) => Json(result).into_response(),
                Err(error) => provider_refusal::error(error),
            };
        }
        Ok(None) => {}
        Err(error) => return provider_refusal::error(error),
    }
    match provider_event_binding(&state, &headers).await {
        Ok(Some((row, raw))) => {
            return custom_put_binding(&state, row, raw, &binding_id, &body).await;
        }
        Ok(None) => {}
        Err(response) => return response,
    }
    let (row, raw) = match provider_channel(&state, &headers).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    let presented = body["agent_key"].as_str().unwrap_or_default();
    let key_matches: bool = presented.as_bytes().ct_eq(raw.as_bytes()).into();
    let owner_matches = body["profile"]["metadata"]["owner"]["subject"] == json!(row.user_id)
        && body["profile"]["metadata"]["provider"] == json!(PROVIDER_SLUG);
    let valid_id = binding_id.len() <= 128
        && binding_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if !key_matches || !owner_matches || !valid_id {
        return problem(StatusCode::FORBIDDEN, "forbidden");
    }
    if row
        .binding_id
        .as_deref()
        .is_some_and(|bound| bound != binding_id)
    {
        return problem(StatusCode::CONFLICT, "binding_conflict");
    }
    match state
        .db
        .collection::<NyxbotChannel>(CHANNELS)
        .update_one(
            doc! {"_id": &row.id, "binding_id": &row.binding_id,
            "route_api_key_id": &row.route_api_key_id, "transport": &row.transport,
            "status": &row.status, "agent_api_key_id": &row.agent_api_key_id,
            "pending_agent_api_key_id": &row.pending_agent_api_key_id},
            {
                let mut set = doc! {"binding_id": &binding_id, "updated_at": bson::DateTime::now()};
                if row.binding_id.as_deref() != Some(binding_id.as_str()) {
                    set.insert("gateway_no_progress", false);
                }
                let mut update = doc! {"$set": set};
                if row.binding_id.as_deref() != Some(binding_id.as_str()) {
                    update.insert("$inc", doc! {"execution_policy_revision":1_i64});
                }
                update
            },
        )
        .await
    {
        Ok(updated) if updated.matched_count == 1 => {}
        Ok(_) => return problem(StatusCode::CONFLICT, "binding_conflict"),
        Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"),
    }
    let mut refused = vec![json!({"field": "model",
        "reason": "NyxBot runs the owner's NyxAgent profile"})];
    if body["profile"]["permission"]["service_scope"]
        .as_array()
        .is_some_and(|scope| !scope.is_empty())
    {
        refused.push(json!({"field": "permission.service_scope",
            "reason": "NyxBot acts with the owner's full NyxID access"}));
    }
    for field in ["skills", "mcp_servers"] {
        if body["profile"]["context"][field]
            .as_array()
            .is_some_and(|items| !items.is_empty())
        {
            refused.push(json!({"field": format!("context.{field}"),
                "reason": "NyxBot uses the owner's NyxID services"}));
        }
    }
    if !body["profile"]["environment"].is_null() {
        refused.push(json!({"field": "environment", "reason": "not supported"}));
    }
    Json(json!({"binding_id": binding_id, "level": "l1",
        "honoured": ["metadata", "permission.action_mode"], "refused": refused}))
    .into_response()
}

pub async fn delete_binding(
    State(state): State<AppState>,
    Path(binding_id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Some(raw) = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    {
        use releases::RetiredAcknowledgement as Ack;
        match releases::acknowledge_retired(&state, raw.trim(), &binding_id).await {
            Ack::Acknowledged => return StatusCode::NO_CONTENT.into_response(),
            Ack::ConflictingLiveReference => {
                return problem(StatusCode::CONFLICT, "binding_conflict");
            }
            Ack::StorageUnavailable => {
                return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable");
            }
            Ack::NotApplicable => {}
        }
    }
    match crate::services::platform_entry_gateway_service::authenticate(&state, &headers).await {
        Ok(Some(authority)) => {
            return match crate::services::platform_entry_gateway_service::delete_binding(
                &state,
                authority,
                &binding_id,
            )
            .await
            {
                Ok(()) => StatusCode::NO_CONTENT.into_response(),
                Err(error) => error.into_response(),
            };
        }
        Ok(None) => {}
        Err(error) => return error.into_response(),
    }
    match provider_event_binding_for_delete(&state, &headers).await {
        Ok(Some((row, _))) => {
            if row.provider_binding_id.as_deref() != Some(binding_id.as_str()) {
                return StatusCode::NOT_FOUND.into_response();
            }
            return match crate::services::nyxbot_event_binding_service::unbind_provider(
                &state, &row,
            )
            .await
            {
                Ok(()) => StatusCode::NO_CONTENT.into_response(),
                Err(error) => error.into_response(),
            };
        }
        Ok(None) => {}
        Err(response) => return response,
    }
    let (row, _) = match provider_channel(&state, &headers).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    if row.binding_id.as_deref() != Some(binding_id.as_str()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    match state
        .db
        .collection::<NyxbotChannel>(CHANNELS)
        .update_one(
            doc! {"_id": &row.id, "binding_id": &binding_id,
            "route_api_key_id": &row.route_api_key_id, "transport": &row.transport,
            "status": &row.status, "agent_api_key_id": &row.agent_api_key_id,
            "pending_agent_api_key_id": &row.pending_agent_api_key_id},
            // Unbind is also used by rollback/consumer cleanup and precedes
            // remote deletion. It is not authority to disconnect a live link
            // or revoke keys. Preserve its binding so cold partitions/rebinds
            // keep working if the gateway retains the record.
            doc! {"$set": {"gateway_binding_unbound_at": bson::DateTime::now(), "updated_at": bson::DateTime::now()}},
        )
        .await
    {
        Ok(updated) if updated.matched_count == 1 => StatusCode::NO_CONTENT.into_response(),
        Ok(_) => problem(StatusCode::CONFLICT, "binding_conflict"),
        Err(_) => problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"),
    }
}

fn valid_partition(value: &str) -> bool {
    value
        .strip_prefix("conv_")
        .is_some_and(|tail| tail.len() == 32 && tail.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub async fn put_conversation(
    State(state): State<AppState>,
    Path((binding_id, conversation_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    provider_refusal::scope(
        &state.db,
        provider_refusal::Endpoint::ConversationPut,
        put_conversation_inner(
            State(state.clone()),
            Path((binding_id, conversation_id)),
            headers,
        ),
    )
    .await
}

async fn put_conversation_inner(
    State(state): State<AppState>,
    Path((binding_id, conversation_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    match crate::services::platform_entry_gateway_service::authenticate(&state, &headers).await {
        Ok(Some(authority)) => {
            provider_refusal::owner(authority.owner_id());
            provider_refusal::binding(authority.binding_matches(&binding_id));
            return match crate::services::platform_entry_gateway_service::conversation(
                &state,
                authority,
                &binding_id,
                &conversation_id,
            )
            .await
            {
                Ok(()) => Json(json!({})).into_response(),
                Err(error) => provider_refusal::error(error),
            };
        }
        Ok(None) => {}
        Err(error) => return provider_refusal::error(error),
    }
    match provider_event_binding(&state, &headers).await {
        Ok(Some((row, _))) => {
            provider_refusal::binding(
                row.provider_binding_id.as_deref() == Some(binding_id.as_str()),
            );
            if row.provider_binding_id.as_deref() != Some(binding_id.as_str())
                || row.partition_policy != "per_event"
                || conversation_id.len() > 256
            {
                return problem(StatusCode::NOT_FOUND, "binding_not_found");
            }
            // Per-event conversations are created atomically when the event
            // arrives. CMA's conversation PUT is an idempotent capability
            // probe; accepting it here avoids creating a shared transcript.
            return Json(json!({})).into_response();
        }
        Ok(None) => {}
        Err(response) => return response,
    }
    let (row, _) = match provider_channel(&state, &headers).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    provider_refusal::binding(row.binding_id.as_deref() == Some(binding_id.as_str()));
    if row.binding_id.as_deref() != Some(binding_id.as_str()) || !valid_partition(&conversation_id)
    {
        if row.binding_id.as_deref() != Some(binding_id.as_str())
            && valid_partition(&conversation_id)
        {
            // The gateway is waiting on this PUT. Remote proof must not make
            // a re-entrant request on that path or delay its unchanged 404.
            crate::services::shutdown::process().spawn(releases::repair_binding_on_refusal(
                state,
                row,
                "conversation_put",
            ));
        }
        return problem(StatusCode::NOT_FOUND, "binding_not_found");
    }
    let now = bson::DateTime::now();
    match state
        .db
        .collection::<NyxbotThread>(THREADS)
        .update_one(
            doc! {"channel_id": &row.id, "partition": &conversation_id},
            doc! {"$setOnInsert": crate::services::nyxbot_chat_settings_service::placeholder(&row, now), "$set": {"updated_at": now}},
        )
        .upsert(true)
        .await
    {
        Ok(_) => Json(json!({})).into_response(),
        Err(_) => problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"),
    }
}

pub async fn delete_conversation(
    State(state): State<AppState>,
    Path((binding_id, conversation_id)): Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    match crate::services::platform_entry_gateway_service::authenticate(&state, &headers).await {
        Ok(Some(authority)) => {
            return match crate::services::platform_entry_gateway_service::delete_conversation(
                &state,
                authority,
                &binding_id,
                &conversation_id,
            )
            .await
            {
                Ok(()) => StatusCode::NO_CONTENT.into_response(),
                Err(error) => error.into_response(),
            };
        }
        Ok(None) => {}
        Err(error) => return error.into_response(),
    }
    match provider_event_binding_for_delete(&state, &headers).await {
        Ok(Some((row, _))) => {
            if row.provider_binding_id.as_deref() != Some(binding_id.as_str()) {
                return StatusCode::NOT_FOUND.into_response();
            }
            return StatusCode::NO_CONTENT.into_response();
        }
        Ok(None) => {}
        Err(response) => return response,
    }
    let (row, _) = match provider_channel(&state, &headers).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    if row.binding_id.as_deref() != Some(binding_id.as_str()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    conversation_delete_response(
        crate::services::nyxbot_chat_settings_service::remove_thread(
            &state.db,
            &row,
            &conversation_id,
        )
        .await,
    )
}

/// Keeps the provider contract: a binding that changed after the check above
/// answers exactly like the check itself (bare 404), never a new 409.
fn conversation_delete_response(result: AppResult<()>) -> Response {
    match result {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(AppError::Conflict(_)) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => error.into_response(),
    }
}

pub async fn get_event_context(
    State(state): State<AppState>,
    Path((binding_id, conversation_id, event_id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    provider_refusal::scope(
        &state.db,
        provider_refusal::Endpoint::Events,
        get_event_context_inner(
            State(state.clone()),
            Path((binding_id, conversation_id, event_id)),
            headers,
        ),
    )
    .await
}

async fn get_event_context_inner(
    State(state): State<AppState>,
    Path((binding_id, conversation_id, event_id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    provider_refusal::event(&event_id);
    match crate::services::platform_entry_gateway_service::authenticate(&state, &headers).await {
        Ok(Some(authority)) => {
            provider_refusal::owner(authority.owner_id());
            return match crate::services::platform_entry_gateway_service::event_context(
                &state,
                authority,
                &binding_id,
                &conversation_id,
                &event_id,
            )
            .await
            {
                // Native context is transient and never persisted as model history.
                Ok(()) => problem(StatusCode::NOT_FOUND, "event_not_found"),
                Err(error) => provider_refusal::error(error),
            };
        }
        Ok(None) => {}
        Err(error) => return provider_refusal::error(error),
    }
    match provider_event_binding(&state, &headers).await {
        Ok(Some((row, _))) => {
            if row.provider_binding_id.as_deref() != Some(binding_id.as_str()) {
                return problem(StatusCode::NOT_FOUND, "event_not_found");
            }
            let event = state
                .db
                .collection::<NyxbotEvent>(EVENTS)
                .find_one(doc! {"custom_binding_id": &row.id, "event_id": &event_id})
                .await;
            let Ok(Some(event)) = event else {
                return problem(StatusCode::NOT_FOUND, "event_not_found");
            };
            provider_refusal::partition_known();
            let Some(ciphertext) = event.event_context_ciphertext.as_ref() else {
                return problem(StatusCode::NOT_FOUND, "event_not_found");
            };
            return match crate::services::nyxbot_event_record::event_context(
                &state.encryption_keys,
                &event,
                ciphertext,
            )
            .await
            {
                Ok(bytes) => {
                    let valid = serde_json::from_slice::<Value>(&bytes).is_ok_and(|context| {
                        context["channel_id"].as_str() == row.gateway_channel_id.as_deref()
                            && context["conversation_id"].as_str() == Some(conversation_id.as_str())
                            && context["activity"]["event_id"].as_str() == Some(event_id.as_str())
                    });
                    if !valid {
                        return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable");
                    }
                    Response::builder()
                        .status(StatusCode::OK)
                        .header("content-type", "application/json")
                        .header("cache-control", "no-store")
                        .body(Body::from(bytes::Bytes::from_owner(bytes)))
                        .unwrap_or_else(|_| {
                            problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable")
                        })
                }
                Err(_) => problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"),
            };
        }
        Ok(None) => {}
        Err(response) => return response,
    }
    let (row, _) = match provider_channel(&state, &headers).await {
        Ok(found) => found,
        Err(response) => return response,
    };
    if row.binding_id.as_deref() != Some(binding_id.as_str()) {
        return problem(StatusCode::NOT_FOUND, "event_not_found");
    }
    let event = state
        .db
        .collection::<NyxbotEvent>(EVENTS)
        .find_one(doc! {"channel_id": &row.id, "partition": &conversation_id,
        "event_id": &event_id})
        .await;
    let Ok(Some(event)) = event else {
        return problem(StatusCode::NOT_FOUND, "event_not_found");
    };
    provider_refusal::partition_known();
    let Some(ciphertext) = event.event_context_ciphertext.as_ref() else {
        return problem(StatusCode::NOT_FOUND, "event_not_found");
    };
    match crate::services::nyxbot_event_record::event_context(
        &state.encryption_keys,
        &event,
        ciphertext,
    )
    .await
    {
        Ok(bytes) => Response::builder()
            .status(StatusCode::OK)
            .header("content-type", "application/json")
            .header("cache-control", "no-store")
            .body(Body::from(bytes::Bytes::from_owner(bytes)))
            .unwrap_or_else(|_| problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable")),
        Err(_) => problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"),
    }
}

fn sse(frames: impl futures::Stream<Item = Value> + Send + 'static) -> Response {
    use futures::StreamExt;
    let stream = frames.map(|frame| {
        let mut event = axum::response::sse::Event::default()
            .event(frame["type"].as_str().unwrap_or("message"))
            .data(frame.to_string());
        if let Some(sequence) = frame["sequence_number"].as_u64() {
            event = event.id(sequence.to_string());
        }
        Ok::<_, Infallible>(event)
    });
    let mut response = axum::response::Sse::new(stream)
        .keep_alive(axum::response::sse::KeepAlive::new().interval(Duration::from_secs(15)))
        .into_response();
    response.headers_mut().insert(
        "cache-control",
        "no-cache, no-transform".parse().expect("static header"),
    );
    response
        .headers_mut()
        .insert("x-accel-buffering", "no".parse().expect("static header"));
    response
}

fn response_sse(
    frames: impl futures::Stream<Item = Value> + Send + 'static,
    response_id: &str,
) -> Response {
    let mut response = sse(frames);
    if let Ok(value) = response_id.parse() {
        response.headers_mut().insert("x-cma-response-id", value);
    }
    response
}

#[cfg(test)]
tokio::task_local! { static TEST_MESSAGE_ITEM_ID: String; }

fn message_frames(response_id: &str, text: Option<&str>) -> Vec<Value> {
    let mut frames = Vec::new();
    let mut output = Vec::new();
    if let Some(text) = text.filter(|text| !text.trim().is_empty()) {
        let item_id = format!("msg_{}", Uuid::new_v4().simple());
        #[cfg(test)]
        let item_id = TEST_MESSAGE_ITEM_ID
            .try_with(Clone::clone)
            .unwrap_or(item_id);
        let item = json!({"id": item_id, "type": "message", "role": "assistant",
            "content": [{"type": "output_text", "text": text}]});
        frames.push(
            json!({"type": "response.output_item.done", "output_index": 0,
            "item": item.clone()}),
        );
        output.push(item);
    }
    frames.push(json!({"type": "response.completed",
        "response": {"id": response_id, "status": "completed", "output": output}}));
    frames
}

fn native_completion_frames(response_id: &str) -> Vec<Value> {
    std::iter::once(json!({"type":"response.created",
        "response":{"id":response_id,"status":"in_progress"}}))
    .chain(message_frames(response_id, None))
    .collect()
}

/// `POST /api/v1/nyxbot/responses`: admit one gateway event as a NyxBot turn.
pub async fn responses(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    responses_with_producers(state, None, headers, body).await
}

pub async fn responses_with_runtime(
    State(state): State<AppState>,
    runtime: Option<
        axum::Extension<
            std::sync::Arc<crate::services::platform_manager_contract::PlatformManagerProducers>,
        >,
    >,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    responses_with_producers(state, runtime.map(|extension| extension.0), headers, body).await
}

fn responses_with_producers(
    state: AppState,
    producers: Option<
        std::sync::Arc<crate::services::platform_manager_contract::PlatformManagerProducers>,
    >,
    headers: HeaderMap,
    body: Bytes,
) -> futures::future::BoxFuture<'static, Response> {
    // Native authentication precedes ordinary routing. Keep that composition's
    // state outside both HTTP caller futures, including ordinary group events.
    Box::pin(async move {
        provider_refusal::scope(
            &state.db,
            provider_refusal::Endpoint::Responses,
            responses_with_producers_impl(state.clone(), producers, headers, body),
        )
        .await
    })
}

async fn media_admission(
    state: &AppState,
    row: &NyxbotChannel,
    source: &str,
    chat: &str,
    sender: &str,
    native_thread: Option<&str>,
    missing_media: bool,
) -> AppResult<(usize, Option<crate::models::nyxbot_channel::EventMedia>)> {
    let request = crate::services::channel_media_authority::MediaRequest {
        channel: row.clone(),
        source_message_id: source.to_owned(),
        chat_id: chat.to_owned(),
        sender_id: sender.to_owned(),
        native_thread_id: native_thread.map(str::to_owned),
        origin: None,
        conversation_id: None,
        agent_id: row.agent_id.clone(),
    };
    let presence = Box::pin(crate::services::channel_media_events::presence(
        &state.db,
        &request,
        missing_media,
    ))
    .await?;
    let media = Box::pin(crate::services::channel_media_events::admission(
        &state.db, &request,
    ))
    .await?;
    Ok((presence, media))
}

async fn custom_event_thread(
    state: &AppState,
    channel: &NyxbotChannel,
    partition: &str,
    destination: &NyxbotThread,
) -> AppResult<NyxbotThread> {
    let now = bson::DateTime::now();
    let upsert = state
        .db
        .collection::<NyxbotThread>(THREADS)
        .update_one(
            doc! {"channel_id": &channel.id, "user_id": &channel.user_id, "partition": partition},
            doc! {
                "$setOnInsert": {"_id": Uuid::new_v4().to_string(), "created_at": now,
                    "channel_id": &channel.id, "user_id": &channel.user_id,
                    "partition": partition, "kind": "private", "title": "Custom event", "allow_posts": false,
                    "owner_chat": false, "agent_id": &channel.agent_id,
                    "relay_partition": &destination.relay_partition,
                    "platform_chat_id": &destination.platform_chat_id,
                    "platform_thread_id": &destination.platform_thread_id,
                    "telegram_topic": bson::to_bson(&destination.telegram_topic).unwrap_or(bson::Bson::Null),
                    "last_message_id": &destination.last_message_id,
                    "last_relay_message_id": &destination.last_relay_message_id},
                "$set": {"updated_at": now}
            },
        )
        .upsert(true)
        .await;
    upsert?;
    let result = state
        .db
        .collection::<NyxbotThread>(THREADS)
        .find_one(
            doc! {"channel_id": &channel.id, "user_id": &channel.user_id, "partition": partition},
        )
        .await;
    result?.ok_or_else(|| AppError::Internal("custom event thread unavailable".into()))
}

async fn custom_responses(
    state: AppState,
    binding: NyxbotEventBinding,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(idempotency) = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty() && value.len() <= 256)
    else {
        return problem(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let Ok(request) = serde_json::from_slice::<Value>(&body) else {
        return problem(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let context = &request["event_context"];
    if !custom_provider_context(&binding, context)
        || request["conversation"]
            .as_str()
            .is_none_or(|v| v.is_empty() || Some(v) != context["conversation_id"].as_str())
    {
        return problem(StatusCode::BAD_REQUEST, "invalid_request");
    }
    let event_id = context["activity"]["event_id"].as_str().unwrap_or_default();
    provider_refusal::event(event_id);
    let event_key = custom_event_key(&binding.id, event_id);
    let request_hash = sha256_hex(request.to_string());
    // The response identity follows the authenticated event, rather than the
    // caller's retry token. A producer retry with a new HTTP idempotency key
    // still observes the same accepted response and can never create a second
    // response record for the event.
    let response_id = dispatch_identity::custom_response(&event_key);
    let destination = match state
        .db
        .collection::<NyxbotChannel>(CHANNELS)
        .find_one(doc! {"_id": &binding.destination_channel_id, "user_id": &binding.user_id, "status": "active"})
        .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return problem(StatusCode::FORBIDDEN, "destination_not_authorized"),
        Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"),
    };
    provider_refusal::channel(&destination.user_id, &destination.id);
    let Ok(agent) =
        crate::services::nyxbot_event_binding_service::authorize_provider(&state, &binding).await
    else {
        return problem(StatusCode::FORBIDDEN, "agent_target_unavailable");
    };
    let destination_targets_agent = destination.agent_id.as_deref() == Some(agent.id.as_str())
        || (destination.agent_id.is_none()
            && agent.is_nyxbot()
            && agent.user_id == destination.user_id);
    if !destination_targets_agent {
        return problem(StatusCode::FORBIDDEN, "destination_target_changed");
    }
    match crate::services::platform_bot_authority::require_personal_routes(
        &state.db,
        &destination.channel_bot_id,
    )
    .await
    {
        Ok(()) => {}
        Err(AppError::Forbidden(_)) => {
            return problem(StatusCode::FORBIDDEN, "destination_requires_native_receipt");
        }
        Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"),
    }
    match org_access(&state, &destination).await {
        Ok(OrgAccess::Holds) => {}
        Ok(OrgAccess::Lost) => {
            return problem(StatusCode::FORBIDDEN, "destination_org_access_lost");
        }
        Ok(OrgAccess::Unavailable) | Err(_) => {
            return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable");
        }
    }
    if destination.gateway_source.is_some() || destination.transport != "direct" {
        return problem(StatusCode::FORBIDDEN, "destination_relay_required");
    }
    let Some(destination_thread) = state
        .db
        .collection::<NyxbotThread>(THREADS)
        .find_one(doc! {
            "channel_id": &destination.id,
            "user_id": &binding.user_id,
            "partition": &binding.destination_partition,
        })
        .await
        .ok()
        .flatten()
    else {
        return problem(StatusCode::FORBIDDEN, "destination_not_authorized");
    };
    if destination_thread.last_message_id.is_none() {
        return problem(StatusCode::FORBIDDEN, "destination_reply_anchor_required");
    }
    let partition = custom_event_partition(&event_key);
    let thread =
        match custom_event_thread(&state, &destination, &partition, &destination_thread).await {
            Ok(thread) => thread,
            Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"),
        };
    let text = request["input"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|item| item["content"].as_array().into_iter().flatten())
        .filter(|part| part["type"] == "input_text")
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    if text.is_empty() {
        return problem(StatusCode::BAD_REQUEST, "invalid_request");
    }
    let ciphertext = match serde_json::to_vec(context) {
        Ok(bytes) => match event_record::seal(
            &state.encryption_keys,
            &event_key,
            &binding.user_id,
            &[event_record::CONTEXT, &destination.id],
            &Zeroizing::new(bytes),
        )
        .await
        {
            Ok(ciphertext) => ciphertext,
            Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"),
        },
        Err(_) => return problem(StatusCode::BAD_REQUEST, "invalid_request"),
    };
    let now = Utc::now();
    let event = NyxbotEvent {
        accepted_answer: None,
        dispatch_identity: Some(dispatch_identity::admission(&binding.id, idempotency)),
        trace_request_id: crate::turn_trace::ingress_request_id(),
        source_media_declared: None,
        media: None,
        native_bot_budget_claimed: false,
        retry_request_sha256: Some(request_hash.clone()),
        delivery: None,
        resolved_thread_id: None,
        resolved_conversation_id: None,
        id: event_key.clone(),
        channel_id: destination.id.clone(),
        user_id: binding.user_id.clone(),
        partition: partition.clone(),
        event_id: event_id.to_owned(),
        relay_message_id: None,
        custom_binding_id: Some(binding.id.clone()),
        event_context_version: event_record::version(&state.encryption_keys),
        event_context_ciphertext: Some(ciphertext),
        status: "running".into(),
        conversation_id: request["conversation"].as_str().map(str::to_owned),
        turn_id: None,
        created_at: now,
        expires_at: now + ChronoDuration::hours(EVENT_RETENTION_HOURS),
    };
    let inserted = if crate::services::channel_adapters::meta::is_meta(&destination.platform) {
        crate::services::channel_media_events::insert_meta_anchored_event(
            &state.db,
            &event,
            &destination.channel_bot_id,
            destination_thread
                .last_message_id
                .as_deref()
                .expect("checked reply anchor"),
        )
        .await
    } else {
        state
            .db
            .collection::<NyxbotEvent>(EVENTS)
            .insert_one(&event)
            .await
            .map(|_| ())
    };
    if let Err(error) = inserted {
        if is_duplicate(&error) {
            let existing = state
                .db
                .collection::<NyxbotEvent>(EVENTS)
                .find_one(doc! {"_id": &event_key, "custom_binding_id": &binding.id})
                .await
                .ok()
                .flatten();
            let Some(existing) = existing else {
                return problem(StatusCode::CONFLICT, "dispatch_identity_conflict");
            };
            if existing.retry_request_sha256 != Some(request_hash) {
                return problem(StatusCode::CONFLICT, "event_conflict");
            }
            match dispatch_identity::alias_result(
                &state.db,
                &event_key,
                &destination.id,
                &event
                    .dispatch_identity
                    .as_ref()
                    .expect("admission identity")
                    .keys[0],
            )
            .await
            {
                Ok(dispatch_identity::AliasOutcome::Added) => {}
                Ok(dispatch_identity::AliasOutcome::Limit) => {
                    return problem(StatusCode::CONFLICT, "dispatch_alias_limit");
                }
                Ok(dispatch_identity::AliasOutcome::Missing) => {
                    return problem(StatusCode::CONFLICT, "dispatch_identity_conflict");
                }
                Err(AppError::Conflict(code)) => {
                    return problem(StatusCode::CONFLICT, &code);
                }
                Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"),
            }
            return custom_replay(&state, &event_key, &response_id).await;
        }
        return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable");
    }
    if let Err(error) =
        capture_hosted_guest_admission(&state, &destination, &event_key, None, false).await
    {
        discard_failed_provider_event(&state.db, &event_key).await;
        return provider_refusal::error(error);
    }
    let sender = Sender {
        source_message: None,
        truncated_original_bytes: None,
        guest_facts: Default::default(),
        guest_mode: None,
        native_discord_activity: None,
        original_kind: None,
        original_message: true,
        media: Vec::new(),
        kind: crate::models::channel_thread::ThreadSenderKind::Human,
        owner_eligible: false,
        id: "custom-event",
        display_name: None,
    };
    let result = Box::pin(start_chat_turn(
        &state,
        &destination,
        &thread,
        &sender,
        ChatTurnInput {
            text: &text,
            guest: true,
            addressed: true,
            binding: None,
            event_key: &event_key,
        },
    ))
    .await;
    let created = json!({"type": "response.created", "response": {"id": &response_id, "status": "in_progress"}});
    match result {
        Ok(Inbound::Turn(turn)) => {
            let mut response = late_delivery::provider_stream_direct(
                state,
                event_key,
                response_id.clone(),
                created,
                turn,
                now,
            );
            if let Ok(value) = response_id.parse() {
                response.headers_mut().insert("x-cma-response-id", value);
            }
            response
        }
        Ok(Inbound::Reply(reply)) => {
            let _ = state
                .db
                .collection::<NyxbotEvent>(EVENTS)
                .update_one(
                    doc! {"_id": &event_key},
                    doc! {"$set": {"status": "refused"}, "$unset": {
                        "event_context_ciphertext": "",
                        "event_context_version": "",
                    }},
                )
                .await;
            response_sse(
                futures::stream::iter(
                    std::iter::once(created).chain(message_frames(&response_id, Some(&reply))),
                ),
                &response_id,
            )
        }
        Ok(Inbound::Silent(_)) => {
            let _ = state
                .db
                .collection::<NyxbotEvent>(EVENTS)
                .update_one(
                    doc! {"_id": &event_key},
                    doc! {"$set": {"status": "refused"}, "$unset": {
                        "event_context_ciphertext": "",
                        "event_context_version": "",
                    }},
                )
                .await;
            response_sse(
                futures::stream::iter(
                    std::iter::once(created).chain(message_frames(&response_id, None)),
                ),
                &response_id,
            )
        }
        Ok(Inbound::Queued) => {
            late_delivery::process(&state, &event_key).await;
            response_sse(
                futures::stream::iter(
                    std::iter::once(created).chain(message_frames(&response_id, None)),
                ),
                &response_id,
            )
        }
        Ok(Inbound::Busy) => {
            let _ = state
                .db
                .collection::<NyxbotEvent>(EVENTS)
                .delete_one(doc! {"_id": &event_key, "turn_id": bson::Bson::Null})
                .await;
            let mut response = problem(StatusCode::CONFLICT, "conversation_in_progress");
            response
                .headers_mut()
                .insert("retry-after", "5".parse().expect("static header"));
            response
        }
        Err(_) => {
            discard_failed_provider_event(&state.db, &event_key).await;
            problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable")
        }
    }
}

async fn responses_with_producers_impl(
    state: AppState,
    producers: Option<
        std::sync::Arc<crate::services::platform_manager_contract::PlatformManagerProducers>,
    >,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Some(value) = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
    {
        provider_refusal::event(value);
    }
    match crate::services::platform_entry_gateway_service::authenticate(&state, &headers).await {
        Ok(Some(authority)) => {
            provider_refusal::owner(authority.owner_id());
            let Some(idempotency) = headers
                .get("idempotency-key")
                .and_then(|value| value.to_str().ok())
                .filter(|value| !value.is_empty() && value.len() <= 256)
            else {
                return problem(StatusCode::BAD_REQUEST, "invalid_request");
            };
            let Ok(request) = serde_json::from_slice::<Value>(&body) else {
                return problem(StatusCode::BAD_REQUEST, "invalid_request");
            };
            return match crate::services::platform_entry_gateway_service::responses(
                &state, authority, &request, producers,
            )
            .await
            {
                Ok(crate::services::platform_entry_gateway_service::GatewayResponsesOutcome::ConversationMissing) => {
                    problem(StatusCode::NOT_FOUND, "conversation_not_found")
                }
                Ok(crate::services::platform_entry_gateway_service::GatewayResponsesOutcome::Dispatched) => {
                    // The shared native delivery claim owns the reply. CMAEG
                    // receives protocol completion without a second source send.
                    let response_id = format!("resp_{}", &sha256_hex(idempotency)[..32]);
                    sse(futures::stream::iter(native_completion_frames(&response_id)))
                }
                Err(error) => provider_refusal::error(error),
            };
        }
        Ok(None) => {}
        Err(error) => return provider_refusal::error(error),
    }
    match provider_event_binding(&state, &headers).await {
        Ok(Some((binding, _))) => return custom_responses(state, binding, headers, body).await,
        Ok(None) => {}
        Err(response) => return response,
    }
    let (row, _, checked) = match provider_channel_with_routes(&state, &headers, false).await {
        Ok(found) => found,
        Err(failure) => {
            return Box::pin(response_read::closed_post(&state, &headers, &body, failure)).await;
        }
    };
    let Some(idempotency) = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty() && value.len() <= 256)
    else {
        return problem(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let Ok(request) = serde_json::from_slice::<Value>(&body) else {
        return problem(StatusCode::BAD_REQUEST, "invalid_request");
    };
    provider_refusal::telegram_group(&row, &request["event_context"]["activity"]);
    provider_refusal::event(
        request["event_context"]["activity"]["event_id"]
            .as_str()
            .unwrap_or(idempotency),
    );
    if row.gateway_source.is_some() {
        return native_responses::respond(
            state,
            row,
            headers.clone(),
            request,
            idempotency,
            checked,
        )
        .await;
    }
    let partition = request["conversation"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    if !valid_partition(&partition) || row.status != "active" {
        return problem(StatusCode::NOT_FOUND, "conversation_not_found");
    }
    provider_refusal::partition(&partition);
    match state
        .db
        .collection::<NyxbotThread>(THREADS)
        .find_one(doc! {"channel_id": &row.id, "partition": &partition})
        .await
    {
        Ok(Some(_)) => provider_refusal::partition_known(),
        Ok(None) => return problem(StatusCode::NOT_FOUND, "conversation_not_found"),
        Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"),
    }
    let text: String = request["input"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|item| item["content"].as_array().into_iter().flatten())
        .filter(|part| part["type"] == "input_text")
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let context = &request["event_context"];
    let activity = &context["activity"];
    let event_id = activity["event_id"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| format!("synthetic_{}", sha256_hex(idempotency)));
    let response_id = dispatch_identity::relay_response(&row.id, idempotency);
    // Synthetic management tests carry no event context: answer without a turn.
    if context.is_null() {
        return sse(futures::stream::iter(
            std::iter::once(json!({"type": "response.created",
                "response": {"id": &response_id, "status": "in_progress"}}))
            .chain(message_frames(&response_id, Some("NyxBot is connected."))),
        ));
    }
    if context["conversation_id"] != json!(partition) || context["activity"].is_null() {
        return problem(StatusCode::BAD_REQUEST, "invalid_request");
    }
    if row.platform == "discord" && !discord_provider_context(&row, context) {
        return problem(StatusCode::BAD_REQUEST, "invalid_request");
    }
    if crate::services::nyxbot_response_recovery::metadata(&request["metadata"]).is_ok() {
        match crate::services::nyxbot_response_recovery::load(&state.db, &row, &response_id).await {
            Ok(Some(stored)) => {
                if stored.request_hash != sha256_hex(request.to_string()) {
                    return problem(StatusCode::CONFLICT, "response_command_changed");
                }
                if let Err(error) = relay_responses::claim_replay(&state, &row, &response_id).await
                {
                    return provider_refusal::error(error);
                }
                return native_responses::stream(state, row, headers.clone(), response_id, None);
            }
            Ok(None) => {}
            Err(_) => {
                return problem(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "response_recovery_unavailable",
                );
            }
        }
    }
    // Durable admission: one turn per idempotency key, context kept verbatim.
    let native_group_event = row.gateway_bot_mentions.enabled
        && activity["source"]["type"] == "nyxid_relay"
        && activity["conversation"]["kind"] == "group";
    let native_source_key = if native_group_event
        && matches!(activity["actor"]["kind"].as_str(), Some("human" | "bot"))
    {
        match crate::services::channel_bot_turn_service::relay_event_key(
            &state.db,
            &row,
            &event_id,
            activity["conversation"]["id"].as_str().unwrap_or_default(),
            activity["actor"]["id"].as_str().unwrap_or_default(),
        )
        .await
        {
            Ok(key) => key,
            Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"),
        }
    } else {
        None
    };
    let event_key = if let Some(key) = native_source_key {
        key
    } else if native_group_event {
        // Native source identity, shared by direct/follow/gateway paths. A
        // changed transport retry key cannot repeat effects or human resets.
        dispatch_identity::followed_event(&row.channel_bot_id, &event_id)
    } else {
        dispatch_identity::dispatch_key(&row.id, idempotency)
    };
    let ciphertext = match serde_json::to_vec(context) {
        Ok(bytes) => match event_record::seal(
            &state.encryption_keys,
            &event_key,
            &row.user_id,
            &[event_record::CONTEXT, &row.id],
            &Zeroizing::new(bytes),
        )
        .await
        {
            Ok(ciphertext) => ciphertext,
            Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"),
        },
        Err(_) => return problem(StatusCode::BAD_REQUEST, "invalid_request"),
    };
    let mut now = Utc::now();
    let retry_digest = sha256_hex(request.to_string());
    let media_text = crate::services::channel_media_events::gateway_text(activity, &row.platform);
    let text = if feature_flag_service::personal_flag_enabled(
        &state.db,
        &row.user_id,
        feature_flag_service::ASSISTANT_CHANNEL_MEDIA_FLAG_KEY,
    )
    .await
    .unwrap_or(false)
    {
        media_text.unwrap_or(&text).to_owned()
    } else {
        text
    };
    let (source_media_declared, media) = if (media_text.is_some()
        || crate::services::channel_media_authority::expanded_relay(canonical_platform(
            &row.platform,
        ))
        || (canonical_platform(&row.platform) == "telegram"
            && activity["actor"]["id"]
                .as_str()
                .is_some_and(|sender| !row.owner_sender_ids.iter().any(|owner| owner == sender))))
        && activity["source"]["type"] == "nyxid_relay"
        && activity["source"]["platform"]
            .as_str()
            .is_some_and(|platform| {
                canonical_platform(platform) == canonical_platform(&row.platform)
            })
        && activity["actor"]["kind"] == "human"
    {
        match Box::pin(media_admission(
            &state,
            &row,
            &event_id,
            activity["conversation"]["id"].as_str().unwrap_or_default(),
            activity["actor"]["id"].as_str().unwrap_or_default(),
            activity["conversation"]["thread_id"].as_str(),
            media_text.is_some()
                || activity["kind"]["attachments"]
                    .as_array()
                    .is_some_and(|items| !items.is_empty()),
        ))
        .await
        {
            Ok(media) => media,
            // A forged stored source is terminal; CMA must not retry it as an outage.
            Err(AppError::Forbidden(_)) => {
                return problem(StatusCode::FORBIDDEN, "media_source_refused");
            }
            Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"),
        }
    } else {
        (0, None)
    };
    // Discord's provider attachment presence predates relay ingestion and must
    // survive disabled/ineligible ingestion. Presence only drives the explicit
    // unavailable-media note; it never authorizes fetching gateway locators.
    let source_media_declared = if row.platform == "discord" {
        source_media_declared.max(
            activity["kind"]["attachments"]
                .as_array()
                .map_or(0, Vec::len),
        )
    } else {
        source_media_declared
    };
    let retention = if media.is_some() {
        ChronoDuration::days(7)
    } else {
        ChronoDuration::hours(EVENT_RETENTION_HOURS)
    };
    let admitted = NyxbotEvent {
        accepted_answer: if activity["source"]["type"] == "nyxid_relay" {
            relay_responses::accepted_answer(&state, &row, &request, &response_id, &event_id, now)
                .await
        } else {
            None
        },
        dispatch_identity: Some(dispatch_identity::admission(&row.id, idempotency)),
        trace_request_id: crate::turn_trace::ingress_request_id(),
        media,
        source_media_declared: Some(source_media_declared),
        native_bot_budget_claimed: false,
        retry_request_sha256: Some(retry_digest.clone()),
        delivery: None,
        resolved_thread_id: None,
        resolved_conversation_id: None,
        id: event_key.clone(),
        channel_id: row.id.clone(),
        user_id: row.user_id.clone(),
        partition: partition.clone(),
        event_id: event_id.clone(),
        relay_message_id: (activity["source"]["type"] == json!("nyxid_relay"))
            .then(|| event_id.clone()),
        custom_binding_id: None,
        event_context_version: event_record::version(&state.encryption_keys),
        event_context_ciphertext: Some(ciphertext),
        status: "running".into(),
        conversation_id: None,
        turn_id: None,
        created_at: now,
        expires_at: now + retention,
    };
    let command = crate::services::nyxbot_response_read::command(&response_id, &request);
    let pending_read = (row.transport == "gateway" && admitted.relay_message_id.is_some())
        .then(|| crate::services::nyxbot_response_read::identity(&row, &admitted, command.clone()));
    let mut newly_admitted = true;
    let mut retry_prefix = None;
    let events = state.db.collection::<NyxbotEvent>(EVENTS);
    if let Err(error) = Box::pin(async {
        if crate::services::channel_adapters::meta::is_meta(&row.platform) {
            crate::services::channel_media_events::insert_meta_response_event(
                &state.db,
                &admitted,
                pending_read.as_ref(),
                &row.channel_bot_id,
            )
            .await
        } else {
            crate::services::channel_media_events::insert_response_event(
                &state.db,
                &admitted,
                pending_read.as_ref(),
            )
            .await
        }
    })
    .await
    {
        if !is_duplicate(&error) {
            return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable");
        }
        newly_admitted = false;
        match crate::services::channel_media_events::record_response_duplicate(
            &state.db,
            &admitted,
            Some(&command),
        )
        .await
        {
            Ok(Some(_)) => {
                return match crate::services::nyxbot_response_read::load(&state.db, &row, &response_id).await {
                    Ok(Some(view)) if view.admitted => response_read::stream(state, row, headers.clone(), response_id, None),
                    Ok(_) => sse(futures::stream::iter(
                        std::iter::once(json!({"type":"response.created","response":{"id":&response_id,"status":"in_progress"}}))
                            .chain(message_frames(&response_id, None)))),
                    Err(error) => provider_refusal::error(error),
                };
            }
            Ok(None) => {}
            Err(AppError::Conflict(code)) => return problem(StatusCode::CONFLICT, &code),
            Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"),
        }
        match dispatch_identity::alias_response(
            &state.db,
            &event_key,
            &row.id,
            &admitted
                .dispatch_identity
                .as_ref()
                .expect("admission identity")
                .keys[0],
            Some(&command),
        )
        .await
        {
            Ok(dispatch_identity::AliasOutcome::Added) => {}
            Ok(dispatch_identity::AliasOutcome::Limit) => {
                return problem(StatusCode::CONFLICT, "dispatch_alias_limit");
            }
            Ok(dispatch_identity::AliasOutcome::Missing) => {
                return problem(StatusCode::CONFLICT, "dispatch_identity_conflict");
            }
            Err(AppError::Conflict(code)) => {
                return problem(StatusCode::CONFLICT, &code);
            }
            Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"),
        }
        match crate::services::nyxbot_response_read::load(&state.db, &row, &response_id).await {
            Ok(Some(view)) if view.admitted => {
                return response_read::stream(state, row, headers.clone(), response_id, None);
            }
            Ok(Some(view)) if view.retryable => {
                retry_prefix = view.payload.frames.into_iter().next()
            }
            Ok(Some(_)) => return provider_in_progress(),
            Ok(None) => {}
            Err(error) => return provider_refusal::error(error),
        }
        // Only an identical, verified human request that previously started
        // no turn may resume. Keep its original budget claim and deadline;
        // concurrent retries contend on this transition before any turn work.
        let resumed = if activity["actor"]["kind"] == "human" {
            let mut resume = doc! {"status":"resuming"};
            if retry_prefix.is_some() {
                resume.insert("response_read_admitted", true);
            }
            events
                .find_one_and_update(
                    doc! {"_id": &event_key, "channel_id": &row.id, "user_id": &row.user_id,
                    "status": "retryable", "native_bot_budget_claimed": true,
                    "retry_request_sha256": &retry_digest, "turn_id": bson::Bson::Null,
                    "expires_at": {"$gt": bson::DateTime::from_chrono(now)}},
                    doc! {"$set": resume},
                )
                .await
        } else {
            Ok(None)
        };
        match resumed {
            Ok(Some(prior)) => now = prior.created_at,
            Ok(None) => return replay(&state, &row, &headers, &event_key, &response_id).await,
            Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"),
        }
    }
    if newly_admitted && matches!(activity["actor"]["kind"].as_str(), Some("human" | "bot")) {
        let source_unavailable =
            match gateway_relay_guest_selector_unavailable(&state.db, &row, activity).await {
                Ok(unavailable) => unavailable,
                Err(error) => {
                    discard_failed_provider_event(&state.db, &event_key).await;
                    return provider_refusal::error(error);
                }
            };
        if let Err(error) = capture_hosted_guest_admission(
            &state,
            &row,
            &event_key,
            Some(&checked),
            source_unavailable,
        )
        .await
        {
            discard_failed_provider_event(&state.db, &event_key).await;
            return provider_refusal::error(error);
        }
    }
    let prepared = if retry_prefix.is_some() {
        relay_responses::Prepared::default()
    } else {
        match relay_responses::prepare(&state, &row, &admitted, &request, &response_id).await {
            Ok(stored) => stored,
            Err(_) => {
                discard_failed_provider_event(&state.db, &event_key).await;
                return problem(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "response_recovery_unavailable",
                );
            }
        }
    };
    if let Some(stored) = prepared.stored {
        let task_state = state.clone();
        let task_row = row.clone();
        let task_response = response_id.clone();
        crate::turn_trace::spawn(async move {
            let _ = Box::pin(dispatch_relay_response(
                task_state,
                task_row,
                request,
                text,
                partition,
                event_key,
                task_response,
                now,
                Some(stored),
                None,
                false,
            ))
            .await;
        });
        return native_responses::stream(state, row, headers.clone(), response_id, None);
    }
    let mut mapped = retry_prefix.is_some();
    let prefix = if newly_admitted {
        match crate::services::nyxbot_response_read::admit(&state.db, &row, &admitted, command)
            .await
        {
            Ok(Some(mapping)) => {
                mapped = true;
                if admitted.accepted_answer.is_some()
                    || relay_responses::accepts_prefix(&state, &row, &request, prepared.discovery)
                        .await
                {
                    Some(
                        crate::services::nyxbot_response_recovery::Payload::new(
                            &response_id,
                            &mapping.conversation_id,
                            mapping.commands[0].metadata.clone(),
                        )
                        .frames
                        .remove(0),
                    )
                } else {
                    None
                }
            }
            Ok(_) => None,
            Err(error) => {
                discard_failed_provider_event(&state.db, &event_key).await;
                return provider_refusal::error(error);
            }
        }
    } else if retry_prefix.is_some()
        && (admitted.accepted_answer.is_some()
            || relay_responses::accepts_prefix(&state, &row, &request, None).await)
    {
        retry_prefix
    } else {
        None
    };
    Box::pin(dispatch_relay_response(
        state,
        row,
        request,
        text,
        partition,
        event_key,
        response_id,
        now,
        None,
        prefix,
        mapped,
    ))
    .await
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_relay_response(
    state: AppState,
    row: NyxbotChannel,
    request: Value,
    text: String,
    partition: String,
    event_key: String,
    response_id: String,
    now: chrono::DateTime<Utc>,
    stored: Option<crate::models::nyxbot_gateway_response::GatewayResponse>,
    prefix: Option<Value>,
    mapped: bool,
) -> Response {
    let context = &request["event_context"];
    let activity = &context["activity"];
    let event_id = activity["event_id"].as_str().unwrap_or_default();
    let events = state.db.collection::<NyxbotEvent>(EVENTS);
    let sender_id = activity["actor"]["id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let display = activity["actor"]["display_name"]
        .as_str()
        .filter(|name| !name.trim().is_empty())
        .map(str::to_owned);
    let sender_kind = match activity["actor"]["kind"].as_str() {
        Some("human") => crate::models::channel_thread::ThreadSenderKind::Human,
        Some("bot") => crate::models::channel_thread::ThreadSenderKind::Bot,
        _ => crate::models::channel_thread::ThreadSenderKind::Unknown,
    };
    let telegram_input = (canonical_platform(&row.platform) == "telegram")
        .then(|| &activity["telegram_input"])
        .filter(|input| {
            input["version"] == 1
                && input["message"].is_object()
                && serde_json::to_vec(&input["message"]).is_ok_and(|v| v.len() <= 64 * 1024)
        });
    let (original_message, media) = if canonical_platform(&row.platform) != "telegram" {
        (true, Vec::new())
    } else if activity["source"]["type"] == "nyxid_relay" {
        match crate::services::telegram_input::relay_input(
            &state.db,
            &row.channel_bot_id,
            &row.route_api_key_id,
            event_id,
            &sender_id,
        )
        .await
        {
            Ok(input) => input,
            Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"),
        }
    } else {
        (
            telegram_input.is_some_and(|input| input["original"] == true),
            telegram_input
                .map(|input| crate::services::telegram_input::attachments(&input["message"]))
                .unwrap_or_default(),
        )
    };
    let mut text = telegram_input
        .map(|input| crate::services::telegram_input::content(&input["message"]))
        .filter(|text| !text.is_empty())
        .unwrap_or(text);
    if text.is_empty() && !media.is_empty() {
        text = crate::services::telegram_input::ATTACHMENT_ONLY.into();
    }
    let human = sender_kind == crate::models::channel_thread::ThreadSenderKind::Human;
    // Admission includes chat reconciliation and turn preparation. Keep that
    // large future off the provider handler's stack as the protocol grows.
    let mut thread_reply = false;
    let inbound = Box::pin(gateway_inbound(
        &state,
        &row,
        &partition,
        activity,
        context["event_ref"].as_str(),
        &Sender {
            source_message: None,
            truncated_original_bytes: None,
            guest_facts: Default::default(),
            guest_mode: None,
            native_discord_activity: None,
            original_kind: None,
            media,
            kind: sender_kind,
            original_message,
            owner_eligible: true,
            id: &sender_id,
            display_name: display.as_deref(),
        },
        &text,
        human,
        &event_key,
        &mut thread_reply,
    ))
    .await;
    if let Some(stored) = stored {
        relay_responses::settle_admission(&state, &stored, &inbound, thread_reply).await;
        return StatusCode::ACCEPTED.into_response();
    }
    if mapped
        && matches!(
            &inbound,
            Ok(Inbound::Turn(_) | Inbound::Queued | Inbound::Reply(_) | Inbound::Silent(_))
        )
        && let Err(error) = crate::services::nyxbot_response_read::freeze_thread(
            &state.db,
            &event_key,
            thread_reply,
        )
        .await
    {
        return provider_refusal::error(error);
    }
    let finish = |status: &'static str, conversation: Option<String>| {
        let state = state.clone();
        let event_key = event_key.clone();
        async move {
            // Messages no turn answered (e.g. group chatter) keep no content.
            let _ = state
                .db
                .collection::<NyxbotEvent>(EVENTS)
                .update_one(
                    unaccepted_provider_event(&event_key),
                    doc! {"$set": {"status": status, "conversation_id": conversation},
                    "$unset": {
                        "event_context_ciphertext": "",
                        "event_context_version": "",
                    }},
                )
                .await;
        }
    };
    let conforming = prefix.is_some();
    let mut created = prefix.unwrap_or_else(|| {
        json!({"type": "response.created",
        "response": {"id": &response_id, "status": "in_progress"}})
    });
    if thread_reply {
        created["response"]["thread_reply"] = json!(true);
    }
    let response_header = response_id.clone();
    let mut response = match inbound {
        Ok(Inbound::Queued) => {
            // Queue admission and the original target were committed together.
            late_delivery::process(&state, &event_key).await;
            sse(futures::stream::iter(
                std::iter::once(created).chain(message_frames(&response_id, None)),
            ))
        }
        Ok(Inbound::Reply(text)) if conforming => {
            match Box::pin(response_read::reply(
                state.clone(),
                &row,
                event_key.clone(),
                response_id,
                created,
                text,
                thread_reply,
            ))
            .await
            {
                Ok(response) => response,
                Err(error) => provider_refusal::error(error),
            }
        }
        Ok(Inbound::Reply(text)) => {
            if text.followed.is_some() {
                if let Err(error) = Box::pin(response_read::record_reply(
                    &state.db,
                    &row,
                    &event_key,
                    &response_id,
                    &text,
                    doc! {"status":"refused"},
                ))
                .await
                {
                    return provider_refusal::error(error);
                }
            } else {
                finish("refused", None).await;
            }
            sse(futures::stream::iter(
                std::iter::once(created).chain(message_frames(&response_id, Some(&text))),
            ))
        }
        Ok(Inbound::Silent(_)) => {
            finish("refused", None).await;
            sse(futures::stream::iter(
                std::iter::once(created).chain(message_frames(&response_id, None)),
            ))
        }
        Ok(Inbound::Busy) => {
            // Let the gateway retry this same event after the running turn.
            let _ = events
                .delete_one({
                    let mut filter = unaccepted_provider_event(&event_key);
                    filter.insert("native_bot_budget_claimed", doc! {"$ne": true});
                    filter
                })
                .await;
            if human {
                // Busy proves this event started no turn. Retain the reset
                // claim so retries cannot refill automated hops again.
                let _ = events
                    .update_one(
                        {
                            let mut filter = unaccepted_provider_event(&event_key);
                            filter.insert("native_bot_budget_claimed", true);
                            filter
                        },
                        // No response has been accepted. An old replica may
                        // choose stored recovery when it resumes this request.
                        doc! {"$set": {"status": "retryable"},
                        "$unset":{"response_read_admitted":""}},
                    )
                    .await;
            }
            let mut response = problem(StatusCode::CONFLICT, "conversation_in_progress");
            response
                .headers_mut()
                .insert("retry-after", "5".parse().expect("static header"));
            response
        }
        Ok(Inbound::Turn(turn)) => {
            late_delivery::provider_stream(state, event_key, response_id, created, turn, now)
        }
        Err(_) => {
            discard_failed_provider_event(&state.db, &event_key).await;
            problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable")
        }
    };
    if conforming && response.status() == StatusCode::OK {
        response.headers_mut().insert(
            "x-cma-response-id",
            response_header.parse().expect("response identity"),
        );
    }
    response
}

/// Only pre-acceptance provider failures may discard source metadata. A
/// committed queue admission or turn binding wins over any later handler error.
fn unaccepted_provider_event(event: &str) -> bson::Document {
    doc! {"_id": event, "status": {"$in": ["running", "resuming"]},
    "turn_id": bson::Bson::Null}
}

async fn discard_failed_provider_event(db: &mongodb::Database, event: &str) {
    let events = db.collection::<NyxbotEvent>(EVENTS);
    let mut discard = unaccepted_provider_event(event);
    discard.insert("native_bot_budget_claimed", doc! {"$ne": true});
    let _ = events.delete_one(discard).await;
    let mut fail = unaccepted_provider_event(event);
    fail.insert("native_bot_budget_claimed", true);
    let _ = events
        .update_one(
            fail,
            doc! {"$set": {"status": "failed"}, "$unset": {
                "event_context_ciphertext": "",
                "event_context_version": "",
            }},
        )
        .await;
}

/// Validate the existing provider Activity envelope without choosing how the
/// gateway obtains Discord events. The authenticated provider supplies actor and
/// address evidence; display names and rendered text never establish identity.
fn discord_provider_context(row: &NyxbotChannel, context: &Value) -> bool {
    use crate::services::discord_gateway::valid_message_id as snowflake;
    let activity = &context["activity"];
    let conversation = &activity["conversation"];
    let thread = &conversation["thread_id"];
    row.transport == "gateway"
        && activity["source"]["platform"] == "discord"
        && (activity["source"]["type"] != "nyxid_relay"
            || activity["source"]["route_id"].as_str() == row.route_id.as_deref())
        && row
            .gateway_channel_id
            .as_deref()
            .is_some_and(|id| context["channel_id"].as_str() == Some(id))
        && activity["event_id"]
            .as_str()
            .is_some_and(|id| !id.is_empty() && id.len() <= 256)
        && context["event_ref"]
            .as_str()
            .is_some_and(|s| !s.is_empty() && s.len() <= 4096)
        && activity["kind"]["type"] == "message"
        && activity["kind"]["attachments"]
            .as_array()
            .is_none_or(|items| items.len() <= 32)
        && matches!(
            conversation["kind"].as_str(),
            Some("private" | "group" | "channel")
        )
        && conversation["id"].as_str().is_some_and(snowflake)
        && (thread.is_null()
            || (conversation["kind"] != "private" && thread.as_str().is_some_and(snowflake)))
        && (!matches!(activity["actor"]["kind"].as_str(), Some("human" | "bot"))
            || activity["actor"]["id"].as_str().is_some_and(snowflake))
}

/// Record the chat and its event reference, then apply shared sender policy.
#[allow(clippy::too_many_arguments)]
async fn gateway_inbound(
    state: &AppState,
    row: &NyxbotChannel,
    partition: &str,
    activity: &Value,
    event_ref: Option<&str>,
    sender: &Sender<'_>,
    text: &str,
    human: bool,
    event_key: &str,
    thread_reply: &mut bool,
) -> AppResult<Inbound> {
    let source = admission_diagnostics::gateway_source(state, row, activity, event_key).await?;
    let facts = if let Some(source) = &source {
        crate::services::nyxbot_admission_service::begin(&state.db, row, source, event_key).await?
    } else {
        None
    };
    let verified_address = facts.filter(|f| f.discord_gateway.is_some()).map(|f| {
        matches!(
            f.address,
            crate::models::channel_thread::ThreadAddress::Mention
                | crate::models::channel_thread::ThreadAddress::ReplyToBot
        )
    });
    let result = Box::pin(gateway_inbound_inner(
        state,
        row,
        partition,
        activity,
        event_ref,
        sender,
        text,
        human,
        event_key,
        thread_reply,
        verified_address,
    ))
    .await;
    if let Some(source) = &source {
        let completed =
            admission_diagnostics::outcome(state, row, source, result.as_ref().map_err(|_| ()))
                .await?;
        if let Some(code) = completed
            && activity["conversation"]["kind"] == "group"
            && row.platform == "telegram"
            && row.gateway_source.is_none()
            && row.transport == "gateway"
        {
            admission_diagnostics::telegram_group_outcome(state, row, source, activity, code).await;
        }
    }
    if row.platform == "whatsapp" && activity["conversation"]["kind"] == "private" {
        if row.gateway_source.is_some() {
            admission_diagnostics::native_whatsapp_outcome(
                state,
                row,
                result.as_ref().map_err(|_| ()),
            )
            .await;
        }
        if matches!(result, Ok(Inbound::Busy)) {
            let language =
                crate::services::channel_notices::chat_language(&state.db, &row.id, partition)
                    .await?;
            return Ok(Inbound::Reply(Notice::NativeBusy.text(language).into()));
        }
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn gateway_inbound_inner(
    state: &AppState,
    row: &NyxbotChannel,
    partition: &str,
    activity: &Value,
    event_ref: Option<&str>,
    sender: &Sender<'_>,
    text: &str,
    human: bool,
    event_key: &str,
    thread_reply: &mut bool,
    verified_address: Option<bool>,
) -> AppResult<Inbound> {
    let conversation = &activity["conversation"];
    let kind = if row.platform == "discord" && conversation["kind"] != "private" {
        "group"
    } else {
        chats::chat_kind(conversation["kind"].as_str().unwrap_or("private"))
    };
    let thread_id = conversation["thread_id"].as_str();
    // Discord threads are addressable channels themselves. Preserve the relay
    // partition whether the provider supplies the parent or child as chat ID.
    let chat_id = (row.platform == "discord")
        .then_some(thread_id)
        .flatten()
        .or_else(|| conversation["id"].as_str())
        .unwrap_or_default();
    use crate::models::channel_thread::ThreadSenderKind;
    if sender.id.is_empty() || sender.kind == ThreadSenderKind::Unknown {
        return Ok(Inbound::Silent("refused_sender"));
    }
    if row.platform == "discord" && row.gateway_bot_id.as_deref() == Some(sender.id) {
        return Ok(Inbound::Silent("refused_self_bot"));
    }
    if sender.kind == ThreadSenderKind::Bot {
        let bot = channel_bot_service::get_bot(&state.db, &row.channel_bot_id).await?;
        if !row.gateway_bot_mentions.enabled
            || kind != "group"
            || activity["kind"]["mentions_bot"] != true
            || !chats::foreign_bot(&bot, row.gateway_bot_id.as_deref(), sender.id)
        {
            return Ok(Inbound::Silent("refused_policy"));
        }
    }
    let native_evidence = if row.gateway_source.is_some() && row.platform == "discord" {
        Some(Box::pin(native_discord::evidence(state, row, activity, event_key)).await?)
    } else {
        None
    };
    let display_name = native_evidence
        .as_ref()
        .and_then(|evidence| evidence.sender_display_name.as_deref())
        .or_else(|| sender.display_name.filter(|name| !name.trim().is_empty()));
    if let Some(evidence) = &native_evidence
        && let Some(message) = evidence.source_message.as_deref()
        && let Some(result) = Box::pin(thread_follow::inbound_impl(
            state,
            row,
            &json!({"conversation":{"type":kind},"sender":{"display_name":display_name}}),
            message,
            text,
            None,
            event_key,
            true,
        ))
        .await?
    {
        *thread_reply = true;
        return Ok(result);
    }
    let receiver_known = if row.platform == "discord" {
        row.gateway_bot_id
            .as_deref()
            .is_some_and(crate::services::discord_gateway::valid_message_id)
    } else {
        !matches!(canonical_platform(&row.platform), "lark" | "feishu")
            || row
                .gateway_bot_id
                .as_deref()
                .is_some_and(|id| id.starts_with("ou_") && id.len() > 3)
    };
    if receiver_known
        && crate::services::channel_thread_service::gateway::candidate(row, activity)
        && let Some(result) = Box::pin(thread_follow::gateway_inbound(
            state, row, activity, text, event_key,
        ))
        .await?
    {
        *thread_reply = true;
        return Ok(result);
    }
    let chat_partition = if kind == "private" {
        // A bot moved from NyxID's relay keeps the chat's thread. The gateway
        // copies the actor and chat IDs from NyxID's relay payload (and Lark's
        // topic from the same `message.thread_id`), so they match the relay's.
        chats::adopt_relay_chat(state, row, partition, chat_id, sender.id, thread_id).await?;
        partition.to_owned()
    } else {
        chats::group_partition(chat_id, thread_id)
    };
    let relay_message_id = (activity["source"]["type"] == json!("nyxid_relay"))
        .then(|| activity["event_id"].as_str().unwrap_or_default().to_owned());
    let chat = if sender.kind == ThreadSenderKind::Bot {
        let Some(chat) = chats::existing_bot_chat(state, row, &chat_partition).await? else {
            return Ok(Inbound::Silent("refused_policy"));
        };
        chat
    } else {
        Box::pin(chats::record_chat_with_relay(
            state,
            row,
            &chat_partition,
            &chats::ChatFacts {
                kind,
                chat_id: chat_id.to_owned(),
                thread_id: thread_id.map(str::to_owned),
                owner: human && row.owner_sender_ids.iter().any(|id| id == sender.id),
                title: (kind == "private")
                    .then(|| chats::private_title(row, sender.id, display_name)),
            },
            None,
            relay_message_id.as_deref(),
        ))
        .await?
    };
    if crate::services::channel_listening::enabled(row, &chat) {
        let attachments = activity
            .pointer("/kind/attachments")
            .unwrap_or(&activity["attachments"]);
        return Box::pin(listen(
            state,
            row,
            &chat,
            sender,
            text,
            event_key,
            attachments,
        ))
        .await;
    }
    if human {
        chats::spawn_title_lookup(state, row, &chat);
    }
    // Keep the exact private-chat mapping for a later flag-off return to
    // the relay; no mentioned names, sender IDs or message content are added.
    let mut metadata = doc! {};
    if matches!(row.platform.as_str(), "telegram" | "telegram-new") {
        use crate::models::channel_thread::TelegramTopic;
        let topic = match crate::services::channel_adapters::telegram::gateway_topic_id(
            &row.platform,
            activity,
        ) {
            Some(id) => TelegramTopic::Topic { id },
            None => TelegramTopic::Chat,
        };
        metadata.insert(
            "telegram_topic",
            bson::to_bson(&topic)
                .map_err(|_| AppError::Internal("Invalid outbound topic".into()))?,
        );
    }
    if kind == "private" && human && !sender.id.is_empty() {
        metadata.insert(
            "relay_partition",
            chats::direct_partition(chat_id, sender.id, thread_id),
        );
    }
    let _ = Box::pin(crate::services::nyxbot_thread_reference::record_activity(
        &state.db,
        &state.encryption_keys,
        &chat,
        metadata,
        event_ref,
        relay_message_id.as_deref(),
    ))
    .await;
    // Only legacy admission implies addressing. A gateway may already have
    // accepted broader thread admission before its acknowledgement is stored.
    // Versioned facts must use explicit evidence even during that window.
    let addressed = if let Some(evidence) = &native_evidence {
        Some(evidence.addressed)
    } else if let Some(addressed) = verified_address {
        let reply = if !addressed && let Some(message) = activity["event_id"].as_str() {
            chats::gateway_replies_to_bot(state, row, chat_id, message).await?
        } else {
            false
        };
        Some(addressed || reply)
    } else if !human {
        Some(activity["kind"]["mentions_bot"] == true)
    } else {
        Some(
            kind == "private"
                || (receiver_known && activity["kind"]["mentions_bot"] == true)
                || (receiver_known
                    && human
                    && row.platform != "discord"
                    && row.gateway_groups.as_deref() != Some("all")
                    && activity["thread"].is_null()
                    && !row
                        .gateway_threads
                        .follow_chat_ids
                        .iter()
                        .any(|id| id == chat_id))
                || match activity["event_id"].as_str() {
                    Some(message_id) => {
                        chats::gateway_replies_to_bot(state, row, chat_id, message_id).await?
                    }
                    None => false,
                },
        )
    };
    let mut sender = sender.clone();
    sender.display_name = display_name;
    sender.source_message = if activity["source"]["type"] == "nyxid_relay"
        && activity["source"]["route_id"].as_str() == row.route_id.as_deref()
        && activity["source"]["platform"]
            .as_str()
            .is_some_and(|platform| {
                canonical_platform(platform) == canonical_platform(&row.platform)
            }) {
        crate::services::channel_turn_context::relay_source_message(
            &state.db,
            row,
            activity["event_id"].as_str().unwrap_or_default(),
            conversation["id"].as_str().unwrap_or_default(),
            sender.id,
            thread_id,
        )
        .await
    } else {
        None
    };
    if native_evidence
        .as_ref()
        .is_some_and(|evidence| evidence.guest_sender_verified)
    {
        sender.guest_facts.sender_id = Some(sender.id);
        sender.guest_facts.shared_room_verified = native_evidence
            .as_ref()
            .is_some_and(|evidence| evidence.guest_shared_room_verified);
    }
    if row.gateway_source.is_some() && row.platform == "discord" && kind == "private" {
        sender.native_discord_activity = Some(activity);
    }
    Box::pin(inbound_message(
        state, row, &chat, &sender, text, addressed, event_key,
    ))
    .await
}

fn is_duplicate(error: &mongodb::error::Error) -> bool {
    matches!(error.kind.as_ref(), mongodb::error::ErrorKind::Write(
        mongodb::error::WriteFailure::WriteError(write)) if write.code == 11000)
}

fn provider_in_progress() -> Response {
    let mut response = problem(StatusCode::CONFLICT, "conversation_in_progress");
    response
        .headers_mut()
        .insert("retry-after", "5".parse().expect("static header"));
    response
}

async fn replay(
    state: &AppState,
    row: &NyxbotChannel,
    headers: &HeaderMap,
    event_key: &str,
    response_id: &str,
) -> Response {
    match crate::services::nyxbot_response_read::load(&state.db, row, response_id).await {
        Ok(Some(view)) if view.admitted => {
            return response_read::stream(
                state.clone(),
                row.clone(),
                headers.clone(),
                response_id.into(),
                None,
            );
        }
        Ok(Some(_)) => return provider_in_progress(),
        Ok(None) => {}
        Err(error) => return provider_refusal::error(error),
    }
    let event = state
        .db
        .collection::<NyxbotEvent>(EVENTS)
        .find_one(doc! {"_id": event_key, "channel_id": &row.id})
        .await
        .ok()
        .flatten();
    let created = json!({"type": "response.created",
        "response": {"id": response_id, "status": "in_progress"}});
    match event.map(|event| event.status) {
        Some(status) if matches!(status.as_str(), "running" | "resuming" | "retryable") => {
            provider_in_progress()
        }
        // The answer was already produced; a lost stream is not re-run.
        _ => sse(futures::stream::iter(
            std::iter::once(created).chain(message_frames(response_id, None)),
        )),
    }
}

/// Replay a custom source's terminal result without admitting another turn.
/// Custom events use the ordinary assistant history as their bounded result
/// store, so this path never persists or returns the producer credential or
/// the original event payload.
async fn custom_replay(state: &AppState, event_key: &str, response_id: &str) -> Response {
    let event = state
        .db
        .collection::<NyxbotEvent>(EVENTS)
        .find_one(doc! {"_id": event_key, "custom_binding_id": {"$exists": true}})
        .await
        .ok()
        .flatten();
    let created = json!({"type": "response.created",
        "response": {"id": response_id, "status": "in_progress"}});
    let Some(event) = event else {
        return problem(StatusCode::NOT_FOUND, "event_not_found");
    };
    if matches!(event.status.as_str(), "running" | "resuming" | "queued") {
        let mut response = problem(StatusCode::CONFLICT, "conversation_in_progress");
        response
            .headers_mut()
            .insert("retry-after", "5".parse().expect("static header"));
        return response;
    }
    let text = match (&event.conversation_id, &event.turn_id) {
        (Some(conversation_id), Some(turn_id)) => state
            .db
            .collection::<crate::models::assistant_message::AssistantMessage>(
                crate::models::assistant_message::COLLECTION_NAME,
            )
            .find_one(doc! {
                "user_id": &event.user_id,
                "conversation_id": conversation_id,
                "turn_id": turn_id,
                "role": "assistant",
            })
            .await
            .ok()
            .flatten()
            .filter(|message| message.status == "completed")
            .map(|message| message.text),
        _ => None,
    };
    if let Some(hosted) = late_delivery::HostedReply::for_event(&event) {
        let state = state.clone();
        let event_key = event.id;
        let response_key = response_id.to_owned();
        return response_sse(
            async_stream::stream! {
                yield created;
                for frame in message_frames(&response_key, text.as_deref()) {
                    if late_delivery::frame_has_answer(&frame)
                        && !late_delivery::hosted_stream_allowed(&state, &event_key, &hosted).await
                    {
                        for frame in message_frames(&response_key, None) { yield frame; }
                        return;
                    }
                    yield frame;
                }
            },
            response_id,
        );
    }
    response_sse(
        futures::stream::iter(
            std::iter::once(created).chain(message_frames(response_id, text.as_deref())),
        ),
        response_id,
    )
}

/// The requester already consumed the signed receipt and saved the
/// transcript. Send only to its verified private route, never the current
/// home preference or an unrelated active turn's source.
pub(crate) async fn workspace_question(
    state: &AppState,
    row: &crate::models::assistant_conversation::AssistantConversation,
    origin: &ChannelOrigin,
    text: &str,
    receipt: &str,
) {
    let mut decision = supplemental::Decision::new(supplemental::Purpose::WorkspaceQuestion);
    decision.question_receipt = Some(receipt.to_owned());
    let _ = deliver_from_source(state, row, origin, text, None, decision, None).await;
}

pub(crate) async fn deliver_machine_control_notice(
    state: &AppState,
    row: &crate::models::assistant_conversation::AssistantConversation,
    text: &str,
    request_id: &str,
    revision: i64,
) {
    // A channel thread answers its chat; the owner's own thread answers the
    // chat they last wrote from.
    let Some(origin) = row.channel.as_ref().or(row.reply_channel.as_ref()) else {
        return;
    };
    let mut decision = supplemental::Decision::new(supplemental::Purpose::MachineDesktopNotice);
    decision.machine_control = Some((request_id.to_owned(), revision));
    let source = row.active_turn.as_ref().map(|turn| {
        crate::services::channel_supplemental_delivery::ResultSource::capture(turn, origin)
    });
    let _ = deliver_from_source(state, row, origin, text, None, decision, source).await;
}

/// The chat a conversation may deliver to: its own channel thread's chat,
/// or (for the owner's own thread) one of the owner's verified private chats
/// that now answers into it. Anything else (a relinked chat, a group) gets
/// nothing, whatever an older replica may have recorded.
pub(crate) async fn delivery_target(
    state: &AppState,
    row: &crate::models::assistant_conversation::AssistantConversation,
    origin: &ChannelOrigin,
) -> AppResult<Option<(NyxbotChannel, NyxbotThread)>> {
    crate::services::channel_turn_delivery::target(&state.db, row, origin).await
}

/// Deliver `text` from the conversation `row` to one chat. Best effort.
#[cfg_attr(not(test), allow(dead_code))]
pub async fn deliver_to(
    state: &AppState,
    row: &crate::models::assistant_conversation::AssistantConversation,
    origin: &ChannelOrigin,
    text: &str,
    images: Option<&images::ImageSendPlan>,
) {
    deliver_to_for(
        state,
        row,
        origin,
        text,
        images,
        supplemental::Purpose::TeamResult,
    )
    .await;
}

pub async fn deliver_to_for(
    state: &AppState,
    row: &crate::models::assistant_conversation::AssistantConversation,
    origin: &ChannelOrigin,
    text: &str,
    images: Option<&images::ImageSendPlan>,
    purpose: supplemental::Purpose,
) {
    deliver_to_for_turn(
        state,
        row,
        origin,
        text,
        images,
        purpose,
        row.active_turn.as_ref(),
    )
    .await;
}

pub(super) async fn deliver_to_for_turn(
    state: &AppState,
    row: &crate::models::assistant_conversation::AssistantConversation,
    origin: &ChannelOrigin,
    text: &str,
    images: Option<&images::ImageSendPlan>,
    purpose: supplemental::Purpose,
    turn: Option<&crate::models::assistant_conversation::ActiveTurn>,
) {
    let source = turn.map(|turn| {
        crate::services::channel_supplemental_delivery::ResultSource::capture(turn, origin)
    });
    let decision = supplemental::Decision::new(purpose);
    let _ = deliver_from_source(state, row, origin, text, images, decision, source).await;
}

// Keep large future construction out of the caller's debug poll frame.
#[inline(never)]
fn box_nyxbot_future<F: std::future::Future>(make: impl FnOnce() -> F) -> std::pin::Pin<Box<F>> {
    Box::pin(make())
}

pub(crate) async fn deliver_supervisor_review(
    state: &AppState,
    request: &crate::models::approval_request::ApprovalRequest,
    review: &crate::services::supervisor_write::PreparedReview,
) -> AppResult<bool> {
    use crate::services::supervisor_write;
    supervisor_write::before_review(&state.db, request).await?;
    let binding = request
        .supervisor_write
        .as_deref()
        .ok_or(AppError::AssistantTurnRequired)?;
    let text = supervisor_write::review_text(request, review);
    match box_nyxbot_future(|| {
        supervisor_review(state, &binding.source.channel, &request.id, &text)
    })
    .await
    {
        Ok(()) => {}
        Err(AppError::Conflict(reason)) if reason == "supervisor_review_not_sent" => {
            supervisor_write::before_review(&state.db, request).await?;
            return Ok(false);
        }
        Err(error) => return Err(error),
    }
    supervisor_write::confirm_review(&state.db, request).await?;
    Ok(true)
}

/// Complete reviews use a fixed authenticated event, never a latest-chat fallback.
pub(crate) async fn supervisor_review(
    state: &AppState,
    source: &crate::models::execution_permission_channel::ChannelSource,
    request_id: &str,
    text: &str,
) -> AppResult<()> {
    let mut session = state.db.client().start_session().await?;
    let rows = crate::services::execution_permission_channel::validate_supervisor(
        &state.db,
        &mut session,
        source,
        false,
    )
    .await?;
    let origin = &rows
        .event
        .delivery
        .as_ref()
        .ok_or(AppError::AssistantTurnRequired)?
        .origin;
    let row = engine::get(&state.db, &source.actor_user_id, &source.conversation_id).await?;
    let mut decision = supplemental::Decision::new(supplemental::Purpose::SupervisorReview);
    decision.saved_result = true;
    decision.supervisor_occurrence = Some(format!("supervisor-write-review:{request_id}"));
    deliver_from_source(
        state,
        &row,
        origin,
        text,
        None,
        decision,
        Some(crate::services::channel_supplemental_delivery::ResultSource::supervisor(source)),
    )
    .await
}

async fn deliver_from_source(
    state: &AppState,
    row: &crate::models::assistant_conversation::AssistantConversation,
    origin: &ChannelOrigin,
    text: &str,
    images: Option<&images::ImageSendPlan>,
    mut decision: supplemental::Decision,
    source: Option<crate::services::channel_supplemental_delivery::ResultSource>,
) -> AppResult<()> {
    if crate::services::channel_guest_access::is_hosted_conversation(&row.id) {
        return Ok(());
    }
    if crate::services::channel_listening::suppressed(
        &state.db,
        &origin.nyxbot_channel_id,
        &origin.partition,
    )
    .await?
    {
        return Ok(());
    }
    let purpose = decision.purpose;
    let turn_id = source.as_ref().map(|source| source.turn_id.clone());
    decision.turn.clone_from(&turn_id);
    decision.event = source
        .as_ref()
        .and_then(|binding| binding.event_id.clone())
        .or_else(|| origin.native_event_id.clone());
    decision.source = source;
    let trace = turn_id
        .as_deref()
        .and_then(crate::turn_trace::TurnContext::for_turn);
    crate::turn_trace::scope(trace, async {
        // Boxed: the image and platform sends make this future large, and it is
        // awaited deep inside turn settlement.
        let result: AppResult<()> = Box::pin(async {
            let fixed = match purpose {
                supplemental::Purpose::CheckingNotice => Some(Notice::Checking),
                supplemental::Purpose::CapacityNotice => Some(Notice::Pending),
                _ => None,
            };
            let text = if let Some(notice) = fixed {
                notice.text(
                    crate::services::channel_notices::chat_language(
                        &state.db,
                        &origin.nyxbot_channel_id,
                        &origin.partition,
                    )
                    .await?,
                )
            } else {
                text
            };
            if origin.thread.is_some() {
                let image_turn = images.and_then(|plan| {
                    turn_id.as_deref().map(|turn_id| images::ImageTurn {
                        plan,
                        turn_id,
                        app_visible: !row.guest_turn && row.channel.is_none(),
                    })
                });
                return thread_follow::send_supplemental(
                    state,
                    &row.user_id,
                    origin,
                    &row.id,
                    text,
                    image_turn,
                    &mut decision,
                )
                .await;
            }
            let Some((channel, thread)) = delivery_target(state, row, origin).await? else {
                decision.skip(supplemental::Reason::NoDestination);
                return Ok(());
            };
            if origin.native_event_id.is_some() && channel.gateway_source.is_none() {
                return Err(AppError::NotFound("Native reply source unavailable".into()));
            }
            let mut bound_anchor = None;
            if decision.saved_result && channel.gateway_source.is_none() {
                use crate::services::channel_supplemental_delivery::{Source, source_for};
                match source_for(&state.db, &row.id, origin, decision.source.as_ref()).await? {
                    Source::Event(event) => {
                        bound_anchor = supplemental::event_anchor(
                            state,
                            &event,
                            &channel,
                            &thread,
                            &mut decision,
                        )
                        .await?;
                        if bound_anchor.is_none() {
                            return Ok(());
                        }
                    }
                    Source::Missing => {
                        decision.skip(supplemental::Reason::MissingAnchor);
                        return Ok(());
                    }
                    Source::Unbound if decision.supervisor_occurrence.is_some() => {
                        decision.skip(supplemental::Reason::MissingAnchor);
                        return Ok(());
                    }
                    Source::Unbound if channel.transport != "gateway" => {
                        let Some(id) = thread.last_message_id.as_deref() else {
                            decision.skip(supplemental::Reason::MissingAnchor);
                            return Ok(());
                        };
                        use crate::services::channel_supplemental_delivery::{
                            result_window, validate_anchor,
                        };
                        match validate_anchor(&state.db, &channel, &thread, id, None).await? {
                            Ok(Some(message)) => {
                                if let Err(reason) = result_window(purpose, message.created_at) {
                                    decision.skip(reason);
                                    return Ok(());
                                }
                                bound_anchor = Some(id.to_owned());
                                decision.anchor = supplemental::Anchor::ChatPointer;
                            }
                            Err(reason) => {
                                decision.skip(reason);
                                return Ok(());
                            }
                            Ok(None) => {
                                decision.skip(supplemental::Reason::MissingAnchor);
                                return Ok(());
                            }
                        }
                    }
                    Source::Unbound => {}
                }
            }
            let mut reply = bounded_reply(text);
            if let Some(plan) = images
                && let Some(turn_id) = turn_id.as_deref()
            {
                let report = images::report_or_failure(
                    state,
                    images::ImageSendContext {
                        source: crate::models::image_preparation::Source::Supplemental {
                            origin: origin.clone(),
                        },
                        owner: &row.user_id,
                        conversation_id: &row.id,
                        turn_id,
                        channel: &channel,
                        thread: &thread,
                        anchor: bound_anchor.as_ref().map_or_else(
                            || images::thread_anchor(&channel, &thread),
                            |id| images::ImageAnchor::Inbound {
                                message_id: id.clone(),
                            },
                        ),
                        audience: images::ImageAudience {
                            owner_private: !row.guest_turn
                                && (row.channel.is_none()
                                    || (thread.kind.as_deref() == Some("private")
                                        && thread.owner_chat)),
                        },
                        deadline: None,
                        initiated: None,
                        fence: None,
                    },
                    plan,
                )
                .await;
                reply = images::append_failure(&reply, &report);
            }
            if reply.trim().is_empty() {
                decision.skip(supplemental::Reason::EmptyOutput);
                return Ok(());
            }
            if channel.gateway_source.is_some() {
                return supplemental::native(
                    state,
                    &channel,
                    origin,
                    &row.id,
                    &reply,
                    &mut decision,
                )
                .await;
            }
            // A chat from before its bot moved to the gateway has no gateway
            // reference yet: it is answered through NyxID's relay, as before.
            let relay_era =
                thread.event_ref_ciphertext.is_none() && thread.last_message_id.is_some();
            if channel.transport == "gateway" && !relay_era {
                supplemental::relay(state, row, origin, &channel, &thread, &reply, &mut decision)
                    .await?;
            } else if let Some(message_id) = bound_anchor
                .as_deref()
                .or(thread.last_message_id.as_deref())
            {
                if bound_anchor.is_none() {
                    decision.anchor = supplemental::Anchor::ChatPointer;
                }
                let claim = decision.needs_post_turn_claim();
                if decision.saved_result || claim {
                    supplemental::prepare_local_result(
                        state, &channel, &thread, message_id, &reply,
                    )
                    .await?;
                }
                if claim
                    && !decision
                        .claim_result(state, &row.user_id, &row.id, origin)
                        .await?
                {
                    return Ok(());
                }
                decision.dispatch(supplemental::Egress::LocalRelay);
                supplemental::send_local(state, &channel, message_id, origin, &reply, &decision)
                    .await?;
                decision.outcome("confirmed");
            }
            Ok(())
        })
        .await;
        decision.result(&result);
        let result = if matches!(purpose, supplemental::Purpose::SupervisorReview)
            && !decision.confirmed()
        {
            let previous = if let Some(occurrence) = decision.supervisor_occurrence.as_deref() {
                crate::services::channel_text_delivery::load(&state.db, occurrence).await?
            } else {
                None
            };
            let possibly_sent = previous.is_some_and(|plan| {
                plan.parts.iter().any(|part| {
                    matches!(
                        part.state,
                        crate::models::channel_text_delivery::TextPartState::Sending
                            | crate::models::channel_text_delivery::TextPartState::Sent
                    )
                })
            });
            if decision.not_sent() && !possibly_sent {
                Err(AppError::Conflict("supervisor_review_not_sent".into()))
            } else {
                Err(AppError::Forbidden(
                    "The complete ledger-write review was not confirmed delivered".into(),
                ))
            }
        } else {
            result
        };
        if let Err(error) = &result {
            tracing::debug!(
                error_code = error.error_code(),
                "NyxBot channel update not delivered"
            );
        }
        decision
            .record_ids(state, &row.user_id, &row.id, turn_id.as_deref())
            .await;
        result
    })
    .await
}

// ---------------------------------------------------------------------------
// Direct relay (platforms the gateway relay does not support yet)
// ---------------------------------------------------------------------------

/// Internal sends act as the live route key, preserving org revocation.
pub(crate) async fn route_key_auth(
    state: &AppState,
    channel: &NyxbotChannel,
) -> AppResult<crate::mw::auth::AuthUser> {
    route_key_auth_with(state, channel, None).await
}

async fn route_key_auth_with(
    state: &AppState,
    channel: &NyxbotChannel,
    checked: Option<&crate::services::platform_bot_authority::PersonalRouteCheck>,
) -> AppResult<crate::mw::auth::AuthUser> {
    crate::services::platform_bot_authority::require_with(
        &state.db,
        &channel.channel_bot_id,
        checked,
    )
    .await?;
    require_org_access_with(state, channel, checked).await?;
    let key_owner = bot_owner(channel);
    let key = key_service::get_api_key(&state.db, key_owner, &channel.route_api_key_id).await?;
    let mut auth = super::assistant_team::owner_auth(key_owner)?;
    auth.auth_method = crate::mw::auth::AuthMethod::ApiKey;
    auth.api_key_id = Some(key.id.clone());
    auth.api_key_name = Some(key.name.clone());
    auth.scope = key.scopes.clone();
    auth.allow_all_services = false;
    Ok(auth)
}

/// Reply through NyxID's own relay: with the message's single-use reply token
/// when present, otherwise as the route key.
async fn direct_reply(
    state: &AppState,
    channel: &NyxbotChannel,
    message_id: &str,
    text: &str,
    reply_token: Option<&str>,
) -> AppResult<()> {
    direct_reply_with_metadata(
        state,
        channel,
        message_id,
        text,
        reply_token,
        crate::services::channel_reply_plan::assistant_metadata(&channel.platform),
    )
    .await
    .map(|_| ())
}

async fn direct_reply_with_metadata(
    state: &AppState,
    channel: &NyxbotChannel,
    message_id: &str,
    text: &str,
    reply_token: Option<&str>,
    metadata: Option<Value>,
) -> AppResult<Option<String>> {
    crate::services::platform_bot_authority::require_personal_routes(
        &state.db,
        &channel.channel_bot_id,
    )
    .await?;
    let mut headers = HeaderMap::new();
    let auth = match reply_token {
        Some(token) => {
            require_org_access(state, channel).await?;
            headers.insert(
                "authorization",
                format!("Bearer {token}")
                    .parse()
                    .map_err(|_| AppError::Internal("Reply token unavailable".into()))?,
            );
            None
        }
        None => Some(route_key_auth(state, channel).await?),
    };
    super::channel_relay::async_reply(
        State(state.clone()),
        headers,
        crate::mw::auth::OptionalAuthUser(auth),
        Json(super::channel_relay::AsyncReplyRequest {
            thread_reply: false,
            message_id: message_id.to_owned(),
            reply: super::channel_relay::AsyncReplyBody {
                text: Some(text.to_owned()),
                metadata,
                attachments: Vec::new(),
            },
        }),
    )
    .await
    .map(|Json(reply)| reply.platform_message_id)
}

/// `POST /api/v1/nyxbot/relay/{channel_id}`: NyxID's signed relay callback for
/// a direct NyxBot channel. Verified exactly like any agent verifies it, then
/// answered asynchronously through the reply API.
pub async fn relay_callback(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let unauthorized = || problem(StatusCode::UNAUTHORIZED, "invalid_callback");
    if Uuid::parse_str(&id).is_err() {
        return unauthorized();
    }
    let Some(token) = headers
        .get("x-nyxid-callback-token")
        .and_then(|value| value.to_str().ok())
    else {
        return unauthorized();
    };
    let Ok(claims) =
        crate::crypto::jwt::validate_relay_callback_token(&state.jwt_keys, &state.config, token)
    else {
        return unauthorized();
    };
    let Ok(payload) = serde_json::from_slice::<Value>(&body) else {
        return unauthorized();
    };
    let row = match state
        .db
        .collection::<NyxbotChannel>(CHANNELS)
        .find_one(doc! {"_id": &id, "transport": "direct", "status": "active"})
        .await
    {
        Ok(Some(row)) => row,
        _ => return unauthorized(),
    };
    if claims.body_sha256 != sha256_hex(&body)
        || claims.api_key_id != row.route_api_key_id
        || payload["message_id"] != json!(claims.message_id)
        || payload["platform"] != json!(claims.platform)
        || payload["correlation_id"] != json!(claims.jti)
    {
        return unauthorized();
    }
    use crate::services::platform_bot_authority as authority;
    let checked = authority::read_personal_routes(&state.db, &row.channel_bot_id).await;
    let checked = match checked {
        Ok(checked) if checked.allows(&row.channel_bot_id) => checked,
        _ => {
            x_diagnostics::for_channel(&state.db, &row, XOutcome::AuthorityChanged).await;
            return problem(
                StatusCode::FORBIDDEN,
                "shared_entry_requires_native_receipt",
            );
        }
    };
    // An org bot reaches a person's agent only while they administer the org.
    match org_access(&state, &row).await {
        Ok(OrgAccess::Holds) => {}
        Ok(OrgAccess::Lost) => {
            x_diagnostics::for_channel(&state.db, &row, XOutcome::OrgAccessLost).await;
            if let Err(error) = release_org_channel(&state, &row).await {
                tracing::warn!(
                    error_code = error.error_code(),
                    "NyxBot org channel release deferred"
                );
            }
            return problem(StatusCode::FORBIDDEN, "org_access_lost");
        }
        Ok(OrgAccess::Unavailable) | Err(_) => {
            x_diagnostics::for_channel(&state.db, &row, XOutcome::OrgAccessUnavailable).await;
            return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable");
        }
    }
    let source = Box::pin(
        crate::services::channel_relay_service::direct_callback_sender(
            &state.db, &row, &claims, &payload,
        ),
    )
    .await;
    let sender = match source {
        Ok(Some(sender)) => sender,
        other => {
            return Box::pin(provider_refusal::scope(
                &state.db,
                provider_refusal::Endpoint::RelayCallback,
                async {
                    provider_refusal::channel(&row.user_id, &row.id);
                    provider_refusal::event(&claims.message_id);
                    if other.is_err() {
                        problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable")
                    } else {
                        problem(StatusCode::FORBIDDEN, "relay_source_refused")
                    }
                },
            ))
            .await;
        }
    };
    let source_unavailable = sender.hosted_guest_selector_unavailable;
    let source_message = if payload["activity"]["reply_supported"] != false {
        crate::services::channel_turn_context::relay_source_message(
            &state.db,
            &row,
            &claims.message_id,
            payload["conversation"]["platform_id"]
                .as_str()
                .unwrap_or_default(),
            &sender.sender_platform_id,
            payload["thread_id"].as_str(),
        )
        .await
    } else {
        None
    };
    let mut sender_id = sender.sender_platform_id;
    let mut display = sender.sender_display_name;
    // Dedup redeliveries of the same inbound message.
    let sender_kind = chats::native_sender_kind(&row.platform, &payload["raw_platform_data"]);
    let native_source_key = if payload["conversation"]["type"] == "group"
        && matches!(
            canonical_platform(&row.platform),
            "telegram" | "lark" | "feishu"
        )
        && matches!(
            sender_kind,
            crate::models::channel_thread::ThreadSenderKind::Human
                | crate::models::channel_thread::ThreadSenderKind::Bot
        ) {
        match crate::services::channel_bot_turn_service::relay_event_key(
            &state.db,
            &row,
            &claims.message_id,
            payload["conversation"]["platform_id"]
                .as_str()
                .unwrap_or_default(),
            &sender_id,
        )
        .await
        {
            Ok(key) => key,
            Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"),
        }
    } else {
        None
    };
    let event_key = if let Some(key) = native_source_key {
        key
    } else if payload["thread_context"].is_object()
        || sender_kind == crate::models::channel_thread::ThreadSenderKind::Bot
    {
        sha256_hex(format!(
            "thread-follow:v1\0{}\0{}",
            row.channel_bot_id, claims.message_id
        ))
    } else {
        sha256_hex(format!("{}\0{}", row.id, claims.message_id))
    };
    let now = Utc::now();
    let kind = chats::chat_kind(
        payload["conversation"]["type"]
            .as_str()
            .unwrap_or("private"),
    );
    let chat_id = payload["conversation"]["platform_id"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let thread_id = payload["thread_id"].as_str().map(str::to_owned);
    // A private chat is one thread per sender (as before); a group, channel
    // or topic is one thread its members share.
    let partition = if kind == "private" {
        chats::direct_partition(&chat_id, &sender_id, thread_id.as_deref())
    } else {
        chats::group_partition(&chat_id, thread_id.as_deref())
    };
    let partition = if kind == "private" {
        match chats::partition_after_gateway(&state, &row, partition).await {
            Ok(partition) => partition,
            Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"),
        }
    } else {
        partition
    };
    let (source_media_declared, media) = if sender_kind
        == crate::models::channel_thread::ThreadSenderKind::Human
        && chats::native_owner_eligible(&row.platform, &payload["raw_platform_data"])
    {
        match Box::pin(media_admission(
            &state,
            &row,
            &claims.message_id,
            &chat_id,
            &sender_id,
            thread_id.as_deref(),
            false,
        ))
        .await
        {
            Ok(media) => media,
            Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"),
        }
    } else {
        (0, None)
    };
    let retention = if media.is_some() {
        ChronoDuration::days(7)
    } else {
        ChronoDuration::hours(EVENT_RETENTION_HOURS)
    };
    let admitted = NyxbotEvent {
        accepted_answer: None,
        dispatch_identity: None,
        trace_request_id: crate::turn_trace::ingress_request_id(),
        media,
        source_media_declared: Some(source_media_declared),
        native_bot_budget_claimed: false,
        retry_request_sha256: None,
        delivery: None,
        resolved_thread_id: None,
        resolved_conversation_id: None,
        id: event_key,
        channel_id: row.id.clone(),
        user_id: row.user_id.clone(),
        partition: partition.clone(),
        event_id: claims.message_id.clone(),
        relay_message_id: Some(claims.message_id.clone()),
        custom_binding_id: None,
        event_context_version: None,
        event_context_ciphertext: None,
        status: "running".into(),
        conversation_id: None,
        turn_id: None,
        created_at: now,
        expires_at: now + retention,
    };
    match Box::pin(async {
        if crate::services::channel_adapters::meta::is_meta(&row.platform) {
            crate::services::channel_media_events::insert_meta_response_event(
                &state.db,
                &admitted,
                None,
                &row.channel_bot_id,
            )
            .await
        } else {
            crate::services::channel_media_events::insert_event(&state.db, &admitted).await
        }
    })
    .await
    {
        Ok(_) => {}
        Err(error) if is_duplicate(&error) => {
            x_diagnostics::for_channel(&state.db, &row, XOutcome::Duplicate).await;
            if crate::services::channel_media_events::record_duplicate(&state.db, &admitted)
                .await
                .is_err()
            {
                return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable");
            }
            return StatusCode::ACCEPTED.into_response();
        }
        Err(_) => return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable"),
    }
    // This internal callback transfers work ownership to NyxID. A transient
    // selection failure releases the unaccepted event for the existing retry.
    if sender_kind != crate::models::channel_thread::ThreadSenderKind::Unknown
        && payload["activity"]["reply_supported"] != false
        && let Err(error) = capture_hosted_guest_admission(
            &state,
            &row,
            &admitted.id,
            Some(&checked),
            source_unavailable,
        )
        .await
    {
        discard_failed_provider_event(&state.db, &admitted.id).await;
        return provider_refusal::error(error);
    }
    let text = payload["content"]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let reply_token = payload["reply_token"]
        .as_str()
        .map(|token| Zeroizing::new(token.to_owned()));
    let raw = payload["raw_platform_data"].clone();
    let mut text = if canonical_platform(&row.platform) == "telegram" {
        chats::native_message(&raw)
            .map(crate::services::telegram_input::content)
            .unwrap_or(text)
    } else {
        text
    };
    if text.is_empty()
        && canonical_platform(&row.platform) == "telegram"
        && chats::native_message(&raw)
            .is_some_and(|m| !crate::services::telegram_input::attachments(m).is_empty())
    {
        text = crate::services::telegram_input::ATTACHMENT_ONLY.into();
    }
    let raw_title = ["message", "edited_message", "channel_post"]
        .iter()
        .find_map(|key| raw.get(*key))
        .and_then(|message| message["chat"]["title"].as_str())
        .map(str::to_owned);
    // A channel post comes from the channel itself.
    if sender_id.is_empty() && kind == "channel" {
        sender_id = format!("channel:{chat_id}");
        display = display.or_else(|| raw_title.clone());
    }
    let reply_to = payload["reply_to_platform_message_id"]
        .as_str()
        .map(str::to_owned);
    let message_id = claims.message_id.clone();
    // Private chats are tracked only where inbound diagnostics exist.
    let track_admission = kind != "private" || matches!(row.platform.as_str(), "x" | "whatsapp");
    let admission_facts = if track_admission {
        match crate::services::nyxbot_admission_service::begin(
            &state.db,
            &row,
            &message_id,
            &admitted.id,
        )
        .await
        {
            Ok(facts) => facts,
            Err(_) => {
                discard_failed_provider_event(&state.db, &admitted.id).await;
                return problem(StatusCode::SERVICE_UNAVAILABLE, "provider_unavailable");
            }
        }
    } else {
        None
    };
    crate::turn_trace::spawn(async move {
        let result: AppResult<()> = async {
            use crate::models::channel_thread::ThreadSenderKind;
            if sender_kind == ThreadSenderKind::Unknown {
                crate::services::nyxbot_admission_service::finish(
                    &state.db,
                    &row,
                    &message_id,
                    "refused_sender",
                )
                .await?;
                return Ok(());
            }
            if sender_kind == ThreadSenderKind::Bot {
                let bot = channel_bot_service::get_bot(&state.db, &row.channel_bot_id).await?;
                let own = own_user_id(&state, &bot).await;
                if kind == "private" || !chats::foreign_bot(&bot, own.as_deref(), &sender_id) {
                    if track_admission {
                        crate::services::nyxbot_admission_service::finish(
                            &state.db,
                            &row,
                            &message_id,
                            "refused_self_bot",
                        )
                        .await?;
                    }
                    return Ok(());
                }
            }
            #[cfg(test)]
            crate::services::assistant_channel_media::test_hooks::reach(
                &state.db,
                &message_id,
                "relay_before_media_text",
            )
            .await;
            let (text, truncated_original_bytes) =
                if matches!(row.platform.as_str(), "lark" | "feishu")
                    && raw
                        .pointer("/event/message/message_type")
                        .and_then(Value::as_str)
                        == Some("post")
                    && (admitted.source_media_declared.unwrap_or(0) > 0
                        || feature_flag_service::personal_flag_enabled(
                            &state.db,
                            &row.user_id,
                            feature_flag_service::ASSISTANT_CHANNEL_MEDIA_FLAG_KEY,
                        )
                        .await
                        .unwrap_or(false))
                {
                    let bot_id =
                        match channel_bot_service::get_bot(&state.db, &row.channel_bot_id).await {
                            Ok(bot) => own_user_id(&state, &bot).await,
                            Err(_) => None,
                        };
                    crate::services::channel_adapters::lark::post_from_raw(&raw, bot_id.as_deref())
                        .map(|post| (post.text, post.truncated_original_bytes))
                        .unwrap_or_default()
                } else {
                    (chats::named_mentions(&text, &raw), None)
                };
            if Box::pin(thread_follow::inbound(
                &state,
                &row,
                &payload,
                &message_id,
                &text,
                truncated_original_bytes,
                &admitted.id,
            ))
            .await?
            {
                return Ok(());
            }
            let chat = if sender_kind == ThreadSenderKind::Bot {
                let Some(chat) = chats::existing_bot_chat(&state, &row, &partition).await? else {
                    crate::services::nyxbot_admission_service::finish(
                        &state.db,
                        &row,
                        &message_id,
                        "refused_chat_policy",
                    )
                    .await?;
                    return Ok(());
                };
                chat
            } else {
                chats::record_chat_with_relay(
                    &state,
                    &row,
                    &partition,
                    &chats::ChatFacts {
                        kind,
                        chat_id: chat_id.clone(),
                        thread_id,
                        owner: sender_kind
                            == crate::models::channel_thread::ThreadSenderKind::Human
                            && row.owner_sender_ids.iter().any(|id| id == &sender_id),
                        title: if kind == "private" {
                            Some(chats::private_title(&row, &sender_id, display.as_deref()))
                        } else {
                            raw_title
                        },
                    },
                    Some(&message_id),
                    Some(&message_id),
                )
                .await?
            };
            if sender_kind == ThreadSenderKind::Human {
                chats::spawn_title_lookup(&state, &row, &chat);
            }
            if sender_id.is_empty()
                || (text.trim().is_empty() && admitted.source_media_declared.unwrap_or(0) == 0)
            {
                if track_admission {
                    crate::services::nyxbot_admission_service::finish(
                        &state.db,
                        &row,
                        &message_id,
                        "refused_empty_content",
                    )
                    .await?;
                }
                return Ok(());
            }
            let addressed = if admission_facts.as_ref().is_some_and(|facts| {
                facts.discord_gateway.is_some()
                    && matches!(
                        facts.address,
                        crate::models::channel_thread::ThreadAddress::Mention
                            | crate::models::channel_thread::ThreadAddress::ReplyToBot
                    )
            }) {
                Some(true)
            } else if sender_kind == ThreadSenderKind::Bot {
                let bot = channel_bot_service::get_bot(&state.db, &row.channel_bot_id).await?;
                let own = own_user_id(&state, &bot).await;
                Some(match canonical_platform(&row.platform) {
                    "telegram" => chats::native_message(&raw)
                        .map(|message| {
                            crate::services::channel_native_mentions::telegram(message, &bot).bot
                        })
                        .unwrap_or(false),
                    "lark" | "feishu" => {
                        crate::services::channel_native_mentions::lark(
                            &raw["event"]["message"],
                            own.as_deref(),
                        )
                        .bot
                    }
                    _ => false,
                })
            } else if kind == "private" {
                Some(true)
            } else {
                let bot = channel_bot_service::get_bot(&state.db, &row.channel_bot_id).await?;
                if chats::replies_to_bot(&state, &bot, &chat_id, reply_to.as_deref()).await? {
                    Some(true)
                } else {
                    // Only messages that mention someone need the bot's own ID.
                    let mentions = raw["event"]["message"]["mentions"]
                        .as_array()
                        .is_some_and(|mentions| !mentions.is_empty());
                    let bot_id = if mentions {
                        own_user_id(&state, &bot).await
                    } else {
                        None
                    };
                    chats::raw_addressed(&bot, &raw, bot_id.as_deref())
                }
            };
            let sender = Sender {
                source_message,
                truncated_original_bytes,
                guest_facts: Default::default(),
                guest_mode: None,
                native_discord_activity: None,
                original_kind: None,
                media: if canonical_platform(&row.platform) == "telegram" {
                    chats::native_message(&raw)
                        .map(crate::services::telegram_input::attachments)
                        .unwrap_or_default()
                } else {
                    Vec::new()
                },
                kind: sender_kind,
                original_message: canonical_platform(&row.platform) != "telegram"
                    || crate::services::telegram_input::original(&raw),
                owner_eligible: chats::native_owner_eligible(&row.platform, &raw),
                id: &sender_id,
                display_name: display.as_deref(),
            };
            let outcome = if crate::services::channel_listening::enabled(&row, &chat) {
                Box::pin(listen(
                    &state,
                    &row,
                    &chat,
                    &sender,
                    &text,
                    &admitted.id,
                    &payload["content"]["attachments"],
                ))
                .await
            } else {
                Box::pin(inbound_message(
                    &state,
                    &row,
                    &chat,
                    &sender,
                    &text,
                    addressed,
                    &admitted.id,
                ))
                .await
            };
            if track_admission {
                admission_diagnostics::outcome(
                    &state,
                    &row,
                    &message_id,
                    outcome.as_ref().map_err(|_| ()),
                )
                .await?;
            }
            let reply = match outcome? {
                Inbound::Reply(text) => Some(text.text),
                Inbound::Queued => {
                    late_delivery::process(&state, &admitted.id).await;
                    None
                }
                Inbound::Silent(_) => None,
                Inbound::Busy => Some(Notice::Capacity.text(chat.notice_language).into()),
                Inbound::Turn(turn) => {
                    let _ = final_reply(turn.receiver).await;
                    late_delivery::process(&state, &admitted.id).await;
                    None
                }
            };
            if let Some(reply) = reply {
                let result = direct_reply(
                    &state,
                    &row,
                    &message_id,
                    &reply,
                    reply_token.as_deref().map(String::as_str),
                )
                .await;
                if let Err(error) = result {
                    x_diagnostics::for_channel(&state.db, &row, XOutcome::ReplyUnconfirmed).await;
                    // The bot moved to the gateway while answering: its route now
                    // answers as the new route key.
                    let current = load_channel(&state, &row.user_id, &row.id).await?;
                    if current.route_api_key_id == row.route_api_key_id
                        || current.status != "active"
                    {
                        return Err(error);
                    }
                    direct_reply(&state, &current, &message_id, &reply, None).await?;
                }
                x_diagnostics::for_channel(&state.db, &row, XOutcome::ReplySent).await;
            }
            Ok(())
        }
        .await;
        if let Err(error) = result {
            if track_admission {
                let _ = crate::services::nyxbot_admission_service::finish(
                    &state.db,
                    &row,
                    &message_id,
                    "refused_processing_error",
                )
                .await;
            }
            tracing::debug!(
                error_code = error.error_code(),
                "NyxBot direct channel message not answered"
            );
        } else if admitted.media.is_some() {
            // Intentional silence is a completed disposition, not a crash.
            let _ = state
                .db
                .collection::<NyxbotEvent>(EVENTS)
                .update_one(
                    doc! {"_id":&admitted.id,"status":"running","conversation_id":bson::Bson::Null,
                    "media.interrupted":{"$ne":true}},
                    doc! {"$set":{"status":"completed"}},
                )
                .await;
        }
        #[cfg(test)]
        tests::relay_callback_completed(&row.id, &message_id);
    });
    StatusCode::ACCEPTED.into_response()
}

#[path = "nyxbot_admission.rs"]
mod admission_diagnostics;
#[path = "nyxbot_gateway_bot_mentions.rs"]
mod gateway_bot_mentions;
#[path = "nyxbot_gateway_retry.rs"]
pub(crate) mod gateway_retry;
#[path = "nyxbot_gateway_threads.rs"]
mod gateway_threads;
#[path = "nyxbot_transport.rs"]
mod transport;

#[path = "nyxbot_chats.rs"]
pub(crate) mod chats;
pub use chats::{list_channel_chats, update_channel_chat};

#[cfg(test)]
#[path = "nyxbot_tests.rs"]
mod tests;

#[cfg(test)]
pub(crate) fn watch_relay_callback_for_test(
    channel_id: &str,
    message_id: &str,
) -> (impl Send, tokio::sync::oneshot::Receiver<()>) {
    tests::watch_relay_callback(channel_id, message_id)
}

#[path = "nyxbot_images.rs"]
pub(crate) mod images;
#[path = "nyxbot_status.rs"]
mod status;
pub(crate) use status::{WaitingItem, check_deliveries, waiting};

pub(crate) async fn machine_update_watch(state: &AppState, watch: &NyxbotWatch) -> AppResult<()> {
    use crate::services::machine_update_service as updates;
    let Some(id) = watch.connect_link_id.as_deref() else {
        return Ok(());
    };
    let Some(row) = updates::watched(&state.db, id).await? else {
        return Ok(());
    };
    if row.requested_by.as_deref() != Some(watch.user_id.as_str()) {
        return Ok(());
    }
    if let Some(node) = updates::node_for_record(&state.db, &row).await? {
        updates::observe(&state.db, &node, None).await?;
    } else {
        updates::finish(&state.db, &row, "failed", Some("machine_unavailable")).await?;
    }
    let Some(row) = updates::watched(&state.db, id).await? else {
        return Ok(());
    };
    if row.pending() {
        return Ok(());
    }
    let successful = row.phase == "connected";
    let message = if successful && row.replace_companion {
        format!(
            "Machine {} now reports valid companion version metadata. The legacy updater replacement completed without restarting the machine. Verify the updater status in nyx__machine_list, then continue the interrupted task; offer a machine update if still needed.",
            row.node_id
        )
    } else if successful {
        format!(
            "Machine {} reconnected on {}. Verify nyx__machine_list reports the target version, run a computer get_window_state AX check and nyx__machine_browser snapshot, then continue the interrupted task. Report a specific health failure and offer recovery if a check fails.",
            row.node_id,
            row.target_version.as_deref().unwrap_or_default()
        )
    } else {
        format!(
            "Machine {} update ended: {} ({}). Explain this outcome and offer the prefilled host recovery command or another owner-identified granted Docker host. Do not claim the upgrade succeeded.",
            row.node_id,
            row.phase,
            row.code.as_deref().unwrap_or("update_failed")
        ) + " "
            + row
                .code
                .as_deref()
                .and_then(nyxid_machine::update::failure_guidance)
                .unwrap_or("")
    };
    machine_wake(
        state,
        watch,
        "machine_update_finished",
        message,
        if successful {
            None
        } else {
            Some(row.code.as_deref().unwrap_or("update_failed"))
        },
    )
    .await
}

async fn machine_setup_watch(state: &AppState, watch: &NyxbotWatch) -> AppResult<()> {
    use crate::models::{
        machine_setup::{COLLECTION_NAME as SETUPS, MachineSetup},
        node::NodeStatus,
    };
    let Some(id) = watch.connect_link_id.as_deref() else {
        return Ok(());
    };
    let row = state
        .db
        .collection::<MachineSetup>(SETUPS)
        .find_one(doc! {"_id":id})
        .await?;
    let Some(mut row) = row else {
        return Ok(());
    };
    if !row.user_id.is_empty() && row.user_id != watch.user_id {
        machine_wake(
            state,
            watch,
            "machine_setup_finished",
            "This pairing was completed by another owner. Start a fresh setup for this account."
                .into(),
            Some("paired_elsewhere"),
        )
        .await?;
        return Ok(());
    }
    let node = crate::services::node_service::get_node_by_id(&state.db, id).await?;
    if node.as_ref().is_some_and(|node| {
        node.user_id != row.choices.owner_id.as_deref().unwrap_or(&watch.user_id)
    }) {
        machine_wake(
            state,
            watch,
            "machine_setup_finished",
            "This machine is not owned by this account. Start a fresh setup.".into(),
            Some("owner_changed"),
        )
        .await?;
        return Ok(());
    }
    let declined_card = if row.status == "pending" {
        state.db.collection::<bson::Document>(crate::models::assistant_acknowledgement::COLLECTION_NAME)
            .find_one(doc! {"user_id":&watch.user_id,"conversation_id":&watch.conversation_id,"tool_name":"nyxid__machine_pair","status":"denied","service_id":id}).await?.is_some()
    } else {
        false
    };
    if declined_card {
        match crate::services::machine_setup_service::decide(
            &state.db,
            &watch.user_id,
            id,
            false,
            Some(&watch.conversation_id),
            &crate::services::nyxbot_watch_service::ReportProvenance::from_watch(watch),
        )
        .await
        {
            Ok(decided) => row = decided,
            Err(AppError::Conflict(_)) => return Ok(()),
            Err(error) => return Err(error),
        }
    }
    let (status, message) = if row.status == "declined" || declined_card {
        (
            "declined",
            "The owner declined machine pairing. Do not retry without a new owner request."
                .to_owned(),
        )
    } else if row.status == "failed" {
        ("failed", "Machine setup failed. Offer a fresh setup link and the machine's local status guidance.".to_owned())
    } else if let Some(node) = node.as_ref().filter(|node| node.machine.is_some()) {
        let profile = node.machine.as_ref().expect("filtered profile");
        if node.status != NodeStatus::Online {
            (
                "offline",
                "The machine registered but is offline. Ask the owner to start its node daemon."
                    .to_owned(),
            )
        } else if profile.computer && !profile.computer_ready {
            ("permissions_missing", "The machine connected, but computer use is unavailable. Ask the owner to check Screen Recording/Accessibility or the Linux display using nyxid node machine status.".to_owned())
        } else if let Some(reason) = Box::pin(
            crate::services::machine_setup_service::setup_selection_reason(&state.db, &row, node),
        )
        .await?
        {
            (
                "selection_required",
                format!(
                    "Machine {} ({}) connected, but owner separation selection is required before new access. {} Owner settings: {}. Do not retry execution or select legacy on the owner's behalf. Existing legacy assignments remain usable.",
                    node.name,
                    node.id,
                    crate::services::machine_access_service::selection_message(reason),
                    crate::services::assistant_links::AssistantPage::MachineSettings {
                        node: &node.id
                    }
                    .path()
                ),
            )
        } else {
            (
                "connected",
                format!(
                    "Machine {} ({}) connected with capabilities {}. Use nyx__machine_list and a harmless check such as git --version to verify it, then continue. Requested specialist grant: {}. Grant it with nyxid__grant_subagent after verification.",
                    node.name,
                    node.id,
                    row.choices.capabilities.join(", "),
                    row.choices.grant_to.as_deref().unwrap_or("none")
                ),
            )
        }
    } else if row.expires_at <= Utc::now() {
        ("expired", "Machine setup expired before it connected. Offer a fresh setup link or ask the owner to run setup again for a new pairing code.".to_owned())
    } else {
        return Ok(());
    };
    state
        .db
        .collection::<MachineSetup>(SETUPS)
        .update_one(
            doc! {"_id":id,"user_id":&row.user_id},
            doc! {"$set":{"status":status}},
        )
        .await?;
    machine_wake(
        state,
        watch,
        "machine_setup_finished",
        message,
        if status == "connected" {
            None
        } else {
            Some(status)
        },
    )
    .await?;
    Ok(())
}

async fn machine_control_watch(state: &AppState, watch: &NyxbotWatch) -> AppResult<()> {
    let Some(node) = watch.connect_link_id.as_deref() else {
        return Ok(());
    };
    let Some(row) = crate::services::machine_desktop_service::get(&state.db, node).await? else {
        return Ok(());
    };
    if row.user_id != watch.user_id
        || row.conversation_id.as_deref() != Some(watch.conversation_id.as_str())
        || row.status != "agent"
        || row.task_note_until.is_some_and(|until| until > Utc::now())
    {
        return Ok(());
    }
    let message = machine_control_return_text(&row);
    machine_wake(state, watch, "machine_control_returned", message, None).await
}

pub(crate) async fn wake_returned_desktop(
    state: &AppState,
    desktop: &crate::models::machine_desktop::MachineDesktop,
) -> AppResult<()> {
    let Some(conversation) = desktop.conversation_id.as_deref() else {
        return Ok(());
    };
    let mut watches = state
        .db
        .collection::<NyxbotWatch>(WATCHES)
        .find(doc! {
            "user_id": &desktop.user_id, "conversation_id": conversation,
            "kind": "machine_control", "status": "pending", "connect_link_id": &desktop.id,
            "desktop_session_id": {"$in": [&desktop.session_id, bson::Bson::Null]},
            "desktop_control_revision": {"$in": [desktop.revision - 1, bson::Bson::Null]},
            "expires_at": {"$gt": bson::DateTime::now()},
        })
        .await?;
    while let Some(watch) = watches.try_next().await? {
        if crate::services::machine_service::settle_returned_desktop_watch(
            &state.db,
            &watch,
            desktop,
            machine_control_return_text(desktop),
        )
        .await?
        {
            Box::pin(super::assistant_team::wake(
                state,
                &watch.user_id,
                &watch.conversation_id,
            ))
            .await;
        }
    }
    Ok(())
}

fn machine_control_return_text(row: &crate::models::machine_desktop::MachineDesktop) -> String {
    let display = match row.display {
        nyxid_machine::desktop::Display::Secure => "secure browser",
        nyxid_machine::desktop::Display::Dev => "dev browser",
    };
    format!(
        "The owner handed machine {} ({display}) back. Observe its state fresh, then continue. Owner note: {}",
        row.node_id,
        row.handback_note.as_deref().unwrap_or_default()
    )
}

async fn machine_wake(
    state: &AppState,
    watch: &NyxbotWatch,
    kind: &str,
    message: String,
    error: Option<&str>,
) -> AppResult<()> {
    if crate::services::machine_service::settle_watch(&state.db, watch, kind, message, error)
        .await?
    {
        super::assistant_team::wake(state, &watch.user_id, &watch.conversation_id).await;
    }
    Ok(())
}

/// A secret-free webhook setup link. Only the page may mint its inbound secret.
pub(crate) async fn trigger_setup_link(
    state: &AppState,
    owner: &str,
    conversation: &str,
    prefill: crate::models::nyxbot_channel::TriggerPrefill,
    provenance: crate::services::nyxbot_watch_service::ReportProvenance,
) -> AppResult<Value> {
    if prefill.instruction.trim().is_empty()
        || prefill.instruction.len() > 8192
        || prefill.label.trim().is_empty()
        || prefill.label.len() > 128
    {
        return Err(AppError::ValidationError(
            "Provide a label and an instruction of at most 8 KB".into(),
        ));
    }
    let now = Utc::now();
    let id = Uuid::new_v4().to_string();
    let invocation_id = provenance.invocation_id.clone();
    let watch = NyxbotWatch {
        wake_claim: None,
        source_connect_link_id: None,
        source_turn_id: None,
        invocation_id: provenance.invocation_id.clone(),
        agent_id: Some(prefill.agent_id.clone()),
        trigger_prefill: Some(prefill),
        trigger_id: None,
        id: id.clone(),
        user_id: owner.into(),
        kind: "trigger_created".into(),
        conversation_id: conversation.into(),
        status: "pending".into(),
        platform: None,
        channel_bot_id: None,
        connect_link_id: None,
        last_error: None,
        report_to: provenance.report_to,
        report_provenance: provenance.version,
        checked_at: None,
        created_at: now,
        expires_at: now + ChronoDuration::minutes(120),
    };
    crate::services::nyxbot_watch_service::upsert(&state.db,owner,invocation_id.as_deref(),doc!{"_id":&id,"user_id":owner},doc!{"$setOnInsert":bson::to_document(&watch).map_err(|_|AppError::Internal("Invalid watch".into()))?}).await?;
    Ok(json!({
        "url": AssistantPage::Automations { setup: Some(&id), agent: None }.url(&state.config.frontend_url),
        "note": "Open this page to create the webhook trigger and save its URL and one-time secret. Never paste the secret into chat. NyxID resumes this thread once it exists. Webhooks default to a dedicated thread. Choose home only with explicit owner consent: untrusted event text would remain in later full-authority owner turns, including private channel chats; webhook confirmation policy does not protect those later turns.",
    }))
}

async fn trigger_created_watch(state: &AppState, watch: &NyxbotWatch) -> AppResult<()> {
    let row = state
        .db
        .collection::<crate::models::trigger::Trigger>(crate::models::trigger::COLLECTION_NAME)
        .find_one(doc! { "user_id": &watch.user_id, "setup_watch_id": &watch.id })
        .await?;
    if let Some(trigger) = row
        && let Some(watch) = claim(state, watch, doc! {}).await?
    {
        settle_and_wake(
            state,
            &watch,
            "trigger_created",
            format!(
                "The owner created webhook trigger {}. Its secret was shown on the \
                 Automations page; never ask to see it. Explain how to configure their event source.",
                trigger.id,
            ),
            None,
            None,
        )
        .await?;
    }
    Ok(())
}

#[path = "nyxbot_thread_follow.rs"]
pub(crate) mod thread_follow;

#[path = "nyxbot_thread_controls.rs"]
pub(crate) mod thread_controls;

#[path = "nyxbot_late_delivery.rs"]
pub(crate) mod late_delivery;

#[path = "nyxbot_handoff_delivery.rs"]
pub(crate) mod handoff_delivery;

#[cfg(test)]
mod future_size_tests {
    use super::*;

    type Runtime = Option<
        axum::Extension<
            std::sync::Arc<crate::services::platform_manager_contract::PlatformManagerProducers>,
        >,
    >;
    type ResponseArgs = (AppState, HeaderMap, Bytes);
    type RuntimeResponseArgs = (AppState, Runtime, HeaderMap, Bytes);

    fn future_size<Args, F: std::future::Future>(_: impl FnOnce(Args) -> F) -> usize {
        std::mem::size_of::<F>()
    }

    #[test]
    fn native_selection_keeps_ordinary_and_runtime_responses_futures_small() {
        let ordinary = future_size(|(state, headers, body): ResponseArgs| {
            responses(State(state), headers, body)
        });
        let runtime = future_size(|(state, runtime, headers, body): RuntimeResponseArgs| {
            responses_with_runtime(State(state), runtime, headers, body)
        });
        let composition = future_size(|(state, headers, body): ResponseArgs| {
            responses_with_producers(state, None, headers, body)
        });
        assert!(
            ordinary < 16 * 1024,
            "ordinary Responses future grew to {ordinary} bytes"
        );
        assert!(
            runtime < 16 * 1024,
            "runtime Responses future grew to {runtime} bytes"
        );
        assert!(
            composition < 1024,
            "Responses composition future grew to {composition} bytes"
        );
    }
}

#[cfg(test)]
mod custom_event_contract_tests {
    use super::{
        custom_binding_id_valid, custom_event_key, custom_event_partition, custom_provider_context,
    };
    use crate::models::nyxbot_event_binding::NyxbotEventBinding;
    use chrono::Utc;
    use serde_json::json;

    fn binding() -> NyxbotEventBinding {
        NyxbotEventBinding {
            member_use: Default::default(),
            id: "binding-a".into(),
            user_id: "owner".into(),
            agent_id: "agent".into(),
            agent_owner_id: "owner".into(),
            destination_channel_id: "destination".into(),
            destination_partition: "conv_0123456789abcdef0123456789abcdef".into(),
            partition_policy: "per_event".into(),
            provider_binding_id: Some("provider-a".into()),
            provider_api_key_id: Some("key".into()),
            provider_key_ciphertext: None,
            producer_secret_ciphertext: None,
            secret_context_versions: Default::default(),
            producer_key_id: "producer".into(),
            gateway_channel_id: Some("cmaeg1".into()),
            custom_event_url: None,
            gateway_record_id: None,
            gateway_version: Some(1),
            status: "ready".into(),
            last_error: None,
            revoked_at: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn event_identity_is_stable_and_namespaced_per_binding() {
        let first = custom_event_key("binding-a", "event-1");
        assert_eq!(first, custom_event_key("binding-a", "event-1"));
        assert_ne!(first, custom_event_key("binding-a", "event-2"));
        assert_ne!(first, custom_event_key("binding-b", "event-1"));
        assert_eq!(custom_event_partition(&first), format!("custom:{first}"));
        assert!(custom_event_partition(&first).len() <= 256);
    }

    #[test]
    fn binding_ids_are_closed_and_bounded() {
        assert!(custom_binding_id_valid("bnd_01-a"));
        assert!(!custom_binding_id_valid(""));
        assert!(!custom_binding_id_valid("bnd/01"));
        assert!(!custom_binding_id_valid(&"x".repeat(129)));
    }

    #[test]
    fn custom_context_requires_the_bound_channel_and_provider_binding() {
        let row = binding();
        let context = json!({
            "schema_version": 1,
            "channel_id": "cmaeg1",
            "conversation_id": "event-conversation",
            "event_ref": "event-ref",
            "activity": {
                "schema_version": 1,
                "event_id": "event-1",
                "source": {"type": "custom"},
                "actor": {"id": "business.example", "kind": "system"},
                "conversation": {"id": "event-subject", "kind": "custom", "thread_id": null},
                "kind": {"type": "event", "ce": {"id": "event-1", "source": "business.example"}}
            }
        });
        assert!(custom_provider_context(&row, &context));
        let mut wrong = context.clone();
        wrong["channel_id"] = json!("other-channel");
        assert!(!custom_provider_context(&row, &wrong));
        let mut threaded = context;
        threaded["activity"]["conversation"]["thread_id"] = json!("unexpected");
        assert!(!custom_provider_context(&row, &threaded));
    }
}

#[path = "nyxbot_native_discord.rs"]
mod native_discord;
#[path = "nyxbot_native_responses.rs"]
pub(crate) mod native_responses;
#[path = "nyxbot_relay_responses.rs"]
mod relay_responses;
#[path = "nyxbot_typing.rs"]
pub(super) mod typing;

fn native_callback(state: &AppState, row: &NyxbotChannel, relay: String) -> String {
    if row.gateway_source.is_some() {
        // This receiver requires transport=direct and refuses native traffic;
        // native sources never receive the route callback credential.
        format!(
            "{}/api/v1/nyxbot/relay/{}",
            state.config.base_url.trim_end_matches('/'),
            row.id
        )
    } else {
        relay
    }
}

#[path = "guest_model_notices.rs"]
pub(crate) mod guest_model_notices;

#[path = "nyxbot_guest_setup_queue.rs"]
pub(crate) mod guest_setup_queue;

#[path = "nyxbot_org_channels.rs"]
mod org_channels;

#[path = "nyxbot_execution_delivery.rs"]
pub(crate) mod execution_delivery;

#[path = "nyxbot_supplemental.rs"]
pub(crate) mod supplemental;

#[path = "nyxbot_dispatches.rs"]
pub(crate) mod dispatches;

#[path = "nyxbot_response_read.rs"]
pub(crate) mod response_read;
