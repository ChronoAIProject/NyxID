use super::*;
use crate::{
    services::{
        channel_adapters::{lark::LarkFamilyAdapter, telegram::TelegramAdapter},
        channel_bot_service::{CreateBotResult, create_bot_linked, get_bot},
        channel_platform::{PlatformAdapter, RegistrationValues},
    },
    test_utils::{connect_test_database, test_app_state},
};
use serde_json::json;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

async fn register(
    state: &AppState,
    adapter: &dyn PlatformAdapter,
    owner: &str,
) -> AppResult<CreateBotResult> {
    let fields = if adapter.platform_id() == "telegram" {
        RegistrationValues([("bot_token", "test-token")].into_iter().collect())
    } else {
        RegistrationValues(
            [
                ("app_id", "cli_test"),
                ("app_secret", "test-secret"),
                ("verification_token", "test-verify"),
            ]
            .into_iter()
            .collect(),
        )
    };
    Box::pin(create_bot_linked(
        &state.db,
        &state.config,
        &state.encryption_keys,
        &state.http_client,
        adapter,
        owner,
        owner,
        Some("Test"),
        &fields,
        None,
        Some(state),
    ))
    .await
}

#[tokio::test]
async fn lark_and_feishu_require_fresh_proof_and_chain_both_events() {
    for platform in ["lark", "feishu"] {
        let db = connect_test_database(&format!("replacement_{platform}"))
            .await
            .unwrap();
        let state = test_app_state(db.clone());
        let server = MockServer::start().await;
        let adapter = LarkFamilyAdapter::media_test_adapter(&server.uri(), platform);
        let endpoint = || {
            Mock::given(method("POST")).and(path("/open-apis/auth/v3/tenant_access_token/internal"))
        };
        let ok = || {
            ResponseTemplate::new(200)
                .set_body_json(json!({"code":0,"tenant_access_token":"fresh","expire":7200}))
        };
        endpoint().respond_with(ok()).mount(&server).await;
        let old = register(&state, &adapter, "old").await.unwrap().bot;
        server.reset().await;
        endpoint()
            .respond_with(ResponseTemplate::new(401))
            .expect(1)
            .mount(&server)
            .await;
        assert!(matches!(
            register(&state, &adapter, "new").await,
            Err(AppError::ChannelPlatformError(_)) | Err(AppError::ValidationError(_))
        ));
        assert!(get_bot(&db, &old.id).await.unwrap().is_active);
        server.reset().await;
        endpoint().respond_with(ok()).mount(&server).await;
        assert!(matches!(
            register(&state, &adapter, "old").await,
            Err(AppError::Conflict(_))
        ));
        let new = register(&state, &adapter, "new").await.unwrap().bot;
        assert_ne!(new.id, old.id);
        assert_ne!(new.webhook_secret_hash, old.webhook_secret_hash);
        assert!(!get_bot(&db, &old.id).await.unwrap().is_active);
        for (user, event) in [
            ("old", "channel_bot_replaced"),
            ("new", "channel_bot_reregistered"),
        ] {
            let audit = db
                .collection::<Document>("audit_log")
                .find_one(doc! {"user_id":user,"event_type":event})
                .await
                .unwrap()
                .unwrap();
            assert!(audit.contains_key("entry_hash"));
            assert!(!audit.to_string().contains("test-secret"));
        }
    }
}

#[tokio::test]
async fn telegram_replacement_retires_only_verified_identity_and_routes() {
    let db = connect_test_database("replacement_telegram").await.unwrap();
    let state = test_app_state(db.clone());
    let server = MockServer::start().await;
    let adapter = TelegramAdapter::media_test_adapter(&server.uri());
    let mut gateway = crate::models::downstream_service::test_helpers::dummy_service();
    gateway.slug = "cmaeg".into();
    gateway.base_url = server.uri();
    gateway.requires_user_credential = false;
    db.collection(crate::models::downstream_service::COLLECTION_NAME)
        .insert_one(gateway)
        .await
        .unwrap();
    Mock::given(path("/bottest-token/getMe"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ok":true,"result":{"id":42,"is_bot":true,"username":"fixture_bot"}
        })))
        .expect(3)
        .mount(&server)
        .await;
    let old = register(&state, &adapter, "old").await.unwrap().bot;
    db.collection(CONVERSATIONS)
        .insert_one(doc! {"channel_bot_id":&old.id,"user_id":"old","is_active":true})
        .await
        .unwrap();
    let links = db.collection::<Document>(nyxbot_channel::COLLECTION_NAME);
    let now = bson::DateTime::now();
    links.insert_one(doc!{"_id":"link","channel_bot_id":&old.id,"user_id":"old","bot_label":"Test",
        "platform":"telegram","transport":"gateway","status":"active","route_api_key_id":"route",
        "gateway_setup_release_id":"missing","created_at":now,"updated_at":now}).await.unwrap();
    assert!(matches!(
        register(&state, &adapter, "new").await,
        Err(AppError::Conflict(_))
    ));
    assert!(get_bot(&db, &old.id).await.unwrap().is_active);
    assert_eq!(
        db.collection::<Document>("audit_log")
            .count_documents(doc! {"event_type":"channel_bot_replaced"})
            .await
            .unwrap(),
        0
    );
    links.update_one(doc!{"_id":"link"},doc!{"$unset":{"gateway_setup_release_id":""},
        "$set":{"gateway_channel_id":"remote","gateway_version":1,"binding_id":"binding","agent_api_key_id":"agent"}}).await.unwrap();
    let new = register(&state, &adapter, "new").await.unwrap().bot;
    assert_eq!(new.platform_bot_id, "42");
    assert_ne!(old.id, new.id);
    assert!(!get_bot(&db, &old.id).await.unwrap().is_active);
    assert!(
        links
            .find_one(doc! {"_id":"link","status":"disconnected"})
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        db.collection::<Document>("nyxbot_gateway_releases")
            .find_one(doc! {"channel_id":"link","binding_id":"binding"})
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        db.collection::<Document>(CONVERSATIONS)
            .find_one(doc! {"channel_bot_id":&old.id,"is_active":false})
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn replacement_rejects_changed_owner_generation_and_manager_authority() {
    let db = connect_test_database("replacement_observed").await.unwrap();
    let state = test_app_state(db.clone());
    let server = MockServer::start().await;
    let adapter = TelegramAdapter::media_test_adapter(&server.uri());
    Mock::given(path("/bottest-token/getMe"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "ok":true,"result":{"id":42,"is_bot":true,"username":"fixture_bot"}
        })))
        .mount(&server)
        .await;
    let old = register(&state, &adapter, "old").await.unwrap().bot;
    let mut new = old.clone();
    new.user_id = "new".into();
    new.id = "successor".into();
    let rows = db.collection::<Document>(COLLECTION_NAME);
    rows.update_one(
        doc! {"_id":&old.id},
        doc! {"$inc":{"ownership_version":1_i64}},
    )
    .await
    .unwrap();
    let mut session = db.client().start_session().await.unwrap();
    session.start_transaction().await.unwrap();
    let attempt = Replacement {
        state: state.clone(),
        actor: "new".into(),
        old: old.clone(),
    };
    assert!(matches!(
        attempt.retire(&new, &mut session).await,
        Err(AppError::Conflict(_))
    ));
    session.abort_transaction().await.unwrap();
    rows.update_one(
        doc! {"_id":&old.id},
        doc! {"$set":{"credential_source":"telegram_manager"}},
    )
    .await
    .unwrap();
    assert!(matches!(
        register(&state, &adapter, "new").await,
        Err(AppError::Conflict(_))
    ));
    assert!(get_bot(&db, &old.id).await.unwrap().is_active);
}

#[tokio::test]
async fn failed_proofs_share_actor_limit_before_lookup() {
    let db = connect_test_database("replacement_limit").await.unwrap();
    let state = test_app_state(db);
    let server = MockServer::start().await;
    let adapter = TelegramAdapter::media_test_adapter(&server.uri());
    Mock::given(path("/bottest-token/getMe"))
        .respond_with(ResponseTemplate::new(401))
        .expect(20)
        .mount(&server)
        .await;
    for _ in 0..20 {
        let result = register(&state, &adapter, "actor").await;
        assert!(!matches!(
            result,
            Ok(_) | Err(AppError::Conflict(_)) | Err(AppError::RateLimited)
        ));
    }
    assert!(matches!(
        register(&state, &adapter, "actor").await,
        Err(AppError::RateLimited)
    ));
}
