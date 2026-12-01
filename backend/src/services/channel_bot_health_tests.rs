use super::*;
use crate::models::org_membership::{COLLECTION_NAME as MEMBERSHIPS, OrgRole};
use crate::models::user::{COLLECTION_NAME as USERS, UserType};

async fn record_connection(
    db: &mongodb::Database,
    row: &crate::models::nyxbot_channel::NyxbotChannel,
    body: &serde_json::Value,
) -> crate::errors::AppResult<()> {
    crate::services::nyxbot_gateway_source::record_discord_connection(db, row, body).await
}

fn facts(platform: &'static str, status: &'static str) -> HealthFacts<'static> {
    HealthFacts {
        answer_delivery: None,
        org_guest_billing: None,
        inbound_outcome: None,
        platform,
        status,
        webhook_registered: true,
        failure_reason: None,
        outbound_reason: None,
        thread_reason: None,
        subscription_registered: None,
        backoff_active: false,
        gateway: false,
        gateway_not_received: None,
        discord_intake: None,
    }
}

/// (platform, status, webhook_registered, failure_reason, backoff, expected action)
type Row = (
    &'static str,
    &'static str,
    bool,
    Option<&'static str>,
    bool,
    &'static str,
);

#[test]
fn recommendation_table_covers_status_mode_and_failure_codes() {
    use codes::*;
    // (platform, status, webhook_registered, failure_reason, backoff, expected action)
    let rows: &[Row] = &[
        ("x", "active", true, None, false, "none"),
        ("x", "active", false, None, false, "none"),
        ("x", "active", false, None, true, "wait_rate_limit"),
        (
            "x",
            "active",
            false,
            Some(RATE_LIMITED),
            true,
            "wait_rate_limit",
        ),
        ("x", "active", false, Some(RATE_LIMITED), false, "none"),
        (
            "x",
            "failed",
            true,
            Some(BILLING_SUSPENDED),
            false,
            "enable_billing",
        ),
        (
            "x",
            "failed",
            false,
            Some(RECONNECT_REQUIRED),
            false,
            "reconnect",
        ),
        ("x", "failed", false, Some(AUTH_REVOKED), false, "reconnect"),
        (
            "x",
            "failed",
            false,
            Some(SCOPES_MISSING),
            false,
            "reconnect",
        ),
        (
            "x",
            "failed",
            false,
            Some(APP_ACCESS_DENIED),
            false,
            "contact_admin",
        ),
        (
            "x",
            "failed",
            false,
            Some(PROVIDER_CREDITS),
            false,
            "contact_admin",
        ),
        (
            "x",
            "active",
            false,
            Some(WEBHOOK_UNCONFIGURED),
            false,
            "contact_admin",
        ),
        (
            "x",
            "failed",
            false,
            Some(WEBHOOK_REQUIRED),
            false,
            "resubscribe",
        ),
        (
            "x",
            "failed",
            false,
            Some(WEBHOOK_SETUP_FAILED),
            false,
            "resubscribe",
        ),
        (
            "x",
            "active",
            true,
            Some(SUBSCRIPTION_MISSING),
            false,
            "resubscribe",
        ),
        (
            "x",
            "active",
            true,
            Some(UNREGISTERED),
            false,
            "resubscribe",
        ),
        (
            "x",
            "failed",
            false,
            Some(PROVIDER_UNAVAILABLE),
            true,
            "verify",
        ),
        // Unknown or legacy free-text causes on a failed bot: reconnect.
        (
            "x",
            "failed",
            false,
            Some("Reconnect the account"),
            false,
            "reconnect",
        ),
        ("x", "failed", false, None, false, "reconnect"),
        // Other platforms never get the X-only resubscribe action.
        (
            "lark",
            "active",
            true,
            Some(SUBSCRIPTION_MISSING),
            false,
            "verify",
        ),
        (
            "telegram",
            "failed",
            true,
            Some(AUTH_REVOKED),
            false,
            "reconnect",
        ),
        ("whatsapp", "active", true, None, false, "none"),
    ];
    for (platform, status, registered, reason, backoff, expected) in rows {
        let facts = HealthFacts {
            answer_delivery: None,
            org_guest_billing: None,
            inbound_outcome: None,
            platform,
            status,
            webhook_registered: *registered,
            failure_reason: *reason,
            outbound_reason: None,
            thread_reason: None,
            subscription_registered: None,
            backoff_active: *backoff,
            gateway: false,
            gateway_not_received: None,
            discord_intake: None,
        };
        assert_eq!(recommend(&facts).action, *expected, "{facts:?}");
    }
}

#[test]
fn advice_text_is_platform_specific_and_separates_provider_from_nyxid_credits() {
    let mut x = facts("x", "failed");
    x.failure_reason = Some(codes::PROVIDER_CREDITS);
    let text = recommend(&x).text;
    assert!(text.contains("X API credits"), "{text}");
    assert!(text.contains("separate from NyxID credits"), "{text}");
    let mut lark = facts("lark", "failed");
    lark.failure_reason = Some(codes::AUTH_REVOKED);
    let text = recommend(&lark).text;
    assert!(text.contains("Lark account"), "{text}");
    assert!(!text.contains("X "), "{text}");
}

#[test]
fn subscription_outbound_and_gateway_facts_drive_the_action() {
    let mut f = facts("x", "active");
    f.subscription_registered = Some(false);
    assert_eq!(recommend(&f).action, "resubscribe");
    f.subscription_registered = Some(true);
    f.outbound_reason = Some(codes::RATE_LIMITED);
    assert_eq!(recommend(&f).action, "wait_rate_limit");
    f.outbound_reason = Some(codes::SCOPES_MISSING);
    assert_eq!(recommend(&f).action, "reconnect");
    f.outbound_reason = Some(codes::RECIPIENT_UNREACHABLE);
    assert_eq!(recommend(&f).action, "none");
    f.failure_reason = Some(codes::BILLING_SUSPENDED);
    f.gateway = true;
    assert_eq!(recommend(&f).action, "gateway");
}

#[test]
fn backoff_is_compared_with_now() {
    let mut bot: ChannelBot = bson::from_document(doc! {
        "_id": "b", "user_id": "u", "platform": "x", "label": "x",
        "bot_token_encrypted": bson::Binary { subtype: bson::spec::BinarySubtype::Generic, bytes: vec![] },
        "platform_bot_id": "10", "platform_bot_username": "x", "webhook_registered": false,
        "webhook_secret_hash": "", "status": "active", "is_active": true,
        "created_at": bson::DateTime::now(), "updated_at": bson::DateTime::now(),
    })
    .unwrap();
    let now = Utc::now();
    bot.poll_backoff_until = Some(now - chrono::Duration::minutes(1));
    assert!(!HealthFacts::for_bot(&bot, now, false).backoff_active);
    assert_eq!(
        recommend(&HealthFacts::for_bot(&bot, now, false)).action,
        "none"
    );
    bot.poll_backoff_until = Some(now + chrono::Duration::minutes(1));
    assert!(HealthFacts::for_bot(&bot, now, false).backoff_active);
    assert_eq!(
        recommend(&HealthFacts::for_bot(&bot, now, false)).action,
        "wait_rate_limit"
    );
    assert_eq!(HealthFacts::for_bot(&bot, now, false).mode(), "poll");
    bot.webhook_registered = true;
    assert_eq!(HealthFacts::for_bot(&bot, now, false).mode(), "webhook");
}

#[test]
fn failure_codes_classify_errors() {
    assert_eq!(
        failure_code(&AppError::ChannelPlatformError(
            "X: rate limited; retry after 5s (HTTP 429)".into()
        )),
        codes::RATE_LIMITED
    );
    assert_eq!(
        failure_code(&AppError::ChannelPlatformError("X: down (HTTP 503)".into())),
        codes::PROVIDER_UNAVAILABLE
    );
    assert_eq!(
        failure_code(&AppError::ChannelPlatformError("no status".into())),
        codes::PROVIDER_ERROR
    );
    assert_eq!(
        failure_code(&AppError::ChannelConversationNotReachable("x".into())),
        codes::RECIPIENT_UNREACHABLE
    );
    assert_eq!(
        failure_code(&AppError::InsufficientCredits),
        codes::BILLING_SUSPENDED
    );
    assert_eq!(
        failure_code(&AppError::ValidationError("connection revoked".into())),
        codes::RECONNECT_REQUIRED
    );
}

#[tokio::test]
async fn unauthenticated_rejections_are_throttled_counters_without_bot_ids() {
    let db = crate::test_utils::connect_test_database("channel_webhook_rejections")
        .await
        .unwrap();
    // A platform name unique to this test keeps the process-wide throttle isolated.
    let platform = format!("test-{}", uuid::Uuid::new_v4().simple());
    for _ in 0..5 {
        record_webhook_rejection(&db, &platform, "signature").await;
    }
    let rows = list_webhook_rejections(&db).await.unwrap();
    let row = rows.iter().find(|r| r.platform == platform).unwrap();
    // The first rejection flushes; the next four wait for the throttle window.
    assert_eq!(row.count, 1);
    assert_eq!(row.reason, "signature");
    assert_eq!(row.id, format!("{platform}:signature"));
    reset_rejection_throttle();
    record_webhook_rejection(&db, &platform, "signature").await;
    let rows = list_webhook_rejections(&db).await.unwrap();
    // A new throttle window flushes again on its first rejection.
    assert_eq!(
        rows.iter().find(|r| r.platform == platform).unwrap().count,
        2
    );
}

#[tokio::test]
async fn failure_notices_go_to_every_org_admin_or_the_personal_owner() {
    let db = crate::test_utils::connect_test_database("channel_bot_failure_notice")
        .await
        .unwrap();
    let org = uuid::Uuid::new_v4().to_string();
    let admins = [
        uuid::Uuid::new_v4().to_string(),
        uuid::Uuid::new_v4().to_string(),
    ];
    let viewer = uuid::Uuid::new_v4().to_string();
    db.collection(USERS)
        .insert_one(crate::test_utils::test_user(&org, UserType::Org))
        .await
        .unwrap();
    for (member, role) in [
        (&admins[0], OrgRole::Admin),
        (&admins[1], OrgRole::Admin),
        (&viewer, OrgRole::Viewer),
    ] {
        db.collection(USERS)
            .insert_one(crate::test_utils::test_user(member, UserType::Person))
            .await
            .unwrap();
        db.collection(MEMBERSHIPS)
            .insert_one(crate::test_utils::test_membership(&org, member, role, None))
            .await
            .unwrap();
    }
    let mut bot: ChannelBot = bson::from_document(doc! {
        "_id": uuid::Uuid::new_v4().to_string(), "user_id": &org, "platform": "x", "label": "Org bot",
        "bot_token_encrypted": bson::Binary { subtype: bson::spec::BinarySubtype::Generic, bytes: vec![] },
        "platform_bot_id": "10", "platform_bot_username": "x", "webhook_registered": true,
        "webhook_secret_hash": "", "status": "failed", "is_active": true,
        "created_at": bson::DateTime::now(), "updated_at": bson::DateTime::now(),
    })
    .unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    TEST_NOTICES.lock().unwrap().insert(bot.id.clone(), tx);
    let advice = recommend(&facts("x", "failed"));
    notify_failure(&db, &bot, &advice);
    let mut recipients = Vec::new();
    for _ in 0..2 {
        let (recipient, context) =
            tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap();
        assert_eq!(context.recommended_action, "reconnect");
        assert_eq!(context.platform_name, "X");
        recipients.push(recipient);
    }
    recipients.sort();
    let mut expected = admins.to_vec();
    expected.sort();
    assert_eq!(
        recipients, expected,
        "admins only, never the viewer or the org user"
    );

    // A personal bot notifies its owner.
    let owner = uuid::Uuid::new_v4().to_string();
    bot.user_id = owner.clone();
    notify_failure(&db, &bot, &advice);
    let (recipient, _) = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(recipient, owner);
    TEST_NOTICES.lock().unwrap().remove(&bot.id);
}

fn discord_bot() -> ChannelBot {
    bson::from_document(doc! {
        "_id":"discord-health","user_id":"owner","platform":"discord","label":"Bot",
        "bot_token_encrypted":bson::Binary{subtype:bson::spec::BinarySubtype::Generic,bytes:vec![]},
        "platform_bot_id":"100","platform_bot_username":"bot","webhook_registered":false,
        "webhook_secret_hash":"","status":"active","is_active":true,
        "created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now(),
    })
    .unwrap()
}

#[test]
fn discord_intake_states_never_report_healthy_without_current_evidence() {
    use crate::models::discord_gateway::DiscordGatewayStatus;
    let mut bot = discord_bot();
    for state in [
        "stopped",
        "disabled",
        "waiting",
        "connecting",
        "disconnected",
        "connected",
    ] {
        bot.diagnostics.discord_gateway = Some(DiscordGatewayStatus {
            state: state.into(),
            reason: None,
            updated_at: Utc::now(),
        });
        let mut facts = HealthFacts::for_bot(&bot, Utc::now(), false);
        facts.discord_intake = Some(discord::project(&bot, None, None, true));
        assert_eq!(
            recommend(&facts).action == "none",
            state == "connected",
            "{state}"
        );
        facts.discord_intake = Some(discord::project(&bot, None, None, false));
        assert_ne!(recommend(&facts).action, "none", "stale {state}");
        facts.discord_intake = Some(discord::project(
            &bot,
            None,
            Some("release_unresolved"),
            true,
        ));
        assert_eq!(
            facts.discord_intake.as_ref().unwrap().code,
            Some(discord::RELAY_BLOCKED)
        );
        assert_eq!(recommend(&facts).action, "contact_admin");
        assert!(recommend(&facts).text.contains("automatically rechecking"));
        assert!(recommend(&facts).text.contains("90-second"));
    }
    let unloaded = HealthFacts::for_bot(&bot, Utc::now(), false);
    assert!(unloaded.discord_intake.is_none());
    assert_eq!(recommend(&unloaded).action, "none");
    assert_eq!(recommend(&unloaded).text, "Healthy.");
    let gateway = HealthFacts::for_bot(&bot, Utc::now(), true);
    assert!(gateway.discord_intake.is_none());
    assert_eq!(recommend(&gateway).action, "gateway");
}

#[tokio::test]
async fn discord_health_live_lease_and_release_fences_are_batched_without_provider_calls() {
    let db = crate::test_utils::connect_test_database("discord_health_evidence")
        .await
        .expect("review Mongo required");
    let mut bot = discord_bot();
    discord_flag(&db, None, "global", None, true).await;
    crate::services::security_readiness_service::ready_test_replica(&db).await;
    bot.diagnostics.discord_gateway = Some(crate::models::discord_gateway::DiscordGatewayStatus {
        state: "connected".into(),
        reason: None,
        updated_at: Utc::now() - chrono::Duration::days(2),
    });
    assert_eq!(
        discord::load(&db, std::slice::from_ref(&bot))
            .await
            .unwrap()[&bot.id]
            .code,
        Some(discord::RELAY_UNCONFIRMED)
    );
    let inventory = setup_evidence(&db, &bot, false).await.unwrap();
    assert_ne!(inventory["recommended_action"], "none");
    assert_eq!(
        inventory["discord_intake"]["code"],
        discord::RELAY_UNCONFIRMED
    );
    db.collection::<bson::Document>(crate::models::coordination::LEASE_COLLECTION_NAME).insert_one(doc!{"_id":format!("discord-gateway:{}",bot.id),"expires_at":bson::DateTime::from_chrono(Utc::now()+chrono::Duration::minutes(1))}).await.unwrap();
    assert!(
        discord::load(&db, std::slice::from_ref(&bot))
            .await
            .unwrap()[&bot.id]
            .code
            .is_none()
    );
    db.collection::<bson::Document>(crate::models::nyxbot_gateway_release::COLLECTION_NAME)
        .insert_one(doc! {"_id":"uncertain","channel_bot_id":&bot.id,"state":"review_required"})
        .await
        .unwrap();
    let loaded = discord::load(&db, std::slice::from_ref(&bot))
        .await
        .unwrap();
    assert_eq!(loaded[&bot.id].code, Some(discord::RELAY_BLOCKED));
    assert_eq!(loaded[&bot.id].block_reason, Some("release_unresolved"));
    bot.platform = "lark".into();
    assert!(discord::load(&db, &[bot]).await.unwrap().is_empty());
    db.drop().await.unwrap();
}

async fn discord_flag(
    db: &mongodb::Database,
    org: Option<&str>,
    kind: &str,
    target: Option<&str>,
    enabled: bool,
) {
    db.collection::<bson::Document>("feature_flag_overrides").insert_one(doc! {
        "_id":uuid::Uuid::new_v4().to_string(), "flag_key":crate::services::feature_flag_service::DISCORD_GATEWAY_FLAG_KEY,
        "org_user_id":org,"target_kind":kind,"target_key":target,"enabled":enabled,
        "updated_by":"test","created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now(),
    }).await.unwrap();
}

#[tokio::test]
async fn discord_health_flag_off_is_neutral_and_enabled_unready_is_blocked() {
    let db = crate::test_utils::connect_test_database("discord_health_flags")
        .await
        .unwrap();
    let mut bot = discord_bot();
    for state in [None, Some("stopped"), Some("connected")] {
        bot.diagnostics.discord_gateway =
            state.map(|s| crate::models::discord_gateway::DiscordGatewayStatus {
                state: s.into(),
                reason: None,
                updated_at: Utc::now(),
            });
        let loaded = discord::load(&db, std::slice::from_ref(&bot))
            .await
            .unwrap();
        let intake = &loaded[&bot.id];
        assert_eq!(intake.receiving_side, "interactions_only");
        assert!(intake.code.is_none());
        let inventory = setup_evidence(&db, &bot, false).await.unwrap();
        assert_eq!(inventory["recommended_action"], "none");
        assert_eq!(inventory["recommended_action_text"], "Healthy.");
    }
    discord_flag(&db, None, "user", Some(&bot.user_id), true).await;
    let loaded = discord::load(&db, std::slice::from_ref(&bot))
        .await
        .unwrap();
    assert_eq!(loaded[&bot.id].code, Some(discord::RELAY_BLOCKED));
    assert_eq!(loaded[&bot.id].block_reason, Some("readiness_unavailable"));
    assert!(
        discord::advice(&loaded[&bot.id])
            .unwrap()
            .text
            .contains("fleet readiness")
    );
    crate::services::security_readiness_service::ready_test_replica(&db).await;
    let loaded = discord::load(&db, std::slice::from_ref(&bot))
        .await
        .unwrap();
    assert_eq!(loaded[&bot.id].code, Some(discord::RELAY_UNCONFIRMED));
    bot.status = "failed".into();
    bot.diagnostics.failure_reason = Some(codes::AUTH_REVOKED.into());
    assert!(
        discord::load(&db, std::slice::from_ref(&bot))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        setup_evidence(&db, &bot, false).await.unwrap()["recommended_action"],
        "reconnect"
    );
    bot.status = "active".into();
    bot.is_active = false;
    assert!(discord::load(&db, &[bot]).await.unwrap().is_empty());
    db.drop().await.unwrap();
}

#[tokio::test]
async fn discord_health_batch_matches_personal_org_global_and_revoked_membership_precedence() {
    use crate::services::feature_flag_service as flags;
    let db = crate::test_utils::connect_test_database("discord_health_precedence")
        .await
        .unwrap();
    crate::services::security_readiness_service::ready_test_replica(&db).await;
    discord_flag(&db, None, "global", None, true).await;
    discord_flag(&db, Some("org"), "org", None, false).await;
    discord_flag(&db, None, "user", Some("personal"), true).await;
    discord_flag(&db, None, "user", Some("disabled"), false).await;
    for (person, revoked) in [("member", false), ("personal", false), ("former", true)] {
        db.collection::<bson::Document>(MEMBERSHIPS).insert_one(doc! {
            "_id":uuid::Uuid::new_v4().to_string(),"org_user_id":"org","member_user_id":person,"role":"member",
            "created_at":bson::DateTime::now(),"revoked_at":if revoked {bson::Bson::DateTime(bson::DateTime::now())}else{bson::Bson::Null},
        }).await.unwrap();
    }
    let bots: Vec<_> = ["member", "personal", "former", "disabled", "org", "global"]
        .into_iter()
        .map(|owner| {
            let mut bot = discord_bot();
            bot.id = owner.into();
            bot.user_id = owner.into();
            bot
        })
        .collect();
    let loaded = discord::load(&db, &bots).await.unwrap();
    for (case, bot) in bots.into_iter().enumerate() {
        // Test-only individual resolution is the existing ingress authority;
        // the production loader resolves all these owners in two batched reads.
        let expected =
            flags::personal_flag_enabled(&db, &bot.user_id, flags::DISCORD_GATEWAY_FLAG_KEY)
                .await
                .unwrap();
        assert_eq!(
            loaded[&bot.id].code.is_some(),
            expected,
            "owner case #{case}"
        );
    }
    db.drop().await.unwrap();
}

#[test]
fn org_guest_billing_advice_yields_to_real_faults_for_gateway_and_relay() {
    for gateway in [false, true] {
        let mut healthy = facts("lark", "active");
        healthy.gateway = gateway;
        assert_eq!(
            recommend(&healthy).action,
            if gateway { "gateway" } else { "none" }
        );
        healthy.org_guest_billing = Some("billing_not_configured");
        assert_eq!(recommend(&healthy).action, "enable_billing");
        for kind in 0..10 {
            let mut failure = healthy.clone();
            match kind {
                0 => failure.failure_reason = Some(codes::AUTH_REVOKED),
                1 => failure.failure_reason = Some(codes::NATIVE_RELAY_CONFLICT),
                2 => failure.status = "failed",
                3 => failure.subscription_registered = Some(false),
                4 => failure.outbound_reason = Some(codes::SCOPES_MISSING),
                5 => failure.thread_reason = Some("thread_reply_failed"),
                6 => failure.backoff_active = true,
                7 => failure.failure_reason = Some("discord_gateway_invalid_token"),
                8 => failure.failure_reason = Some(codes::NYXBOT_ORG_RESTORATION_PENDING),
                _ => {
                    failure.discord_intake = Some(discord::Intake {
                        org_specialist: false,
                        receiving_side: "relay",
                        state: "stopped".into(),
                        code: Some(discord::RELAY_STOPPED),
                        block_reason: None,
                        handed_over_at: None,
                        last_inbound_at: None,
                    })
                }
            }
            let with_billing = recommend(&failure);
            failure.org_guest_billing = None;
            failure.gateway = false;
            let without_billing = recommend(&failure);
            assert_eq!(
                with_billing.action, without_billing.action,
                "{gateway} {kind}"
            );
            assert_eq!(with_billing.text, without_billing.text, "{gateway} {kind}");
            assert_ne!(with_billing.action, "gateway");
        }
    }
}

#[tokio::test]
async fn discord_2323_unknown_create_health_explains_gateway_proof_without_extra_reads() {
    let db =
        crate::test_utils::connect_transaction_test_database("discord_unknown_create_health").await;
    let bot = discord_bot();
    discord_flag(&db, None, "global", None, true).await;
    crate::services::security_readiness_service::ready_test_replica(&db).await;
    db.collection::<bson::Document>(crate::models::nyxbot_gateway_release::COLLECTION_NAME)
        .insert_one(doc! {
            "_id":"unknown-create","channel_bot_id":&bot.id,"state":"review_required",
            "last_error":"create_outcome_unconfirmed","review_reason":"auth_refused",
            "dispatch_started_at":bson::DateTime::from_millis(0)
        })
        .await
        .unwrap();
    for new_metadata in [false, true] {
        if new_metadata {
            db.collection::<bson::Document>(crate::models::nyxbot_gateway_release::COLLECTION_NAME)
                .update_one(
                    doc! {"_id":"unknown-create"},
                    doc! {"$set":{"last_gateway_answer":"not_found"}},
                )
                .await
                .unwrap();
        }
        let loaded = discord::load(&db, std::slice::from_ref(&bot))
            .await
            .unwrap();
        assert_eq!(
            loaded[&bot.id].block_reason,
            Some("create_outcome_unconfirmed")
        );
        let recommendation = discord::advice(&loaded[&bot.id]).unwrap();
        assert_eq!(recommendation.action, "contact_admin");
        assert!(
            recommendation
                .text
                .contains("cannot yet confirm the record was never created")
        );
        assert!(recommendation.text.contains("keeps checking automatically"));
        assert!(recommendation.text.contains("Ask a platform administrator"));
        assert!(
            recommendation
                .text
                .contains("original request can no longer complete")
        );
        assert!(
            recommendation
                .text
                .contains("second Discord session cannot start")
        );
    }
    db.collection::<bson::Document>(crate::models::nyxbot_gateway_release::COLLECTION_NAME)
        .update_one(doc! {"_id":"unknown-create"},doc! {"$set":{"gateway_channel_id":"cmaeg1.ch.known","last_error":"release_unconfirmed"}}).await.unwrap();
    let loaded = discord::load(&db, std::slice::from_ref(&bot))
        .await
        .unwrap();
    assert_eq!(loaded[&bot.id].block_reason, Some("release_unresolved"));
    db.drop().await.unwrap();
}

#[tokio::test]
async fn discord_2323_health_identifies_actionable_review_reasons_through_transient_failures() {
    let db = crate::test_utils::connect_transaction_test_database("discord_reason_health").await;
    let bot = discord_bot();
    discord_flag(&db, None, "global", None, true).await;
    crate::services::security_readiness_service::ready_test_replica(&db).await;
    let releases =
        db.collection::<bson::Document>(crate::models::nyxbot_gateway_release::COLLECTION_NAME);
    for (reason, block, who) in [
        ("preserved", "preserved", "administrator preserved"),
        (
            "gateway_destination_changed",
            "destination_changed",
            "platform administrator must restore or reconcile",
        ),
        (
            "owner_authority_unavailable",
            "owner_unavailable",
            "platform administrator must restore the owner's",
        ),
        (
            "gateway_authority_refused",
            "auth_refused",
            "gateway administrator must restore",
        ),
        (
            "remote_identity_invalid",
            "identity_unconfirmed",
            "platform administrator must inspect",
        ),
        (
            "remote_version_changed",
            "changed_version",
            "will not delete a replacement",
        ),
        (
            "release_unconfirmed",
            "release_unresolved",
            "automatically rechecking",
        ),
    ] {
        for transient in [false, true] {
            releases.delete_many(doc! {}).await.unwrap();
            releases.insert_one(doc! {"_id":"review","channel_bot_id":&bot.id,
                "state":if reason=="preserved" {"settled"} else {"review_required"},"resolution":if reason=="preserved" {Some("preserved")} else {None},
                "last_error":if transient {"gateway_unavailable"} else {reason},
                "review_reason":crate::services::nyxbot_gateway_release_service::diagnostic_reason(Some(reason)),
                "last_gateway_answer":if transient {"server_error"} else {"not_requested"},
            }).await.unwrap();
            let intake = discord::load(&db, std::slice::from_ref(&bot))
                .await
                .unwrap();
            assert_eq!(intake[&bot.id].block_reason, Some(block), "{reason}");
            let text = discord::advice(&intake[&bot.id]).unwrap();
            assert!(text.text.contains(who), "{}", text.text);
            assert_eq!(text.action, "contact_admin");
        }
    }
    db.drop().await.unwrap();
}

#[test]
fn gateway_answer_failure_recommendations_do_not_render_as_healthy() {
    let mut facts = facts("lark", "active");
    facts.gateway = true;
    facts.thread_reason = Some("thread_target_rejected");
    assert_ne!(recommend(&facts).action, "none");
    facts.thread_reason = None;
    facts.outbound_reason = Some("gateway_reply_unconfirmed");
    assert_ne!(recommend(&facts).action, "none");
}

#[tokio::test]
async fn discord_2945_connection_observations_are_monotonic_and_notify_each_transition() {
    use crate::models::nyxbot_channel::{COLLECTION_NAME as CHANNELS, NyxbotChannel};
    use serde_json::json;
    for organization in [false, true] {
        let db = crate::test_utils::connect_test_database("discord_2945_notices")
            .await
            .unwrap();
        let mut bot = discord_bot();
        bot.id = uuid::Uuid::new_v4().to_string();
        bot.user_id = uuid::Uuid::new_v4().to_string();
        let owner = if organization {
            db.collection(USERS)
                .insert_one(crate::test_utils::test_user(&bot.user_id, UserType::Org))
                .await
                .unwrap();
            let admins: Vec<String> = (0..2).map(|_| uuid::Uuid::new_v4().to_string()).collect();
            let viewer = uuid::Uuid::new_v4().to_string();
            for (member, role) in [
                (&admins[0], OrgRole::Admin),
                (&admins[1], OrgRole::Admin),
                (&viewer, OrgRole::Viewer),
            ] {
                db.collection(USERS)
                    .insert_one(crate::test_utils::test_user(member, UserType::Person))
                    .await
                    .unwrap();
                db.collection(MEMBERSHIPS)
                    .insert_one(crate::test_utils::test_membership(
                        &bot.user_id,
                        member,
                        role,
                        None,
                    ))
                    .await
                    .unwrap();
            }
            admins
        } else {
            vec![bot.user_id.clone()]
        };
        db.collection::<ChannelBot>(crate::models::channel_bot::COLLECTION_NAME)
            .insert_one(&bot)
            .await
            .unwrap();
        let row: NyxbotChannel = bson::from_document(doc! {
            "_id":"channel", "user_id": &owner[0], "channel_bot_id": &bot.id,
            "bot_owner_id": organization.then_some(&bot.user_id),
            "platform":"discord", "bot_label":"Bot", "transport":"gateway", "status":"active",
            "route_api_key_id":"route", "binding_id":"binding", "gateway_channel_id":"remote",
            "gateway_native_phase":"ready", "gateway_source":{"type":"discord", "bot_id":"100"},
            "delivery_status":"failing", "delivery_error":"not_received",
            "created_at":bson::DateTime::now(), "updated_at":bson::DateTime::now(),
        })
        .unwrap();
        let channels = db.collection::<NyxbotChannel>(CHANNELS);
        channels.insert_one(&row).await.unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        TEST_NOTICES.lock().unwrap().insert(bot.id.clone(), tx);
        let base = Utc::now() - chrono::Duration::minutes(1);
        let report = |seconds: i64, ready: bool| {
            json!({"native_discord_activation": {"state":"selected", "connection": {
                "scope":"serving_instance", "stage":"ready", "outcome":"ok", "lease":"acquired", "identify":"resume_sent",
                "connected":ready, "authenticated":ready, "ready":ready, "stale":false,
                "observed_at":(base + chrono::Duration::seconds(seconds)).to_rfc3339(), "retry_at":null
            }}})
        };
        let mut nonowner = report(20, false);
        nonowner["native_discord_activation"]["connection"] = json!({"scope":"serving_instance", "stage":"resolve", "outcome":"retrying", "lease":"unknown", "identify":"not_attempted", "last_failure_code":"authority_refused", "observed_at":Utc::now().to_rfc3339(), "stale":false, "connected":null,"authenticated":null,"ready":null,"retry_at":Utc::now().to_rfc3339()});
        let mut released = report(21, false);
        released["native_discord_activation"]["connection"]["lease"] = json!("released");
        let mut lost = report(22, true);
        lost["native_discord_activation"]["connection"]["lease"] = json!("lost");
        lost["native_discord_activation"]["connection"]["last_ready_at"] = json!(base.to_rfc3339());
        let mut wrong_remote = report(23, false);
        wrong_remote["channel_id"] = json!("other-remote");
        let mut malformed = report(21, false);
        malformed["native_discord_activation"]["connection"]["ready"] = json!("false");
        let intake = || async {
            discord::load(&db, std::slice::from_ref(&bot))
                .await
                .unwrap()
                .remove(&bot.id)
                .unwrap()
        };
        let ready = report(0, true);
        record_connection(&db, &row, &ready).await.unwrap();
        assert_eq!(intake().await.code, Some(discord::NATIVE_UNCONFIRMED));
        let mut future_retry = report(1, false);
        future_retry["native_discord_activation"]["connection"]["retry_at"] =
            json!((Utc::now() + chrono::Duration::minutes(5)).to_rfc3339());
        record_connection(&db, &row, &future_retry).await.unwrap();
        assert_eq!(
            intake().await.code,
            Some(discord::NATIVE_UNCONFIRMED),
            "future retry stays inconclusive"
        );
        let prior = bson::DateTime::from_chrono(base - chrono::Duration::days(3));
        channels.update_one(doc!{"_id":&row.id}, doc!{"$set":{"gateway_intake":{"binding_id":"binding","handed_over_at":prior,"last_inbound_at":prior}}}).await.unwrap();
        assert_eq!(intake().await.state, "event_observed");
        for unknown in [
            &nonowner,
            &released,
            &lost,
            &malformed,
            &wrong_remote,
            &json!({"native_discord_activation":{"state":"selected"}}),
        ] {
            record_connection(&db, &row, unknown).await.unwrap();
            assert_eq!(intake().await.code, None);
        }
        let mut stale = ready.clone();
        let connection = &mut stale["native_discord_activation"]["connection"];
        connection["stale"] = json!(true);
        connection["outcome"] = json!("unknown");
        connection["valid_until"] = json!((base - chrono::Duration::hours(1)).to_rfc3339());
        for field in ["connected", "authenticated", "ready"] {
            connection[field] = serde_json::Value::Null;
        }
        // A stale projection has the original timestamp. Concurrent repeats
        // make one transition, and an equally old ready report cannot clear it.
        let mut retrying = report(2, false);
        retrying["native_discord_activation"]["connection"]["retry_at"] =
            json!((base + chrono::Duration::seconds(1)).to_rfc3339());
        for down in [stale, retrying] {
            let (first, second) = tokio::join!(
                record_connection(&db, &row, &down),
                record_connection(&db, &row, &down)
            );
            first.unwrap();
            second.unwrap();
            assert_eq!(intake().await.code, Some(discord::NATIVE_CONNECTION_DOWN));
            record_connection(&db, &row, &ready).await.unwrap();
            for unknown in [&nonowner, &released, &lost, &malformed, &wrong_remote] {
                record_connection(&db, &row, unknown).await.unwrap();
            }
            assert_eq!(intake().await.code, Some(discord::NATIVE_CONNECTION_DOWN));
            let mut recipients = Vec::new();
            for _ in &owner {
                let (recipient, notice) =
                    tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
                        .await
                        .unwrap()
                        .unwrap();
                assert_eq!(notice.recommended_action, "contact_admin");
                recipients.push(recipient);
            }
            recipients.sort();
            let mut expected = owner.clone();
            expected.sort();
            assert_eq!(recipients, expected);
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv())
                    .await
                    .is_err()
            );
            let seconds = if down["native_discord_activation"]["connection"]["stale"] == true {
                1
            } else {
                // A later stranded report continues the same outage despite
                // the retry disappearing; the owner gets no duplicate notice.
                record_connection(&db, &row, &report(3, false))
                    .await
                    .unwrap();
                assert_eq!(intake().await.code, Some(discord::NATIVE_CONNECTION_DOWN));
                assert!(
                    tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv())
                        .await
                        .is_err()
                );
                4
            };
            record_connection(&db, &row, &report(seconds, true))
                .await
                .unwrap();
            assert_eq!(
                intake().await.state,
                "event_observed",
                "quiet recovery uses the prior event"
            );
            assert_eq!(intake().await.code, None);
            record_connection(&db, &row, &down).await.unwrap();
            assert_eq!(
                intake().await.code,
                None,
                "delayed down cannot undo recovery"
            );
        }
        let saved = channels
            .find_one(doc! {"_id":&row.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(saved.delivery_error.as_deref(), Some("not_received"));
        channels
            .update_one(
                doc! {"_id":&row.id},
                doc! {"$set":{"binding_id":"replacement","gateway_channel_id":"new-remote","gateway_discord_connection.down":true}},
            )
            .await
            .unwrap();
        record_connection(&db, &row, &report(5, false))
            .await
            .unwrap();
        assert_eq!(intake().await.code, Some(discord::NATIVE_UNCONFIRMED));
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), rx.recv())
                .await
                .is_err()
        );
        TEST_NOTICES.lock().unwrap().remove(&bot.id);
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn discord_2945_native_outage_is_isolated_from_meta_health() {
    use crate::models::nyxbot_channel::{COLLECTION_NAME as CHANNELS, NyxbotChannel};
    use serde_json::json;

    let db = crate::test_utils::connect_test_database("discord_2945_meta_isolation")
        .await
        .unwrap();
    let bot = discord_bot();
    let row: NyxbotChannel = bson::from_document(doc! {
        "_id":"discord-channel", "user_id": &bot.user_id, "channel_bot_id": &bot.id,
        "platform":"discord", "bot_label":"Bot", "transport":"gateway", "status":"active",
        "route_api_key_id":"route", "binding_id":"binding", "gateway_channel_id":"remote",
        "gateway_native_phase":"ready", "gateway_source":{"type":"discord", "bot_id": &bot.platform_bot_id},
        "created_at":bson::DateTime::now(), "updated_at":bson::DateTime::now(),
    })
    .unwrap();
    db.collection::<ChannelBot>(crate::models::channel_bot::COLLECTION_NAME)
        .insert_one(&bot)
        .await
        .unwrap();
    db.collection::<NyxbotChannel>(CHANNELS)
        .insert_one(&row)
        .await
        .unwrap();
    record_connection(&db, &row, &json!({"native_discord_activation":{"state":"selected","connection":{
        "scope":"serving_instance", "lease":"acquired", "connected":false, "authenticated":false,
        "ready":false, "stale":false, "observed_at":Utc::now().to_rfc3339(), "retry_at":null
    }}})).await.unwrap();

    for (platform, action) in [("messenger", "verify"), ("instagram", "reconnect")] {
        let mut meta = bot.clone();
        meta.id = format!("{platform}-bot");
        meta.platform = platform.into();
        meta.diagnostics.failure_reason = Some("meta_inbox_control_lost".into());
        assert!(
            discord::load(&db, std::slice::from_ref(&meta))
                .await
                .unwrap()
                .is_empty()
        );
        let intake = discord::load(&db, &[bot.clone(), meta.clone()])
            .await
            .unwrap();
        assert_eq!(intake.len(), 1);
        assert_eq!(intake[&bot.id].code, Some(discord::NATIVE_CONNECTION_DOWN));
        assert!(!intake.contains_key(&meta.id));
        let health = setup_evidence(&db, &meta, false).await.unwrap();
        assert!(health.get("discord_intake").is_none());
        assert_eq!(health["failure_reason"], "meta_inbox_control_lost");
        assert_eq!(health["recommended_action"], action);
        assert!(
            !health["recommended_action_text"]
                .as_str()
                .unwrap()
                .contains("Discord")
        );
    }
    db.drop().await.unwrap();
}

fn ac3176_channel(bot: &ChannelBot) -> crate::models::nyxbot_channel::NyxbotChannel {
    bson::from_document(doc! {
        "_id":"channel", "user_id":&bot.user_id,"channel_bot_id":&bot.id,
        "platform":"discord","bot_label":"Bot","transport":"gateway","status":"active",
        "route_api_key_id":"route","binding_id":"binding","gateway_channel_id":"remote",
        "gateway_native_phase":"ready","gateway_source":{"type":"discord","bot_id":"100"},
        "created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()
    })
    .unwrap()
}

#[test]
fn ac5_ac6_native_terminal_and_non_serving_projection_precedence() {
    use crate::models::nyxbot_channel::{DiscordConnectionObservation, GatewayIntake};
    let bot = discord_bot();
    let mut row = ac3176_channel(&bot);
    for state in [
        "capacity_exceeded",
        "not_selected",
        "provider_unavailable",
        "admissions_paused",
        "disabled",
        "routing_required",
        "creation_pending",
        "selected",
        "pending_discovery",
        "unknown",
    ] {
        row.gateway_intake = None;
        row.gateway_native_activation = Some(state.into());
        let intake = discord::project(&bot, Some(&row), None, false);
        let non_serving = !matches!(state, "selected" | "pending_discovery" | "unknown");
        assert_eq!(intake.block_reason, non_serving.then_some(state));
        assert_eq!(intake.code, Some(discord::NATIVE_UNCONFIRMED));
        let advice = discord::advice(&intake).unwrap();
        assert_eq!(advice.action, "contact_admin");
        assert_eq!(advice.text.contains("No message can arrive"), non_serving);
        row.gateway_intake = Some(GatewayIntake {
            binding_id: "binding".into(),
            handed_over_at: Some(Utc::now() - chrono::Duration::minutes(1)),
            last_inbound_at: Some(Utc::now()),
        });
        assert_eq!(
            discord::project(&bot, Some(&row), None, false).state,
            "event_observed"
        );
    }
    for code in [
        "authentication_failed",
        "discovery_unauthorized",
        "bot_identity_mismatch",
        "sharding_required",
        "sharding_unsupported",
        "unsupported_version",
        "invalid_configuration",
        "hello_timeout",
        "hello_invalid",
        "protocol",
        "disallowed_intents",
        "invalid_intents",
        "missing_message_content_intent",
    ] {
        row.gateway_discord_connection = Some(DiscordConnectionObservation {
            binding_id: "binding".into(),
            gateway_channel_id: "remote".into(),
            bot_id: "100".into(),
            observed_at: Utc::now(),
            down: true,
            failure_code: Some(code.into()),
        });
        let intake = discord::project(&bot, Some(&row), None, false);
        assert_eq!(intake.state, "connection_down");
        assert_eq!(intake.block_reason, Some(code));
        let intents = crate::services::nyxbot_gateway_source::discord_intents_failure(code);
        assert_eq!(
            intake.code,
            Some(if intents {
                discord::NATIVE_INTENTS_REQUIRED
            } else {
                discord::NATIVE_CONNECTION_DOWN
            })
        );
        let advice = discord::advice(&intake).unwrap();
        assert_eq!(
            advice.action,
            if intents {
                "reconnect"
            } else {
                "contact_admin"
            }
        );
        assert!(advice.text.contains(if intents {
            "does not retry this connection by itself"
        } else {
            "Reported reason:"
        }));
        if matches!(code, "authentication_failed" | "discovery_unauthorized") {
            assert!(advice.text.contains("does not update the gateway copy"));
        }
        assert!(
            !serde_json::to_value(intake)
                .unwrap()
                .as_object()
                .unwrap()
                .contains_key("org_specialist")
        );
    }
}

#[test]
fn ac14_relay_failure_reason_cannot_hijack_native_or_direct_intent_advice() {
    let make_intake = |native, code| discord::Intake {
        org_specialist: false,
        receiving_side: if native {
            "native_gateway"
        } else {
            "nyxid_relay"
        },
        state: "event_observed".into(),
        code,
        block_reason: None,
        handed_over_at: None,
        last_inbound_at: None,
    };
    for (native, code) in [
        (false, Some(discord::MESSAGE_CONTENT_REQUIRED)),
        (true, None),
        (true, Some(discord::NATIVE_INTENTS_REQUIRED)),
    ] {
        let mut facts = facts("discord", "active");
        facts.gateway = native;
        facts.answer_delivery = Some(answer::Delivery {
            state: answer::State::Confirmed,
            reason: "confirmed",
        });
        facts.discord_intake = Some(make_intake(native, code));
        facts.failure_reason = Some("discord_gateway_intents_required");
        let recommendation = recommend(&facts);
        assert_eq!(
            recommendation.action,
            if code.is_some() { "reconnect" } else { "none" }
        );
        if code.is_none() {
            assert_eq!(
                recommendation.text,
                "The platform confirmed delivery of the latest answer."
            );
        } else {
            assert!(recommendation.text.contains("Message Content Intent"));
        }
        facts.failure_reason = Some("discord_event_webhooks_wrong_endpoint");
        assert!(recommend(&facts).text.contains("Interactions Endpoint URL"));
        if !native {
            for failure in [
                "discord_gateway_invalid_token",
                "discord_gateway_identity_mismatch",
            ] {
                facts.failure_reason = Some(failure);
                assert_ne!(recommend(&facts).text, recommendation.text);
            }
        }
    }
}

#[tokio::test]
async fn ac4_terminal_observations_clear_codes_and_notice_only_on_down_transition() {
    use crate::models::nyxbot_channel::{COLLECTION_NAME as CHANNELS, NyxbotChannel};
    use serde_json::json;
    let db = crate::test_utils::connect_test_database("ac4_3176_terminal")
        .await
        .unwrap();
    let mut bot = discord_bot();
    bot.id = uuid::Uuid::new_v4().to_string();
    db.collection::<ChannelBot>(crate::models::channel_bot::COLLECTION_NAME)
        .insert_one(&bot)
        .await
        .unwrap();
    let row = ac3176_channel(&bot);
    db.collection::<NyxbotChannel>(CHANNELS)
        .insert_one(&row)
        .await
        .unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    TEST_NOTICES.lock().unwrap().insert(bot.id.clone(), tx);
    let base = Utc::now() - chrono::Duration::minutes(1);
    let report = |seconds: i64, code: Option<&str>, ready: bool| {
        json!({"native_discord_activation":{"state":"selected","connection":{
        "scope":"serving_instance","lease":if code.is_some(){"released"}else{"acquired"},"outcome":if code.is_some(){"blocked"}else{"ok"},
        "observed_at":(base+chrono::Duration::seconds(seconds)).to_rfc3339(),"retry_at":null,"stale":false,
        "connected":ready,"authenticated":ready,"ready":ready,"last_failure_code":code}}})
    };
    record_connection(&db, &row, &report(0, None, false))
        .await
        .unwrap();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    record_connection(&db, &row, &report(1, Some("disallowed_intents"), false))
        .await
        .unwrap();
    assert!(
        rx.try_recv().is_err(),
        "generic to coded down is one outage"
    );
    let saved = db
        .collection::<NyxbotChannel>(CHANNELS)
        .find_one(doc! {"_id":&row.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        saved
            .gateway_discord_connection
            .unwrap()
            .failure_code
            .as_deref(),
        Some("disallowed_intents")
    );
    let intake = discord::load(&db, std::slice::from_ref(&bot))
        .await
        .unwrap();
    assert_eq!(intake[&bot.id].code, Some(discord::NATIVE_INTENTS_REQUIRED));
    record_connection(&db, &row, &report(2, None, true))
        .await
        .unwrap();
    let saved = db
        .collection::<NyxbotChannel>(CHANNELS)
        .find_one(doc! {"_id":&row.id})
        .await
        .unwrap()
        .unwrap();
    assert!(
        saved
            .gateway_discord_connection
            .unwrap()
            .failure_code
            .is_none()
    );
    record_connection(&db, &row, &report(3, Some("disallowed_intents"), false))
        .await
        .unwrap();
    let (_, notice) = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(notice.recommended_action, "reconnect");
    let intake = discord::load(&db, std::slice::from_ref(&bot))
        .await
        .unwrap();
    assert_eq!(
        notice.recommended_action_text,
        discord::advice(&intake[&bot.id]).unwrap().text
    );
    TEST_NOTICES.lock().unwrap().remove(&bot.id);
    db.drop().await.unwrap();
}

#[test]
fn ac1_connected_live_relay_and_release_fences_precede_direct_intent_refusal() {
    let mut bot = discord_bot();
    let mut row = ac3176_channel(&bot);
    row.transport = "direct".into();
    row.gateway_native_activation = Some(discord::MESSAGE_CONTENT_REQUIRED.into());
    bot.diagnostics.discord_gateway = Some(crate::models::discord_gateway::DiscordGatewayStatus {
        state: "connected".into(),
        reason: None,
        updated_at: Utc::now(),
    });
    assert_eq!(discord::project(&bot, Some(&row), None, true).code, None);
    assert_eq!(
        discord::project(&bot, Some(&row), None, false).code,
        Some(discord::MESSAGE_CONTENT_REQUIRED)
    );
    assert_eq!(
        discord::project(&bot, Some(&row), Some("release_unresolved"), true).code,
        Some(discord::RELAY_BLOCKED)
    );
    let mut native = discord::Intake {
        org_specialist: true,
        receiving_side: "native_gateway",
        state: "connection_down".into(),
        code: Some(discord::NATIVE_INTENTS_REQUIRED),
        block_reason: Some("disallowed_intents"),
        handed_over_at: None,
        last_inbound_at: None,
    };
    assert!(
        discord::advice(&native)
            .unwrap()
            .text
            .contains("an organization admin must disconnect")
    );
    native.org_specialist = false;
    assert!(
        discord::advice(&native)
            .unwrap()
            .text
            .contains("or disconnect the bot")
    );
}
