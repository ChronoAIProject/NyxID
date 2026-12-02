//! Original-message references are data from this installation's stored ingress.
use super::*;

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
                tokio::time::timeout(Duration::from_secs(30), done)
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

#[tokio::test]
async fn source_reference_2346_telegram_private_group_and_topic_gateway_input() {
    for (chat, kind, topic, link) in [
        ("7", "private", None, None),
        ("-12345", "group", None, None),
        (
            "-10012345",
            "group",
            Some("9"),
            Some("https://t.me/c/12345/42"),
        ),
        (
            "-10012345",
            "channel",
            None,
            Some("https://t.me/c/12345/42"),
        ),
    ] {
        let (state, calls, server) = setup("reference_telegram").await;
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
        let id = Uuid::new_v4().to_string();
        store(&state, &row, &id, "42", chat, "7").await;
        if let Some(topic) = topic {
            state
                .db
                .collection::<bson::Document>(crate::models::channel_message::COLLECTION_NAME)
                .update_one(doc! {"_id":&id}, doc! {"$set":{"thread_id":topic}})
                .await
                .unwrap();
        }
        let mut body = event("Original source question", "7", &id);
        let activity = &mut body["event_context"]["activity"];
        activity["source"]["route_id"] = json!(row.route_id);
        activity["conversation"] = json!({"id":chat,"kind":kind});
        if let Some(topic) = topic {
            activity["conversation"]["thread_id"] = json!(topic);
        }
        activity["kind"]["mentions_bot"] = json!(true);
        assert!(
            body_text(respond(&state, &key, &body, &id).await)
                .await
                .contains("Here is your answer")
        );
        let cs = turn_context_tests::contexts(&calls.lock().await[0]);
        let mut expected = json!({"platform_message_id":"42","platform_chat_id":chat});
        if let Some(topic) = topic {
            expected["platform_thread_id"] = json!(topic);
        }
        if let Some(link) = link {
            expected["link"] = json!(link);
        }
        assert_eq!(cs[0]["source_message"], expected);
        server.abort();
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
