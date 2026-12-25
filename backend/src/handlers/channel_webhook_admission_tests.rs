//! HTTP-level admission checks use signed envelopes, a replica set and a local receiver.
use super::*;
use crate::crypto::hmac_keys::HmacKeyInit;
use crate::handlers::{
    channel_relay::meta_integration_tests as inbox, credential_record_fixtures::BotSecret,
};
use crate::models::{
    channel_bot::{COLLECTION_NAME as BOTS, ChannelBot},
    channel_message::COLLECTION_NAME as MESSAGES,
};
use crate::services::{
    channel_adapters::meta, channel_x_tests as x, platform_entry_native::tests as native,
};
use bson::Document;
use chrono::Utc;
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

struct Fixture {
    state: AppState,
    bot: ChannelBot,
    server: MockServer,
    _origin: crate::services::resource_adapter::TestOrigin,
}

fn discord_key() -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&[17; 32])
}

impl Fixture {
    async fn new(platform: &str) -> Self {
        let (state, server, bot) = if meta::is_meta(platform) {
            let (state, _, server, bot) = meta::tests::fixture(platform).await;
            inbox::configure(&state, &bot).await;
            Mock::given(method("GET")).and(path("/v25.0/222/thread_owner"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":[{"thread_owner":{"app_id":111,"expiration":Utc::now().timestamp()+3600}}]})))
                .mount(&server).await;
            (state, server, bot)
        } else if platform == "x" {
            let (state, adapter, server, owner, connection) = x::fixture().await;
            x::webhooks::credentials(&state, &adapter, &owner).await;
            let bot = x::insert_bot(&state, &owner, &connection).await;
            state
                .db
                .collection::<Document>(BOTS)
                .update_one(
                    doc! {"_id":&bot.id},
                    doc! {"$set":{"webhook_registered":true}},
                )
                .await
                .unwrap();
            (state, server, bot)
        } else {
            let state = crate::test_utils::test_app_state(
                crate::test_utils::connect_transaction_test_database("webhook_ack").await,
            );
            let mut bot = native::bot();
            bot.platform = platform.into();
            bot.platform_bot_id = "100".into();
            bot.webhook_secret_hash = hex::encode(Sha256::digest(b"verify-token"));
            match platform {
                "discord" => {
                    bot.public_key = Some(hex::encode(discord_key().verifying_key().as_bytes()))
                }
                "lark" | "feishu" => {
                    BotSecret::LarkVerificationToken
                        .set(&state.encryption_keys, &mut bot, b"verify-token")
                        .await
                }
                "whatsapp" | "slack" => {
                    BotSecret::AppSecret
                        .set(&state.encryption_keys, &mut bot, b"fixture-signing-secret")
                        .await
                }
                _ => {}
            }
            state
                .db
                .collection(crate::models::user::COLLECTION_NAME)
                .insert_one(crate::test_utils::test_user(
                    &bot.user_id,
                    crate::models::user::UserType::Person,
                ))
                .await
                .unwrap();
            state
                .db
                .collection::<ChannelBot>(BOTS)
                .insert_one(&bot)
                .await
                .unwrap();
            (state, MockServer::start().await, bot)
        };
        let origin = crate::services::resource_adapter::register_test_origin(&server.uri());
        inbox::route(&state, &bot, &format!("{}/callback", server.uri())).await;
        Self {
            state,
            bot,
            server,
            _origin: origin,
        }
    }

    fn message(&self, id: i64) -> Value {
        let event = id.to_string();
        match self.bot.platform.as_str() {
            "slack" => {
                json!({"type":"event_callback","event_id":format!("Ev{id}"),"event":{"type":"message","channel":"D123","user":"U123","channel_type":"im","ts":format!("{id}.123456"),"text":"fixture text"}})
            }
            "discord" => {
                let mut m = native::discord_message("status", None);
                m["id"] = json!(
                    (((Utc::now().timestamp_millis() - 1_420_070_400_000) << 22) + id).to_string()
                );
                m
            }
            "lark" | "feishu" => {
                json!({"schema":"2.0","header":{"event_id":format!("ev_{id}"),"event_type":"im.message.receive_v1","token":"verify-token"},"event":{"sender":{"sender_id":{"open_id":"ou_A"}},"message":{"message_id":format!("om_{id}"),"chat_id":"oc_B","chat_type":"p2p","message_type":"text","content":"{\"text\":\"fixture text\"}"}}})
            }
            "telegram" | "telegram-new" => {
                json!({"update_id":id,"message":{"message_id":id,"chat":{"id":333,"type":"private"},"from":{"id":333},"text":"fixture text"}})
            }
            "whatsapp" => {
                json!({"object":"whatsapp_business_account","entry":[{"changes":[{"field":"messages","value":{"messaging_product":"whatsapp","metadata":{"phone_number_id":"100"},"messages":[{"from":"15551234567","id":format!("wamid.{id}"),"type":"text","text":{"body":"fixture text"}}]}}]}]})
            }
            "x" => {
                serde_json::from_slice(&super::diagnostics_tests::dm(&self.bot.id, &event)).unwrap()
            }
            platform => {
                json!({"object":if platform=="messenger"{"page"}else{"instagram"},"entry":[{"id":"222","messaging":[inbox::event("222","333",&format!("mid.{event}"))]}]})
            }
        }
    }

    fn signed(&self, body: &[u8]) -> HeaderMap {
        let now = Utc::now().timestamp();
        match self.bot.platform.as_str() {
            "x" => super::diagnostics_tests::sign(body),
            "telegram" | "telegram-new" => HeaderMap::from_iter([(
                axum::http::HeaderName::from_static("x-telegram-bot-api-secret-token"),
                "verify-token".parse().unwrap(),
            )]),
            "slack" => {
                let mut mac = Hmac::<Sha256>::new_from_slice(b"fixture-signing-secret").unwrap();
                mac.update(format!("v0:{now}:").as_bytes());
                mac.update(body);
                let mut headers = HeaderMap::new();
                headers.insert(
                    "x-slack-signature",
                    format!("v0={}", hex::encode(mac.finalize().into_bytes()))
                        .parse()
                        .unwrap(),
                );
                headers.insert(
                    "x-slack-request-timestamp",
                    now.to_string().parse().unwrap(),
                );
                headers
            }
            "discord" => native::discord_headers(&discord_key(), body, now),
            "lark" | "feishu" => HeaderMap::new(),
            _ => meta::tests::signed(body),
        }
    }

    async fn request(&self, headers: HeaderMap, body: Bytes) -> StatusCode {
        let p = &self.bot.platform;
        let response = if meta::is_meta(p) || p == "x" {
            platform_webhook(
                State(self.state.clone()),
                Path(p.clone()),
                headers,
                None,
                body,
            )
            .await
        } else {
            channel_webhook(
                State(self.state.clone()),
                Path((p.clone(), self.bot.id.clone())),
                "/".parse().unwrap(),
                headers,
                body,
            )
            .await
        };
        response.status()
    }

    async fn post(&self, message: &Value) -> StatusCode {
        let body = serde_json::to_vec(message).unwrap();
        self.request(self.signed(&body), body.into()).await
    }
}

use crate::services::channel_inbound_service::{WEBHOOK_TEST, WebhookTest};
use std::time::Duration;

impl Fixture {
    async fn callback(&self, delay: Duration) {
        Mock::given(method("POST"))
            .and(path("/callback"))
            .respond_with(ResponseTemplate::new(202).set_delay(delay))
            .mount(&self.server)
            .await;
    }
    async fn received(&self) -> usize {
        self.server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path() == "/callback")
            .count()
    }
    async fn rows(&self, filter: Document) -> u64 {
        self.state
            .db
            .collection::<Document>(MESSAGES)
            .count_documents(filter)
            .await
            .unwrap()
    }
    async fn delivered(&self, n: u64) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while self.rows(doc! {"callback_status":"delivered"}).await < n {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{} delivery stalled", self.bot.platform));
        assert_eq!(self.received().await, n as usize);
    }
    async fn validator(&self, filter: Document) {
        self.state
            .db
            .run_command(doc! {"collMod":MESSAGES,"validator":filter})
            .await
            .unwrap();
    }
}

async fn contract(p: &str) {
    let f = Fixture::new(p).await;
    f.callback(Duration::from_millis(300)).await;
    meta::with_test_graph_base(f.server.uri(), check(&f, p)).await;
    f.state.db.drop().await.unwrap();
}

async fn check(f: &Fixture, p: &str) {
    let db = &f.state.db;
    db.create_collection(MESSAGES).await.unwrap();
    let first = f.message(710);
    let mut forged = first.clone();
    if matches!(p, "lark" | "feishu") {
        forged["header"]["token"] = json!("wrong");
    }
    let before = db
        .collection::<Document>(BOTS)
        .find_one(doc! {"_id":&f.bot.id})
        .await
        .unwrap();
    assert!(
        !f.request(
            HeaderMap::new(),
            serde_json::to_vec(&forged).unwrap().into()
        )
        .await
        .is_success(),
        "{p}"
    );
    assert_eq!(f.rows(doc! {}).await, 0);
    assert_eq!(
        db.collection::<Document>(crate::models::coordination::EVENT_DEDUP_COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    assert!(
        before
            == db
                .collection::<Document>(BOTS)
                .find_one(doc! {"_id":&f.bot.id})
                .await
                .unwrap()
    );
    // Model a stopped worker after the HTTP answer, before its first send.
    assert_eq!(
        WEBHOOK_TEST.scope(WebhookTest::Stop, f.post(&first)).await,
        StatusCode::OK,
        "{p}"
    );
    assert_eq!(f.rows(doc! {"callback_status":"pending"}).await, 1, "{p}");
    assert_eq!(f.post(&first).await, StatusCode::OK);
    assert_eq!(f.rows(doc! {}).await, 1);
    let stored = db
        .collection::<Document>(MESSAGES)
        .find_one(doc! {})
        .await
        .unwrap()
        .unwrap();
    assert!(!stored.to_string().contains("fixture text"));
    assert_eq!(f.received().await, 0);
    if p == "discord" {
        assert!(
            stored.get_str("thread_id").is_ok_and(
                |handle| handle.starts_with("interaction:100:synthetic-interaction-token")
            )
        );
    }
    let health = || crate::handlers::channel_bots::health_loaded(&f.state, &f.bot, false, true);
    let code = Some(crate::services::channel_bot_health::HANDOFF_PENDING);
    assert_ne!(
        health()
            .await
            .unwrap()
            .diagnostics
            .failure_reason
            .as_deref(),
        code
    );
    db.collection::<Document>(MESSAGES).update_one(doc!{},doc!{"$set":{"created_at":bson::DateTime::from_chrono(Utc::now()-chrono::Duration::minutes(15))}}).await.unwrap();
    assert_eq!(
        health()
            .await
            .unwrap()
            .diagnostics
            .failure_reason
            .as_deref(),
        code
    );
    let mut reassigned = f.bot.clone();
    reassigned.user_id = uuid::Uuid::new_v4().to_string();
    assert!(
        crate::services::channel_bot_health::unconfirmed_handoffs(db, &[reassigned], 30)
            .await
            .unwrap()
            .is_empty()
    );
    db.collection::<Document>(MESSAGES).update_one(doc!{},doc!{"$set":{"created_at":bson::DateTime::from_chrono(Utc::now()-chrono::Duration::hours(25))}}).await.unwrap();
    assert_ne!(
        health()
            .await
            .unwrap()
            .diagnostics
            .failure_reason
            .as_deref(),
        code
    );
    let second = f.message(711);
    f.validator(doc! {"absent":{"$exists":true}}).await;
    assert_eq!(f.post(&second).await, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(f.rows(doc! {}).await, 1);
    f.validator(doc! {}).await;
    let (entered, release) = (
        std::sync::Arc::new(tokio::sync::Notify::new()),
        std::sync::Arc::new(tokio::sync::Notify::new()),
    );
    let held = WEBHOOK_TEST.scope(
        WebhookTest::Hold(entered.clone(), release.clone()),
        f.post(&second),
    );
    let concurrent = async {
        tokio::time::timeout(Duration::from_secs(5), entered.notified())
            .await
            .unwrap();
        let stored = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(f.rows(doc! {}).await, 1);
            release.notify_one();
        };
        tokio::join!(f.post(&second), stored).0
    };
    // The repeated delivery is confirmed only after the first one is stored.
    let answers = tokio::join!(held, concurrent);
    assert_eq!(answers, (StatusCode::OK, StatusCode::OK), "{p}");
    assert_eq!(
        f.rows(doc! {"callback_status":"pending"}).await,
        2,
        "{p} waited on callback"
    );
    assert_eq!(f.post(&second).await, StatusCode::OK);
    f.delivered(1).await;
    assert_eq!(f.rows(doc! {}).await, 2);
    assert_eq!(f.post(&first).await, StatusCode::OK);
    assert_eq!(f.received().await, 1);
    let third = f.message(712);
    let release = std::sync::Arc::new(tokio::sync::Notify::new());
    let delayed = WebhookTest::Hold(Default::default(), release.clone());
    let started = tokio::time::Instant::now();
    assert_eq!(
        WEBHOOK_TEST.scope(delayed, f.post(&third)).await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(started.elapsed() < Duration::from_secs(3));
    assert!(crate::services::shutdown::process().counts().detached > 0);
    // Without a stored message, a repeated delivery is refused as well.
    assert_eq!(f.post(&third).await, StatusCode::SERVICE_UNAVAILABLE, "{p}");
    assert_eq!(f.rows(doc! {}).await, 2);
    release.notify_one();
    f.delivered(2).await;
    assert_eq!(f.post(&third).await, StatusCode::OK);
    assert_eq!(f.rows(doc! {}).await, 3);
}
macro_rules! admission_tests {
    ($($name:ident => $platform:literal),*) => {
        $(#[tokio::test] async fn $name(){contract($platform).await;})*
    }
}
admission_tests!(
    telegram=>"telegram",managed_telegram=>"telegram-new",slack=>"slack",discord=>"discord",
    lark=>"lark",feishu=>"feishu",whatsapp=>"whatsapp",x_activity=>"x",messenger=>"messenger",instagram=>"instagram"
);

#[tokio::test]
async fn mixed_batches_keep_the_admitted_members_on_retry() {
    for platform in ["whatsapp", "x", "messenger", "instagram"] {
        let f = Fixture::new(platform).await;
        f.callback(Duration::ZERO).await;
        meta::with_test_graph_base(f.server.uri(), async {
            let path = match platform {
                "x" => "/data/payload/direct_message_events",
                "whatsapp" => "/entry/0/changes/0/value/messages",
                _ => "/entry/0/messaging",
            };
            let mut message = f.message(701);
            for id in [702, 703] {
                message
                    .pointer_mut(path)
                    .unwrap()
                    .as_array_mut()
                    .unwrap()
                    .push(f.message(id).pointer(path).unwrap()[0].clone());
            }
            f.state
                .db
                .create_collection(MESSAGES)
                .validator(doc! {"platform_message_id":{"$nin":["702","wamid.702","mid.702"]}})
                .await
                .unwrap();
            assert_eq!(
                f.post(&message).await,
                StatusCode::SERVICE_UNAVAILABLE,
                "{platform}"
            );
            assert_eq!(f.rows(doc! {}).await, 2);
            f.delivered(2).await;
            f.validator(doc! {}).await;
            assert_eq!(f.post(&message).await, StatusCode::OK);
            f.delivered(3).await;
            assert_eq!(f.rows(doc! {}).await, 3);
            assert_eq!(f.post(&message).await, StatusCode::OK);
            assert_eq!(f.received().await, 3);
        })
        .await;
        f.state.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn telegram_edits_are_new_updates_and_captions_stay_out_of_storage() {
    for platform in ["telegram", "telegram-new"] {
        let f = Fixture::new(platform).await;
        f.callback(Duration::ZERO).await;
        let mut upload = f.message(980);
        let message = upload["message"].as_object_mut().unwrap();
        message.remove("text");
        message.insert("document".into(),json!({"file_id":"opaque","file_name":"private-name.pdf","mime_type":"application/pdf"}));
        message.insert("caption".into(), json!("private caption"));
        let mut edit = json!({"update_id":981,"edited_message":upload["message"]});
        edit["edited_message"]["caption"] = json!("updated caption");
        for message in [&upload, &edit, &edit, &upload] {
            assert_eq!(f.post(message).await, StatusCode::OK);
        }
        f.delivered(2).await;
        let rows = f.state.db.collection::<Document>(MESSAGES);
        assert_eq!(f.rows(doc! {}).await, 2);
        for id in ["980", "981"] {
            let row = rows
                .find_one(doc! {"native_event_id":id})
                .await
                .unwrap()
                .unwrap()
                .to_string();
            assert!(row.contains("private-name.pdf"));
            assert!(!row.contains("private caption"));
            assert!(!row.contains("updated caption"));
        }
        f.state.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn telegram_and_slack_document_names_survive_webhook_admission() {
    for platform in ["telegram", "slack"] {
        let f = Fixture::new(platform).await;
        f.callback(Duration::ZERO).await;
        let mut body = f.message(953);
        if platform == "telegram" {
            body["message"]["document"] = json!({"file_id":"opaque","file_name":"Quarterly report.pdf","mime_type":"application/pdf"});
            body["message"].as_object_mut().unwrap().remove("text");
        } else {
            body["event"]["subtype"] = json!("file_share");
            body["event"]["files"] = json!([{"id":"F123","name":"Quarterly report.pdf","mimetype":"application/pdf","url_private":"https://files.slack.com/private/F123"}]);
        }
        assert_eq!(f.post(&body).await, StatusCode::OK);
        f.delivered(1).await;
        let row = f
            .state
            .db
            .collection::<crate::models::channel_message::ChannelMessage>(MESSAGES)
            .find_one(doc! {})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            row.attachments[0].filename.as_deref(),
            Some("Quarterly report.pdf"),
            "{platform}"
        );
        f.state.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn shared_webhook_ack_covers_all_targets_and_skips_unconfigured_targets() {
    let f = Fixture::new("instagram").await;
    f.callback(Duration::ZERO).await;
    let db = &f.state.db;
    let mut other = f.bot.clone();
    other.id = uuid::Uuid::new_v4().to_string();
    other.platform_bot_id = "444".into();
    other.credential_source = "platform".into();
    other.meta_binding.as_mut().unwrap().grant_id = uuid::Uuid::new_v4().to_string();
    db.collection::<ChannelBot>(BOTS)
        .insert_one(&other)
        .await
        .unwrap();
    inbox::route(&f.state, &other, &format!("{}/callback", f.server.uri())).await;
    db.create_collection(MESSAGES)
        .validator(doc! {"channel_bot_id":{"$ne":&other.id}})
        .await
        .unwrap();
    let body = json!({"object":"instagram","entry":[
        {"id":"222","messaging":[inbox::event("222","333","mid.1")]},
        {"id":"444","messaging":[inbox::event("444","333","mid.1")]},
        {"id":"999","messaging":[inbox::event("999","333","mid.1")]}
    ]});
    meta::with_test_graph_base(f.server.uri(), async {
        assert_eq!(f.post(&body).await, StatusCode::SERVICE_UNAVAILABLE);
        f.delivered(1).await;
        f.validator(doc! {}).await;
        assert_eq!(f.post(&body).await, StatusCode::OK);
        f.delivered(2).await;
        assert_eq!(f.post(&body).await, StatusCode::OK);
        for id in [&other.id, &f.bot.id] {
            assert_eq!(f.rows(doc! {"channel_bot_id":id}).await, 1);
        }
    })
    .await;
    db.drop().await.unwrap();
}

#[tokio::test]
async fn native_discord_receipt_and_message_commit_once_even_after_receipt_cleanup() {
    use crate::models::platform_entry_identity::NATIVE_RECEIPTS;
    let server = MockServer::start().await;
    let (state, bot, _) =
        crate::services::platform_native_reply_service::tests::discord_fixture(&server.uri()).await;
    let key = ed25519_dalek::SigningKey::from_bytes(&[37; 32]);
    let mut message = native::discord_message("status", None);
    message["id"] =
        json!((message["id"].as_str().unwrap().parse::<u64>().unwrap() + 1).to_string());
    let body = serde_json::to_vec(&message).unwrap();
    let send = || {
        channel_webhook(
            State(state.clone()),
            Path(("discord".into(), bot.id.clone())),
            "/".parse().unwrap(),
            native::discord_headers(&key, &body, Utc::now().timestamp()),
            body.clone().into(),
        )
    };
    let response = WEBHOOK_TEST.scope(WebhookTest::Stop, send()).await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 1024)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap(),
        json!({"type":5})
    );
    let messages = state.db.collection::<Document>(MESSAGES);
    let receipts = state.db.collection::<Document>(NATIVE_RECEIPTS);
    let filter = doc! {"platform_message_id":message["id"].as_str().unwrap()};
    let row = messages.find_one(filter.clone()).await.unwrap().unwrap();
    assert!(!row.to_string().contains("synthetic-interaction-token"));
    let id = row.get_str("_id").unwrap();
    assert!(receipts.find_one(doc! {"_id":id}).await.unwrap().is_some());
    assert_eq!(send().await.status(), StatusCode::OK);
    receipts
        .update_one(
            doc! {"_id":id},
            doc! {"$set":{"expires_at":bson::DateTime::from_millis(1)}},
        )
        .await
        .unwrap();
    crate::services::platform_entry_receipts::cleanup_expired(&state.db, 10)
        .await
        .unwrap();
    assert_eq!(send().await.status(), StatusCode::OK);
    assert_eq!(receipts.count_documents(doc! {}).await.unwrap(), 1);
    assert_eq!(messages.count_documents(filter).await.unwrap(), 1);
    assert_eq!(
        messages
            .count_documents(doc! {"_id":id,"callback_status":"pending"})
            .await
            .unwrap(),
        1
    );
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn unsupported_events_and_inactive_bots_are_terminal() {
    let f = Fixture::new("slack").await;
    let mut body = f.message(700);
    body["event"]["type"] = json!("unhandled");
    assert_eq!(f.post(&body).await, StatusCode::OK);
    f.state
        .db
        .collection::<Document>(BOTS)
        .update_one(doc! {"_id":&f.bot.id}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert_eq!(f.post(&f.message(701)).await, StatusCode::OK);
    assert_eq!(f.rows(doc! {}).await, 0);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn independent_lark_card_actions_on_the_same_message_each_dispatch_once() {
    let f = Fixture::new("lark").await;
    f.callback(Duration::ZERO).await;
    for event in ["a", "a", "b", "b"] {
        let payload = json!({"schema":"2.0",
            "header":{"event_type":"card.action.trigger","event_id":event,"token":"verify-token"},
            "event":{"operator":{"open_id":"ou_A"},"action":{"tag":"button","value":"private button"},
            "context":{"open_chat_id":"oc_B","chat_type":"p2p","open_message_id":"same"}}});
        assert_eq!(f.post(&payload).await, StatusCode::OK);
    }
    f.delivered(2).await;
    assert_eq!(f.rows(doc! {"content_type":"card_action"}).await, 2);
    f.state.db.drop().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn committed_but_unobserved_response_times_out_and_only_original_can_dispatch() {
    use mongodb::event::{EventHandler, command::CommandEvent};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };
    let mut f = Fixture::new("whatsapp").await;
    f.callback(Duration::ZERO).await;
    let (release, held) = std::sync::mpsc::channel::<()>();
    let held = Mutex::new(held);
    let armed = Arc::new(AtomicBool::new(false));
    let delay = armed.clone();
    // Intercept the successful commit response on this client only. The
    // server has committed, but the original task cannot know that yet.
    let monitor = crate::test_utils::connect_transaction_test_database_with_command_handler(
        "webhook_commit",
        EventHandler::callback(move |event| {
            if matches!(event,CommandEvent::Succeeded(e) if e.command_name=="commitTransaction")
                && delay.swap(false, Ordering::SeqCst)
            {
                tokio::task::block_in_place(|| {
                    let _ = held.lock().unwrap().recv_timeout(Duration::from_secs(15));
                });
            }
        }),
    )
    .await;
    let original = f.state.db.clone();
    f.state.db = monitor.client().database(original.name());
    let message = f.message(760);
    armed.store(true, Ordering::SeqCst);
    assert_eq!(f.post(&message).await, StatusCode::SERVICE_UNAVAILABLE);
    assert!(!armed.load(Ordering::SeqCst));
    f.state.db = original;
    assert_eq!(f.rows(doc! {"callback_status":"pending"}).await, 1);
    assert_eq!(f.post(&message).await, StatusCode::OK);
    assert_eq!(f.received().await, 0);
    release.send(()).unwrap();
    f.delivered(1).await;
    assert_eq!(f.post(&message).await, StatusCode::OK);
    assert_eq!(f.rows(doc! {}).await, 1);
    assert_eq!(f.received().await, 1);
    monitor.drop().await.unwrap();
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn malformed_signed_payloads_are_terminal_and_unsigned_requests_stay_rejected() {
    for p in [
        "telegram",
        "telegram-new",
        "slack",
        "discord",
        "whatsapp",
        "x",
        "messenger",
        "instagram",
    ] {
        let f = Fixture::new(p).await;
        let bytes = Bytes::from_static(b"not-json");
        assert_eq!(
            f.request(HeaderMap::new(), bytes.clone()).await,
            StatusCode::UNAUTHORIZED,
            "{p}"
        );
        assert_eq!(
            f.request(f.signed(&bytes), bytes).await,
            StatusCode::OK,
            "{p}"
        );
        if p == "whatsapp" {
            assert!(f.state.db.collection::<Document>(BOTS).find_one(doc!{"_id":&f.bot.id,"diagnostics.last_inbound_outcome.code":"whatsapp_payload_invalid"}).await.unwrap().is_some());
        }
        assert_eq!(f.rows(doc! {}).await, 0);
        assert_eq!(f.received().await, 0);
        f.state.db.drop().await.unwrap();
    }
}

#[test]
fn permanent_validation_and_ambiguous_storage_have_different_answers() {
    assert_eq!(
        refusal_status(&AppError::ValidationError(
            "Invalid channel bot record".into()
        )),
        StatusCode::OK
    );
    assert_eq!(
        refusal_status(&crate::services::transaction_service::indeterminate_commit()),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        refusal_status(&AppError::SecurityReadinessUnavailable),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        refusal_status(&AppError::ChannelWebhookVerificationFailed(
            "invalid".into()
        )),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        refusal_status(&AppError::BadRequest("bad envelope".into())),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn slow_first_handoff_orders_five_updates_across_clients_without_blocking_another_chat() {
    for p in ["telegram", "telegram-new", "lark", "feishu"] {
        let mut f = Fixture::new(p).await;
        f.callback(Duration::from_millis(40)).await;
        let entered = std::sync::Arc::new(tokio::sync::Notify::new());
        let release = std::sync::Arc::new(tokio::sync::Notify::new());
        let held = WebhookTest::BeforeSend(entered.clone(), release.clone());
        assert_eq!(
            WEBHOOK_TEST.scope(held, f.post(&f.message(900))).await,
            StatusCode::OK
        );
        tokio::time::timeout(Duration::from_secs(3), entered.notified())
            .await
            .unwrap();
        let other = crate::test_utils::connect_transaction_test_database("webhook_peer").await;
        f.state.db = other.client().database(f.state.db.name());
        for n in 901..=904 {
            assert_eq!(f.post(&f.message(n)).await, StatusCode::OK);
        }
        assert_eq!(f.rows(doc! {"callback_status":"pending"}).await, 5);
        let mut independent = f.message(905);
        if p.starts_with("telegram") {
            independent["message"]["chat"]["id"] = json!(888);
            independent["message"]["from"]["id"] = json!(888);
        } else {
            independent["event"]["message"]["chat_id"] = json!("oc_other");
        }
        assert_eq!(f.post(&independent).await, StatusCode::OK);
        f.delivered(1).await;
        assert_eq!(f.rows(doc! {"callback_status":"pending"}).await, 5);
        release.notify_one();
        f.delivered(6).await;
        let mut actual = vec![];
        for req in f
            .server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path() == "/callback")
        {
            let payload: Value = serde_json::from_slice(&req.body).unwrap();
            let row = f
                .state
                .db
                .collection::<Document>(MESSAGES)
                .find_one(doc! {"_id":payload["message_id"].as_str().unwrap()})
                .await
                .unwrap()
                .unwrap();
            actual.push(
                row.get_str("native_event_id")
                    .unwrap()
                    .trim_start_matches("ev_")
                    .parse::<i64>()
                    .unwrap(),
            );
        }
        assert_eq!(actual, [905, 900, 901, 902, 903, 904], "{p}");
        crate::services::channel_bot_health::assert_healthy_handoff(&f.state.db, &f.bot, MESSAGES)
            .await;
        other.drop().await.unwrap();
        f.state.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn missing_worker_blocks_only_until_its_own_callback_deadline_capped_at_sixty_seconds() {
    for (timeout, limit) in [(5, 5), (120, 60)] {
        let mut f = Fixture::new("telegram").await;
        f.state.config.channel_relay_callback_timeout_secs = timeout;
        let arrived = std::sync::Arc::new(std::sync::OnceLock::new());
        let observed = arrived.clone();
        Mock::given(method("POST"))
            .and(path("/callback"))
            .respond_with(move |_: &wiremock::Request| {
                observed.get_or_init(Utc::now);
                ResponseTemplate::new(202)
            })
            .mount(&f.server)
            .await;
        assert_eq!(
            WEBHOOK_TEST
                .scope(WebhookTest::Stop, f.post(&f.message(940)))
                .await,
            StatusCode::OK
        );

        // Age only the original admission. Two seconds remain when the
        // second message arrives, regardless of that message's own age.
        let admitted = Utc::now() - chrono::Duration::seconds(limit - 2);
        let deadline = admitted + chrono::Duration::seconds(limit);
        f.state
            .db
            .collection::<Document>(MESSAGES)
            .update_one(
                doc! {},
                doc! {"$set":{"created_at":bson::DateTime::from_chrono(admitted)}},
            )
            .await
            .unwrap();
        assert_eq!(f.post(&f.message(941)).await, StatusCode::OK);
        tokio::time::timeout(Duration::from_secs(4), f.delivered(1))
            .await
            .unwrap();
        assert!(*arrived.get().unwrap() >= deadline - chrono::Duration::milliseconds(1));
        assert_eq!(
            f.rows(doc! {"native_event_id":"940","callback_status":"pending"})
                .await,
            1
        );
        assert_eq!(f.post(&f.message(940)).await, StatusCode::OK);
        assert_eq!(f.received().await, 1);
        f.state.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn settled_refusal_unblocks_the_next_handoff_before_the_final_status_write() {
    let f = Fixture::new("lark").await;
    f.callback(Duration::ZERO).await;
    assert_eq!(
        WEBHOOK_TEST
            .scope(WebhookTest::Stop, f.post(&f.message(942)))
            .await,
        StatusCode::OK
    );
    assert_eq!(f.post(&f.message(943)).await, StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(f.received().await, 0);
    // A 202 disposition is durable even if the final status update is lost.
    f.state
        .db
        .collection::<Document>(MESSAGES)
        .update_one(
            doc! {"native_event_id":"ev_942"},
            doc! {"$set":{"callback_disposition":{"status":"refused","reason":"bot_sender"}}},
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), f.delivered(1))
        .await
        .unwrap();
    crate::services::channel_bot_health::assert_healthy_handoff(&f.state.db, &f.bot, MESSAGES)
        .await;
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn shutdown_releases_only_local_handoffs_and_keeps_uncertain_sends_visible() {
    let mut f = Fixture::new("telegram").await;
    Mock::given(method("POST"))
        .and(path("/callback"))
        .respond_with(ResponseTemplate::new(202).set_delay(Duration::from_secs(20)))
        .up_to_n_times(1)
        .mount(&f.server)
        .await;
    assert_eq!(f.post(&f.message(944)).await, StatusCode::OK);
    tokio::time::timeout(Duration::from_secs(3), async {
        while f.received().await == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(f.post(&f.message(945)).await, StatusCode::OK);
    f.state.shutdown.begin_drain();
    assert_eq!(f.rows(doc! {"callback_status":"pending"}).await, 2);
    f.state.shutdown.interrupt();
    tokio::time::timeout(Duration::from_secs(3),async {
        while f.rows(doc! {"native_event_id":"944","callback_failure_reason":"webhook_handoff_interrupted"}).await==0 ||
            f.rows(doc! {"native_event_id":"945","callback_status":"failed","callback_failure_reason":"shutdown_before_callback"}).await==0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap();
    f.state.shutdown = Default::default();
    f.callback(Duration::ZERO).await;
    assert_eq!(f.post(&f.message(946)).await, StatusCode::OK);
    tokio::time::timeout(Duration::from_secs(3), async {
        while f
            .rows(doc! {"native_event_id":"946","callback_status":"delivered"})
            .await
            == 0
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(f.received().await, 2);
    f.state.db.collection::<Document>(MESSAGES).update_one(
        doc! {"native_event_id":"944"},
        doc! {"$set":{"created_at":bson::DateTime::from_chrono(Utc::now()-chrono::Duration::minutes(20))}}
    ).await.unwrap();
    assert!(
        crate::services::channel_bot_health::unconfirmed_handoffs(
            &f.state.db,
            std::slice::from_ref(&f.bot),
            30
        )
        .await
        .unwrap()
        .contains_key(&f.bot.id)
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn known_unsent_callback_has_a_reason_and_no_health_warning() {
    let f = Fixture::new("telegram").await;
    let entered = std::sync::Arc::new(tokio::sync::Notify::new());
    let release = std::sync::Arc::new(tokio::sync::Notify::new());
    let pause = WebhookTest::BeforeSend(entered.clone(), release.clone());
    assert_eq!(
        WEBHOOK_TEST.scope(pause, f.post(&f.message(950))).await,
        StatusCode::OK
    );
    tokio::time::timeout(Duration::from_secs(3), entered.notified())
        .await
        .unwrap();
    f.state
        .db
        .collection::<Document>(crate::models::channel_conversation::COLLECTION_NAME)
        .update_many(doc! {}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(4),async {
        while f.rows(doc!{"callback_status":"failed","callback_failure_reason":"callback_authority_changed"}).await==0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap();
    assert_eq!(f.received().await, 0);
    crate::services::channel_bot_health::assert_healthy_handoff(&f.state.db, &f.bot, MESSAGES)
        .await;
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn health_uses_newest_unconfirmed_time_across_both_collections_and_skips_known_receipts() {
    use crate::models::channel_activity::NOTIFICATIONS_COLLECTION;
    let f = Fixture::new("x").await;
    let db = &f.state.db;
    let at = Utc::now() - chrono::Duration::minutes(14);
    let row = |minutes| doc! {"user_id":&f.bot.user_id,"channel_bot_id":&f.bot.id,"platform":"x","direction":"inbound","agent_api_key_id":"agent","callback_status":"pending","created_at":bson::DateTime::from_chrono(at-chrono::Duration::minutes(minutes))};
    let messages = db.collection::<Document>(MESSAGES);
    let mut accepted = row(-1);
    accepted.insert("nyxbot_admission", doc! {"disposition":"received"});
    let mut disposition = row(-2);
    disposition.insert("callback_disposition", doc! {"status":"accepted"});
    messages
        .insert_many([row(3), accepted, disposition])
        .await
        .unwrap();
    db.collection::<Document>(NOTIFICATIONS_COLLECTION)
        .insert_one(row(0))
        .await
        .unwrap();
    let health = crate::handlers::channel_bots::health_loaded(&f.state, &f.bot, false, true)
        .await
        .unwrap();
    assert!(
        health
            .recommended_action_text
            .contains(&at.format("%Y-%m-%d %H:%M:%S UTC").to_string())
    );
    messages
        .delete_many(doc! {"nyxbot_admission":null,"callback_disposition":null})
        .await
        .unwrap();
    db.collection::<Document>(NOTIFICATIONS_COLLECTION)
        .delete_many(doc! {})
        .await
        .unwrap();
    assert!(
        crate::services::channel_bot_health::unconfirmed_handoffs(db, &[f.bot], 30)
            .await
            .unwrap()
            .is_empty()
    );
    db.drop().await.unwrap();
}
