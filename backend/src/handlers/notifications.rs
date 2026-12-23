use axum::{Json, extract::State};
use chrono::Utc;
use mongodb::bson::{self, doc};
use rand::RngExt;
use serde::{Deserialize, Serialize};

use crate::AppState;
use crate::errors::{AppError, AppResult};
use crate::models::notification_channel::{COLLECTION_NAME, NotificationChannel};
use crate::mw::auth::AuthUser;
use crate::services::approval_policy::GlobalApprovalMode;
use crate::services::{audit_service, notification_service};
use crate::telemetry::{TelemetryContext, TelemetryEvent, emit_event};

// --- Response types ---

#[derive(Debug, Serialize)]
pub struct NotificationSettingsResponse {
    pub id: String,
    pub telegram_connected: bool,
    pub telegram_link_pending: bool,
    pub telegram_username: Option<String>,
    pub telegram_enabled: bool,
    /// Compatibility flag: some operations need approval. Use global_approval_mode for the scope.
    pub approval_required: bool,
    pub global_approval_mode: GlobalApprovalMode,
    /// Retained for older clients; required approval is never suspended by delivery.
    pub approval_suspended: bool,
    pub approval_delivery_configured: bool,
    pub approval_web_available: bool,
    pub approval_timeout_secs: u32,
    pub grant_expiry_days: u32,
    pub push_enabled: bool,
    pub group_mentions_enabled: bool,
    pub push_device_count: usize,
    pub updated_at: String,
}

/// Assistant postcondition projection for notification settings.  The detail
/// response may contain an upstream Telegram username; the projection omits
/// it and retains only booleans, counters, the binding id, and a timestamp.
#[derive(Debug, Serialize)]
pub struct NotificationSettingsAuthorizationEvidenceResponse {
    pub id: String,
    pub telegram_connected: bool,
    pub telegram_link_pending: bool,
    pub telegram_enabled: bool,
    /// Compatibility flag: some operations need approval. Use global_approval_mode for the scope.
    pub approval_required: bool,
    pub global_approval_mode: GlobalApprovalMode,
    pub approval_timeout_secs: u32,
    pub grant_expiry_days: u32,
    pub push_enabled: bool,
    pub group_mentions_enabled: bool,
    pub push_device_count: usize,
    pub updated_at: String,
}

impl NotificationSettingsAuthorizationEvidenceResponse {
    pub fn from_settings_response(response: &NotificationSettingsResponse) -> Self {
        Self {
            id: response.id.clone(),
            telegram_connected: response.telegram_connected,
            telegram_link_pending: response.telegram_link_pending,
            telegram_enabled: response.telegram_enabled,
            approval_required: response.approval_required,
            global_approval_mode: response.global_approval_mode,
            approval_timeout_secs: response.approval_timeout_secs,
            grant_expiry_days: response.grant_expiry_days,
            push_enabled: response.push_enabled,
            group_mentions_enabled: response.group_mentions_enabled,
            push_device_count: response.push_device_count,
            updated_at: response.updated_at.clone(),
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct UpdateNotificationSettingsRequest {
    pub telegram_enabled: Option<bool>,
    pub approval_required: Option<bool>,
    pub global_approval_mode: Option<GlobalApprovalMode>,
    pub approval_timeout_secs: Option<u32>,
    pub grant_expiry_days: Option<u32>,
    pub push_enabled: Option<bool>,
    pub group_mentions_enabled: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct TelegramLinkResponse {
    pub link_code: String,
    pub bot_username: String,
    pub expires_in_secs: u32,
    pub instructions: String,
}

#[derive(Debug, Serialize)]
pub struct MessageResponse {
    pub message: String,
}

// --- Handlers ---

/// GET /api/v1/notifications/settings
pub async fn get_settings(
    State(state): State<AppState>,
    auth_user: AuthUser,
) -> AppResult<Json<NotificationSettingsResponse>> {
    let user_id = auth_user.user_id.to_string();
    let channel = notification_service::get_or_create_channel(&state.db, &user_id).await?;

    Ok(Json(to_settings_response(
        &channel,
        delivery_configured(&state, &channel),
    )))
}

/// GET /api/v1/notifications/settings/authorization
pub async fn get_settings_authorization(
    State(state): State<AppState>,
    auth_user: AuthUser,
) -> AppResult<Json<NotificationSettingsAuthorizationEvidenceResponse>> {
    let Json(detail) = get_settings(State(state), auth_user).await?;
    Ok(Json(
        NotificationSettingsAuthorizationEvidenceResponse::from_settings_response(&detail),
    ))
}

/// PUT /api/v1/notifications/settings
pub async fn update_settings(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Json(body): Json<UpdateNotificationSettingsRequest>,
) -> AppResult<Json<NotificationSettingsResponse>> {
    let requested_mode =
        GlobalApprovalMode::from_update(body.approval_required, body.global_approval_mode)?;
    let user_id = auth_user.user_id.to_string();
    let channel = notification_service::get_or_create_channel(&state.db, &user_id).await?;

    // Validate ranges
    if let Some(timeout) = body.approval_timeout_secs
        && !(10..=300).contains(&timeout)
    {
        return Err(AppError::ValidationError(
            "approval_timeout_secs must be between 10 and 300".to_string(),
        ));
    }
    if let Some(days) = body.grant_expiry_days
        && !(1..=365).contains(&days)
    {
        return Err(AppError::ValidationError(
            "grant_expiry_days must be between 1 and 365".to_string(),
        ));
    }

    // Cannot enable Telegram without a linked chat
    if body.telegram_enabled == Some(true) && channel.telegram_chat_id.is_none() {
        return Err(AppError::BadRequest(
            "Cannot enable Telegram notifications without linking your Telegram account first"
                .to_string(),
        ));
    }

    // Cannot enable push without at least one registered device
    if body.push_enabled == Some(true) && channel.push_devices.is_empty() {
        return Err(AppError::BadRequest(
            "Cannot enable push notifications without registering at least one device first"
                .to_string(),
        ));
    }

    let now = bson::DateTime::from_chrono(Utc::now());
    let mut update_doc = doc! { "updated_at": now };

    if let Some(v) = body.telegram_enabled {
        update_doc.insert("telegram_enabled", v);
    }
    let mut unset_doc = doc! {};
    match requested_mode {
        Some(GlobalApprovalMode::WritesOnly) => {
            update_doc.insert("approval_writes_only", true);
            unset_doc.insert("approval_required", "");
        }
        Some(mode) => {
            if let Some(v) = mode.stored() {
                update_doc.insert("approval_required", v);
            }
            unset_doc.insert("approval_writes_only", "");
        }
        None => {}
    }
    if let Some(v) = body.approval_timeout_secs {
        debug_assert!(
            v <= i32::MAX as u32,
            "approval_timeout_secs exceeds i32::MAX"
        );
        update_doc.insert("approval_timeout_secs", v as i32);
    }
    if let Some(v) = body.grant_expiry_days {
        debug_assert!(v <= i32::MAX as u32, "grant_expiry_days exceeds i32::MAX");
        update_doc.insert("grant_expiry_days", v as i32);
    }
    if let Some(v) = body.group_mentions_enabled {
        update_doc.insert("group_mentions_enabled", v);
    }
    if let Some(v) = body.push_enabled {
        update_doc.insert("push_enabled", v);
    }

    let mut update = doc! { "$set": update_doc };
    if !unset_doc.is_empty() {
        update.insert("$unset", unset_doc);
    }
    state
        .db
        .collection::<NotificationChannel>(COLLECTION_NAME)
        .update_one(doc! { "_id": &channel.id }, update)
        .await?;

    let updated = notification_service::get_or_create_channel(&state.db, &user_id).await?;

    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "notification_settings_updated",
        Some(serde_json::json!({
            "telegram_enabled": updated.telegram_enabled,
            "approval_required": updated.approval_required,
            "global_approval_mode": GlobalApprovalMode::of_channel(&updated),
            "approval_suspended": false,
            "approval_delivery_configured": delivery_configured(&state, &updated),
            "approval_timeout_secs": updated.approval_timeout_secs,
            "grant_expiry_days": updated.grant_expiry_days,
            "push_enabled": updated.push_enabled,
            "group_mentions_enabled": updated.group_mentions_enabled,
        })),
    );

    Ok(Json(to_settings_response(
        &updated,
        delivery_configured(&state, &updated),
    )))
}

// TODO(telemetry): emit `notification.channel_linked { channel: "telegram" }`
// from the Telegram webhook handler (`handlers/telegram_webhook.rs`), where
// the link is actually completed when the user sends the /start code to the
// bot. This handler only generates the link code; emitting here would misfire
// whenever a user starts but never finishes the flow. Webhook file is out of
// scope for this chunk.
//
/// POST /api/v1/notifications/telegram/link
///
/// Generate a one-time link code for connecting Telegram account.
pub async fn telegram_link(
    State(state): State<AppState>,
    auth_user: AuthUser,
) -> AppResult<Json<TelegramLinkResponse>> {
    let user_id = auth_user.user_id.to_string();
    let channel = notification_service::get_or_create_channel(&state.db, &user_id).await?;

    // Generate an 8-character alphanumeric code (~41 bits of entropy)
    let code: String = {
        let mut rng = crate::crypto::os_rng();
        (0..8)
            .map(|_| {
                let idx = rng.random_range(0..36);
                if idx < 10 {
                    (b'0' + idx) as char
                } else {
                    (b'A' + idx - 10) as char
                }
            })
            .collect()
    };
    let link_code = format!("NYXID-{code}");

    let expires_at = Utc::now() + chrono::Duration::minutes(5);
    let now = bson::DateTime::from_chrono(Utc::now());

    state
        .db
        .collection::<NotificationChannel>(COLLECTION_NAME)
        .update_one(
            doc! { "_id": &channel.id },
            doc! {
                "$set": {
                    "telegram_link_code": &link_code,
                    "telegram_link_code_expires_at": bson::DateTime::from_chrono(expires_at),
                    "updated_at": now,
                }
            },
        )
        .await?;

    let bot_username = state
        .config
        .telegram_bot_username
        .clone()
        .unwrap_or_else(|| "NyxIDBot".to_string());

    Ok(Json(TelegramLinkResponse {
        link_code: link_code.clone(),
        bot_username: bot_username.clone(),
        expires_in_secs: 300,
        instructions: format!("Send /start {link_code} to @{bot_username} on Telegram"),
    }))
}

/// DELETE /api/v1/notifications/telegram
///
/// Disconnect Telegram from the user's notification settings.
pub async fn telegram_disconnect(
    State(state): State<AppState>,
    auth_user: AuthUser,
    tele: TelemetryContext,
) -> AppResult<Json<MessageResponse>> {
    let user_id = auth_user.user_id.to_string();
    let channel = notification_service::get_or_create_channel(&state.db, &user_id).await?;

    let now = bson::DateTime::from_chrono(Utc::now());
    let set_doc = doc! {
        "telegram_chat_id": bson::Bson::Null,
        "telegram_username": bson::Bson::Null,
        "telegram_enabled": false,
        "telegram_link_code": bson::Bson::Null,
        "telegram_link_code_expires_at": bson::Bson::Null,
        "updated_at": now,
    };

    state
        .db
        .collection::<NotificationChannel>(COLLECTION_NAME)
        .update_one(doc! { "_id": &channel.id }, doc! { "$set": set_doc })
        .await?;

    let updated_channel = notification_service::get_or_create_channel(&state.db, &user_id).await?;
    let web_only = GlobalApprovalMode::of_channel(&updated_channel) != GlobalApprovalMode::Off
        && !delivery_configured(&state, &updated_channel);

    audit_service::log_for_user(
        state.db.clone(),
        &auth_user,
        "telegram_disconnected",
        if web_only {
            Some(
                serde_json::json!({ "approval_suspended": false, "approval_delivery_configured": false }),
            )
        } else {
            None
        },
    );

    // Telemetry: notification.channel_unlinked (Telegram). Only emit
    // when the pre-update state actually had Telegram linked --
    // otherwise a repeated tap / retry / no-op disconnect would
    // fabricate unlink activity. The endpoint is idempotent, so this
    // handler must be too.
    let telegram_was_linked = channel.telegram_chat_id.is_some() || channel.telegram_enabled;
    if telegram_was_linked {
        emit_event(
            state.telemetry.as_deref(),
            &user_id,
            auth_user.api_key_id.as_deref(),
            &tele,
            TelemetryEvent::NotificationChannelUnlinked {
                channel: "telegram".to_string(),
            },
        )
        .await;
    }

    let message = if web_only {
        "Telegram disconnected. Approval remains required. Review pending requests in Approval History on the web.".to_string()
    } else {
        "Telegram disconnected".to_string()
    };

    Ok(Json(MessageResponse { message }))
}

fn delivery_configured(state: &AppState, channel: &NotificationChannel) -> bool {
    notification_service::approval_delivery_configured(
        channel,
        &state.config,
        state.fcm_auth.is_some(),
        state.apns_auth.is_some(),
    )
}

fn to_settings_response(
    channel: &NotificationChannel,
    delivery_configured: bool,
) -> NotificationSettingsResponse {
    NotificationSettingsResponse {
        id: channel.id.clone(),
        telegram_connected: channel.telegram_chat_id.is_some(),
        telegram_link_pending: channel.telegram_link_code.is_some()
            && channel
                .telegram_link_code_expires_at
                .is_some_and(|expires_at| expires_at > Utc::now()),
        telegram_username: channel.telegram_username.clone(),
        telegram_enabled: channel.telegram_enabled,
        approval_required: GlobalApprovalMode::of_channel(channel) != GlobalApprovalMode::Off,
        global_approval_mode: GlobalApprovalMode::of_channel(channel),
        approval_suspended: false,
        approval_delivery_configured: delivery_configured,
        approval_web_available: true,
        approval_timeout_secs: channel.approval_timeout_secs,
        grant_expiry_days: channel.grant_expiry_days,
        push_enabled: channel.push_enabled,
        group_mentions_enabled: channel.group_mentions_enabled,
        push_device_count: channel.push_devices.len(),
        updated_at: channel.updated_at.to_rfc3339(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn group_mentions_setting_defaults_on_and_partial_updates_preserve_it() {
        let db = crate::test_utils::connect_test_database("group_mentions_settings")
            .await
            .unwrap();
        let state = crate::test_utils::test_app_state(db.clone());
        let owner = uuid::Uuid::new_v4().to_string();
        let auth = || crate::test_utils::test_auth_user(&owner);
        assert!(
            get_settings(State(state.clone()), auth())
                .await
                .unwrap()
                .0
                .group_mentions_enabled
        );
        for input in [
            serde_json::json!({"group_mentions_enabled":false}),
            serde_json::json!({"approval_timeout_secs":60}),
        ] {
            let response = update_settings(
                State(state.clone()),
                auth(),
                Json(serde_json::from_value(input).unwrap()),
            )
            .await
            .unwrap()
            .0;
            assert!(!response.group_mentions_enabled);
        }
        db.collection::<bson::Document>(COLLECTION_NAME)
            .update_one(
                doc! {"user_id":&owner},
                doc! {"$unset":{"group_mentions_enabled":""}},
            )
            .await
            .unwrap();
        assert!(
            get_settings(State(state), auth())
                .await
                .unwrap()
                .0
                .group_mentions_enabled
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn unrelated_settings_preserve_unset_mode_and_conflicting_choices_do_not_create_rows() {
        let db = crate::test_utils::connect_test_database("notification_unset_mode_updates")
            .await
            .expect("real Mongo required");
        let state = crate::test_utils::test_app_state(db.clone());
        let owner = uuid::Uuid::new_v4().to_string();
        let request =
            |value| serde_json::from_value::<UpdateNotificationSettingsRequest>(value).unwrap();
        for (mode, legacy) in [("writes_only", true), ("all", false), ("off", true)] {
            let result = update_settings(
                State(state.clone()),
                crate::test_utils::test_auth_user(&owner),
                Json(request(
                    serde_json::json!({"global_approval_mode":mode,"approval_required":legacy}),
                )),
            )
            .await;
            assert!(matches!(result, Err(AppError::ValidationError(_))));
        }
        assert_eq!(
            db.collection::<NotificationChannel>(COLLECTION_NAME)
                .count_documents(doc! {"user_id":&owner})
                .await
                .unwrap(),
            0
        );
        let Json(updated) = update_settings(
            State(state.clone()),
            crate::test_utils::test_auth_user(&owner),
            Json(request(
                serde_json::json!({"approval_timeout_secs":60,"telegram_enabled":false}),
            )),
        )
        .await
        .unwrap();
        assert_eq!(updated.global_approval_mode, GlobalApprovalMode::Off);
        assert!(!updated.approval_required);
        assert_eq!(updated.approval_timeout_secs, 60);
        let raw = || async {
            db.collection::<bson::Document>(COLLECTION_NAME)
                .find_one(doc! {"user_id":&owner})
                .await
                .unwrap()
                .unwrap()
        };
        let row = raw().await;
        assert!(!row.contains_key("approval_required"));
        assert!(!row.contains_key("approval_writes_only"));
        // Writes only is stored as its own marker with the boolean removed, so
        // replicas that only read the boolean still see Writes only.
        for (mode, legacy, marker) in [
            ("writes_only", None, Some(true)),
            ("all", Some(true), None),
            ("writes_only", None, Some(true)),
            ("off", Some(false), None),
        ] {
            let Json(updated) = update_settings(
                State(state.clone()),
                crate::test_utils::test_auth_user(&owner),
                Json(request(serde_json::json!({"global_approval_mode":mode}))),
            )
            .await
            .unwrap();
            assert_eq!(
                serde_json::to_value(updated.global_approval_mode).unwrap(),
                mode
            );
            assert_eq!(updated.approval_required, mode != "off");
            let row = raw().await;
            assert_eq!(row.get_bool("approval_required").ok(), legacy, "{mode}");
            assert_eq!(row.get_bool("approval_writes_only").ok(), marker, "{mode}");
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn web_only_settings_allow_explicit_enable_opt_out_and_disabled_delivery() {
        let db = crate::test_utils::connect_test_database("notification_web_settings")
            .await
            .expect("configured Mongo required");
        let state = crate::test_utils::test_app_state(db.clone());
        let owner = uuid::Uuid::new_v4().to_string();
        let Json(first) = get_settings(
            State(state.clone()),
            crate::test_utils::test_auth_user(&owner),
        )
        .await
        .unwrap();
        assert!(!first.approval_required && first.approval_web_available);
        assert_eq!(first.global_approval_mode, GlobalApprovalMode::Off);
        assert!(!first.approval_suspended && !first.approval_delivery_configured);
        assert_eq!(first.approval_timeout_secs, 300);
        for required in [false, true] {
            let Json(result) = update_settings(
                State(state.clone()),
                crate::test_utils::test_auth_user(&owner),
                Json(UpdateNotificationSettingsRequest {
                    group_mentions_enabled: None,
                    telegram_enabled: Some(false),
                    push_enabled: Some(false),
                    approval_required: Some(required),
                    global_approval_mode: None,
                    approval_timeout_secs: None,
                    grant_expiry_days: None,
                }),
            )
            .await
            .unwrap();
            assert_eq!(result.approval_required, required);
            assert!(!result.approval_suspended);
            assert_eq!(
                crate::services::approval_service::user_requires_approval(
                    &db,
                    &owner,
                    &crate::models::service_approval_config::ApprovalVerb::Write
                )
                .await
                .unwrap(),
                required
            );
        }
        let mut channel = notification_service::get_or_create_channel(&db, &owner)
            .await
            .unwrap();
        channel.push_enabled = true;
        channel
            .push_devices
            .push(crate::models::notification_channel::DeviceToken {
                device_id: "dummy".into(),
                platform: "fcm".into(),
                token: "dummy".into(),
                device_name: None,
                app_id: None,
                registered_at: Utc::now(),
                last_used_at: None,
            });
        let mut config = state.config.clone();
        config.fcm_project_id = Some("fixture-project".into());
        assert!(!notification_service::approval_delivery_configured(
            &channel, &config, false, false
        ));
        assert!(notification_service::approval_delivery_configured(
            &channel, &config, true, false
        ));
        channel.push_devices[0].token.clear();
        assert!(!notification_service::approval_delivery_configured(
            &channel, &config, true, true
        ));
        channel.push_devices[0].token = "dummy".into();
        channel.push_devices[0].platform = "apns".into();
        assert!(!notification_service::approval_delivery_configured(
            &channel, &config, true, true
        ));
        config.apns_topic = Some("dev.fixture.app".into());
        assert!(notification_service::approval_delivery_configured(
            &channel, &config, false, true
        ));
        channel.push_devices[0].platform = "unsupported".into();
        assert!(!notification_service::approval_delivery_configured(
            &channel, &config, true, true
        ));
    }

    fn make_channel() -> NotificationChannel {
        NotificationChannel {
            id: uuid::Uuid::new_v4().to_string(),
            user_id: uuid::Uuid::new_v4().to_string(),
            telegram_chat_id: None,
            telegram_username: None,
            telegram_enabled: false,
            telegram_link_code: None,
            telegram_link_code_expires_at: None,
            approval_timeout_secs: 30,
            grant_expiry_days: 30,
            approval_required: Some(false),
            approval_writes_only: None,
            group_mentions_enabled: true,
            push_enabled: false,
            push_devices: vec![],
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    // --- Pure function tests: to_settings_response ---

    #[test]
    fn to_settings_response_defaults_with_no_telegram_and_no_push() {
        let channel = make_channel();
        let resp = to_settings_response(&channel, false);

        assert!(!resp.telegram_connected);
        assert!(resp.telegram_username.is_none());
        assert!(!resp.telegram_enabled);
        assert!(!resp.approval_required);
        assert!(!resp.approval_suspended);
        assert_eq!(resp.approval_timeout_secs, 30);
        assert_eq!(resp.grant_expiry_days, 30);
        assert!(!resp.push_enabled);
        assert_eq!(resp.push_device_count, 0);
    }

    #[test]
    fn to_settings_response_with_telegram_connected() {
        let mut channel = make_channel();
        channel.telegram_chat_id = Some(12345);
        channel.telegram_username = Some("testuser".to_string());
        channel.telegram_enabled = true;

        let resp = to_settings_response(&channel, false);

        assert!(resp.telegram_connected);
        assert_eq!(resp.telegram_username.as_deref(), Some("testuser"));
        assert!(resp.telegram_enabled);
    }

    #[test]
    fn to_settings_response_counts_push_devices() {
        let mut channel = make_channel();
        channel.push_enabled = true;
        for i in 0..3 {
            channel
                .push_devices
                .push(crate::models::notification_channel::DeviceToken {
                    device_id: format!("device-{i}"),
                    platform: "fcm".to_string(),
                    token: format!("token-{i}"),
                    device_name: None,
                    app_id: None,
                    registered_at: Utc::now(),
                    last_used_at: None,
                });
        }

        let resp = to_settings_response(&channel, false);

        assert!(resp.push_enabled);
        assert_eq!(resp.push_device_count, 3);
    }

    #[test]
    fn to_settings_response_with_custom_approval_settings() {
        let mut channel = make_channel();
        channel.approval_required = Some(true);
        channel.approval_timeout_secs = 120;
        channel.grant_expiry_days = 7;

        let resp = to_settings_response(&channel, false);

        assert!(resp.approval_required);
        assert!(!resp.approval_suspended);
        assert!(resp.approval_web_available);
        assert!(!resp.approval_delivery_configured);
        assert_eq!(resp.approval_timeout_secs, 120);
        assert_eq!(resp.grant_expiry_days, 7);
    }

    #[test]
    fn notification_authorization_projection_omits_telegram_username() {
        let mut channel = make_channel();
        channel.telegram_chat_id = Some(42);
        channel.telegram_username = Some("Bearer nyxid_ag_abcdefghijklmnop".to_string());
        channel.updated_at = Utc::now();
        let detail = to_settings_response(&channel, false);
        let value = serde_json::to_value(
            NotificationSettingsAuthorizationEvidenceResponse::from_settings_response(&detail),
        )
        .unwrap();
        assert!(value.get("telegram_username").is_none());
        assert!(value.to_string().find("nyxid_").is_none());
        assert_eq!(value["id"], channel.id);
    }

    // --- Serialization tests: NotificationSettingsResponse ---

    #[test]
    fn notification_settings_response_serialization() {
        let resp = NotificationSettingsResponse {
            id: "binding-1".to_string(),
            telegram_connected: true,
            telegram_link_pending: false,
            telegram_username: Some("alice".to_string()),
            telegram_enabled: true,
            approval_required: false,
            global_approval_mode: GlobalApprovalMode::Off,
            approval_suspended: false,
            approval_delivery_configured: false,
            approval_web_available: true,
            approval_timeout_secs: 60,
            grant_expiry_days: 14,
            group_mentions_enabled: true,
            push_enabled: true,
            push_device_count: 2,
            updated_at: "2024-01-01T00:00:00Z".to_string(),
        };
        let json = serde_json::to_value(&resp).unwrap();

        assert_eq!(json["telegram_connected"], true);
        assert_eq!(json["telegram_username"], "alice");
        assert_eq!(json["telegram_enabled"], true);
        assert_eq!(json["approval_required"], false);
        assert_eq!(json["approval_suspended"], false);
        assert_eq!(json["approval_timeout_secs"], 60);
        assert_eq!(json["grant_expiry_days"], 14);
        assert_eq!(json["push_enabled"], true);
        assert_eq!(json["push_device_count"], 2);
    }

    #[test]
    fn notification_settings_response_null_username() {
        let resp = NotificationSettingsResponse {
            id: "binding-1".to_string(),
            telegram_connected: false,
            telegram_link_pending: false,
            telegram_username: None,
            telegram_enabled: false,
            approval_required: false,
            global_approval_mode: GlobalApprovalMode::Off,
            approval_suspended: false,
            approval_delivery_configured: false,
            approval_web_available: true,
            approval_timeout_secs: 30,
            grant_expiry_days: 30,
            group_mentions_enabled: true,
            push_enabled: false,
            push_device_count: 0,
            updated_at: "2024-01-01T00:00:00Z".to_string(),
        };
        let json = serde_json::to_value(&resp).unwrap();

        assert_eq!(json["telegram_connected"], false);
        assert!(json["telegram_username"].is_null());
    }

    // --- Serialization tests: TelegramLinkResponse ---

    #[test]
    fn telegram_link_response_serialization() {
        let resp = TelegramLinkResponse {
            link_code: "NYXID-ABC12345".to_string(),
            bot_username: "NyxIDBot".to_string(),
            expires_in_secs: 300,
            instructions: "Send /start NYXID-ABC12345 to @NyxIDBot on Telegram".to_string(),
        };
        let json = serde_json::to_value(&resp).unwrap();

        assert_eq!(json["link_code"], "NYXID-ABC12345");
        assert_eq!(json["bot_username"], "NyxIDBot");
        assert_eq!(json["expires_in_secs"], 300);
        assert!(json["instructions"].as_str().unwrap().contains("/start"));
    }

    // --- Serialization tests: MessageResponse ---

    #[test]
    fn message_response_serialization() {
        let resp = MessageResponse {
            message: "Telegram disconnected".to_string(),
        };
        let json = serde_json::to_value(&resp).unwrap();
        assert_eq!(json["message"], "Telegram disconnected");
    }

    // --- Deserialization tests: UpdateNotificationSettingsRequest ---

    #[test]
    fn update_notification_settings_request_deserialization_all_fields() {
        let json = serde_json::json!({
            "telegram_enabled": true,
            "approval_required": false,
            "approval_timeout_secs": 120,
            "grant_expiry_days": 7,
            "push_enabled": true
        });
        let req: UpdateNotificationSettingsRequest = serde_json::from_value(json).unwrap();

        assert_eq!(req.telegram_enabled, Some(true));
        assert_eq!(req.approval_required, Some(false));
        assert_eq!(req.approval_timeout_secs, Some(120));
        assert_eq!(req.grant_expiry_days, Some(7));
        assert_eq!(req.push_enabled, Some(true));
    }

    #[test]
    fn update_notification_settings_request_deserialization_empty_body() {
        let json = serde_json::json!({});
        let req: UpdateNotificationSettingsRequest = serde_json::from_value(json).unwrap();

        assert!(req.telegram_enabled.is_none());
        assert!(req.approval_required.is_none());
        assert!(req.approval_timeout_secs.is_none());
        assert!(req.grant_expiry_days.is_none());
        assert!(req.push_enabled.is_none());
    }
}
