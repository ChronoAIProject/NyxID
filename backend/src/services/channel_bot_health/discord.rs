//! Intake evidence sampled by the native status sweep and projected by health reads.
use std::collections::{HashMap, HashSet};

use bson::{Document, doc};
use futures::TryStreamExt;
use mongodb::Database;
use serde::Serialize;

use crate::{
    errors::AppResult,
    models::{
        channel_bot::ChannelBot,
        nyxbot_channel::{GatewaySource, NyxbotChannel},
    },
};

pub const RELAY_STOPPED: &str = "discord_relay_stopped";
pub const RELAY_BLOCKED: &str = "discord_relay_blocked";
pub const RELAY_UNCONFIRMED: &str = "discord_relay_unconfirmed";
pub const NATIVE_UNCONFIRMED: &str = "discord_native_intake_unconfirmed";
pub const NATIVE_BLOCKED: &str = "discord_native_intake_blocked";
pub const NATIVE_CONNECTION_DOWN: &str = "discord_native_connection_down";
pub const MESSAGE_CONTENT_REQUIRED: &str =
    crate::services::nyxbot_gateway_source::MESSAGE_CONTENT_REQUIRED;

fn native_activation_block(state: Option<&str>) -> Option<&'static str> {
    match state? {
        "capacity_exceeded" => Some("capacity_exceeded"),
        "not_selected" => Some("not_selected"),
        "admissions_paused" => Some("admissions_paused"),
        "disabled" => Some("disabled"),
        "routing_required" => Some("routing_required"),
        "provider_unavailable" => Some("provider_unavailable"),
        _ => None,
    }
}

fn message_content_refused(channel: Option<&NyxbotChannel>) -> bool {
    channel.is_some_and(|c| {
        c.transport == "direct"
            && c.gateway_native_activation.as_deref() == Some(MESSAGE_CONTENT_REQUIRED)
    })
}

#[derive(Clone, Debug, Serialize, utoipa::ToSchema)]
#[schema(as = ChannelIntake)]
pub struct Intake {
    pub receiving_side: &'static str,
    pub state: String,
    #[schema(required)]
    pub code: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub last_connection_failure: Option<AttemptFailure>,
    #[schema(required)]
    pub block_reason: Option<&'static str>,
    #[schema(required)]
    pub handed_over_at: Option<String>,
    #[schema(required)]
    pub last_inbound_at: Option<String>,
}

#[derive(Clone, Debug, Serialize, utoipa::ToSchema)]
#[schema(as = ChannelAttemptFailure)]
pub struct AttemptFailure {
    pub code: String,
    pub at: String,
}

fn native_intake(channel: Option<&NyxbotChannel>) -> Intake {
    let evidence = channel.and_then(|c| {
        c.gateway_intake
            .as_ref()
            .filter(|i| Some(&i.binding_id) == c.binding_id.as_ref())
    });
    let last = evidence.and_then(|i| {
        i.last_inbound_at
            .filter(|at| i.handed_over_at.is_none_or(|handover| *at >= handover))
    });
    Intake {
        receiving_side: "native_gateway",
        state: if last.is_some() {
            "event_observed"
        } else {
            "unconfirmed"
        }
        .into(),
        code: last.is_none().then_some(NATIVE_UNCONFIRMED),
        block_reason: None,
        last_connection_failure: None,
        handed_over_at: evidence.and_then(|i| i.handed_over_at.map(|at| at.to_rfc3339())),
        last_inbound_at: last.map(|at| at.to_rfc3339()),
    }
}

/// The delivery sweep can check intake without reading bot credentials.
#[derive(serde::Deserialize)]
pub(crate) struct IntakeBot {
    #[serde(rename = "_id")]
    id: String,
    user_id: String,
    platform: String,
    platform_bot_id: String,
    status: String,
    is_active: bool,
    #[serde(default)]
    diagnostics: crate::models::channel_bot::ChannelBotDiagnostics,
}

impl From<&ChannelBot> for IntakeBot {
    fn from(bot: &ChannelBot) -> Self {
        Self {
            id: bot.id.clone(),
            user_id: bot.user_id.clone(),
            platform: bot.platform.clone(),
            platform_bot_id: bot.platform_bot_id.clone(),
            status: bot.status.clone(),
            is_active: bot.is_active,
            diagnostics: bot.diagnostics.clone(),
        }
    }
}

pub(crate) fn project(
    bot: &ChannelBot,
    channel: Option<&NyxbotChannel>,
    block: Option<&'static str>,
    live_lease: bool,
) -> Intake {
    project_intake(&bot.into(), channel, block, live_lease)
}

fn project_intake(
    bot: &IntakeBot,
    channel: Option<&NyxbotChannel>,
    block: Option<&'static str>,
    live_lease: bool,
) -> Intake {
    if let Some(row) = channel.filter(|row| native(Some(row))) {
        let mut intake = native_intake(Some(row));
        if !crate::services::nyxbot_gateway_source::ready(row) {
            return intake;
        }
        let evidence = row
            .gateway_intake
            .as_ref()
            .filter(|i| row.binding_id.as_ref() == Some(&i.binding_id));
        let last_inbound = evidence.and_then(|i| {
            i.last_inbound_at
                .filter(|at| i.handed_over_at.is_none_or(|handover| *at >= handover))
        });
        let superseded_by_inbound = last_inbound
            .is_some_and(|at| row.delivery_checked_at.is_none_or(|checked| at > checked));
        if let Some(activation_block) =
            native_activation_block(row.gateway_native_activation.as_deref())
            && !superseded_by_inbound
        {
            intake.state = "not_started".into();
            intake.code = Some(NATIVE_BLOCKED);
            intake.block_reason = Some(activation_block);
            return intake;
        }
        let same_source = |binding: &str, remote: &str, bot_id: &str| {
            row.binding_id.as_deref() == Some(binding)
                && row.gateway_channel_id.as_deref() == Some(remote)
                && matches!(&row.gateway_source, Some(GatewaySource::Discord { bot_id: source }) if source == bot_id && source == &bot.platform_bot_id)
        };
        let observation = row.gateway_discord_connection.as_ref().filter(|saved| {
            same_source(&saved.binding_id, &saved.gateway_channel_id, &saved.bot_id)
        });
        if observation.is_some_and(|saved| saved.down) {
            intake.state = "connection_down".into();
            intake.code = Some(NATIVE_CONNECTION_DOWN);
        }
        if let Some(attempt) = row.gateway_discord_attempt.as_ref().filter(|failure| {
            same_source(
                &failure.binding_id,
                &failure.gateway_channel_id,
                &failure.bot_id,
            ) && !observation.is_some_and(|saved| !saved.down && saved.observed_at >= failure.at)
                && !evidence.is_some_and(|i| {
                    i.last_inbound_at >= Some(failure.at) || i.handed_over_at > Some(failure.at)
                })
        }) && let Some(code) = &attempt.failure_code
        {
            intake.last_connection_failure = Some(AttemptFailure {
                code: code.clone(),
                at: attempt.at.to_rfc3339(),
            });
        }
        return intake;
    }
    let state = bot
        .diagnostics
        .discord_gateway
        .as_ref()
        .map_or("unknown", |s| s.state.as_str());
    let (state_str, code, block_reason) = if block.is_some() {
        (state, Some(RELAY_BLOCKED), block)
    } else if message_content_refused(channel) && (state != "connected" || !live_lease) {
        (
            "message_content_required",
            Some(MESSAGE_CONTENT_REQUIRED),
            Some("message_content_required"),
        )
    } else if state == "stopped" {
        (state, Some(RELAY_STOPPED), None)
    } else if state != "connected" || !live_lease {
        (state, Some(RELAY_UNCONFIRMED), None)
    } else {
        (state, None, None)
    };
    Intake {
        receiving_side: "nyxid_relay",
        state: state_str.into(),
        code,
        block_reason,
        last_connection_failure: None,
        handed_over_at: None,
        last_inbound_at: bot.diagnostics.last_inbound_at.map(|t| t.to_rfc3339()),
    }
}

fn native(channel: Option<&NyxbotChannel>) -> bool {
    channel.is_some_and(|c| {
        c.transport == "gateway" && matches!(c.gateway_source, Some(GatewaySource::Discord { .. }))
    })
}

fn relay_candidate(bot: &IntakeBot) -> bool {
    // Match the socket discovery filter; preserve existing failure advice for
    // suspended/failed/inactive bots rather than asking them to start a socket.
    bot.is_active && matches!(bot.status.as_str(), "active" | "pending_webhook")
}

/// Match discord_gateway::enabled's owner flag precedence without per-bot I/O.
/// Two batched reads: active memberships, then the relevant compiled-flag rows.
async fn relay_enabled_owners(db: &Database, owners: &HashSet<&str>) -> AppResult<HashSet<String>> {
    use crate::services::feature_flag_service as flags;
    let owners: Vec<_> = owners.iter().copied().collect();
    flags::personal_batch(db, &owners, &[flags::DISCORD_GATEWAY_FLAG_KEY]).await
}

/// At most seven batched reads: channels/releases/leases (3), relay owner flag
/// resolution (2), and one fleet readiness report (2). No per-bot read loops,
/// provider probes, or intake advice inferred from an unloaded snapshot.
pub async fn load(db: &Database, bots: &[ChannelBot]) -> AppResult<HashMap<String, Intake>> {
    let bots: Vec<_> = bots
        .iter()
        .filter(|b| b.platform == "discord")
        .map(IntakeBot::from)
        .collect();
    load_intake(db, &bots, false).await
}

pub(crate) async fn delivery_candidates(
    db: &Database,
    bots: &[IntakeBot],
) -> AppResult<HashMap<String, Intake>> {
    load_intake(db, bots, true).await
}

async fn load_intake(
    db: &Database,
    bots: &[IntakeBot],
    selecting: bool,
) -> AppResult<HashMap<String, Intake>> {
    use crate::models::{
        coordination::LEASE_COLLECTION_NAME, nyxbot_channel::COLLECTION_NAME as CHANNELS,
        nyxbot_gateway_release::COLLECTION_NAME as RELEASES,
    };
    let ids: Vec<_> = bots
        .iter()
        .filter(|b| b.platform == "discord")
        .map(|b| b.id.as_str())
        .collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let channels: Vec<NyxbotChannel> = db
        .collection(CHANNELS)
        .find(doc! {"channel_bot_id":{"$in":&ids},"status":{"$in":["active","pending"]}})
        .await?
        .try_collect()
        .await?;
    let relay_owners: HashSet<_> = bots
        .iter()
        .filter(|b| b.platform == "discord")
        .filter(|b| {
            relay_candidate(b) && !native(channels.iter().find(|c| c.channel_bot_id == b.id))
        })
        .map(|b| b.user_id.as_str())
        .collect();
    let enabled = relay_enabled_owners(db, &relay_owners).await?;
    let ready = if enabled.is_empty() {
        true
    } else {
        let report = crate::services::security_readiness_service::serving_report(
            db,
            crate::services::feature_flag_service::DISCORD_GATEWAY_FLAG_KEY,
        )
        .await;
        // Health reads show unavailable readiness as blocked. A worker
        // selecting a page must leave the page due on a read error.
        if selecting {
            report?.serving_ready
        } else {
            report.is_ok_and(|report| report.serving_ready)
        }
    };
    let releases:Vec<Document>=db.collection(RELEASES).find(doc!{"channel_bot_id":{"$in":&ids},"$or":[
        {"state":{"$ne":"settled"}},{"resolution":{"$nin":crate::services::nyxbot_gateway_release_service::accepted_resolutions_bson()}}
    ]}).projection(doc!{"channel_bot_id":1,"native_drain_for":1,"native_not_before":1,"state":1,"last_error":1,"gateway_channel_id":1,"dispatch_started_at":1,"last_gateway_answer":1,"review_reason":1,"resolution":1}).await?.try_collect().await?;
    let leases:Vec<Document>=db.collection(LEASE_COLLECTION_NAME).find(doc!{"_id":{"$in":ids.iter().map(|id|format!("discord-gateway:{id}")).collect::<Vec<_>>()},"$expr":{"$gt":["$expires_at","$$NOW"]}}).projection(doc!{"_id":1}).await?.try_collect().await?;
    let mut result = HashMap::new();
    for bot in bots.iter().filter(|b| b.platform == "discord") {
        let channel = channels.iter().find(|c| c.channel_bot_id == bot.id);
        if !native(channel) && !relay_candidate(bot) {
            continue;
        }
        if !native(channel) && !enabled.contains(&bot.user_id) {
            let refused = message_content_refused(channel);
            result.insert(
                bot.id.clone(),
                Intake {
                    receiving_side: "interactions_only",
                    state: if refused {
                        "message_content_required"
                    } else {
                        "not_enabled"
                    }
                    .into(),
                    code: refused.then_some(MESSAGE_CONTENT_REQUIRED),
                    block_reason: refused.then_some("message_content_required"),
                    last_connection_failure: None,
                    handed_over_at: None,
                    last_inbound_at: bot.diagnostics.last_inbound_at.map(|at| at.to_rfc3339()),
                },
            );
            continue;
        }
        let block = if !ready {
            Some("readiness_unavailable")
        } else if channel.is_some_and(|c| {
            c.pending_agent_api_key_id.is_some() || c.gateway_setup_release_id.is_some()
        }) {
            Some("setup_pending")
        } else if releases
            .iter()
            .any(|r| r.get_str("channel_bot_id") == Ok(&bot.id))
        {
            releases
                .iter()
                .filter(|r| r.get_str("channel_bot_id") == Ok(&bot.id))
                .map(release_block_reason)
                .min_by_key(|reason| match *reason {
                    "preserved" => 0,
                    "destination_changed" => 1,
                    "owner_unavailable" => 2,
                    "auth_refused" => 3,
                    "identity_unconfirmed" | "changed_version" => 4,
                    "create_outcome_unconfirmed" => 5,
                    "release_unresolved" => 6,
                    _ => 7,
                })
        } else if channel.is_some_and(|c| c.transport != "direct") {
            Some("gateway_owned")
        } else {
            None
        };
        let lease = leases
            .iter()
            .any(|l| l.get_str("_id") == Ok(format!("discord-gateway:{}", bot.id).as_str()));
        result.insert(bot.id.clone(), project_intake(bot, channel, block, lease));
    }
    Ok(result)
}

fn release_block_reason(row: &Document) -> &'static str {
    use crate::services::nyxbot_gateway_release_service::diagnostic_reason;
    if row.get_str("state") == Ok("settled") {
        return "preserved";
    }
    let current = diagnostic_reason(row.get_str("last_error").ok());
    // A fresh not-found observation supersedes historical refusal evidence;
    // it still cannot prove that an unacknowledged create never happened.
    if current == "create_outcome_unconfirmed"
        && row.get_str("gateway_channel_id").is_err()
        && row.get_datetime("dispatch_started_at").is_ok()
        && matches!(row.get_str("last_gateway_answer"), Err(_) | Ok("not_found"))
    {
        return "create_outcome_unconfirmed";
    }
    // Keep the original actionable reason through a transient re-observation.
    let reason = if row.get_str("state") == Ok("review_required")
        && matches!(current, "unavailable" | "unspecified")
    {
        row.get_str("review_reason")
            .ok()
            .map(|r| diagnostic_reason(Some(r)))
            .filter(|r| *r != "unspecified")
            .unwrap_or(current)
    } else {
        current
    };
    if matches!(
        reason,
        "preserved"
            | "destination_changed"
            | "owner_unavailable"
            | "auth_refused"
            | "identity_unconfirmed"
            | "changed_version"
    ) {
        return reason;
    }
    if row.get_datetime("native_not_before").is_ok() {
        "native_draining"
    } else {
        "release_unresolved"
    }
}

pub fn advice(intake: &Intake) -> Option<super::Recommendation> {
    if matches!(
        intake.code,
        Some(NATIVE_UNCONFIRMED | NATIVE_CONNECTION_DOWN)
    ) && let Some(failure) = &intake.last_connection_failure
    {
        let guidance = match failure.code.as_str() {
            "disallowed_intents" => {
                "Check Message Content Intent in Discord Developer Portal > Bot > Privileged Gateway Intents. Verified apps need Discord approval."
            }
            "authentication_failed" | "discovery_unauthorized" => {
                "Check the bot token for this Discord application."
            }
            _ => "Ask a gateway administrator to inspect native Discord intake.",
        };
        return Some(super::advice(
            "contact_admin",
            format!(
                "The Agent Event Gateway reported a failed Discord connection attempt at {} ({}). {guidance}",
                failure.at, failure.code
            ),
        ));
    }
    let (action, text) = match intake.code? {
        RELAY_BLOCKED if intake.block_reason == Some("readiness_unavailable") => (
            "contact_admin",
            "Discord relay is enabled, but fleet readiness is unavailable. An administrator must restore channel:discord-gateway readiness across the serving replicas before intake can resume.",
        ),
        RELAY_BLOCKED if intake.block_reason == Some("create_outcome_unconfirmed") => (
            "contact_admin",
            "The gateway reports this connection as missing and cannot yet confirm the record was never created. NyxID keeps checking automatically, up to one hour apart. Ask a platform administrator to review the release using the link to this bot’s NyxID page and verify with the gateway that the original request can no longer complete. Relay intake stays paused until cleanup is confirmed and the 90-second drain finishes, so a second Discord session cannot start.",
        ),
        RELAY_BLOCKED if intake.block_reason == Some("preserved") => (
            "contact_admin",
            "An administrator preserved the gateway record. NyxID will not delete it automatically. A platform administrator must arrange its removal at the gateway; NyxID keeps checking for confirmed absence before the safety drain and relay restart.",
        ),
        RELAY_BLOCKED if intake.block_reason == Some("destination_changed") => (
            "contact_admin",
            "The configured gateway destination no longer matches this release. A platform administrator must restore or reconcile the catalog destination. NyxID keeps checking, but cannot send cleanup to a different destination without matching authority.",
        ),
        RELAY_BLOCKED if intake.block_reason == Some("owner_unavailable") => (
            "contact_admin",
            "The release owner's account is unavailable. A platform administrator must restore the owner's authority or arrange gateway cleanup. NyxID keeps checking; relay intake remains paused until cleanup is confirmed and the safety drain finishes.",
        ),
        RELAY_BLOCKED if intake.block_reason == Some("auth_refused") => (
            "contact_admin",
            "The gateway refused NyxID's cleanup authority. A gateway administrator must restore creator authentication and permission for this owner. NyxID keeps checking; a native activation retry cannot bypass this refusal.",
        ),
        RELAY_BLOCKED
            if matches!(
                intake.block_reason,
                Some("identity_unconfirmed" | "changed_version")
            ) =>
        {
            (
                "contact_admin",
                "The gateway record's identity or version does not match the retained cleanup authority. A platform administrator must inspect the release and coordinate with the gateway administrator. NyxID keeps checking but will not delete a replacement record or start a second Discord session.",
            )
        }
        RELAY_BLOCKED if intake.block_reason == Some("native_draining") => (
            "contact_admin",
            "NyxID is waiting for the 90-second safety drain after confirmed gateway cleanup. Discord relay intake resumes automatically after all retained releases are resolved.",
        ),
        RELAY_BLOCKED if intake.block_reason == Some("release_unresolved") => (
            "contact_admin",
            "NyxID is automatically rechecking the retained gateway release, with retries up to one hour apart. Relay intake resumes only after the gateway confirms cleanup and the 90-second safety drain finishes. Uncertain creation or deletion keeps intake paused; NyxID will not start a second Discord session.",
        ),
        RELAY_BLOCKED => (
            "contact_admin",
            "Discord relay intake is blocked by a retained setup or release fence. NyxID repairs safe failed attempts automatically. An administrator must review unresolved gateway releases; do not start a second Discord session.",
        ),
        RELAY_STOPPED => (
            "contact_admin",
            "Discord relay intake is stopped. No current relay connection is confirmed. Ask an administrator to check channel:discord-gateway, replica readiness and retained gateway releases. Eligible relay sessions restart automatically.",
        ),
        RELAY_UNCONFIRMED => (
            "verify",
            "Discord relay intake is not confirmed connected. Check the reported state, bot token, Message Content Intent and channel permissions. A stale connected report is not live connection proof.",
        ),
        NATIVE_BLOCKED if intake.block_reason == Some("capacity_exceeded") => (
            "contact_admin",
            "The Agent Event Gateway did not start native Discord intake because its native Discord capacity is full (capacity_exceeded). Ask a gateway administrator to increase native Discord capacity or free a slot. NyxID retains this channel's native assignment.",
        ),
        NATIVE_BLOCKED if intake.block_reason == Some("not_selected") => (
            "contact_admin",
            "The Agent Event Gateway did not select this bot for native Discord intake (not_selected). Ask a gateway administrator to check native Discord rollout selection for this channel. NyxID retains this channel's native assignment.",
        ),
        NATIVE_BLOCKED if intake.block_reason == Some("admissions_paused") => (
            "contact_admin",
            "The Agent Event Gateway paused native Discord admissions (admissions_paused), so this bot was not started. Ask a gateway administrator to resume native Discord admissions. NyxID retains this channel's native assignment.",
        ),
        NATIVE_BLOCKED if intake.block_reason == Some("disabled") => (
            "contact_admin",
            "Native Discord intake is disabled on the Agent Event Gateway (disabled), so this bot was not started. Ask a gateway administrator to check CMA native Discord configuration. NyxID retains this channel's native assignment.",
        ),
        NATIVE_BLOCKED if intake.block_reason == Some("routing_required") => (
            "contact_admin",
            "The Agent Event Gateway did not start native Discord intake because channel routing is required (routing_required). Ask a gateway administrator to inspect this channel's routing state. NyxID retains this channel's native assignment.",
        ),
        NATIVE_BLOCKED if intake.block_reason == Some("provider_unavailable") => (
            "contact_admin",
            "The Agent Event Gateway did not start native Discord intake because its Discord provider is unavailable (provider_unavailable). Ask a gateway administrator to check CMA native Discord intake. NyxID retains this channel's native assignment.",
        ),
        NATIVE_BLOCKED => (
            "contact_admin",
            "The Agent Event Gateway did not start native Discord intake. Ask a gateway administrator to check CMA native Discord activation. NyxID retains this channel's native assignment.",
        ),
        MESSAGE_CONTENT_REQUIRED => (
            "verify",
            "Native Discord intake was refused because Message Content Intent is off. Open Discord Developer Portal > Bot > Privileged Gateway Intents, enable Message Content Intent and save your changes, then retry native gateway activation. Verified apps need Discord approval.",
        ),
        NATIVE_CONNECTION_DOWN => (
            "contact_admin",
            "The Agent Event Gateway reports that its native Discord connection is down or stale. Ask an administrator to check CMA native intake and restore the connection. NyxID retains this channel’s native assignment.",
        ),
        NATIVE_UNCONFIRMED => (
            "contact_admin",
            "Intake is assigned to the native Agent Event Gateway, but no authenticated event is confirmed for this hand-over. Gateway selection does not confirm connection health. Send a message and ask an administrator to check CMA native intake; NyxID has not switched this bot back to relay.",
        ),
        _ => return None,
    };
    Some(super::advice(action, text.into()))
}

pub const INTAKE_CODES: &[&str] = &[
    RELAY_STOPPED,
    RELAY_BLOCKED,
    RELAY_UNCONFIRMED,
    NATIVE_UNCONFIRMED,
    NATIVE_BLOCKED,
    NATIVE_CONNECTION_DOWN,
    MESSAGE_CONTENT_REQUIRED,
];

pub fn is_intake_code(code: &str) -> bool {
    INTAKE_CODES.contains(&code)
}
