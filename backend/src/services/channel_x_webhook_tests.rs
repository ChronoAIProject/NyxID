use super::*;
use crate::services::channel_connection_webhook_service as webhooks;

pub(crate) async fn credentials(state: &AppState, adapter: &XAdapter, owner: &str) {
    platform_credential_service::update(
        &state.db,
        &state.encryption_keys,
        &adapter.platform_credentials().unwrap(),
        owner,
        &[
            (
                "app_bearer_token".into(),
                Some(zeroize::Zeroizing::new("app-token".into())),
            ),
            (
                "consumer_secret".into(),
                Some(zeroize::Zeroizing::new("api-secret".into())),
            ),
        ]
        .into(),
        false,
    )
    .await
    .unwrap();
}

pub(super) async fn provider_setup(server: &MockServer, bot: &ChannelBot) {
    Mock::given(method("GET"))
        .and(path("/2/webhooks"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"data": [{"id": "100", "valid": true,
            "url": "https://nyx.example/api/v1/webhooks/channel/x/platform"}]})),
        )
        .mount(server)
        .await;
    Mock::given(method("GET")).and(path("/2/activity/subscriptions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [{"subscription_id": "200", "event_type": "dm.received",
            "filter": {"user_id": "10"}, "webhook_id": "100", "tag": format!("nyxid:{}", bot.id)}]}))).mount(server).await;
}

#[tokio::test]
async fn registered_x_channels_survive_read_only_provider_setup_failure() {
    use crate::models::channel_bot::XChannelEvent::{Chat, Dm, Mentions};
    for (event, metered, listing_status) in [
        (Dm, false, 503),
        (Dm, false, 401),
        (Mentions, false, 503),
        (Chat, false, 503),
        (Dm, true, 503),
        (Chat, true, 503),
    ] {
        let (mut state, adapter, server, owner, connection) = fixture().await;
        if metered {
            super::billing::enable_billing(&mut state, &owner).await;
        }
        let bot = insert_bot(&state, &owner, &connection).await;
        let events = vec![event];
        state.db.collection::<ChannelBot>(BOTS).update_one(
            doc! { "_id": &bot.id },
            doc! { "$set": { "webhook_registered": true, "x_events": bson::to_bson(&events).unwrap() } },
        ).await.unwrap();
        state.db.collection::<UserApiKey>(KEYS).update_one(
            doc! { "_id": &connection },
            doc! { "$set": { "token_scopes": super::super::channel_adapters::x::PUBLIC_SCOPES.join(" ") } },
        ).await.unwrap();
        let bot = channel_bot_service::get_bot(&state.db, &bot.id)
            .await
            .unwrap();
        credentials(&state, &adapter, &owner).await;
        Mock::given(method("GET")).and(path("/2/webhooks"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [{
                "id": "100", "valid": true, "url": "https://nyx.example/api/v1/webhooks/channel/x/platform"
            }]}))).mount(&server).await;
        Mock::given(method("GET"))
            .and(path("/2/activity/subscriptions"))
            .respond_with(ResponseTemplate::new(listing_status))
            .expect(1)
            .mount(&server)
            .await;
        assert!(
            webhooks::configure(
                &state.db,
                &state.billing,
                &state.encryption_keys,
                &state.http_client,
                &adapter,
                &bot,
                "https://nyx.example"
            )
            .await
            .is_err()
        );
        let current = channel_bot_service::get_bot(&state.db, &bot.id)
            .await
            .unwrap();
        assert_eq!(current.status, "active");
        assert!(current.webhook_registered);
        {
            webhooks::remove_stopped(
                &state.db,
                &state.encryption_keys,
                &state.http_client,
                &adapter,
                &current,
            )
            .await
            .unwrap();
            assert_eq!(server.received_requests().await.unwrap().len(), 2);
        }
        assert!(
            server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .all(|request| request.method == "GET")
        );
    }
}

#[tokio::test]
async fn registered_x_dm_fails_closed_after_uncertain_subscription_mutation() {
    let (state, adapter, server, owner, connection) = fixture().await;
    let bot = insert_bot(&state, &owner, &connection).await;
    state
        .db
        .collection::<ChannelBot>(BOTS)
        .update_one(
            doc! { "_id": &bot.id },
            doc! { "$set": { "webhook_registered": true } },
        )
        .await
        .unwrap();
    let bot = channel_bot_service::get_bot(&state.db, &bot.id)
        .await
        .unwrap();
    credentials(&state, &adapter, &owner).await;
    Mock::given(method("GET")).and(path("/2/webhooks"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [{
            "id": "100", "valid": true, "url": "https://nyx.example/api/v1/webhooks/channel/x/platform"
        }]}))).mount(&server).await;
    Mock::given(method("GET"))
        .and(path("/2/activity/subscriptions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [{
            "subscription_id": "200", "event_type": "dm.received", "filter": {"user_id": "10"},
            "webhook_id": "99", "tag": format!("nyxid:{}", bot.id)
        }]})))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/2/activity/subscriptions/200"))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&server)
        .await;
    assert!(
        webhooks::configure(
            &state.db,
            &state.billing,
            &state.encryption_keys,
            &state.http_client,
            &adapter,
            &bot,
            "https://nyx.example"
        )
        .await
        .is_err()
    );
    let current = channel_bot_service::get_bot(&state.db, &bot.id)
        .await
        .unwrap();
    assert_eq!(current.status, "failed");
    assert!(current.webhook_registered);
}

#[tokio::test]
async fn registered_x_channels_survive_setup_lease_contention() {
    for (metered, chat) in [(false, false), (false, true), (true, false), (true, true)] {
        let (mut state, adapter, server, owner, connection) = fixture().await;
        if metered {
            super::billing::enable_billing(&mut state, &owner).await;
        }
        let bot = insert_bot(&state, &owner, &connection).await;
        state
        .db
        .collection::<ChannelBot>(BOTS)
        .update_one(
            doc! { "_id": &bot.id },
            doc! { "$set": { "webhook_registered": true, "x_events": if chat { vec!["dm", "chat"] } else { vec!["dm"] } } },
        )
        .await
        .unwrap();
        let bot = channel_bot_service::get_bot(&state.db, &bot.id)
            .await
            .unwrap();
        let runtime = super::super::coordination_service::cluster_lease_runtime();
        let lease = runtime
            .acquire(&state.db, "channel-webhook:x")
            .await
            .unwrap()
            .unwrap();
        let result = webhooks::configure(
            &state.db,
            &state.billing,
            &state.encryption_keys,
            &state.http_client,
            &adapter,
            &bot,
            "https://nyx.example",
        )
        .await;
        super::super::coordination_service::LeaseStore::release(&state.db, &lease)
            .await
            .unwrap();
        assert!(matches!(result, Err(AppError::Conflict(_))));
        assert_eq!(
            channel_bot_service::get_bot(&state.db, &bot.id)
                .await
                .unwrap()
                .status,
            "active"
        );
        assert!(server.received_requests().await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn x_notification_events_require_webhooks_without_public_reply_scopes() {
    use crate::models::channel_bot::XChannelEvent;

    for event in [XChannelEvent::Chat, XChannelEvent::Posts] {
        for configured in [false, true] {
            let (state, adapter, server, owner, connection) = fixture().await;
            let mut bot = insert_bot(&state, &owner, &connection).await;
            bot.x_events = Some(vec![event]);
            bot.poll_cursor = None;
            state
                .db
                .collection::<ChannelBot>(BOTS)
                .replace_one(doc! {"_id": &bot.id}, &bot)
                .await
                .unwrap();
            assert!(!super::super::channel_adapters::x::public_events_enabled(
                &bot
            ));
            assert!(super::super::channel_adapters::x::webhook_events_enabled(
                &bot
            ));
            // The fixture grants the DM scopes, without tweet.write.
            channel_credentials::resolve_bot_token(
                &state.db,
                &state.encryption_keys,
                &adapter,
                &bot,
            )
            .await
            .unwrap();
            identity(&server, "10").await;
            channel_bot_service::reconnect_bot(
                &state.db,
                &state.billing,
                &state.encryption_keys,
                &state.http_client,
                &adapter,
                &bot,
                &connection,
            )
            .await
            .unwrap();
            let bot = channel_bot_service::get_bot(&state.db, &bot.id)
                .await
                .unwrap();
            assert!(bot.poll_cursor.is_none());
            if configured {
                credentials(&state, &adapter, &owner).await;
                Mock::given(path("/2/webhooks"))
                    .respond_with(ResponseTemplate::new(403))
                    .mount(&server)
                    .await;
            }
            assert!(
                webhooks::configure(
                    &state.db,
                    &state.billing,
                    &state.encryption_keys,
                    &state.http_client,
                    &adapter,
                    &bot,
                    "https://nyx.example",
                )
                .await
                .is_err()
            );
            let failed = channel_bot_service::get_bot(&state.db, &bot.id)
                .await
                .unwrap();
            assert_eq!(failed.status, "failed");
            assert_eq!(failed.webhook_registered, configured);
            assert_eq!(failure_audit_count(&state, &bot.id).await, 1);
            assert_ne!(failed.error.as_deref(), Some(webhooks::SETUP_PENDING_ERROR));
            channel_poll_service::poll_bot(&state, &adapter, &bot.id, 60)
                .await
                .unwrap();
            // A reconnect can reactivate a row before Verify establishes the webhook.
            // The polling worker must also reject that transitional state.
            state
                .db
                .collection::<ChannelBot>(BOTS)
                .update_one(
                    doc! {"_id": &bot.id},
                    doc! {"$set": {"status": "active", "webhook_registered": false}},
                )
                .await
                .unwrap();
            channel_poll_service::poll_bot(&state, &adapter, &bot.id, 60)
                .await
                .unwrap();
            let current = channel_bot_service::get_bot(&state.db, &bot.id)
                .await
                .unwrap();
            assert_eq!(current.status, "failed");
            assert!(current.poll_cursor.is_none());
            assert!(
                server
                    .received_requests()
                    .await
                    .unwrap()
                    .iter()
                    .all(|request| request.url.path() != "/2/dm_events")
            );
        }
    }
}

#[tokio::test]
async fn registered_x_chat_survives_transient_oauth_refresh_failure() {
    let (state, adapter, server, owner, connection) = fixture().await;
    credentials(&state, &adapter, &owner).await;
    let bot = insert_bot(&state, &owner, &connection).await;
    state
        .db
        .collection::<ChannelBot>(BOTS)
        .update_one(
            doc! {"_id": &bot.id},
            doc! {"$set": {"webhook_registered": true, "x_events": ["dm", "chat"]}},
        )
        .await
        .unwrap();
    state
        .db
        .collection::<UserApiKey>(KEYS)
        .update_one(
            doc! {"_id": &connection},
            doc! {"$set": {"expires_at": bson::DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    let bot = channel_bot_service::get_bot(&state.db, &bot.id)
        .await
        .unwrap();
    assert!(matches!(
        webhooks::configure(
            &state.db,
            &state.billing,
            &state.encryption_keys,
            &state.http_client,
            &adapter,
            &bot,
            "https://nyx.example"
        )
        .await,
        Err(AppError::ChannelPlatformError(_))
    ));
    let current = channel_bot_service::get_bot(&state.db, &bot.id)
        .await
        .unwrap();
    assert_eq!(current.status, "active");
    assert!(current.webhook_registered);
    let requests = server.received_requests().await.unwrap();
    assert!(!requests.is_empty());
    assert!(
        requests
            .iter()
            .all(|request| request.url.path() == "/token")
    );
}

#[tokio::test]
async fn pending_x_setup_preserves_specific_credential_failure_and_one_audit() {
    let (state, adapter, server, owner, connection) = fixture().await;
    credentials(&state, &adapter, &owner).await;
    let mut bot = insert_bot(&state, &owner, &connection).await;
    bot.webhook_registered = true;
    bot.status = "failed".into();
    bot.error = Some(webhooks::SETUP_PENDING_ERROR.into());
    state
        .db
        .collection::<ChannelBot>(BOTS)
        .replace_one(doc! {"_id": &bot.id}, &bot)
        .await
        .unwrap();
    state
        .db
        .collection::<UserApiKey>(KEYS)
        .delete_one(doc! {"_id": &connection})
        .await
        .unwrap();

    let result = webhooks::configure(
        &state.db,
        &state.billing,
        &state.encryption_keys,
        &state.http_client,
        &adapter,
        &bot,
        "https://nyx.example",
    )
    .await;
    assert!(matches!(result, Err(AppError::ValidationError(_))));
    let current = channel_bot_service::get_bot(&state.db, &bot.id)
        .await
        .unwrap();
    assert_eq!(current.status, "failed");
    assert!(
        current
            .error
            .as_deref()
            .unwrap()
            .contains("Reconnect the channel account")
    );
    assert_eq!(failure_audit_count(&state, &bot.id).await, 1);
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn x_event_downgrade_retains_cleanup_state_after_read_only_setup_failure() {
    use crate::models::channel_bot::XChannelEvent;
    let (state, adapter, server, owner, connection) = fixture().await;
    credentials(&state, &adapter, &owner).await;
    let mut bot = insert_bot(&state, &owner, &connection).await;
    bot.x_events = Some(vec![XChannelEvent::Dm, XChannelEvent::Chat]);
    bot.webhook_registered = true;
    state
        .db
        .collection::<ChannelBot>(BOTS)
        .replace_one(doc! {"_id": &bot.id}, &bot)
        .await
        .unwrap();
    let changed = channel_bot_service::update_bot(
        &state.db,
        &state.encryption_keys,
        &state.http_client,
        &adapter,
        &bot.id,
        &owner,
        channel_bot_service::UpdateBotParams {
            x_events: Some(&[XChannelEvent::Dm]),
            bot_token: None,
            label: None,
            verification_token: None,
            encrypt_key: channel_bot_service::SecretPatch::Unchanged,
            app_id: None,
            app_secret: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(changed.status, "failed");
    Mock::given(method("GET"))
        .and(path("/2/webhooks"))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&server)
        .await;
    assert!(
        webhooks::configure(
            &state.db,
            &state.billing,
            &state.encryption_keys,
            &state.http_client,
            &adapter,
            &changed,
            "https://nyx.example"
        )
        .await
        .is_err()
    );
    let current = channel_bot_service::get_bot(&state.db, &bot.id)
        .await
        .unwrap();
    assert_eq!(current.status, "failed");
    assert!(
        current.webhook_registered,
        "interrupted selection remains eligible for remote cleanup"
    );
    assert_eq!(failure_audit_count(&state, &bot.id).await, 1);
    assert_ne!(
        current.error.as_deref(),
        Some(webhooks::SETUP_PENDING_ERROR)
    );
}

async fn failure_audit_count(state: &AppState, bot_id: &str) -> u64 {
    state
        .db
        .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
        .count_documents(doc! {"event_type": "channel_bot_failed", "event_data.bot_id": bot_id})
        .await
        .unwrap()
}

#[tokio::test]
async fn x_webhook_onboarding_preserves_safe_fallback_and_cleans_uncertain_subscriptions() {
    for outcome in ["ok", "read_failure", "mutation_failure"] {
        let setup_ok = outcome == "ok";
        let (mut state, adapter, server, owner, connection) = fixture().await;
        state.config.base_url = "https://nyx.example".into();
        credentials(&state, &adapter, &owner).await;
        identity(&server, "10").await;
        Mock::given(method("GET")).and(path("/2/webhooks"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [{
                "id": "100", "valid": true, "url": "https://nyx.example/api/v1/webhooks/channel/x/platform"
            }]}))).mount(&server).await;
        Mock::given(method("GET"))
            .and(path("/2/activity/subscriptions"))
            .respond_with(if outcome == "read_failure" {
                ResponseTemplate::new(503)
            } else {
                ResponseTemplate::new(200).set_body_json(json!({"data": []}))
            })
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/2/activity/subscriptions"))
            .respond_with(if setup_ok {
                ResponseTemplate::new(200)
                    .set_body_json(json!({"data": {"subscription": {"subscription_id": "200"}}}))
            } else {
                ResponseTemplate::new(403)
                    .set_body_json(json!({"detail": "private upstream error"}))
            })
            .expect(if outcome == "read_failure" { 0 } else { 1 })
            .mount(&server)
            .await;
        let bot = create(&state, &adapter, &owner, &connection).await.unwrap();
        assert_eq!(
            bot.status,
            if outcome == "mutation_failure" {
                "failed"
            } else {
                "active"
            }
        );
        assert_eq!(bot.webhook_registered, outcome != "read_failure");
        assert_eq!(
            failure_audit_count(&state, &bot.id).await,
            u64::from(outcome == "mutation_failure"),
        );
        assert!(bot.poll_cursor.is_none());
        assert!(bot.last_polled_at.is_none());
        assert!(
            !server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .any(|r| r.url.path() == "/2/dm_events")
        );
        if setup_ok {
            assert!(bot.error.is_none());
        } else if outcome == "mutation_failure" {
            assert!(bot.error.as_deref().unwrap().contains("Verify"));
            assert_ne!(bot.error.as_deref(), Some(webhooks::SETUP_PENDING_ERROR));
            server.reset().await;
            provider_setup(&server, &bot).await;
            Mock::given(method("DELETE"))
                .and(path("/2/activity/subscriptions/200"))
                .respond_with(ResponseTemplate::new(204))
                .expect(1)
                .mount(&server)
                .await;
            webhooks::remove_stopped(
                &state.db,
                &state.encryption_keys,
                &state.http_client,
                &adapter,
                &bot,
            )
            .await
            .unwrap();
            assert!(
                !channel_bot_service::get_bot(&state.db, &bot.id)
                    .await
                    .unwrap()
                    .webhook_registered
            );
        } else {
            assert!(bot.error.as_deref().unwrap().contains("Verify"));
            Mock::given(method("GET"))
                .and(path("/2/dm_events"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(json!({"data": [{"id": "300"}]})),
                )
                .expect(1)
                .mount(&server)
                .await;
            channel_poll_service::poll_bot(&state, &adapter, &bot.id, 60)
                .await
                .unwrap();
            let current = channel_bot_service::get_bot(&state.db, &bot.id)
                .await
                .unwrap();
            assert_eq!(current.poll_cursor.as_deref(), Some("300"));
            assert_eq!(current.status, "active");
            assert_eq!(
                state
                    .db
                    .collection::<bson::Document>(crate::models::channel_message::COLLECTION_NAME)
                    .count_documents(doc! {})
                    .await
                    .unwrap(),
                0
            );
        }
    }
}

#[tokio::test]
async fn x_webhook_credentials_are_separate_from_shared_oauth_and_clear_independently() {
    let (state, adapter, _, owner, _) = fixture().await;
    credentials(&state, &adapter, &owner).await;
    let descriptor = adapter.platform_credentials().unwrap();
    let row = state
        .db
        .collection::<crate::models::platform_credential::PlatformCredential>(
            crate::models::platform_credential::COLLECTION_NAME,
        )
        .find_one(doc! {"provider": "x"})
        .await
        .unwrap()
        .unwrap();
    assert!(!row.secrets.contains_key("client_secret"));
    assert_ne!(row.secrets["consumer_secret"].bytes, b"api-secret");
    let loaded =
        platform_credential_service::load_decrypted(&state.db, &state.encryption_keys, &descriptor)
            .await
            .unwrap();
    assert_eq!(loaded.get("client_secret"), Some("platform-secret"));
    assert_eq!(loaded.get("consumer_secret"), Some("api-secret"));
    assert!(adapter.connection_webhook_configured(&loaded));
    platform_credential_service::update(
        &state.db,
        &state.encryption_keys,
        &descriptor,
        &owner,
        &[("consumer_secret".into(), None)].into(),
        false,
    )
    .await
    .unwrap();
    let loaded =
        platform_credential_service::load_decrypted(&state.db, &state.encryption_keys, &descriptor)
            .await
            .unwrap();
    assert_eq!(loaded.get("client_secret"), Some("platform-secret"));
    assert!(loaded.get("consumer_secret").is_none());
    assert!(adapter.connection_webhook_configured(&loaded));
}

#[tokio::test]
async fn x_webhook_activation_stops_polling_and_deletion_removes_only_its_subscription() {
    let (state, adapter, server, owner, connection) = fixture().await;
    let bot = insert_bot(&state, &owner, &connection).await;
    assert_eq!(
        channel_bot_service::webhook_url("https://nyx.example/", &bot),
        "https://nyx.example/api/v1/webhooks/channel/x/platform"
    );
    credentials(&state, &adapter, &owner).await;
    provider_setup(&server, &bot).await;
    assert!(
        webhooks::configure(
            &state.db,
            &state.billing,
            &state.encryption_keys,
            &state.http_client,
            &adapter,
            &bot,
            "https://nyx.example"
        )
        .await
        .unwrap()
    );
    let current = channel_bot_service::get_bot(&state.db, &bot.id)
        .await
        .unwrap();
    assert!(current.webhook_registered);
    assert_eq!(current.poll_cursor, bot.poll_cursor);
    Mock::given(path("/2/dm_events"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;
    channel_poll_service::poll_bot(&state, &adapter, &bot.id, 60)
        .await
        .unwrap();
    Mock::given(method("DELETE"))
        .and(path("/2/activity/subscriptions/200"))
        .and(header("authorization", "Bearer app-token"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let cleanup = channel_bot_service::delete_bot(
        &state.db,
        &state.config,
        &state.http_client,
        &state.encryption_keys,
        &adapter,
        &bot.id,
        &owner,
    )
    .await
    .unwrap();
    assert_eq!(cleanup, Some("removed"));
    assert!(
        state
            .db
            .collection::<UserApiKey>(KEYS)
            .find_one(doc! {"_id": &connection})
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        !channel_bot_service::get_bot(&state.db, &bot.id)
            .await
            .unwrap()
            .is_active
    );
}

#[tokio::test]
async fn x_deleted_channel_retains_subscription_cleanup_until_retry_succeeds() {
    let (state, adapter, server, owner, connection) = fixture().await;
    let bot = insert_bot(&state, &owner, &connection).await;
    credentials(&state, &adapter, &owner).await;
    provider_setup(&server, &bot).await;
    let attempts = std::sync::atomic::AtomicUsize::new(0);
    Mock::given(method("DELETE"))
        .and(path("/2/activity/subscriptions/200"))
        .respond_with(move |_: &wiremock::Request| {
            ResponseTemplate::new(
                if attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    503
                } else {
                    204
                },
            )
        })
        .expect(2)
        .mount(&server)
        .await;
    assert_eq!(
        channel_bot_service::delete_bot(
            &state.db,
            &state.config,
            &state.http_client,
            &state.encryption_keys,
            &adapter,
            &bot.id,
            &owner,
        )
        .await
        .unwrap(),
        Some("failed")
    );
    let deleted = channel_bot_service::get_bot(&state.db, &bot.id)
        .await
        .unwrap();
    assert!(!deleted.is_active);
    assert_eq!(deleted.status, "inactive");
    assert!(deleted.webhook_registered);
    webhooks::remove_stopped(
        &state.db,
        &state.encryption_keys,
        &state.http_client,
        &adapter,
        &deleted,
    )
    .await
    .unwrap();
    let cleaned = channel_bot_service::get_bot(&state.db, &bot.id)
        .await
        .unwrap();
    assert!(!cleaned.is_active);
    assert!(!cleaned.webhook_registered);
    webhooks::remove_stopped(
        &state.db,
        &state.encryption_keys,
        &state.http_client,
        &adapter,
        &deleted,
    )
    .await
    .unwrap();
    server.verify().await;
}

#[tokio::test]
async fn x_webhook_verify_preserves_subscription_when_channel_is_edited_concurrently() {
    let (state, _, _, owner, connection) = fixture().await;
    let mut bot = insert_bot(&state, &owner, &connection).await;
    bot.webhook_registered = true;
    state
        .db
        .collection::<ChannelBot>(BOTS)
        .update_one(
            doc! {"_id": &bot.id},
            doc! {"$set": {"webhook_registered": true}},
        )
        .await
        .unwrap();
    let db = state.db.clone();
    let bot_id = bot.id.clone();
    let edited_at = bson::DateTime::from_chrono(bot.updated_at + chrono::Duration::seconds(1));
    let webhook = axum::routing::get(move || {
        let db = db.clone();
        let bot_id = bot_id.clone();
        async move {
            db.collection::<ChannelBot>(BOTS)
                .update_one(
                    doc! {"_id": bot_id},
                    doc! {"$set": {"label": "Edited during Verify", "updated_at": edited_at}},
                )
                .await
                .unwrap();
            Json(json!({"data": [{"id": "100", "valid": true,
                "url": "https://nyx.example/api/v1/webhooks/channel/x/platform"}]}))
        }
    });
    let tag = format!("nyxid:{}", bot.id);
    let subscriptions = axum::routing::get(move || {
        let tag = tag.clone();
        async move {
            Json(
                json!({"data": [{"subscription_id": "200", "event_type": "dm.received",
            "filter": {"user_id": "10"}, "webhook_id": "100", "tag": tag}]}),
            )
        }
    });
    let deletes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = deletes.clone();
    let remove = axum::routing::delete(move || {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        async { axum::http::StatusCode::NO_CONTENT }
    });
    let router = axum::Router::new()
        .route("/2/webhooks", webhook)
        .route("/2/activity/subscriptions", subscriptions)
        .route("/2/activity/subscriptions/200", remove);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let adapter = XAdapter {
        api_base: Some(format!("http://{}", listener.local_addr().unwrap())),
    };
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    credentials(&state, &adapter, &owner).await;
    assert!(matches!(
        webhooks::configure(
            &state.db,
            &state.billing,
            &state.encryption_keys,
            &state.http_client,
            &adapter,
            &bot,
            "https://nyx.example"
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    let current = channel_bot_service::get_bot(&state.db, &bot.id)
        .await
        .unwrap();
    assert!(current.webhook_registered);
    assert_eq!(current.label, "Edited during Verify");
    assert_eq!(deletes.load(std::sync::atomic::Ordering::SeqCst), 0);
    task.abort();
}

#[tokio::test]
async fn x_webhook_setup_failures_preserve_polling_and_revoked_connections_cannot_subscribe() {
    let (state, adapter, server, owner, connection) = fixture().await;
    let bot = insert_bot(&state, &owner, &connection).await;
    credentials(&state, &adapter, &owner).await;
    Mock::given(path("/2/webhooks"))
        .respond_with(
            ResponseTemplate::new(403).set_body_json(json!({"detail": "PRIVATE UPSTREAM TEXT"})),
        )
        .mount(&server)
        .await;
    let result = webhooks::configure(
        &state.db,
        &state.billing,
        &state.encryption_keys,
        &state.http_client,
        &adapter,
        &bot,
        "https://nyx.example",
    )
    .await;
    assert!(!format!("{}", result.unwrap_err()).contains("PRIVATE UPSTREAM TEXT"));
    let current = channel_bot_service::get_bot(&state.db, &bot.id)
        .await
        .unwrap();
    assert!(!current.webhook_registered);
    assert_eq!(current.status, "active");
    server.reset().await;
    state
        .db
        .collection::<UserApiKey>(KEYS)
        .update_one(
            doc! {"_id": &connection},
            doc! {"$set": {"status": "revoked"}},
        )
        .await
        .unwrap();
    assert!(
        webhooks::configure(
            &state.db,
            &state.billing,
            &state.encryption_keys,
            &state.http_client,
            &adapter,
            &bot,
            "https://nyx.example"
        )
        .await
        .is_err()
    );
    assert!(server.received_requests().await.unwrap().is_empty());
    assert_eq!(
        channel_bot_service::get_bot(&state.db, &bot.id)
            .await
            .unwrap()
            .status,
        "failed"
    );
}

#[tokio::test]
async fn x_crc_endpoint_returns_json_using_live_platform_secret() {
    use crate::crypto::hmac_keys::HmacKeyInit;
    use axum::http::{Request, StatusCode};
    use base64::{Engine, engine::general_purpose::STANDARD};
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    use tower::ServiceExt;
    let (state, adapter, _, owner, _) = fixture().await;
    credentials(&state, &adapter, &owner).await;
    let (_, router) = crate::routes::build_router_with_state(state.clone());
    let response = router
        .with_state(state)
        .oneshot(
            Request::builder()
                .uri("/api/v1/webhooks/channel/x/platform?crc_token=challenge")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["content-type"], "application/json");
    let body = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    let mut mac = Hmac::<Sha256>::new_from_slice(b"platform-secret").unwrap();
    mac.update(b"challenge");
    assert_eq!(
        body["response_token"],
        format!("sha256={}", STANDARD.encode(mac.finalize().into_bytes()))
    );
}

#[tokio::test]
async fn x_event_settings_require_consent_and_recover_partial_public_setup() {
    use crate::models::channel_bot::XChannelEvent::{Dm, Mentions, Replies};
    use crate::services::channel_bot_service::{SecretPatch, UpdateBotParams};
    let (state, adapter, server, owner, connection) = fixture().await;
    let bot = insert_bot(&state, &owner, &connection).await;
    credentials(&state, &adapter, &owner).await;
    let update = |events| {
        channel_bot_service::update_bot(
            &state.db,
            &state.encryption_keys,
            &state.http_client,
            &adapter,
            &bot.id,
            &owner,
            UpdateBotParams {
                x_events: Some(events),
                bot_token: None,
                label: None,
                verification_token: None,
                encrypt_key: SecretPatch::Unchanged,
                app_id: None,
                app_secret: None,
            },
        )
    };
    assert!(update(&[Dm, Mentions, Replies]).await.is_err());
    assert!(
        channel_bot_service::get_bot(&state.db, &bot.id)
            .await
            .unwrap()
            .x_events
            .is_none()
    );
    for events in [&[][..], &[Dm, Dm][..]] {
        assert!(matches!(
            update(events).await,
            Err(AppError::ValidationError(_))
        ));
    }
    state.db.collection::<bson::Document>(KEYS).update_one(doc! {"_id": &connection},
        doc! {"$set": {"token_scopes": super::super::channel_adapters::x::PUBLIC_SCOPES.join(" ")}}).await.unwrap();
    let current = update(&[Dm, Mentions, Replies]).await.unwrap();
    assert_eq!(current.x_events, Some(vec![Dm, Mentions, Replies]));
    provider_setup(&server, &bot).await;
    let fail = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let fail_response = fail.clone();
    Mock::given(method("POST"))
        .and(path("/2/activity/subscriptions"))
        .respond_with(move |request: &wiremock::Request| {
            let body: serde_json::Value = request.body_json().unwrap();
            if body["event_type"] == "post.reply.create"
                && fail_response.load(std::sync::atomic::Ordering::SeqCst)
            {
                ResponseTemplate::new(403)
            } else {
                ResponseTemplate::new(200)
                    .set_body_json(json!({"data": {"subscription": {"subscription_id": "300"}}}))
            }
        })
        .mount(&server)
        .await;
    assert!(
        webhooks::configure(
            &state.db,
            &state.billing,
            &state.encryption_keys,
            &state.http_client,
            &adapter,
            &current,
            "https://nyx.example"
        )
        .await
        .is_err()
    );
    let failed = channel_bot_service::get_bot(&state.db, &bot.id)
        .await
        .unwrap();
    assert_eq!(failed.status, "failed");
    assert!(
        failed.webhook_registered,
        "partial subscriptions remain eligible for cleanup"
    );
    Mock::given(path("/2/dm_events"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;
    channel_poll_service::poll_bot(&state, &adapter, &bot.id, 60)
        .await
        .unwrap();
    fail.store(false, std::sync::atomic::Ordering::SeqCst);
    assert!(
        webhooks::configure(
            &state.db,
            &state.billing,
            &state.encryption_keys,
            &state.http_client,
            &adapter,
            &failed,
            "https://nyx.example"
        )
        .await
        .unwrap()
    );
    let recovered = channel_bot_service::get_bot(&state.db, &bot.id)
        .await
        .unwrap();
    assert_eq!(recovered.status, "active");
    assert!(recovered.error.is_none());
    assert_eq!(recovered.x_events, Some(vec![Dm, Mentions, Replies]));
}

/// The production callback must be HTTPS for X; tests use a public-looking base.
fn https_state(state: &AppState) -> AppState {
    let mut config = state.config.clone();
    config.base_url = "https://nyx.example".into();
    crate::test_utils::test_app_state_with_config(state.db.clone(), config)
}

async fn mount_live(server: &MockServer, bot: &ChannelBot, subscribed: bool) {
    server.reset().await;
    identity(server, "10").await;
    Mock::given(method("GET"))
        .and(path("/2/webhooks"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"data": [{"id": "100", "valid": true,
            "url": "https://nyx.example/api/v1/webhooks/channel/x/platform"}]})),
        )
        .mount(server)
        .await;
    let rows = if subscribed {
        json!([{"subscription_id": "200", "event_type": "dm.received", "filter": {"user_id": "10"},
            "webhook_id": "100", "tag": format!("nyxid:{}", bot.id)}])
    } else {
        json!([])
    };
    Mock::given(method("GET"))
        .and(path("/2/activity/subscriptions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": rows})))
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path("/2/activity/subscriptions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(
            json!({"data": {"subscription_id": "200",
            "event_type": "dm.received", "filter": {"user_id": "10"}, "webhook_id": "100",
            "tag": format!("nyxid:{}", bot.id)}}),
        ))
        .mount(server)
        .await;
}

fn health(bot: &ChannelBot) -> crate::handlers::channel_bots::ChannelBotHealthResponse {
    crate::handlers::channel_bots::health_for(bot, false, true)
}

#[tokio::test]
async fn verify_live_check_persists_a_missing_subscription_and_resubscribe_restores_it() {
    let (state, adapter, server, owner, connection) = fixture().await;
    let state = https_state(&state);
    credentials(&state, &adapter, &owner).await;
    let bot = insert_bot(&state, &owner, &connection).await;
    // X accepts the subscription create but does not list it: Verify must say so.
    mount_live(&server, &bot, false).await;
    let _verified = crate::handlers::channel_bots::verify_bot_with_adapter(
        &state,
        bot.clone(),
        &adapter,
        &crate::services::telegram_new_api::TelegramApi {
            http: &state.http_client,
            base_url: &server.uri(),
        },
        None,
    )
    .await
    .unwrap();
    let current = channel_bot_service::get_bot(&state.db, &bot.id)
        .await
        .unwrap();
    assert!(current.webhook_registered);
    let subscription = current.diagnostics.subscription_state.as_ref().unwrap();
    assert!(!subscription.registered);
    assert_eq!(
        subscription.last_error.as_deref(),
        Some("subscription_missing")
    );
    assert_eq!(
        current.diagnostics.failure_reason.as_deref(),
        Some("subscription_missing")
    );
    assert_eq!(health(&current).recommended_action, "resubscribe");

    // Resubscribe re-runs setup and the live check; this time X lists it.
    mount_live(&server, &bot, true).await;
    assert!(
        crate::handlers::channel_bots::resubscribe_with_adapter(&state, &current, &adapter)
            .await
            .unwrap()
    );
    let restored = channel_bot_service::get_bot(&state.db, &bot.id)
        .await
        .unwrap();
    assert!(
        restored
            .diagnostics
            .subscription_state
            .as_ref()
            .unwrap()
            .registered
    );
    assert!(restored.diagnostics.failure_reason.is_none());
    assert!(restored.poll_backoff_until.is_none());
    let view = health(&restored);
    assert_eq!(view.recommended_action, "none");
    assert_eq!(view.mode, "webhook");
}

#[tokio::test]
async fn resubscribe_without_platform_webhook_credentials_asks_an_admin() {
    let (state, adapter, _server, owner, connection) = fixture().await;
    let state = https_state(&state);
    let bot = insert_bot(&state, &owner, &connection).await;
    assert!(
        !crate::handlers::channel_bots::resubscribe_with_adapter(&state, &bot, &adapter)
            .await
            .unwrap()
    );
    let current = channel_bot_service::get_bot(&state.db, &bot.id)
        .await
        .unwrap();
    assert_eq!(
        current.diagnostics.failure_reason.as_deref(),
        Some("webhook_unconfigured")
    );
    assert!(
        !current
            .diagnostics
            .subscription_state
            .as_ref()
            .unwrap()
            .registered
    );
    let view = health(&current);
    assert_eq!(view.recommended_action, "contact_admin");
    assert!(
        view.recommended_action_text
            .contains("Platform Credentials")
    );
}

#[tokio::test]
async fn resubscribe_keeps_success_when_post_write_readback_is_unavailable() {
    for status in [503, 429] {
        let (state, adapter, server, owner, connection) = fixture().await;
        let state = https_state(&state);
        credentials(&state, &adapter, &owner).await;
        let bot = insert_bot(&state, &owner, &connection).await;
        Mock::given(method("GET"))
            .and(path("/2/webhooks"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": [{
                "id": "100", "valid": true, "url": "https://nyx.example/api/v1/webhooks/channel/x/platform"
            }]})))
            .mount(&server).await;
        Mock::given(method("GET"))
            .and(path("/2/activity/subscriptions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": []})))
            .expect(1)
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/2/activity/subscriptions"))
            .respond_with(ResponseTemplate::new(status))
            .expect(1)
            .with_priority(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/2/activity/subscriptions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {
                "subscription_id": "200", "event_type": "dm.received", "filter": {"user_id": "10"},
                "webhook_id": "100", "tag": format!("nyxid:{}", bot.id)
            }})))
            .mount(&server)
            .await;
        assert!(
            crate::handlers::channel_bots::resubscribe_with_adapter(&state, &bot, &adapter)
                .await
                .unwrap()
        );
        let current = channel_bot_service::get_bot(&state.db, &bot.id)
            .await
            .unwrap();
        assert!(current.webhook_registered);
        assert_eq!(
            current.diagnostics.failure_reason.as_deref(),
            Some("subscription_check_failed")
        );
    }
}
