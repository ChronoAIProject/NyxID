use super::*;
use crate::models::channel_message::COLLECTION_NAME as MESSAGES;
use crate::models::channel_text_delivery::COLLECTION_NAME as JOURNAL;
use crate::services::channel_adapters::telegram::TelegramAdapter;

const GATEWAY_ID: &str = "cmaeg1.ch.1.AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

struct Fixture {
    state: AppState,
    bot: ChannelBot,
    gateway: MockServer,
    telegram: MockServer,
    model_calls: Calls,
    model: tokio::task::JoinHandle<()>,
    policy: Value,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.model.abort();
        crate::services::assistant_channel_media::TEST_ADAPTERS
            .lock()
            .unwrap()
            .remove(&self.bot.id);
    }
}

impl Fixture {
    async fn new() -> Self {
        let (state, model_calls, model) = setup("telegram_media_refusal").await;
        let (row, _) = Box::pin(channel(&state, "gateway")).await;
        let gateway = MockServer::start().await;
        let telegram = MockServer::start().await;
        register_mock_gateway(&state, &gateway).await;
        let db = &state.db;
        crate::services::security_readiness_service::ready_test_replica(db).await;
        crate::services::channel_text_delivery::ensure_indexes(db)
            .await
            .unwrap();
        db.collection::<bson::Document>(CHANNELS).update_one(doc!{"_id":&row.id},
            doc!{"$set":{"owner_sender_ids":["7"],"gateway_channel_id":GATEWAY_ID,"binding_id":"bound"}}).await.unwrap();
        db.collection::<bson::Document>(crate::models::api_key::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&row.route_api_key_id},
                doc! {"$set":{"callback_url":format!("{}/callbacks/{GATEWAY_ID}",gateway.uri())}},
            )
            .await
            .unwrap();
        set_bot_secrets(
            &state,
            &row,
            doc! {"webhook_secret_hash":sha256_hex("fixture")},
            &[(BotSecret::Token, b"fixture")],
        )
        .await;
        let bot = channel_bot_service::get_bot(db, &row.channel_bot_id)
            .await
            .unwrap();
        crate::services::assistant_channel_media::TEST_ADAPTERS
            .lock()
            .unwrap()
            .insert(
                bot.id.clone(),
                Arc::new(TelegramAdapter::for_api_base(&telegram.uri())),
            );
        let policy = json!({"channel_id":GATEWAY_ID,"provider":{"slug":"nyxbot","binding_id":"bound"},"definition":{
            "owner":{"kind":"human","subject":OWNER},"reply":{"auto_final":true,"sinks":[{"type":"source"}]},
            "sources":[{"type":"nyxid_relay","platform":"telegram","bot_username":"helper_bot","issuer":state.config.jwt_issuer,"route_ids":[row.route_id],
            "key_id":row.route_api_key_id,"admission":{"type":"scoped","senders":{"type":"open"},"chats":{"type":"open"},"groups":"mention_or_reply_to_bot"}}]}});
        Self {
            state,
            bot,
            gateway,
            telegram,
            model_calls,
            model,
            policy,
        }
    }

    async fn callbacks(&self, response: Value) {
        self.gateway.reset().await;
        Mock::given(method("POST"))
            .and(path(format!("/callbacks/{GATEWAY_ID}")))
            .respond_with(ResponseTemplate::new(202).set_body_json(response))
            .mount(&self.gateway)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/channels/{GATEWAY_ID}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(&self.policy))
            .mount(&self.gateway)
            .await;
    }

    async fn deliver(&self, update: &Value) {
        telegram_webhook(&self.state, &self.bot, update, &self.telegram).await;
    }

    async fn receipt(&self, chat: i64, id: i64) -> bson::Document {
        self.state.db.collection::<bson::Document>(JOURNAL).find_one(doc!{"logical_key":format!("telegram-media-refusal:v1:{}:{chat}:{id}",self.bot.id)}).await.unwrap().expect("original notice operation")
    }
}

fn photo(id: i64, chat: i64) -> Value {
    json!({"update_id":id,"message":{"message_id":id,"chat":{"id":chat,"type":if chat>0 {"private"}else{"supergroup"}},
        "from":{"id":7,"is_bot":false},"photo":[{"file_id":"private-file","width":1,"height":1}],
        "caption":"@helper_bot private caption","caption_entities":[{"type":"mention","offset":0,"length":11}]}})
}

#[tokio::test]
async fn telegram_media_refusal_replies_once_to_original_private_and_topic_messages() {
    let f = Fixture::new().await;
    Mock::given(method("POST"))
        .and(path("/botfixture/sendMessage"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"ok":true,"result":{"message_id":123}})),
        )
        .mount(&f.telegram)
        .await;
    f.callbacks(json!({"status":"refused","reason":"attachment_unsupported"}))
        .await;
    let private = photo(42, 7);
    let send = || telegram_webhook_status(&f.state, &f.bot, &private, &f.telegram);
    let (first, second) = tokio::join!(send(), send());
    assert!([first, second].contains(&StatusCode::OK));
    assert!(
        [first, second]
            .into_iter()
            .all(|s| matches!(s, StatusCode::OK | StatusCode::SERVICE_UNAVAILABLE))
    );
    f.deliver(&private).await;
    f.callbacks(json!({"status":"refused","reason":"content_unsupported"}))
        .await;
    let mut topic = photo(42, -88);
    topic["update_id"] = json!(43);
    let msg = topic["message"].as_object_mut().unwrap();
    msg.remove("photo");
    msg.insert(
        "document".into(),
        json!({"file_id":"private-file","mime_type":"image/png"}),
    );
    msg.insert("message_thread_id".into(), json!(19));
    msg.insert("is_topic_message".into(), json!(true));
    f.deliver(&topic).await;
    f.deliver(&topic).await;
    let sent = f.telegram.received_requests().await.unwrap();
    assert_eq!(sent.len(), 2);
    for (request, chat) in sent.iter().zip([7, -88]) {
        let body: Value = request.body_json().unwrap();
        assert_eq!(
            body["text"],
            "I couldn’t process this attachment here. Please resend the relevant details as text."
        );
        assert_eq!(body["chat_id"], chat.to_string());
        assert_eq!(body["reply_to_message_id"], 42);
        assert_eq!(
            body["message_thread_id"],
            if chat == 7 { Value::Null } else { json!(19) }
        );
        let row = f.receipt(chat, 42).await;
        let part = row.get_array("parts").unwrap()[0].as_document().unwrap();
        assert_eq!(part.get_str("state"), Ok("sent"));
        assert_eq!(part.get_str("platform_message_id"), Ok("123"));
    }
    assert!(f.model_calls.lock().await.is_empty());
    assert_eq!(
        f.state
            .db
            .collection::<bson::Document>(EVENTS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn telegram_media_refusal_ambiguous_send_stays_unresolved_across_replay() {
    let f = Fixture::new().await;
    f.callbacks(json!({"status":"refused","reason":"attachment_unsupported"}))
        .await;
    Mock::given(method("POST"))
        .and(path("/botfixture/sendMessage"))
        .respond_with(ResponseTemplate::new(200).set_body_string("lost acknowledgement"))
        .mount(&f.telegram)
        .await;
    let update = photo(71, 7);
    f.deliver(&update).await;
    let before = f.receipt(7, 71).await;
    let part = before.get_array("parts").unwrap()[0].as_document().unwrap();
    assert_eq!(part.get_str("state"), Ok("sending"));
    assert!(part.get_str("attempt_id").is_ok());
    let source = f
        .state
        .db
        .collection::<bson::Document>(MESSAGES)
        .find_one(doc! {"_id":before.get_str("source_id").unwrap()})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(source.get_str("callback_status"), Ok("delivered"));
    assert_eq!(
        source
            .get_document("callback_disposition")
            .unwrap()
            .get_str("reason"),
        Ok("attachment_unsupported")
    );
    f.deliver(&update).await;
    assert_eq!(before, f.receipt(7, 71).await);
    assert_eq!(f.telegram.received_requests().await.unwrap().len(), 1);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn telegram_media_refusal_unknown_accepted_and_ineligible_sources_stay_quiet() {
    let mut f = Fixture::new().await;
    let refused = json!({"status":"refused","reason":"content_unsupported"});
    for (id, disposition) in [
        (1, json!({"status":"accepted"})),
        (2, json!({"status":"unknown"})),
        (3, json!({"status":"refused","reason":"sender_denied"})),
        (4, json!({"status":"refused","reason":"new_code"})),
        (5, json!({"status":"accepted"})),
    ] {
        f.callbacks(disposition).await;
        let mut update = photo(id, 7);
        if id == 5 {
            update["message"].as_object_mut().unwrap().remove("caption");
        }
        f.deliver(&update).await;
        let requests = f.gateway.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let envelope = requests[0].body_json::<Value>().unwrap();
        assert_eq!(envelope["raw_platform_data"], update);
        assert_eq!(
            envelope["content"]["attachments"].as_array().unwrap().len(),
            1
        );
    }
    f.callbacks(refused.clone()).await;
    let mut text = photo(6, 7);
    text["message"].as_object_mut().unwrap().remove("photo");
    text["message"]["text"] = "hello".into();
    f.deliver(&text).await;
    f.callbacks(json!({"status":"accepted"})).await;
    text["update_id"] = 11.into();
    text["message"]["message_id"] = 11.into();
    f.deliver(&text).await;
    let accepted = f.gateway.received_requests().await.unwrap();
    assert_eq!(accepted.len(), 1);
    assert_eq!(
        accepted[0].body_json::<Value>().unwrap()["content"]["text"],
        "hello"
    );
    f.callbacks(refused.clone()).await;
    let mut bot = photo(7, 7);
    bot["message"]["from"]["is_bot"] = true.into();
    f.deliver(&bot).await;
    let mut quiet = photo(8, -88);
    quiet["message"]
        .as_object_mut()
        .unwrap()
        .remove("caption_entities");
    f.deliver(&quiet).await;
    let mut guest = photo(9, 8);
    guest["message"]["from"]["id"] = 8.into();
    f.deliver(&guest).await;
    f.policy["definition"]["reply"]["auto_final"] = false.into();
    f.callbacks(refused).await;
    f.deliver(&photo(10, 7)).await;
    assert!(f.telegram.received_requests().await.unwrap().is_empty());
    assert_eq!(
        f.state
            .db
            .collection::<bson::Document>(JOURNAL)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    assert!(f.model_calls.lock().await.is_empty());
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn telegram_media_refusal_waits_for_competing_routes_and_acceptance_vetoes_replay() {
    let f = Fixture::new().await;
    Mock::given(method("POST"))
        .and(path("/botfixture/sendMessage"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"ok":true,"result":{"message_id":91}})),
        )
        .mount(&f.telegram)
        .await;
    let messages = f.state.db.collection::<bson::Document>(MESSAGES);
    f.callbacks(json!({"status":"refused","reason":"attachment_unsupported"}))
        .await;
    for (id, outcome) in [(80, "accepted"), (81, "refused")] {
        let update = photo(id, 7);
        let competing = Uuid::new_v4().to_string();
        messages
            .insert_one(
                doc! {"_id":&competing,"user_id":OWNER,"channel_bot_id":&f.bot.id,
                "platform":"telegram","direction":"inbound","platform_message_id":id.to_string(),
                "platform_conversation_id":"7","conversation_id":Uuid::new_v4().to_string(),
                "callback_status":"pending","created_at":bson::DateTime::now()},
            )
            .await
            .unwrap();
        f.deliver(&update).await;
        let count = f.telegram.received_requests().await.unwrap().len();
        assert_eq!(count, 0);
        messages
            .update_one(
                doc! {"_id":&competing},
                doc! {"$set":{"callback_status":"delivered",
                "callback_disposition":{"status":"unknown"}}},
            )
            .await
            .unwrap();
        f.deliver(&update).await;
        assert_eq!(f.telegram.received_requests().await.unwrap().len(), count);
        let status = if outcome == "accepted" {
            doc! {"status":"accepted"}
        } else {
            doc! {"status":"refused","reason":"attachment_unsupported"}
        };
        messages
            .update_one(
                doc! {"_id":&competing},
                doc! {"$set":{"callback_disposition":status}},
            )
            .await
            .unwrap();
        f.deliver(&update).await;
        f.deliver(&update).await;
        assert_eq!(
            f.telegram.received_requests().await.unwrap().len(),
            usize::from(outcome == "refused")
        );
    }
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn telegram_media_refusal_provider_ack_before_crash_is_never_redispatched() {
    let f = Fixture::new().await;
    f.callbacks(json!({"status":"refused","reason":"content_unsupported"}))
        .await;
    Mock::given(method("POST"))
        .and(path("/botfixture/sendMessage"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"ok":true,"result":{"message_id":88}})),
        )
        .mount(&f.telegram)
        .await;
    let update = photo(99, 7);
    // Exercise the service directly so the injected crash reaches the sending task.
    let adapter = TelegramAdapter::for_api_base(&f.telegram.uri());
    let inbound = adapter
        .parse_inbound(&serde_json::to_vec(&update).unwrap())
        .await
        .unwrap();
    use crate::services::channel_inbound_service::{
        InboundDeps, InboundSource, process_inbound_messages,
    };
    crate::services::durable_wake_tests::drop_after(
        "text_part_provider_accepted",
        Box::pin(process_inbound_messages(
            InboundSource::Poll,
            InboundDeps::from(&f.state),
            &f.bot,
            &adapter,
            &inbound,
        )),
    )
    .await;
    let before = f.receipt(7, 99).await;
    f.deliver(&update).await;
    let after = f.receipt(7, 99).await;
    assert_eq!(after, before);
    assert_eq!(
        after.get_array("parts").unwrap()[0]
            .as_document()
            .unwrap()
            .get_str("state"),
        Ok("sending")
    );
    assert_eq!(f.telegram.received_requests().await.unwrap().len(), 1);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn telegram_media_refusal_retries_only_after_definite_rate_refusal_and_live_permission() {
    let mut f = Fixture::new().await;
    let refused = json!({"status":"refused","reason":"attachment_unsupported"});
    f.callbacks(refused.clone()).await;
    let accepted =
        ResponseTemplate::new(200).set_body_json(json!({"ok":true,"result":{"message_id":37}}));
    Mock::given(method("POST"))
        .and(path("/botfixture/sendMessage"))
        .respond_with(
            ResponseTemplate::new(429).set_body_json(
                json!({"ok":false,"error_code":429,"parameters":{"retry_after":300}}),
            ),
        )
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&f.telegram)
        .await;
    Mock::given(method("POST"))
        .and(path("/botfixture/sendMessage"))
        .respond_with(accepted)
        .mount(&f.telegram)
        .await;
    let channel = f
        .state
        .db
        .collection::<NyxbotChannel>(CHANNELS)
        .find_one(doc! {"channel_bot_id":&f.bot.id})
        .await
        .unwrap()
        .unwrap();
    f.state
        .db
        .collection::<bson::Document>(THREADS)
        .insert_one(doc! {
            "_id":Uuid::new_v4().to_string(),"channel_id":&channel.id,"user_id":OWNER,
            "kind":"private","platform_chat_id":"7","partition":"private","notice_language":"zh-TW",
            "created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()
        })
        .await
        .unwrap();
    let update = photo(87, 7);
    f.deliver(&update).await;
    let receipt = f.receipt(7, 87).await;
    assert_eq!(
        receipt.get_array("parts").unwrap()[0]
            .as_document()
            .unwrap()
            .get_str("state"),
        Ok("pending")
    );
    assert!(receipt.get_datetime("retry_at").is_ok());
    f.deliver(&update).await;
    assert_eq!(f.telegram.received_requests().await.unwrap().len(), 1);
    let id = receipt.get_str("_id").unwrap();
    f.state
        .db
        .collection::<bson::Document>(JOURNAL)
        .update_one(
            doc! {"_id":id},
            doc! {"$set":{"retry_at":bson::DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    f.policy["definition"]["sources"][0]["admission"]["senders"] = json!({"type":"deny"});
    f.callbacks(refused.clone()).await;
    f.deliver(&update).await;
    assert_eq!(f.telegram.received_requests().await.unwrap().len(), 1);
    f.policy["definition"]["sources"][0]["admission"]["senders"] = json!({"type":"open"});
    f.callbacks(refused).await;
    f.deliver(&update).await;
    f.deliver(&update).await;
    let sent = f.telegram.received_requests().await.unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].body, sent[1].body);
    assert_eq!(
        sent[1].body_json::<Value>().unwrap()["text"],
        "我無法在這裡處理這個附件。請以文字形式重新傳送相關內容。"
    );
    let final_receipt = f.receipt(7, 87).await;
    assert_eq!(final_receipt.get_str("_id"), Ok(id));
    assert_eq!(
        final_receipt.get_array("parts").unwrap()[0]
            .as_document()
            .unwrap()
            .get_str("state"),
        Ok("sent")
    );
    f.state.db.drop().await.unwrap();
}
