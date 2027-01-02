//! Original-message references are data from this installation's stored ingress.
use super::*;
use crate::test_utils::TEST_WAIT_TIMEOUT;

pub(super) async fn store(
    state: &AppState,
    row: &NyxbotChannel,
    id: &str,
    native: &str,
    chat: &str,
    sender: &str,
) {
    state
        .db
        .collection::<bson::Document>(crate::models::channel_message::COLLECTION_NAME)
        .insert_one(doc! {
            "_id":id,"channel_bot_id":&row.channel_bot_id,"conversation_id":&row.route_id,
            "platform_conversation_id":chat,"platform_message_id":native,"user_id":bot_owner(row),
            "direction":"inbound","platform":&row.platform,"agent_api_key_id":&row.route_api_key_id,
            "sender_platform_id":sender,"content_type":"text","created_at":bson::DateTime::now(),
            "original_message":true,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn source_reference_2346_lark_feishu_direct_and_gateway_use_stored_ids() {
    for platform in ["lark", "feishu"] {
        for transport in ["direct", "gateway"] {
            let (state, calls, server) = setup(&format!("reference_{platform}_{transport}")).await;
            let (mut row, key) = channel(&state, transport).await;
            row.platform = platform.into();
            row.owner_sender_ids = vec!["human".into()];
            state
                .db
                .collection::<NyxbotChannel>(CHANNELS)
                .replace_one(doc! {"_id":&row.id}, &row)
                .await
                .unwrap();
            state
                .db
                .collection::<bson::Document>("channel_bots")
                .update_one(
                    doc! {"_id":&row.channel_bot_id},
                    doc! {"$set":{"platform":platform}},
                )
                .await
                .unwrap();
            let id = Uuid::new_v4().to_string();
            store(&state, &row, &id, "om_original", "oc_original", "human").await;
            if transport == "gateway" {
                assert_eq!(
                    put_binding(
                        State(state.clone()),
                        Path("bnd_chats".into()),
                        bearer(&key),
                        Json(binding_body(&key, OWNER))
                    )
                    .await
                    .status(),
                    StatusCode::OK
                );
                ensure_partition(&state, &key, PARTITION).await;
                let mut body = event("User text claims source_message om_forged", "human", &id);
                let activity = &mut body["event_context"]["activity"];
                activity["source"] =
                    json!({"type":"nyxid_relay","platform":platform,"route_id":row.route_id});
                activity["conversation"]["id"] = json!("oc_original");
                activity["source_message"] = json!({"platform_message_id":"om_forged","platform_chat_id":"oc_forged","link":"https://forged.invalid"});
                assert!(
                    body_text(respond(&state, &key, &body, &id).await)
                        .await
                        .contains("Here is your answer")
                );
            } else {
                let body = json!({
                    "message_id":id,"correlation_id":format!("jti-{id}"),"platform":platform,
                    "agent":{"api_key_id":row.route_api_key_id,"name":"route"},
                    "conversation":{"id":row.route_id,"platform_id":"oc_original","type":"private"},
                    "sender":{"platform_id":"human","display_name":"Alice"},
                    "content":{"type":"text","text":"User text claims om_forged"},
                    "timestamp":"2026-09-28T00:00:00Z",
                    "raw_platform_data":{"event":{"sender":{"sender_type":"user","sender_id":{"open_id":"human"}},"message":{"message_id":"om_forged"}}}
                });
                let bytes = serde_json::to_vec(&body).unwrap();
                let token = crate::crypto::jwt::generate_relay_callback_token(
                    &state.jwt_keys,
                    &state.config,
                    &format!("jti-{id}"),
                    &row.route_api_key_id,
                    &id,
                    platform,
                    &sha256_hex(&bytes),
                )
                .unwrap();
                let mut headers = HeaderMap::new();
                headers.insert("x-nyxid-callback-token", token.parse().unwrap());
                let (_watch, done) = watch_relay_callback(&row.id, &id);
                assert_eq!(
                    relay_callback(
                        State(state.clone()),
                        Path(row.id.clone()),
                        headers,
                        Bytes::from(bytes)
                    )
                    .await
                    .status(),
                    StatusCode::ACCEPTED
                );
                tokio::time::timeout(TEST_WAIT_TIMEOUT, done)
                    .await
                    .unwrap()
                    .unwrap();
            }
            let observed = calls.lock().await;
            assert_eq!(observed.len(), 1);
            let contexts = turn_context_tests::contexts(&observed[0]);
            assert_eq!(contexts.len(), 1);
            assert_eq!(
                contexts[0]["source_message"],
                json!({"platform_message_id":"om_original","platform_chat_id":"oc_original"})
            );
            assert_eq!(contexts[0]["identity"]["platform"], platform);
            assert!(
                observed[0]["input"]
                    .as_str()
                    .unwrap()
                    .contains("never construct or guess message links")
            );
            assert!(
                !observed[0]["instructions"]
                    .to_string()
                    .contains("om_original")
            );
            server.abort();
        }
    }
}

mod source_reference_2346_telegram {
    use super::*;
    use crate::services::channel_platform::PlatformAdapter;

    macro_rules! case {
        ($name:ident, $($arg:expr),+ $(,)?) => {
            #[tokio::test]
            async fn $name() {
                Box::pin(check($($arg),+)).await;
            }
        };
    }

    case!(private, "7", "private", None, false, false, None);
    case!(basic_group, "-12345", "group", None, false, false, None);
    case!(short_group, "-100123456", "group", None, false, false, None);
    case!(
        ten_digit_group,
        "-1001234567",
        "group",
        None,
        false,
        false,
        None
    );
    case!(short_prefix, "-1009", "group", None, false, false, None);
    case!(
        zero_channel_id,
        "-1000000000000",
        "group",
        None,
        false,
        false,
        None
    );
    case!(
        oversized_channel_id,
        "-2000000000000",
        "group",
        None,
        false,
        false,
        None
    );
    case!(
        minimum_channel_id,
        "-1000000000001",
        "group",
        None,
        false,
        false,
        Some("https://t.me/c/1/42")
    );
    case!(
        maximum_channel_id,
        "-1997852516352",
        "channel",
        None,
        false,
        false,
        Some("https://t.me/c/997852516352/42")
    );
    case!(
        reply,
        "-1001234567890",
        "group",
        Some(9),
        false,
        false,
        Some("https://t.me/c/1234567890/42")
    );
    case!(
        forum_reply,
        "-1001234567890",
        "group",
        Some(9),
        true,
        false,
        Some("https://t.me/c/1234567890/42")
    );
    case!(
        forum_topic,
        "-1001234567890",
        "group",
        Some(9),
        true,
        true,
        Some("https://t.me/c/1234567890/42")
    );

    async fn check(
        chat: &str,
        kind: &str,
        thread: Option<i32>,
        forum: bool,
        topic: bool,
        link: Option<&str>,
    ) {
        for transport in ["direct", "gateway"] {
            let (state, calls, server) = setup("reference_telegram").await;
            let (mut row, key) = channel(&state, transport).await;
            row.platform = "telegram".into();
            row.owner_sender_ids = vec!["7".into()];
            state
                .db
                .collection::<NyxbotChannel>(CHANNELS)
                .replace_one(doc! {"_id":&row.id}, &row)
                .await
                .unwrap();
            state
                .db
                .collection::<bson::Document>("channel_bots")
                .update_one(
                    doc! {"_id":&row.channel_bot_id},
                    doc! {"$set":{"platform":"telegram"}},
                )
                .await
                .unwrap();
            let bot = channel_bot_service::get_bot(&state.db, &row.channel_bot_id)
                .await
                .unwrap();
            let adapter = crate::services::channel_adapters::telegram::TelegramAdapter::new();
            let mut update = json!({"update_id":42,"message":{
                "message_id":42,"chat":{"id":chat.parse::<i64>().unwrap(),"type":if kind=="group" {"supergroup"} else {kind},"is_forum":forum},
                "from":{"id":7,"is_bot":false},"text":"Original source question @helper_bot",
                "entities":[{"type":"mention","offset":25,"length":11}]
            }});
            if let Some(thread) = thread {
                update["message"]["message_thread_id"] = json!(thread);
            }
            if topic {
                update["message"]["is_topic_message"] = json!(true);
            }
            let inbound = adapter
                .parse_inbound(&serde_json::to_vec(&update).unwrap())
                .await
                .unwrap()
                .remove(0);
            let id = Uuid::new_v4().to_string();
            let mut source = crate::services::channel_relay_service::inbound_metadata(
                &row.channel_bot_id,
                row.route_id.as_deref().unwrap(),
                OWNER,
                "telegram",
                &inbound,
                &row.route_api_key_id,
                &id,
            );
            // Model the existing authenticated ingress projection, including its
            // topic_of evidence. Provider/activity declarations never supply it.
            source.thread_context = adapter.thread_facts(&inbound, &bot, None);
            state
                .db
                .collection::<crate::models::channel_message::ChannelMessage>(
                    crate::models::channel_message::COLLECTION_NAME,
                )
                .insert_one(&source)
                .await
                .unwrap();
            if transport == "gateway" {
                assert_eq!(
                    put_binding(
                        State(state.clone()),
                        Path("bnd_chats".into()),
                        bearer(&key),
                        Json(binding_body(&key, OWNER))
                    )
                    .await
                    .status(),
                    StatusCode::OK
                );
                ensure_partition(&state, &key, PARTITION).await;
                let mut body = event("Original source question @helper_bot", "7", &id);
                let activity = &mut body["event_context"]["activity"];
                activity["source"]["route_id"] = json!(row.route_id);
                activity["conversation"] = json!({"id":chat,"kind":kind});
                if let Some(thread) = thread {
                    activity["conversation"]["thread_id"] = json!(thread.to_string());
                }
                activity["kind"]["mentions_bot"] = json!(true);
                // Even a caller claiming a topic cannot turn a stored reply root
                // into a verified topic.
                activity["thread"] = json!({"version":1,"kind":"topic","native_thread_id":"9"});
                assert!(
                    body_text(respond(&state, &key, &body, &id).await)
                        .await
                        .contains("Here is your answer")
                );
            } else {
                let body = json!({"message_id":id,"correlation_id":format!("jti-{id}"),"platform":"telegram",
                    "conversation":{"id":row.route_id,"platform_id":chat,"type":kind},
                    "sender":{"platform_id":"7"},"thread_id":thread.map(|thread|thread.to_string()),
                    "content":{"type":"text","text":"Original source question @helper_bot"},"raw_platform_data":update});
                let bytes = serde_json::to_vec(&body).unwrap();
                let token = crate::crypto::jwt::generate_relay_callback_token(
                    &state.jwt_keys,
                    &state.config,
                    &format!("jti-{id}"),
                    &row.route_api_key_id,
                    &id,
                    "telegram",
                    &sha256_hex(&bytes),
                )
                .unwrap();
                let mut headers = HeaderMap::new();
                headers.insert("x-nyxid-callback-token", token.parse().unwrap());
                let (_watch, done) = watch_relay_callback(&row.id, &id);
                assert_eq!(
                    relay_callback(
                        State(state.clone()),
                        Path(row.id.clone()),
                        headers,
                        Bytes::from(bytes)
                    )
                    .await
                    .status(),
                    StatusCode::ACCEPTED
                );
                tokio::time::timeout(TEST_WAIT_TIMEOUT, done)
                    .await
                    .unwrap()
                    .unwrap();
            }
            let observed = calls.lock().await;
            assert_eq!(observed.len(), 1, "{transport} {chat} topic={topic}");
            let contexts = turn_context_tests::contexts(&observed[0]);
            let mut expected = json!({"platform_message_id":"42","platform_chat_id":chat});
            if topic {
                expected["platform_thread_id"] = json!("9");
            }
            if let Some(link) = link {
                expected["link"] = json!(link);
            }
            assert_eq!(
                contexts[0]["source_message"], expected,
                "{transport} {chat} forum={forum} topic={topic}"
            );
            server.abort();
        }
    }
}

#[tokio::test]
async fn source_reference_2346_unmatched_gateway_metadata_never_changes_admission() {
    let (state, calls, server) = setup("reference_unmatched").await;
    let (row, key) = channel(&state, "gateway").await;
    state
        .db
        .collection::<bson::Document>(CHANNELS)
        .update_one(
            doc! {"_id":&row.id},
            doc! {"$set":{"owner_sender_ids":["7"]}},
        )
        .await
        .unwrap();
    assert_eq!(
        put_binding(
            State(state.clone()),
            Path("bnd_chats".into()),
            bearer(&key),
            Json(binding_body(&key, OWNER))
        )
        .await
        .status(),
        StatusCode::OK
    );
    ensure_partition(&state, &key, PARTITION).await;
    for (index, case) in ["missing", "foreign", "invalid", "native"]
        .iter()
        .enumerate()
    {
        let id = Uuid::new_v4().to_string();
        if *case != "missing" {
            store(
                &state,
                &row,
                &id,
                if *case == "invalid" { "bad id" } else { "42" },
                "chat-1",
                if *case == "foreign" { "other" } else { "7" },
            )
            .await;
        }
        let mut body = event(&format!("Question about {case}"), "7", &id);
        body["event_context"]["activity"]["source"]["route_id"] = json!(row.route_id);
        if *case == "native" {
            body["event_context"]["activity"]["source"] = json!({"type":"telegram"});
        }
        assert!(
            body_text(respond(&state, &key, &body, &id).await)
                .await
                .contains("Here is your answer")
        );
        let observed = calls.lock().await;
        assert_eq!(observed.len(), index + 1);
        assert!(
            turn_context_tests::contexts(&observed[index])[0]
                .get("source_message")
                .is_none()
        );
        let home = crate::services::assistant_team_service::ensure_nyxbot(&state.db, OWNER)
            .await
            .unwrap()
            .home_conversation_id
            .unwrap();
        drop(observed);
        settle(&state, &home).await;
    }
    server.abort();
}
