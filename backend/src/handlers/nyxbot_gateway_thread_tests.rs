use super::*;
use crate::{
    models::{
        channel_message::{COLLECTION_NAME as MESSAGES, ChannelMessage},
        channel_thread::{ChannelThreadFacts, ThreadAddress, ThreadKind, ThreadSenderKind},
    },
    services::{
        channel_platform::InboundMessage, channel_thread_follow_service as follow,
        channel_thread_service as threads,
    },
};
use futures::TryStreamExt;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::*};

#[tokio::test]
async fn gateway_dispatch_native_group_and_followed_aliases_are_recorded_by_post() {
    let f = Box::pin(Fixture::new("gateway_dispatch_group_post")).await;
    crate::services::security_readiness_service::ready_test_replica(&f.state.db).await;
    let (body, id) = f
        .input("group lookup", ThreadAddress::Mention, false, true)
        .await;
    let response = Box::pin(respond(&f.state, &f.key, &body, &id)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let _ = body_text(response).await;
    let calls = f.calls.lock().await.len();
    let duplicate = Box::pin(respond(&f.state, &f.key, &body, "new-dispatch-key")).await;
    assert_eq!(duplicate.status(), StatusCode::OK);
    let _ = body_text(duplicate).await;
    assert_eq!(f.calls.lock().await.len(), calls);
    let row = f
        .state
        .db
        .collection::<NyxbotEvent>(EVENTS)
        .find_one(doc! {"channel_id":&f.row.id,"event_id":&id})
        .await
        .unwrap()
        .unwrap();
    assert_ne!(row.id, dispatch_identity::dispatch_key(&f.row.id, &id));
    assert!(
        row.dispatch_identity
            .as_ref()
            .unwrap()
            .keys
            .contains(&dispatch_identity::dispatch_key(&f.row.id, &id))
    );
    assert!(row.dispatch_identity.as_ref().unwrap().keys.contains(
        &dispatch_identity::dispatch_key(&f.row.id, "new-dispatch-key")
    ));
    for n in 2..32 {
        let duplicate = Box::pin(respond(&f.state, &f.key, &body, &format!("alias-{n}"))).await;
        assert_eq!(duplicate.status(), StatusCode::OK);
        let _ = body_text(duplicate).await;
    }
    let overflow = Box::pin(respond(&f.state, &f.key, &body, "alias-overflow")).await;
    assert_eq!(overflow.status(), StatusCode::CONFLICT);
    assert!(body_text(overflow).await.contains("dispatch_alias_limit"));
    let repeated = Box::pin(respond(&f.state, &f.key, &body, &id)).await;
    assert_eq!(repeated.status(), StatusCode::OK);
    let _ = body_text(repeated).await;
    assert_eq!(f.calls.lock().await.len(), calls);
    for key in [&id, "new-dispatch-key"] {
        let mut headers = bearer(&f.key);
        headers.insert("idempotency-key", key.parse().unwrap());
        let response = dispatches::get(
            State(f.state.clone()),
            headers,
            axum::extract::Query(dispatches::Query {
                dispatched_at: None,
            }),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value = serde_json::from_str(&body_text(response).await).unwrap();
        assert!(matches!(
            body["state"].as_str(),
            Some("in_progress" | "finished")
        ));
    }
}

#[tokio::test]
async fn gateway_dispatch_alias_conflicts_never_start_or_replay_other_events() {
    let f = Box::pin(Fixture::new("gateway_dispatch_alias_conflict")).await;
    for native_source in [true, false] {
        let (body_a, id_a) = f
            .input("answer A", ThreadAddress::Mention, false, true)
            .await;
        let (body_b, id_b) = f
            .input("answer B", ThreadAddress::Mention, false, true)
            .await;
        if !native_source {
            // Without a retained native source, admission uses the thread-follow
            // event identity. Both identities must obey the HTTP alias fence.
            f.state
                .db
                .collection::<ChannelMessage>(MESSAGES)
                .delete_many(doc! {"_id":{"$in":[&id_a,&id_b]}})
                .await
                .unwrap();
        }
        let key_a = format!("key-a-{native_source}");
        let key_b = format!("key-b-{native_source}");
        let response = Box::pin(respond(&f.state, &f.key, &body_a, &key_a)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let _ = body_text(response).await;
        let events = f.state.db.collection::<bson::Document>(EVENTS);
        let event_a = events
            .find_one(doc! {"channel_id":&f.row.id,"event_id":&id_a})
            .await
            .unwrap()
            .unwrap();
        assert_ne!(
            event_a.get_str("_id").unwrap(),
            dispatch_identity::dispatch_key(&f.row.id, &key_a)
        );
        let calls = f.calls.lock().await.len();
        let response = Box::pin(respond(&f.state, &f.key, &body_b, &key_a)).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = body_text(response).await;
        assert!(body.contains("dispatch_identity_conflict"), "{body}");
        assert!(!body.contains("response.created") && !body.contains("Here is your answer"));
        assert_eq!(f.calls.lock().await.len(), calls);
        assert_eq!(
            events
                .count_documents(doc! {"channel_id":&f.row.id,"event_id":&id_b})
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            events
                .find_one(doc! {"_id":event_a.get_str("_id").unwrap()})
                .await
                .unwrap()
                .unwrap(),
            event_a
        );

        // Admit B under its own key, then try to attach B's alias to A.
        let response = Box::pin(respond(&f.state, &f.key, &body_b, &key_b)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let _ = body_text(response).await;
        let event_b = events
            .find_one(doc! {"channel_id":&f.row.id,"event_id":&id_b})
            .await
            .unwrap()
            .unwrap();
        let calls = f.calls.lock().await.len();
        let response = Box::pin(respond(&f.state, &f.key, &body_a, &key_b)).await;
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = body_text(response).await;
        assert!(body.contains("dispatch_identity_conflict"), "{body}");
        assert!(!body.contains("response.created") && !body.contains("Here is your answer"));
        assert_eq!(f.calls.lock().await.len(), calls);
        assert_eq!(
            events
                .find_one(doc! {"_id":event_a.get_str("_id").unwrap()})
                .await
                .unwrap()
                .unwrap(),
            event_a
        );
        assert_eq!(
            events
                .find_one(doc! {"_id":event_b.get_str("_id").unwrap()})
                .await
                .unwrap()
                .unwrap(),
            event_b
        );
    }
}

struct Fixture {
    state: AppState,
    row: NyxbotChannel,
    key: String,
    calls: Calls,
    model: tokio::task::JoinHandle<()>,
    gateway: MockServer,
    platform: MockServer,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.model.abort();
        thread_follow::TEST_ADAPTERS
            .lock()
            .unwrap()
            .remove(&self.row.channel_bot_id);
    }
}
impl Fixture {
    async fn new(name: &str) -> Self {
        Box::pin(Self::with_org(name, false)).await
    }
    async fn with_org(name: &str, org: bool) -> Self {
        Box::pin(Self::with_output(
            name,
            org,
            message_output("Here is your answer"),
        ))
        .await
    }
    async fn with_output(name: &str, org: bool, output: Value) -> Self {
        let (state, calls, model) = Box::pin(setup_with_output(name, output)).await;
        let (mut row, key) = if org {
            let (row, key, _, _) = org_channel_tests::org_channel(&state, false).await;
            (row, key)
        } else {
            Box::pin(channel(&state, "gateway")).await
        };
        row.platform = "lark".into();
        row.owner_sender_ids = vec!["human".into()];
        row.gateway_channel_id = Some("cmaeg1.ch.test".into());
        row.gateway_bot_id = Some("ou_bot".into());
        row.gateway_version = Some(1);
        row.gateway_bot_mentions.supported = true;
        row.gateway_bot_mentions.enabled = true;
        row.gateway_bot_mentions.checked_at = Some(Utc::now());
        row.gateway_threads.supported = true;
        row.gateway_threads.version = Some(1);
        row.gateway_threads.enabled = true;
        row.gateway_threads.checked_at = Some(Utc::now());
        state
            .db
            .collection::<NyxbotChannel>(CHANNELS)
            .replace_one(doc! {"_id":&row.id}, &row)
            .await
            .unwrap();
        let mut bot = bot_doc("lark", "Thread helper");
        bot.insert("_id", &row.channel_bot_id);
        bot.insert("user_id", row.bot_owner_id.as_deref().unwrap_or(OWNER));
        bot.insert("platform_bot_id", "ou_bot");
        BotSecret::Token
            .set_document(&state.encryption_keys, &mut bot, b"app:secret")
            .await;
        state
            .db
            .collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
            .replace_one(
                doc! {"_id": bot.get_str("_id").unwrap().to_owned()},
                bot.clone(),
            )
            .upsert(true)
            .await
            .unwrap();
        state
            .db
            .collection::<bson::Document>("api_keys")
            .update_one(
                doc! {"_id":&row.route_api_key_id},
                doc! {"$set":{"callback_url":"https://example.test/callback"}},
            )
            .await
            .unwrap();
        // Reuse channel()'s real route so native validation sees one active
        // default whose identity matches the source, rather than two defaults.
        assert_eq!(state.db.collection::<bson::Document>("channel_conversations").replace_one(
            doc! {"_id": &row.route_id},
            doc! {"_id":&row.route_id,"user_id":row.bot_owner_id.as_deref().unwrap_or(OWNER),"channel_bot_id":&row.channel_bot_id,"platform":"lark","platform_conversation_id":"*","platform_conversation_type":"group","agent_api_key_id":&row.route_api_key_id,"default_agent":true,"is_active":true,"created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()}
        ).await.unwrap().matched_count, 1);
        state.db.collection::<bson::Document>("feature_flag_overrides").insert_one(doc! {"_id":"follow-flag","org_user_id":bson::Bson::Null,"flag_key":crate::services::feature_flag_service::NYXBOT_THREAD_FOLLOW_FLAG_KEY,"target_kind":"user","target_key":OWNER,"enabled":true,"updated_by":"admin","created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()}).await.unwrap();
        let gateway = MockServer::start().await;
        let mut service = crate::models::downstream_service::test_helpers::dummy_service();
        service.id = Uuid::new_v4().to_string();
        service.slug = "cmaeg".into();
        service.requires_user_credential = false;
        service.service_category = "internal".into();
        service.base_url = gateway.uri();
        state
            .db
            .collection::<DownstreamService>(SERVICES)
            .insert_one(service)
            .await
            .unwrap();
        Mock::given(method("PUT")).respond_with(|r:&wiremock::Request| {
            let body:Value=r.body_json().unwrap();
            ResponseTemplate::new(200).set_body_json(json!({"version":body["expected_version"].as_i64().unwrap()+1,"definition":body}))
        }).mount(&gateway).await;
        let platform = MockServer::start().await;
        Mock::given(path("/open-apis/auth/v3/tenant_access_token/internal"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    json!({"code":0,"tenant_access_token":"test-token","expire":7200}),
                ),
            )
            .mount(&platform)
            .await;
        thread_follow::TEST_ADAPTERS.lock().unwrap().insert(
            row.channel_bot_id.clone(),
            Arc::new(
                crate::services::channel_adapters::lark::LarkFamilyAdapter::media_test_adapter(
                    &platform.uri(),
                    "lark",
                ),
            ),
        );
        assert_eq!(
            Box::pin(put_binding(
                State(state.clone()),
                Path("bnd_chats".into()),
                bearer(&key),
                Json(binding_body(&key, OWNER))
            ))
            .await
            .status(),
            StatusCode::OK
        );
        Box::pin(ensure_partition(&state, &key, PARTITION)).await;
        Self {
            state,
            row,
            key,
            calls,
            model,
            gateway,
            platform,
        }
    }
    async fn input(
        &self,
        text: &str,
        address: ThreadAddress,
        others: bool,
        metadata: bool,
    ) -> (Value, String) {
        let id = Uuid::new_v4().to_string();
        let native = format!("om_{}", Uuid::new_v4().simple());
        let facts = ChannelThreadFacts {
            version: 1,
            kind: ThreadKind::Native,
            chat_id: "oc_chat".into(),
            message_id: native.clone(),
            root_id: Some("om_root".into()),
            native_thread_id: Some("omt_thread".into()),
            sender_kind: ThreadSenderKind::Human,
            address,
            mentions_others: others,
            ..Default::default()
        };
        let inbound = InboundMessage {
            embedded_attachments: Vec::new(),
            embedded_attachments_omitted: 0,
            platform_message_id: native,
            conversation_id: "oc_chat".into(),
            conversation_type: "group".into(),
            sender_platform_id: "human".into(),
            sender_display_name: None,
            content_type: "text".into(),
            text: Some(text.into()),
            attachments: vec![],
            reply_to_platform_message_id: None,
            thread_id: Some("omt_thread".into()),
            raw_data: json!({}),
        };
        let source = crate::services::channel_relay_service::inbound_metadata(
            &self.row.channel_bot_id,
            self.row.route_id.as_deref().unwrap(),
            self.row.bot_owner_id.as_deref().unwrap_or(OWNER),
            "lark",
            &inbound,
            &self.row.route_api_key_id,
            &id,
        );
        self.state
            .db
            .collection::<ChannelMessage>(MESSAGES)
            .insert_one(&source)
            .await
            .unwrap();
        let mut body = event(text, "human", &id);
        let activity = &mut body["event_context"]["activity"];
        activity["source"] =
            json!({"type":"nyxid_relay","platform":"lark","route_id":self.row.route_id});
        activity["conversation"] = json!({"id":"oc_chat","kind":"group","thread_id":"omt_thread"});
        activity["kind"]["mentions_bot"] = json!(address == ThreadAddress::Mention);
        if metadata {
            activity["thread"] = serde_json::to_value(facts).unwrap();
        }
        (body, id)
    }
    async fn send(&self, body: &Value, id: &str) -> String {
        let response = Box::pin(respond(&self.state, &self.key, body, id)).await;
        assert_eq!(response.status(), StatusCode::OK);
        body_text(response).await
    }
    async fn children(&self) -> Vec<NyxbotThread> {
        self.state
            .db
            .collection(THREADS)
            .find(doc! {"channel_id":&self.row.id,"record_scope":follow::SCOPE})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn gateway_follow_shares_child_filters_other_mentions_and_retains_context() {
    let f = Box::pin(Fixture::new("nyx_gateway_follow")).await;
    let (body, id) = f.input("start", ThreadAddress::Mention, false, true).await;
    let answer = f.send(&body, &id).await;
    assert!(answer.contains("Here is your answer"), "{answer}");
    assert!(answer.contains("\"thread_reply\":true"), "{answer}");
    let children = f.children().await;
    assert_eq!(children.len(), 1);
    let conversation = children[0].conversation_id.as_deref().unwrap();
    settle(&f.state, conversation).await;
    let source = f
        .state
        .db
        .collection::<ChannelMessage>(MESSAGES)
        .find_one(doc! {"_id":&id})
        .await
        .unwrap()
        .unwrap();
    let contexts = super::turn_context_tests::contexts(&f.calls.lock().await[0]);
    assert_eq!(
        contexts[0]["source_message"],
        json!({
            "platform_message_id":source.platform_message_id.unwrap(),
            "platform_chat_id":"oc_chat","platform_thread_id":"omt_thread"
        })
    );
    let row = load_channel(&f.state, OWNER, &f.row.id).await.unwrap();
    assert_eq!(row.gateway_threads.follow_chat_ids, ["oc_chat"]);
    let requests = f.gateway.received_requests().await.unwrap();
    assert!(requests.iter().any(|r| {
        r.body_json::<Value>()
            .unwrap()
            .pointer("/reply/thread_contract/follow_chat_ids")
            == Some(&json!(["oc_chat"]))
    }));
    let (quiet, quiet_id) = f
        .input(
            "addressed to someone else",
            ThreadAddress::NotAddressed,
            true,
            true,
        )
        .await;
    assert!(
        !f.send(&quiet, &quiet_id)
            .await
            .contains("Here is your answer")
    );
    assert_eq!(f.calls.lock().await.len(), 1);
    let retained = f
        .state
        .db
        .collection::<ChannelMessage>(MESSAGES)
        .find_one(doc! {"_id":&quiet_id})
        .await
        .unwrap()
        .unwrap();
    assert!(retained.thread_context.unwrap().mentions_others);
    let (mut plain, id) = f
        .input(
            "ordinary follow-up",
            ThreadAddress::NotAddressed,
            false,
            true,
        )
        .await;
    let guest_partition = "conv_00000000000000000000000000000009";
    ensure_partition(&f.state, &f.key, guest_partition).await;
    plain["conversation"] = json!(guest_partition);
    plain["event_context"]["conversation_id"] = json!(guest_partition);
    plain["event_context"]["activity"]["actor"]["id"] = json!("guest");
    f.state
        .db
        .collection::<ChannelMessage>(MESSAGES)
        .update_one(
            doc! {"_id":&id},
            doc! {"$set":{"sender_platform_id":"guest"}},
        )
        .await
        .unwrap();
    assert!(f.send(&plain, &id).await.contains("Here is your answer"));
    assert_eq!(
        f.children().await[0].conversation_id.as_deref(),
        Some(conversation)
    );
    assert_eq!(f.calls.lock().await.len(), 2);
    assert!(
        f.calls.lock().await[1].to_string().contains(
            quiet["event_context"]["activity"]["thread"]["message_id"]
                .as_str()
                .unwrap()
        )
    );
    assert!(
        !f.calls.lock().await[1]
            .to_string()
            .contains("addressed to someone else")
    );
    settle(&f.state, conversation).await;
    let (both, id) = f
        .input("bot and others", ThreadAddress::Mention, false, true)
        .await;
    assert!(f.send(&both, &id).await.contains("Here is your answer"));
    settle(&f.state, conversation).await;
    // Broadcasts are ordinary followed messages, never bot mentions.
    let (broadcast, id) = f
        .input("broadcast", ThreadAddress::NotAddressed, false, true)
        .await;
    assert!(
        f.send(&broadcast, &id)
            .await
            .contains("Here is your answer")
    );
    settle(&f.state, conversation).await;
    // Widened admission alone cannot make missing metadata address the bot.
    let before = f.calls.lock().await.len();
    let (missing, id) = f
        .input(
            "missing metadata",
            ThreadAddress::NotAddressed,
            false,
            false,
        )
        .await;
    assert!(!f.send(&missing, &id).await.contains("Here is your answer"));
    assert_eq!(f.calls.lock().await.len(), before);
}

#[tokio::test]
async fn gateway_without_negotiation_or_metadata_keeps_legacy_thread_behavior() {
    let f = Box::pin(Fixture::new("nyx_gateway_legacy")).await;
    f.state
        .db
        .collection::<NyxbotChannel>(CHANNELS)
        .update_one(
            doc! {"_id":&f.row.id},
            doc! {"$unset":{"gateway_threads":""}},
        )
        .await
        .unwrap();
    // A lost management acknowledgement can leave local readiness unset while
    // the gateway already admits ordinary messages with the new metadata.
    let (unacknowledged, id) = f
        .input(
            "ordinary message before acknowledgement",
            ThreadAddress::NotAddressed,
            false,
            true,
        )
        .await;
    assert!(
        !f.send(&unacknowledged, &id)
            .await
            .contains("Here is your answer")
    );
    assert!(f.calls.lock().await.is_empty());
    let (body, id) = f
        .input("legacy mention", ThreadAddress::Mention, false, false)
        .await;
    let answer = f.send(&body, &id).await;
    assert!(answer.contains("Here is your answer"), "{answer}");
    assert!(!answer.contains("thread_reply"));
    assert!(f.children().await.is_empty());
    assert!(f.gateway.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn gateway_no_follow_or_private_or_missing_metadata_performs_zero_follow_commands() {
    use mongodb::event::{EventHandler, command::CommandEvent};
    let commands = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = commands.clone();
    let db = crate::test_utils::connect_transaction_test_database_with_command_handler(
        "nyx_gw_fast",
        EventHandler::callback(move |e| {
            if let CommandEvent::Started(e) = e {
                sink.lock().unwrap().push(e.command_name);
            }
        }),
    )
    .await;
    let state = crate::test_utils::test_app_state(db);
    let (mut row, _) = channel(&state, "gateway").await;
    row.platform = "lark".into();
    row.gateway_threads.version = Some(1);
    row.gateway_threads.supported = true;
    let mut activity =
        json!({"conversation":{"kind":"group","id":"oc_chat"},"thread":{"version":1}});
    commands.lock().unwrap().clear();
    assert!(
        Box::pin(thread_follow::gateway_inbound(
            &state, &row, &activity, "text", "event"
        ))
        .await
        .unwrap()
        .is_none()
    );
    row.gateway_threads.enabled = true;
    row.gateway_threads.excluded_chat_ids.push("oc_chat".into());
    assert!(
        Box::pin(thread_follow::gateway_inbound(
            &state, &row, &activity, "text", "event"
        ))
        .await
        .unwrap()
        .is_none()
    );
    row.gateway_threads.excluded_chat_ids.clear();
    activity["conversation"]["kind"] = json!("private");
    assert!(
        Box::pin(thread_follow::gateway_inbound(
            &state, &row, &activity, "text", "event"
        ))
        .await
        .unwrap()
        .is_none()
    );
    activity["conversation"]["kind"] = json!("group");
    activity["thread"] = Value::Null;
    assert!(
        Box::pin(thread_follow::gateway_inbound(
            &state, &row, &activity, "text", "event"
        ))
        .await
        .unwrap()
        .is_none()
    );
    assert!(commands.lock().unwrap().is_empty());
    assert!(!threads::gateway::candidate(&row, &activity));
}

#[tokio::test]
async fn gateway_reply_uses_original_native_root_and_rejects_unbound_sources() {
    use crate::handlers::channel_relay::{
        AsyncReplyBody, AsyncReplyRequest, async_reply_with_test_adapter,
    };
    let f = Box::pin(Fixture::new("nyx_gw_reply")).await;
    let (body, id) = f.input("start", ThreadAddress::Mention, false, true).await;
    assert!(f.send(&body, &id).await.contains("Here is your answer"));
    Mock::given(method("POST"))
        .and(path("/open-apis/im/v1/messages/om_root/reply"))
        .and(body_partial_json(json!({"reply_in_thread":true})))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"code":0,"data":{"message_id":"om_answer"}})),
        )
        .expect(1)
        .mount(&f.platform)
        .await;
    let token = crate::crypto::jwt::generate_relay_reply_token(
        &f.state.jwt_keys,
        &f.state.config,
        &f.row.route_api_key_id,
        f.row.route_id.as_deref().unwrap(),
        &id,
        "lark",
    )
    .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
    let adapter = thread_follow::TEST_ADAPTERS
        .lock()
        .unwrap()
        .get(&f.row.channel_bot_id)
        .cloned()
        .unwrap();
    let result = Box::pin(async_reply_with_test_adapter(
        &f.state,
        &headers,
        AsyncReplyRequest {
            message_id: id.clone(),
            thread_reply: true,
            reply: AsyncReplyBody {
                text: Some("native answer".into()),
                metadata: None,
                attachments: vec![],
            },
        },
        adapter.as_ref(),
    ))
    .await
    .unwrap();
    assert_eq!(result.0.platform_message_id.as_deref(), Some("om_answer"));
    let stored = f
        .state
        .db
        .collection::<ChannelMessage>(MESSAGES)
        .find_one(doc! {"_id":result.0.message_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        stored.thread_context.unwrap().root_id.as_deref(),
        Some("om_root")
    );
    let child = f.children().await.remove(0);
    settle(&f.state, child.conversation_id.as_deref().unwrap()).await;
    let (mut replying, reply_id) = f
        .input(
            "reply to bot while mentioning others",
            ThreadAddress::NotAddressed,
            true,
            true,
        )
        .await;
    replying["event_context"]["activity"]["thread"]["parent_message_id"] = json!("om_answer");
    f.state
        .db
        .collection::<ChannelMessage>(MESSAGES)
        .update_one(
            doc! {"_id":&reply_id},
            doc! {"$set":{"reply_to_platform_message_id":"om_answer"}},
        )
        .await
        .unwrap();
    assert!(
        f.send(&replying, &reply_id)
            .await
            .contains("Here is your answer")
    );
    let (_, unbound) = f
        .input("no metadata", ThreadAddress::Mention, false, false)
        .await;
    let token = crate::crypto::jwt::generate_relay_reply_token(
        &f.state.jwt_keys,
        &f.state.config,
        &f.row.route_api_key_id,
        f.row.route_id.as_deref().unwrap(),
        &unbound,
        "lark",
    )
    .unwrap();
    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
    assert!(
        Box::pin(async_reply_with_test_adapter(
            &f.state,
            &headers,
            AsyncReplyRequest {
                message_id: unbound,
                thread_reply: true,
                reply: AsyncReplyBody {
                    text: Some("must not escape".into()),
                    metadata: None,
                    attachments: vec![]
                }
            },
            adapter.as_ref()
        ))
        .await
        .is_err()
    );
}

#[tokio::test]
async fn gateway_negotiation_requires_advertisement_and_echo_and_backs_off_legacy() {
    let f = Box::pin(Fixture::new("nyx_gw_negotiate")).await;
    f.state
        .db
        .collection::<NyxbotChannel>(CHANNELS)
        .update_one(
            doc! {"_id":&f.row.id},
            doc! {"$unset":{"gateway_threads":""}, "$set":{"gateway_bot_mentions.supported":false,"gateway_bot_mentions.enabled":false,"gateway_bot_mentions.checked_at":bson::DateTime::now()}},
        )
        .await
        .unwrap();
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"version":1})))
        .expect(1)
        .mount(&f.gateway)
        .await;
    chats::sync_gateway_groups(&f.state, &f.row, true)
        .await
        .unwrap();
    let legacy = load_channel(&f.state, OWNER, &f.row.id).await.unwrap();
    assert!(!threads::gateway::negotiated(&legacy));
    assert!(legacy.gateway_no_progress);
    chats::sync_gateway_groups(&f.state, &legacy, true)
        .await
        .unwrap();
    let requests = f.gateway.received_requests().await.unwrap();
    // Unsupported thread capability is probed once and backs off, while an
    // independent, echoed policy update reconciles quiet delivery exactly once.
    assert_eq!(requests.iter().filter(|r| r.method == "GET").count(), 1);
    let updates = requests
        .iter()
        .filter(|r| r.method == "PUT")
        .collect::<Vec<_>>();
    assert_eq!(updates.len(), 1);
    assert_eq!(
        updates[0].body_json::<Value>().unwrap()["reply"]["ack_after_ms"],
        0
    );
    f.gateway.reset().await;
    f.state
        .db
        .collection::<NyxbotChannel>(CHANNELS)
        .update_one(
            doc! {"_id":&f.row.id},
            doc! {"$unset":{"gateway_threads.checked_at":""}, "$set":{"gateway_no_progress":false}},
        )
        .await
        .unwrap();
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"version":1,"thread_contract_versions":[1]})),
        )
        .mount(&f.gateway)
        .await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"version":2})))
        .mount(&f.gateway)
        .await;
    assert_eq!(
        chats::sync_gateway_groups(&f.state, &legacy, true)
            .await
            .unwrap(),
        Some("gateway_thread_contract_unavailable")
    );
    let unconfirmed = load_channel(&f.state, OWNER, &f.row.id).await.unwrap();
    assert!(!threads::gateway::negotiated(&unconfirmed));
    assert!(!unconfirmed.gateway_no_progress);
    f.gateway.reset().await;
    Mock::given(method("PUT"))
        .respond_with(|r: &wiremock::Request| {
            ResponseTemplate::new(200)
                .set_body_json(json!({"version":3,"definition":r.body_json::<Value>().unwrap()}))
        })
        .mount(&f.gateway)
        .await;
    assert!(
        chats::sync_gateway_groups(&f.state, &legacy, true)
            .await
            .unwrap()
            .is_none()
    );
    let confirmed = load_channel(&f.state, OWNER, &f.row.id).await.unwrap();
    assert!(threads::gateway::negotiated(&confirmed));
    assert!(confirmed.gateway_no_progress);
}

#[tokio::test]
async fn nyxbot_followed_thread_images_use_native_components_before_direct_or_gateway_text() {
    use crate::models::{
        assistant_attachment::AssistantAttachment, assistant_conversation::TurnAttachment,
    };
    for gateway in [false, true] {
        let f = Box::pin(Fixture::new("nyxbot_follow_images")).await;
        let (body, id) = f.input("start", ThreadAddress::Mention, false, true).await;
        assert!(f.send(&body, &id).await.contains("Here is your answer"));
        let child = f.children().await.remove(0);
        let row = followed_result_row(&f, &child).await;
        let origin = row.channel.clone().unwrap();
        let turn_id = row.active_turn.as_ref().unwrap().turn_id.clone();
        if !gateway {
            f.state
                .db
                .collection::<bson::Document>(CHANNELS)
                .update_one(doc! {"_id":&f.row.id}, doc! {"$set":{"transport":"direct"}})
                .await
                .unwrap();
        }
        let mut attachments = Vec::new();
        for _ in 0..2 {
            let mut attachment = AssistantAttachment {
                artifact: Default::default(),
                secret_context_versions: Default::default(),
                id: Uuid::new_v4().to_string(),
                origin: "tool".into(),
                user_id: OWNER.into(),
                conversation_id: row.id.clone(),
                turn_id: turn_id.clone(),
                content_type: "image/png".into(),
                size: 6,
                chunks: 0,
                data_encrypted: Vec::new(),
                created_at: Utc::now(),
            };
            set_image_data(&f.state.encryption_keys, &mut attachment, b"pixels").await;
            f.state
                .db
                .collection::<AssistantAttachment>(
                    crate::models::assistant_attachment::COLLECTION_NAME,
                )
                .insert_one(&attachment)
                .await
                .unwrap();
            attachments.push(TurnAttachment {
                artifact: Default::default(),
                id: attachment.id,
                label: "private label".into(),
                content_type: "image/png".into(),
                size: 6,
                origin: "tool".into(),
                pages: None,
                chat_delivery: None,
                image_input: None,
                image_input_reason: None,
                pdf: None,
                image_inspection: None,
            });
        }
        Mock::given(path("/open-apis/im/v1/images"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"code":0,"data":{"image_key":"image"}})),
            )
            .expect(2)
            .mount(&f.platform)
            .await;
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen = count.clone();
        Mock::given(path("/open-apis/im/v1/messages/om_root/reply")).and(body_partial_json(json!({"reply_in_thread":true})))
            .respond_with(move |r:&wiremock::Request| {
                let body:Value=r.body_json().unwrap();
                if body["msg_type"]=="image" {seen.fetch_add(1,std::sync::atomic::Ordering::SeqCst);}else{assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst),2);}
                assert!(!body.to_string().contains("private label"));
                ResponseTemplate::new(200).set_body_json(json!({"code":0,"data":{"message_id":format!("om_sent_{}",Uuid::new_v4().simple())}}))
            }).expect(3).mount(&f.platform).await;
        let seen = count.clone();
        Mock::given(path("/events/cmaeg1.ev.sealed-reference/replies"))
            .respond_with(move |r: &wiremock::Request| {
                assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 2);
                let body: Value = r.body_json().unwrap();
                assert_eq!(body["thread_reply"], true);
                assert_eq!(body["text"], "event result");
                ResponseTemplate::new(200).set_body_json(json!({"ok":true}))
            })
            .expect(0)
            .mount(&f.gateway)
            .await;
        deliver_to(
            &f.state,
            &row,
            &origin,
            "event result",
            Some(&images::ImageSendPlan {
                delegated: Vec::new(),
                attachments,
            }),
        )
        .await;
        deliver_to(&f.state, &row, &origin, "event result", None).await;
        let duplicate = f
            .state
            .db
            .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
            .count_documents(doc! {
                "event_type":"nyxbot_channel_supplemental_delivery",
                "event_data.turn_id":&turn_id,
                "event_data.reason":"already_claimed",
            })
            .await
            .unwrap();
        assert_eq!(duplicate, 1);
        assert_eq!(count.load(std::sync::atomic::Ordering::SeqCst), 2);
        let requests = f.platform.received_requests().await.unwrap();
        let replies: Vec<_> = requests
            .iter()
            .filter(|request| request.url.path().ends_with("/reply"))
            .collect();
        for request in replies {
            assert_eq!(
                request.url.path(),
                "/open-apis/im/v1/messages/om_root/reply"
            );
            let body: Value = request.body_json().unwrap();
            assert_eq!(body["reply_in_thread"], true);
            if body["msg_type"] == "image" {
                let content: Value =
                    serde_json::from_str(body["content"].as_str().unwrap()).unwrap();
                assert_eq!(content["image_key"], "image");
            }
        }
        assert!(
            !requests
                .iter()
                .any(|request| request.url.path() == "/open-apis/im/v1/messages")
        );
        f.platform.verify().await;
        f.gateway.verify().await;
        let claims = f
            .state
            .db
            .collection::<crate::models::nyxbot_image_delivery::NyxbotImageDelivery>(
                crate::models::nyxbot_image_delivery::COLLECTION_NAME,
            )
            .find(doc! {"conversation_id":&row.id})
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert_eq!(claims.len(), 2);
        assert!(
            claims
                .iter()
                .all(|i| i.state == crate::models::nyxbot_image_delivery::ImageDeliveryState::Sent)
        );
        f.state.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn gateway_complete_thread_reply_uses_one_token_and_reconstructs_every_part() {
    use crate::handlers::channel_relay::{
        AsyncReplyBody, AsyncReplyRequest, async_reply_with_test_adapter,
    };
    let f = Box::pin(Fixture::new("nyx_gw_complete_reply")).await;
    let (body, id) = f.input("start", ThreadAddress::Mention, false, true).await;
    assert!(f.send(&body, &id).await.contains("Here is your answer"));
    let counter = std::sync::atomic::AtomicUsize::new(1);
    Mock::given(method("POST"))
        .and(path("/open-apis/im/v1/messages/om_root/reply"))
        .and(body_partial_json(json!({"reply_in_thread":true})))
        .respond_with(move |_: &wiremock::Request| ResponseTemplate::new(200).set_body_json(json!({
            "code":0,"data":{"message_id":format!("om_part_{}", counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst))}
        }))).mount(&f.platform).await;
    let token = crate::crypto::jwt::generate_relay_reply_token(
        &f.state.jwt_keys,
        &f.state.config,
        &f.row.route_api_key_id,
        f.row.route_id.as_deref().unwrap(),
        &id,
        "lark",
    )
    .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
    let adapter = thread_follow::TEST_ADAPTERS
        .lock()
        .unwrap()
        .get(&f.row.channel_bot_id)
        .cloned()
        .unwrap();
    let text = format!(
        "{}\n\nhttps://example.com/complete-link",
        "界🦉\\*\n\n".repeat(8000)
    );
    let request = || AsyncReplyRequest {
        message_id: id.clone(),
        thread_reply: true,
        reply: AsyncReplyBody {
            text: Some(text.clone()),
            metadata: None,
            attachments: vec![],
        },
    };
    let result = Box::pin(async_reply_with_test_adapter(
        &f.state,
        &headers,
        request(),
        adapter.as_ref(),
    ))
    .await
    .unwrap();
    assert!(
        result
            .0
            .platform_message_id
            .unwrap()
            .starts_with("om_part_")
    );
    let requests: Vec<_> = f
        .platform
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.url.path() == "/open-apis/im/v1/messages/om_root/reply")
        .collect();
    assert!(requests.len() > 1);
    let mut reconstructed = String::new();
    for request in &requests {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["reply_in_thread"], true);
        let content = body["content"].as_str().unwrap();
        assert!(content.len() <= 30 * 1024);
        let content: Value = serde_json::from_str(content).unwrap();
        reconstructed.push_str(content["text"].as_str().unwrap());
    }
    assert_eq!(reconstructed, text);
    assert!(
        Box::pin(async_reply_with_test_adapter(
            &f.state,
            &headers,
            request(),
            adapter.as_ref()
        ))
        .await
        .is_err()
    );
    let record = f
        .state
        .db
        .collection::<bson::Document>(crate::models::channel_reply_delivery::COLLECTION_NAME)
        .find_one(doc! {"inbound_message_id": &id})
        .await
        .unwrap()
        .unwrap();
    assert!(record.get_bool("complete").unwrap());
    assert_eq!(record.get_array("parts").unwrap().len(), requests.len());
}

#[tokio::test]
async fn external_bot_mention_in_followed_thread_is_a_guest_and_spends_the_parent_budget() {
    let f = Box::pin(Fixture::new("external_bot_follow")).await;
    let (human, id) = f.input("start", ThreadAddress::Mention, false, true).await;
    assert!(f.send(&human, &id).await.contains("Here is your answer"));
    let child = f.children().await.remove(0);
    settle(&f.state, child.conversation_id.as_deref().unwrap()).await;
    // A delivered app actor, not a sender who has linked an OAuth account.
    let (mut body, id) = f
        .input("exact mention", ThreadAddress::Mention, false, true)
        .await;
    let activity = &mut body["event_context"]["activity"];
    activity["actor"]["kind"] = json!("bot");
    activity["actor"]["id"] = json!("ou_foreign_bot");
    activity["thread"]["sender_kind"] = json!("bot");
    f.state.db.collection::<ChannelMessage>(MESSAGES).update_one(doc! {"_id": &id},
        doc! {"$set":{"sender_platform_id":"ou_foreign_bot","thread_context":bson::to_bson(&activity["thread"]).unwrap()}}).await.unwrap();
    let text = f.send(&body, &id).await;
    assert!(text.contains("Here is your answer"), "{text}");
    assert!(text.contains("\"thread_reply\":true"), "{text}");
    let children = f.children().await;
    assert_eq!(children.len(), 1);
    assert_eq!(children[0].id, child.id);
    assert_eq!(
        children[0].follow.follow_expires_at, child.follow.follow_expires_at,
        "a bot cannot renew follow"
    );
    let conversation = crate::services::assistant_nyxagent::get(
        &f.state.db,
        OWNER,
        children[0].conversation_id.as_deref().unwrap(),
    )
    .await
    .unwrap();
    assert!(conversation.guest_turn);
    assert!(
        conversation
            .channel
            .as_ref()
            .unwrap()
            .thread
            .as_ref()
            .unwrap()
            .guest
    );
    assert_eq!(f.calls.lock().await.len(), 2);
}

#[tokio::test]
async fn hosted_guest_follow_keeps_the_ordinary_child_and_binds_the_original_source() {
    use crate::services::channel_guest_access as guest;

    let f = Box::pin(Fixture::new("hosted_guest_follow")).await;
    let (owner, owner_id) = f
        .input("Open this thread", ThreadAddress::Mention, false, true)
        .await;
    assert!(
        f.send(&owner, &owner_id)
            .await
            .contains("Here is your answer")
    );
    let child = f.children().await.remove(0);
    let ordinary = child.conversation_id.as_deref().unwrap();
    settle(&f.state, ordinary).await;

    crate::services::security_readiness_service::ready_test_replica(&f.state.db).await;
    guest_runtime_tests::enable_guest_test_bot(&f.state, &f.row.channel_bot_id).await;
    let (mut body, event_id) = f
        .input("Guest question", ThreadAddress::Mention, false, true)
        .await;
    body["event_context"]["activity"]["actor"]["id"] = json!("ou_visitor");
    f.state
        .db
        .collection::<ChannelMessage>(MESSAGES)
        .update_one(
            doc! {"_id": &event_id},
            doc! {"$set": {"sender_platform_id": "ou_visitor"}},
        )
        .await
        .unwrap();
    let answer = f.send(&body, &event_id).await;
    assert!(answer.contains("Here is your answer"), "{answer}");
    assert!(answer.contains("\"thread_reply\":true"), "{answer}");

    let rows = f.children().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, child.id);
    assert_eq!(rows[0].conversation_id.as_deref(), Some(ordinary));
    let guest = channel_conversations(&f.state, &f.row.id)
        .await
        .into_iter()
        .find(|row| guest::is_hosted_conversation(&row.id))
        .expect("hosted followed conversation");
    assert!(guest.guest_turn);
    let turn = crate::services::channel_guest_access::admitted_turn(
        &f.state.db,
        &f.row.channel_bot_id,
        &f.row.id,
        &f.row.platform,
        &f.state
            .db
            .collection::<NyxbotEvent>(EVENTS)
            .find_one(doc! {"channel_id":&f.row.id,"event_id":&event_id})
            .await
            .unwrap()
            .unwrap()
            .id,
    )
    .await
    .unwrap()
    .unwrap();
    // This personal follow fixture has no provider identity evidence. Its
    // event-scoped actor still retains the authorized original-source read path.
    assert_eq!(turn.actor.assurance, guest::GuestAssurance::Unverified);
    assert!(turn.matches_sender("ou_visitor"));
    let mut wrong_event = turn.clone();
    wrong_event.source_event_id = "different-event".into();
    assert!(!wrong_event.matches_sender("ou_visitor"));
    let mut wrong_actor = turn.clone();
    wrong_actor.actor.id = "different-actor".into();
    assert!(!wrong_actor.matches_sender("ou_visitor"));
    let origin = guest.channel.as_ref().unwrap();
    let authorized = follow::validate_delivery(&f.state.db, OWNER, origin, &guest.id)
        .await
        .unwrap();
    assert_eq!(authorized.id, child.id);
    assert_eq!(authorized.agent_id, guest.agent_id);
    let mut wrong_source = origin.clone();
    wrong_source.thread.as_mut().unwrap().source_message_id = owner_id;
    assert!(
        follow::validate_delivery(&f.state.db, OWNER, &wrong_source, &guest.id)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn channel_media_relay_and_gateway_follow_share_one_native_barrier_and_authority() {
    use crate::{
        models::channel_message::StoredAttachment,
        services::channel_media_authority::{self as authority, MediaRequest},
    };
    // Construct large fixture and handler futures outside the test's polling
    // frame; inline Box::pin still reserves construction temporaries on its stack.
    fn fixture() -> futures::future::BoxFuture<'static, Fixture> {
        Box::pin(Fixture::new("media_follow_barrier"))
    }
    fn gateway_response<'a>(
        f: &'a Fixture,
        body: &'a Value,
        id: &'a str,
    ) -> futures::future::BoxFuture<'a, Response> {
        Box::pin(respond(&f.state, &f.key, body, id))
    }
    fn direct_response(
        f: &Fixture,
        headers: HeaderMap,
        body: Bytes,
    ) -> futures::future::BoxFuture<'static, Response> {
        Box::pin(relay_callback(
            State(f.state.clone()),
            Path(f.row.id.clone()),
            headers,
            body,
        ))
    }
    for gateway in [false, true] {
        let mut f = fixture().await;
        f.state
            .db
            .collection::<bson::Document>("feature_flag_overrides")
            .insert_one(doc! {
                "_id":Uuid::new_v4().to_string(),"org_user_id":bson::Bson::Null,
                "flag_key":crate::services::feature_flag_service::ASSISTANT_CHANNEL_MEDIA_FLAG_KEY,
                "target_kind":"user","target_key":OWNER,"enabled":true,"updated_by":"test",
                "created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()
            })
            .await
            .unwrap();
        if !gateway {
            f.row.transport = "direct".into();
            f.state
                .db
                .collection::<NyxbotChannel>(CHANNELS)
                .replace_one(doc! {"_id":&f.row.id}, &f.row)
                .await
                .unwrap();
        }
        Mock::given(path("/open-apis/im/v1/messages/om_root/reply"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"code":0,"data":{"message_id":"om_reply"}})),
            )
            .mount(&f.platform)
            .await;
        let (mut a, id_a) = f
            .input("receipt with caption", ThreadAddress::Mention, false, true)
            .await;
        let (mut b, id_b) = f
            .input("receipt with caption", ThreadAddress::Mention, false, true)
            .await;
        let provider = super::media_tests::ingestion_provider(
            &f.state,
            &f.row,
            super::media_tests::native_png(),
        )
        .await;
        for (body, id) in [(&mut a, &id_a), (&mut b, &id_b)] {
            body["event_context"]["activity"]["kind"]["attachments"] =
                json!([{"kind":"image","source":{"type":"nyxid_relay","index":0}}]);
            body["event_context"]["activity"]["thread"]["message_id"] = json!("om_native_receipt");
            let item = StoredAttachment {
                content_type: "image".into(),
                provider_ref: format!(
                    "{}/open-apis/im/v1/messages/om_native_receipt/resources/img_receipt?type=image",
                    provider.uri()
                ),
                platform_message_id: Some("om_native_receipt".into()),
                image_key: Some("img_receipt".into()),
                file_key: None,
                filename: None,
                mime_type: None,
                size_bytes: Some(42),
            };
            let facts: ChannelThreadFacts =
                serde_json::from_value(body["event_context"]["activity"]["thread"].clone())
                    .unwrap();
            f.state.db.collection::<ChannelMessage>(MESSAGES).update_one(doc!{"_id":id},doc!{"$set":{
                "platform_message_id":"om_native_receipt","content_type":"image","attachments":[bson::to_bson(&item).unwrap()],"thread_context":bson::to_bson(&facts).unwrap()
            }}).await.unwrap();
        }
        if gateway {
            let (a, b) = tokio::join!(
                gateway_response(&f, &a, &id_a),
                gateway_response(&f, &b, &id_b)
            );
            assert_eq!(a.status(), StatusCode::OK);
            assert_eq!(b.status(), StatusCode::OK);
            let _ = tokio::join!(body_text(a), body_text(b));
        } else {
            let signed = |id: &str| {
                let payload = json!({"message_id":id,"correlation_id":format!("jti-{id}"),"platform":"lark",
                    "conversation":{"id":f.row.route_id,"platform_id":"oc_chat","type":"group"},"thread_id":"omt_thread",
                    "sender":{"platform_id":"human"},"content":{"type":"image","text":"receipt with caption"},
                    "raw_platform_data":{"event":{"sender":{"sender_type":"user","sender_id":{"open_id":"human"}}}}});
                let bytes = serde_json::to_vec(&payload).unwrap();
                let token = crate::crypto::jwt::generate_relay_callback_token(
                    &f.state.jwt_keys,
                    &f.state.config,
                    &format!("jti-{id}"),
                    &f.row.route_api_key_id,
                    id,
                    "lark",
                    &sha256_hex(&bytes),
                )
                .unwrap();
                let mut headers = HeaderMap::new();
                headers.insert("x-nyxid-callback-token", token.parse().unwrap());
                (headers, Bytes::from(bytes))
            };
            let (ha, ba) = signed(&id_a);
            let (hb, bb) = signed(&id_b);
            let (a, b) = tokio::join!(direct_response(&f, ha, ba), direct_response(&f, hb, bb));
            assert_eq!(a.status(), StatusCode::ACCEPTED);
            assert_eq!(b.status(), StatusCode::ACCEPTED);
            wait_for_calls(&f.calls, 1).await;
        }
        assert_eq!(f.calls.lock().await.len(), 1, "gateway={gateway}");
        assert!(f.calls.lock().await[0].to_string().contains("input_image"));
        let events: Vec<NyxbotEvent> = f
            .state
            .db
            .collection(EVENTS)
            .find(doc! {"channel_id":&f.row.id})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert!(event.media.is_some());
        assert!(event.turn_id.is_some());
        let loser = if event.event_id == id_a { &id_b } else { &id_a };
        assert_eq!(
            f.state
                .db
                .collection::<ChannelMessage>(MESSAGES)
                .find_one(doc! {"_id":loser})
                .await
                .unwrap()
                .unwrap()
                .duplicate_of_media_key
                .as_deref(),
            Some(event.media.as_ref().unwrap().key.as_str())
        );
        let conversation = engine::get(
            &f.state.db,
            OWNER,
            event.conversation_id.as_deref().unwrap(),
        )
        .await
        .unwrap();
        let origin = conversation.channel.unwrap();
        let request = MediaRequest {
            channel: load_channel(&f.state, OWNER, &f.row.id).await.unwrap(),
            source_message_id: event.event_id.clone(),
            chat_id: "oc_chat".into(),
            sender_id: "human".into(),
            native_thread_id: Some("omt_thread".into()),
            agent_id: Some(origin.thread.as_ref().unwrap().agent_id.clone()),
            origin: Some(origin.clone()),
            conversation_id: Some(conversation.id),
        };
        authority::resolve(&f.state.db, &request).await.unwrap();
        for case in ["generation", "agent", "sender", "channel_generation"] {
            let mut bad = request.clone();
            let binding = bad.origin.as_mut().unwrap().thread.as_mut().unwrap();
            match case {
                "generation" => binding.generation += 1,
                "agent" => binding.agent_id = "changed".into(),
                "sender" => binding.sender_id = "stranger".into(),
                "channel_generation" => binding.channel_generation += 1,
                _ => unreachable!(),
            }
            assert!(
                authority::resolve(&f.state.db, &bad).await.is_err(),
                "{case}: authority refusal"
            );
            let result = async {
                let allowed = authority::resolve(&f.state.db, &bad).await?;
                let adapter =
                    crate::services::channel_adapters::lark::LarkFamilyAdapter::media_test_adapter(
                        &f.platform.uri(),
                        "lark",
                    );
                crate::services::channel_media_fetch::fetch(
                    &f.state.db,
                    &f.state.encryption_keys,
                    &f.state.http_client,
                    &allowed.bot,
                    &allowed.source.attachments[0],
                    &adapter,
                    1024,
                )
                .await
                .map(|_| ())
            }
            .await;
            assert!(result.is_err(), "{case}");
            assert!(
                !f.platform
                    .received_requests()
                    .await
                    .unwrap()
                    .iter()
                    .any(|r| r.url.path().contains("/resources/")),
                "{case}: zero downloads"
            );
        }
    }
}

#[tokio::test]
async fn channel_media_gateway_follow_post_text_flags_guest_and_unaddressed_first_photo() {
    use crate::models::channel_message::StoredAttachment;
    for media_on in [false, true] {
        let f = Box::pin(Fixture::new("media_gateway_follow_posts")).await;
        if media_on {
            super::media_tests::enable_media(&f.state).await;
        }
        let provider = super::media_tests::ingestion_provider(
            &f.state,
            &f.row,
            super::media_tests::native_png(),
        )
        .await;
        for (n, text, addressed, guest) in [
            (0, "", false, false),
            (1, "Receipt\nDinner", true, false),
            (2, "", false, true),
        ] {
            let (mut body, id) = f
                .input(
                    text,
                    if addressed {
                        ThreadAddress::Mention
                    } else {
                        ThreadAddress::NotAddressed
                    },
                    false,
                    true,
                )
                .await;
            let native = body["event_context"]["activity"]["thread"]["message_id"]
                .as_str()
                .unwrap();
            let item = StoredAttachment {
                content_type: "image".into(),
                provider_ref: format!(
                    "{}/open-apis/im/v1/messages/{native}/resources/img_receipt?type=image",
                    provider.uri()
                ),
                platform_message_id: Some(native.into()),
                image_key: Some("img_receipt".into()),
                file_key: None,
                filename: None,
                mime_type: None,
                size_bytes: None,
            };
            let sender = if guest { "guest" } else { "human" };
            body["event_context"]["activity"]["actor"]["id"] = json!(sender);
            body["event_context"]["activity"]["kind"]["attachments"] =
                json!([{"kind":"image","variant":"embedded"}]);
            // CMA's authenticated post flattener has removed the own-bot mention.
            body["input"][0]["content"][0]["text"] = json!(if n == 1 {
                "legacy post @Thread helper"
            } else {
                ""
            });
            f.state.db.collection::<ChannelMessage>(MESSAGES).update_one(doc! {"_id":&id}, doc! {"$set":{
                "content_type":"unknown", "sender_platform_id":sender,"embedded_attachments":[bson::to_bson(&item).unwrap()]
            }}).await.unwrap();
            let before = provider
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter(|r| r.method == "GET")
                .count();
            let answer = f.send(&body, &id).await;
            let calls = f.calls.lock().await;
            if n == 0 || (guest && !media_on) {
                assert!(!answer.contains("Here is your answer"));
                assert_eq!(calls.len(), if n == 0 { 0 } else { 1 });
            } else {
                assert!(answer.contains("Here is your answer"), "{answer}");
                let call = calls.last().unwrap();
                let text = call["input"]
                    .as_str()
                    .unwrap_or_else(|| call["input"][0]["content"][0]["text"].as_str().unwrap());
                if guest {
                    assert!(text.contains(crate::services::assistant_channel_media::GUEST_NOTE));
                    assert_eq!(
                        provider
                            .received_requests()
                            .await
                            .unwrap()
                            .iter()
                            .filter(|r| r.method == "GET")
                            .count(),
                        before
                    );
                } else if media_on {
                    assert!(text.contains("Receipt\nDinner"));
                    assert!(!text.contains("@Thread helper"));
                    assert!(call.to_string().contains("input_image"));
                } else {
                    assert!(text.contains("legacy post @Thread helper"));
                }
            }
            drop(calls);
        }
    }
}

#[tokio::test]
async fn supplemental_followed_reply_preserves_thread_callback_variants_and_parts() {
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;
    Box::pin(async {
        for commonmark in [false,true] {
            let mut baseline = None;
            for notice in [false,true] {
                let f=Box::pin(Fixture::new("supplemental_follow_callback")).await;
                let (body,id)=Box::pin(f.input("start",ThreadAddress::Mention,false,true)).await;
                f.state.db.collection::<bson::Document>(MESSAGES).update_one(doc!{"_id":&id},doc!{"$set":{"thread_context":bson::to_bson(&body["event_context"]["activity"]["thread"]).unwrap()}}).await.unwrap();
                assert!(Box::pin(f.send(&body,&id)).await.contains("Here is your answer"));
                let child=f.children().await.remove(0);
                let row=followed_result_row(&f,&child).await;
                let counter=std::sync::atomic::AtomicUsize::new(1);
                Mock::given(path("/open-apis/im/v1/messages/om_root/reply")).respond_with(move |_:&wiremock::Request|ResponseTemplate::new(200).set_body_json(json!({"code":0,"data":{"message_id":format!("om_part_{}",counter.fetch_add(1,std::sync::atomic::Ordering::SeqCst))}}))).mount(&f.platform).await;
                let token=crate::crypto::jwt::generate_relay_reply_token(&f.state.jwt_keys,&f.state.config,&f.row.route_api_key_id,f.row.route_id.as_deref().unwrap(),&id,"lark").unwrap();
                let adapter=thread_follow::TEST_ADAPTERS.lock().unwrap().get(&f.row.channel_bot_id).cloned().unwrap();
                crate::handlers::channel_relay::TEST_REPLY_ADAPTERS.lock().unwrap().insert(f.row.channel_bot_id.clone(),adapter);
                if notice {
                    deliver_to_for(&f.state,&row,row.channel.as_ref().unwrap(),"supplemental result",None,supplemental::Purpose::TeamResult).await;
                    assert_eq!(f.state.db.collection::<bson::Document>("reply_token_uses").count_documents(doc!{}).await.unwrap(),0);
                }
                let endpoint=if commonmark {"/thread-reply/commonmark"} else {"/thread-reply"};
                let route=if commonmark {axum::routing::post(crate::handlers::channel_relay_request::commonmark_thread_reply)}else{axum::routing::post(crate::handlers::channel_relay_request::thread_reply)};
                let response=axum::Router::new().route(endpoint,route).with_state(f.state.clone()).oneshot(Request::builder().method("POST").uri(endpoint).header("authorization",format!("Bearer {token}")).header("content-type","application/json").body(Body::from(json!({"message_id":id,"reply":{"text":"中文 English မြန်မာစာ\n".repeat(8000)}}).to_string())).unwrap()).await.unwrap();
                let status=response.status();
                let bytes=axum::body::to_bytes(response.into_body(),8192).await.unwrap();
                assert_eq!(status,StatusCode::OK,"{}",String::from_utf8_lossy(&bytes));
                let reply:Value=serde_json::from_slice(&bytes).unwrap();
                let requests:Vec<Value>=f.platform.received_requests().await.unwrap().iter().filter(|r|r.url.path().ends_with("/om_root/reply")).map(|r|serde_json::from_slice(&r.body).unwrap()).collect();
                assert!(requests.len()>2);
                assert!(requests.iter().all(|b|b["reply_in_thread"]==true));
                let final_requests=requests[usize::from(notice)..].to_vec();
                if let Some(baseline)=&baseline {assert_eq!(baseline,&final_requests);}else{baseline=Some(final_requests.clone());}
                let receipts:Vec<bson::Document>=f.state.db.collection::<bson::Document>(crate::models::channel_reply_delivery::COLLECTION_NAME).find(doc!{"inbound_message_id":&id}).await.unwrap().try_collect().await.unwrap();
                let receipt=receipts.iter().find(|r|r.get_array("parts").unwrap().iter().any(|p|p.as_document().unwrap().get_str("outbound_message_id").ok()==reply["message_id"].as_str())).unwrap();
                assert!(receipt.get_bool("complete").unwrap());
                assert_eq!(receipt.get_array("parts").unwrap().len(),final_requests.len());
                assert!(f.gateway.received_requests().await.unwrap().iter().all(|r|!r.url.path().ends_with("/replies")));
                f.state.db.drop().await.unwrap();
            }
        }
    }).await;
}

/// Exercise the public relay endpoint, including token dispatch and the adapter.
pub(super) async fn post_thread_answer(
    state: &AppState,
    row: &NyxbotChannel,
    source: &str,
    headers: &HeaderMap,
) -> Response {
    post_thread_body(
        state,
        row,
        source,
        headers,
        json!({"text":"Answer in the original thread","attachments":[],"metadata":null}),
        false,
    )
    .await
}
async fn post_thread_body(
    state: &AppState,
    row: &NyxbotChannel,
    source: &str,
    headers: &HeaderMap,
    reply: Value,
    ordinary_endpoint: bool,
) -> Response {
    use tower::ServiceExt;
    let adapter = thread_follow::TEST_ADAPTERS
        .lock()
        .unwrap()
        .get(&row.channel_bot_id)
        .cloned()
        .unwrap();
    crate::handlers::channel_relay::TEST_REPLY_ADAPTERS
        .lock()
        .unwrap()
        .insert(row.channel_bot_id.clone(), adapter);
    let app = Router::new()
        .route(
            "/api/v1/channel-relay/reply",
            post(crate::handlers::channel_relay::async_reply),
        )
        .route(
            "/api/v1/channel-relay/thread-reply",
            post(crate::handlers::channel_relay::async_thread_reply),
        )
        .with_state(state.clone());
    let mut request = axum::http::Request::builder()
        .method("POST")
        .uri(if ordinary_endpoint {
            "/api/v1/channel-relay/reply"
        } else {
            "/api/v1/channel-relay/thread-reply"
        })
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"message_id":source,"thread_reply":true,
        "reply":reply})
            .to_string(),
        ))
        .unwrap();
    request.headers_mut().extend(headers.clone());
    Box::pin(app.oneshot(request)).await.unwrap()
}

pub(super) fn thread_reply_headers(
    state: &AppState,
    row: &NyxbotChannel,
    source: &str,
) -> (HeaderMap, String) {
    let token = crate::crypto::jwt::generate_relay_reply_token(
        &state.jwt_keys,
        &state.config,
        &row.route_api_key_id,
        row.route_id.as_deref().unwrap(),
        source,
        "lark",
    )
    .unwrap();
    let claims =
        crate::crypto::jwt::validate_relay_reply_token(&state.jwt_keys, &state.config, &token)
            .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
    (headers, claims.jti)
}

async fn org_member_group_dm_group(linking_admin: bool) {
    use crate::services::org_channel_service as org;
    let mut f = Box::pin(Fixture::with_org(
        &format!("org_group_dm_group_{linking_admin}"),
        true,
    ))
    .await;
    org::management::update(
        &f.state.db,
        OWNER,
        &f.row,
        serde_json::from_value(json!({"enabled":false})).unwrap(),
        None,
    )
    .await
    .unwrap();
    f.row = org::management::load(&f.state.db, OWNER, &f.row.id, true)
        .await
        .unwrap();
    assert!(!f.row.org_specialist.as_ref().unwrap().guests.enabled);
    let actor = if linking_admin {
        OWNER.to_owned()
    } else {
        let actor = Uuid::new_v4().to_string();
        f.state
            .db
            .collection(USERS)
            .insert_one(test_user(&actor, UserType::Person))
            .await
            .unwrap();
        f.state
            .db
            .collection("org_memberships")
            .insert_one(crate::test_utils::test_membership(
                f.row.bot_owner_id.as_deref().unwrap(),
                &actor,
                crate::models::org_membership::OrgRole::Member,
                None,
            ))
            .await
            .unwrap();
        actor
    };
    let challenge = org::links::issue(&f.state.db, &actor, &f.row)
        .await
        .unwrap();
    assert!(
        org::links::receive(
            &f.state.db,
            &f.row,
            "human",
            challenge["code"].as_str().unwrap(),
            None
        )
        .await
        .unwrap()
    );
    org::links::confirm(
        &f.state.db,
        &actor,
        &f.row,
        challenge["id"].as_str().unwrap(),
    )
    .await
    .unwrap();
    let parent = chats::record_chat(
        &f.state,
        &f.row,
        &chats::group_partition("oc_chat", None),
        &chats::ChatFacts {
            kind: "group",
            chat_id: "oc_chat".into(),
            thread_id: None,
            owner: true,
            title: Some("QA group".into()),
        },
        None,
    )
    .await
    .unwrap();
    f.state.db.collection::<bson::Document>(THREADS).update_one(doc! {"_id":&parent.id},
        doc! {"$set":{"members":"everyone","reply_mode":"mention","owner_seen":true,"threads":"follow"}}).await.unwrap();
    enable_relay_response_recovery(&f.state).await;
    Mock::given(path("/channel-capabilities"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
        "relay_authoring":{"response_recovery_providers":["nyxbot"]}})))
        .mount(&f.gateway)
        .await;
    Mock::given(path("/events/cmaeg1.ev.sealed-reference/reply-target")).respond_with(ResponseTemplate::new(200).set_body_json(json!({
        "reply_target_ref":"cmaeg1.rt.recovery","expires_at":(Utc::now()+ChronoDuration::hours(23)).timestamp()}))).mount(&f.gateway).await;
    Mock::given(method("POST")).and(path("/open-apis/im/v1/messages/om_root/reply"))
        .and(body_partial_json(json!({"reply_in_thread":true})))
        .respond_with(|_: &wiremock::Request| ResponseTemplate::new(200).set_body_json(json!({"code":0,"data":{"message_id":format!("om_answer_{}",Uuid::new_v4().simple())}})))
        .expect(3).mount(&f.platform).await;
    Mock::given(method("POST"))
        .and(path("/events/cmaeg1.ev.sealed-reference/replies"))
        .and(body_partial_json(json!({"thread_reply":true})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(1)
        .mount(&f.gateway)
        .await;
    let mut private_conversation = None;
    let mut group_conversation = None;
    for phase in 0..3 {
        if phase == 1 {
            let partition = "conv_00000000000000000000000000002455";
            ensure_partition(&f.state, &f.key, partition).await;
            let id = Uuid::new_v4().to_string();
            let mut body = event("DM between group mentions", "human", &id);
            body["conversation"] = json!(partition);
            body["event_context"]["conversation_id"] = json!(partition);
            body["event_context"]["activity"]["conversation"] =
                json!({"id":"oc_private","kind":"private"});
            body["event_context"]["activity"]["source"] =
                json!({"type":"nyxid_relay","platform":"lark","route_id":f.row.route_id});
            body["metadata"] = json!({"cmaeg.channel":&sha256_hex("cmaeg1.ch.test")[..16],"cmaeg.event":id,
                "cmaeg.partition":"0123456789abcdef","cmaeg.actor":"human"});
            let response = Box::pin(respond(&f.state, &f.key, &body, &id)).await;
            assert!(response.headers().contains_key("x-cma-response-id"));
            assert!(body_text(response).await.contains("Here is your answer"));
            let event = f
                .state
                .db
                .collection::<NyxbotEvent>(EVENTS)
                .find_one(doc! {"event_id":id})
                .await
                .unwrap()
                .unwrap();
            private_conversation = event.conversation_id;
            assert_ne!(private_conversation, group_conversation);
            continue;
        }
        let (body, id) = f
            .input("Group mention", ThreadAddress::Mention, false, true)
            .await;
        let response = Box::pin(respond(&f.state, &f.key, &body, &id)).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!response.headers().contains_key("x-cma-response-id"));
        let text = body_text(response).await;
        assert!(
            text.contains("Here is your answer") && text.contains("\"thread_reply\":true"),
            "{text}"
        );
        let event = f
            .state
            .db
            .collection::<NyxbotEvent>(EVENTS)
            .find_one(doc! {"event_id":&id})
            .await
            .unwrap()
            .unwrap();
        assert!(event.turn_id.is_some());
        assert_eq!(event.conversation_id, event.resolved_conversation_id);
        let conversation = f
            .state
            .db
            .collection::<AssistantConversation>(CONVERSATIONS)
            .find_one(doc! {"_id":&event.conversation_id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(conversation.user_id, actor);
        assert!(!conversation.guest_turn);
        assert!(
            !conversation
                .channel
                .as_ref()
                .unwrap()
                .org_execution
                .as_ref()
                .unwrap()
                .guest
        );
        group_conversation = event.conversation_id.clone();
        assert_ne!(group_conversation, private_conversation);
        let child = f.children().await.remove(0);
        assert_ne!(child.conversation_id, event.conversation_id);
        assert_ne!(child.follow.context_status.as_deref(), Some("pending"));
        let listed = thread_controls::list(&f.state, OWNER, &f.row.id, None, &Default::default())
            .await
            .unwrap();
        if linking_admin {
            assert_eq!(listed["threads"][0]["conversation_id"], conversation.id);
        } else {
            assert!(
                listed["threads"][0]["conversation_id"].is_null(),
                "another member's lane is private"
            );
        }
        let chats = serde_json::to_value(
            chats::list_chats(&f.state, OWNER, Some(&f.row.id))
                .await
                .unwrap(),
        )
        .unwrap();
        assert!(
            chats
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["follow_readiness"] == "ready"
                    && c["follow_guidance"]
                        != "Thread follow is unavailable on this gateway version.")
        );
        let (headers, jti) = thread_reply_headers(&f.state, &f.row, &id);
        if phase == 0 {
            f.state
                .db
                .collection::<bson::Document>(EVENTS)
                .update_one(
                    doc! {"_id":&event.id},
                    doc! {"$set":{"resolved_thread_id":"wrong-child"}},
                )
                .await
                .unwrap();
            let refused = Box::pin(post_thread_answer(&f.state, &f.row, &id, &headers)).await;
            assert!(!refused.status().is_success());
            assert_eq!(
                f.state
                    .db
                    .collection::<bson::Document>("reply_token_uses")
                    .count_documents(doc! {"_id":&jti})
                    .await
                    .unwrap(),
                0
            );
            let bot = channel_bot_service::get_bot(&f.state.db, &f.row.channel_bot_id)
                .await
                .unwrap();
            assert_eq!(
                bot.diagnostics
                    .last_outbound_error
                    .as_ref()
                    .unwrap()
                    .thread_reason
                    .as_deref(),
                Some("thread_target_rejected")
            );
            let health = crate::services::channel_bot_health::recommend(
                &crate::services::channel_bot_health::HealthFacts::for_bot(&bot, Utc::now(), true),
            );
            assert_eq!(health.action, "reconnect");
            assert_eq!(f.state.db.collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
                .count_documents(doc! {"event_type":"nyxbot_thread_reply_failed","event_data.source_message_id":&id,"event_data.reason":"thread_target_rejected"}).await.unwrap(),1);
            f.state
                .db
                .collection::<bson::Document>(EVENTS)
                .update_one(
                    doc! {"_id":&event.id},
                    doc! {"$set":{"resolved_thread_id":&child.id}},
                )
                .await
                .unwrap();
        } else {
            // Old-admitter snapshot: the new reader must use committed admission without repairing the row.
            f.state
                .db
                .collection::<bson::Document>(EVENTS)
                .update_one(
                    doc! {"_id":&event.id},
                    doc! {"$set":{"resolved_conversation_id":&child.conversation_id}},
                )
                .await
                .unwrap();
            assert!(
                gateway_threads::send(
                    &f.state,
                    &f.row,
                    conversation.channel.as_ref().unwrap(),
                    "wrong-conversation",
                    "Delayed answer"
                )
                .await
                .is_err()
            );
            let bot = channel_bot_service::get_bot(&f.state.db, &f.row.channel_bot_id)
                .await
                .unwrap();
            assert_eq!(
                bot.diagnostics
                    .last_outbound_error
                    .unwrap()
                    .thread_reason
                    .as_deref(),
                Some("thread_target_rejected")
            );
            assert_eq!(f.state.db.collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
                .count_documents(doc! {"event_type":"nyxbot_thread_reply_failed","event_data.source_message_id":&id,"event_data.reason":"thread_target_rejected"}).await.unwrap(),1);
            gateway_threads::send(
                &f.state,
                &f.row,
                conversation.channel.as_ref().unwrap(),
                &conversation.id,
                "Delayed answer",
            )
            .await
            .unwrap();
        }
        if phase == 2 {
            let mut conversation = conversation.clone();
            settled_result_turn(&f.state, &mut conversation).await;
            // Main's supplemental path must also accept the committed lane on
            // pre-upgrade events, without consuming the final reply capability.
            Box::pin(deliver_to_for(
                &f.state,
                &conversation,
                conversation.channel.as_ref().unwrap(),
                "Supplemental result",
                None,
                supplemental::Purpose::TeamResult,
            ))
            .await;
            assert_eq!(
                f.state
                    .db
                    .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
                    .count_documents(doc! {
                        "event_type":"nyxbot_channel_supplemental_delivery",
                        "event_data.conversation_id":&conversation.id,
                        "event_data.channel_event_id":&event.id,
                        "event_data.outcome":"confirmed",
                        "event_data.egress":"local_relay",
                    })
                    .await
                    .unwrap(),
                1
            );
            let mut wrong_source = conversation.channel.as_ref().unwrap().clone();
            wrong_source.thread.as_mut().unwrap().source_message_id = Uuid::new_v4().to_string();
            Box::pin(deliver_to_for(
                &f.state,
                &conversation,
                &wrong_source,
                "Refused source",
                None,
                supplemental::Purpose::TeamResult,
            ))
            .await;
            assert_eq!(
                f.state
                    .db
                    .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
                    .count_documents(doc! {
                        "event_type":"nyxbot_channel_supplemental_delivery",
                        "event_data.conversation_id":&conversation.id,
                        "event_data.outcome":"skipped",
                        "event_data.reason":"authority_refused",
                    })
                    .await
                    .unwrap(),
                1
            );
            assert_eq!(
                f.state
                    .db
                    .collection::<bson::Document>("reply_token_uses")
                    .count_documents(doc! {"_id":&jti})
                    .await
                    .unwrap(),
                0
            );
        }
        let posted = Box::pin(post_thread_answer(&f.state, &f.row, &id, &headers)).await;
        assert_eq!(
            posted.status(),
            StatusCode::OK,
            "{}",
            body_text(posted).await
        );
        assert_eq!(
            f.state
                .db
                .collection::<bson::Document>("reply_token_uses")
                .count_documents(doc! {"_id":&jti})
                .await
                .unwrap(),
            1
        );
        let before_replay = reply_state(&f, &id).await;
        let bot = channel_bot_service::get_bot(&f.state.db, &f.row.channel_bot_id)
            .await
            .unwrap();
        assert!(bot.diagnostics.last_outbound_error.is_none());
        assert_eq!(
            crate::services::channel_bot_health::recommend(
                &crate::services::channel_bot_health::HealthFacts::for_bot(&bot, Utc::now(), true)
            )
            .action,
            "gateway"
        );
        let reused = Box::pin(post_thread_answer(&f.state, &f.row, &id, &headers)).await;
        assert_eq!(reused.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(reply_state(&f, &id).await, before_replay);
        let posts: Vec<_> = f
            .platform
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.url.path() == "/open-apis/im/v1/messages/om_root/reply")
            .collect();
        assert_eq!(posts.len(), if phase == 0 { 1 } else { 3 });
        assert!(
            posts
                .iter()
                .all(|r| r.body_json::<Value>().unwrap()["reply_in_thread"] == true)
        );
        let after = f
            .state
            .db
            .collection::<NyxbotEvent>(EVENTS)
            .find_one(doc! {"_id":&event.id})
            .await
            .unwrap()
            .unwrap();
        if phase == 2 {
            assert_eq!(
                after.resolved_conversation_id, child.conversation_id,
                "compatibility must not edit the old event"
            );
        }
    }
    assert_eq!(f.calls.lock().await.len(), 3);
    f.platform.verify().await;
    f.gateway.verify().await;
    crate::handlers::channel_relay::TEST_REPLY_ADAPTERS
        .lock()
        .unwrap()
        .remove(&f.row.channel_bot_id);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn qa_linking_org_admin_followed_group_then_dm_then_group_delivers_each_group_reply() {
    Box::pin(org_member_group_dm_group(true)).await;
}
#[tokio::test]
async fn qa_non_linking_org_member_followed_group_then_dm_then_group_delivers_each_group_reply() {
    Box::pin(org_member_group_dm_group(false)).await;
}

#[tokio::test]
async fn gateway_thread_reply_concurrent_token_dispatches_once_and_unknown_effect_keeps_token() {
    Box::pin(async {
        let f = Box::pin(Fixture::new("thread_token_dispatch")).await;
        Mock::given(method("POST")).and(path("/open-apis/im/v1/messages/om_root/reply"))
            // An unusable platform response has an unknown effect; no second POST is safe.
            .respond_with(ResponseTemplate::new(200).set_body_string("unconfirmed"))
            .expect(1).mount(&f.platform).await;
        let (body, id) = f.input("start", ThreadAddress::Mention, false, true).await;
        assert!(f.send(&body, &id).await.contains("Here is your answer"));
        let (headers, jti) = thread_reply_headers(&f.state, &f.row, &id);
        let (a,b) = tokio::join!(post_thread_answer(&f.state,&f.row,&id,&headers),post_thread_answer(&f.state,&f.row,&id,&headers));
        assert!(!a.status().is_success());assert!(!b.status().is_success());
        assert_eq!(f.state.db.collection::<bson::Document>("reply_token_uses").count_documents(doc! {"_id":jti}).await.unwrap(),1);
        let before_replay = reply_state(&f, &id).await;
        assert_eq!(post_thread_answer(&f.state,&f.row,&id,&headers).await.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(reply_state(&f, &id).await, before_replay);
        let receipts: Vec<bson::Document> = f.state.db.collection("channel_reply_deliveries")
            .find(doc!{"inbound_message_id":&id}).await.unwrap().try_collect().await.unwrap();
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].get_array("parts").unwrap()[0].as_document().unwrap().get_str("status"), Ok("uncertain"));
        let bot=channel_bot_service::get_bot(&f.state.db,&f.row.channel_bot_id).await.unwrap();
        assert_eq!(bot.diagnostics.last_outbound_error.unwrap().thread_reason.as_deref(),Some("thread_reply_failed"));
        assert_eq!(f.state.db.collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME)
            .count_documents(doc! {"event_type":"nyxbot_thread_reply_failed","event_data.source_message_id":&id}).await.unwrap(),1);
        f.platform.verify().await;
        crate::handlers::channel_relay::TEST_REPLY_ADAPTERS.lock().unwrap().remove(&f.row.channel_bot_id);
        f.state.db.drop().await.unwrap();
    }).await;
}

#[tokio::test]
async fn gateway_thread_reply_revoked_route_records_health_without_consuming_token() {
    Box::pin(async {
        let f = Box::pin(Fixture::new("thread_revoked_route")).await;
        let (body, id) = f.input("start", ThreadAddress::Mention, false, true).await;
        assert!(f.send(&body, &id).await.contains("Here is your answer"));
        f.state
            .db
            .collection::<bson::Document>("channel_conversations")
            .update_one(
                doc! {"_id":&f.row.route_id},
                doc! {"$set":{"is_active":false}},
            )
            .await
            .unwrap();
        let (headers, jti) = thread_reply_headers(&f.state, &f.row, &id);
        assert!(
            !post_thread_answer(&f.state, &f.row, &id, &headers)
                .await
                .status()
                .is_success()
        );
        assert_eq!(
            f.state
                .db
                .collection::<bson::Document>("reply_token_uses")
                .count_documents(doc! {"_id":jti})
                .await
                .unwrap(),
            0
        );
        let bot = channel_bot_service::get_bot(&f.state.db, &f.row.channel_bot_id)
            .await
            .unwrap();
        assert_eq!(
            bot.diagnostics
                .last_outbound_error
                .unwrap()
                .thread_reason
                .as_deref(),
            Some("thread_target_rejected")
        );
        assert!(
            f.platform
                .received_requests()
                .await
                .unwrap()
                .iter()
                .all(|r| !r.url.path().ends_with("/reply"))
        );
        crate::handlers::channel_relay::TEST_REPLY_ADAPTERS
            .lock()
            .unwrap()
            .remove(&f.row.channel_bot_id);
        f.state.db.drop().await.unwrap();
    })
    .await;
}

// Snapshot all delivery and owner-visible effects; a token replay may change none.
async fn reply_state(f: &Fixture, source: &str) -> bson::Document {
    let bot = f
        .state
        .db
        .collection::<bson::Document>(crate::models::channel_bot::COLLECTION_NAME)
        .find_one(doc! {"_id":&f.row.channel_bot_id})
        .await
        .unwrap()
        .unwrap();
    let receipts: Vec<bson::Document> = f
        .state
        .db
        .collection("channel_reply_deliveries")
        .find(doc! {"inbound_message_id":source})
        .sort(doc! {"_id":1})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    let audits: Vec<bson::Document> = f
        .state
        .db
        .collection(crate::models::audit_log::COLLECTION_NAME)
        .find(
            doc! {"event_type":"nyxbot_thread_reply_failed","event_data.source_message_id":source},
        )
        .sort(doc! {"_id":1})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    doc! {"diagnostics":bot.get("diagnostics").cloned().unwrap_or(bson::Bson::Null),"receipts":receipts,"audits":audits}
}

#[tokio::test]
async fn gateway_thread_prepared_reply_carries_verified_capability_through_dispatch() {
    Box::pin(async {
        let f = Box::pin(Fixture::new("thread_carried_capability")).await;
        Mock::given(method("POST"))
            .and(path("/open-apis/im/v1/messages/om_root/reply"))
            .and(body_partial_json(json!({"reply_in_thread":true})))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"code":0,"data":{"message_id":"om_sent"}})),
            )
            .expect(1)
            .mount(&f.platform)
            .await;
        let (body, id) = f.input("start", ThreadAddress::Mention, false, true).await;
        assert!(f.send(&body, &id).await.contains("Here is your answer"));
        let (headers, jti) = thread_reply_headers(&f.state, &f.row, &id);
        let request = serde_json::from_value(
            json!({"message_id":id,"thread_reply":true,"reply":{"text":"answer"}}),
        )
        .unwrap();
        let context = crate::handlers::channel_relay::resolve_reply_request_context(
            &f.state, &headers, None, &request,
        )
        .await
        .unwrap();
        assert_eq!(
            f.state
                .db
                .collection::<bson::Document>("reply_token_uses")
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
        let adapter = thread_follow::TEST_ADAPTERS
            .lock()
            .unwrap()
            .get(&f.row.channel_bot_id)
            .cloned()
            .unwrap();
        // Internal prepared delivery carries the verified capability even without
        // the HTTP Authorization header; it still crosses the unique-use barrier.
        let response = crate::handlers::channel_relay::deliver_prepared_reply(
            &f.state,
            &HeaderMap::new(),
            context,
            crate::services::channel_platform::OutboundReply {
                text: Some("answer".into()),
                metadata: None,
                attachments: vec![],
                reply_to_platform_message_id: None,
            },
            true,
            adapter.as_ref(),
        )
        .await
        .unwrap();
        assert_eq!(response.0.platform_message_id.as_deref(), Some("om_sent"));
        assert_eq!(
            f.state
                .db
                .collection::<bson::Document>("reply_token_uses")
                .count_documents(doc! {"_id":jti})
                .await
                .unwrap(),
            1
        );
        let before = reply_state(&f, &id).await;
        assert_eq!(
            post_thread_answer(&f.state, &f.row, &id, &headers)
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(reply_state(&f, &id).await, before);
        f.platform.verify().await;
        crate::handlers::channel_relay::TEST_REPLY_ADAPTERS
            .lock()
            .unwrap()
            .remove(&f.row.channel_bot_id);
        f.state.db.drop().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn gateway_thread_reply_concurrent_success_and_replay_leave_health_and_receipt_unchanged() {
    Box::pin(async {
        let f = Box::pin(Fixture::new("thread_token_success")).await;
        Mock::given(method("POST"))
            .and(path("/open-apis/im/v1/messages/om_root/reply"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(std::time::Duration::from_millis(150))
                    .set_body_json(json!({"code":0,"data":{"message_id":"om_sent"}})),
            )
            .expect(1)
            .mount(&f.platform)
            .await;
        let (body, id) = f.input("start", ThreadAddress::Mention, false, true).await;
        assert!(f.send(&body, &id).await.contains("Here is your answer"));
        let (headers, _) = thread_reply_headers(&f.state, &f.row, &id);
        let (a, b) = tokio::join!(
            post_thread_answer(&f.state, &f.row, &id, &headers),
            post_thread_answer(&f.state, &f.row, &id, &headers)
        );
        assert!(
            (a.status() == StatusCode::OK && b.status() == StatusCode::UNAUTHORIZED)
                || (b.status() == StatusCode::OK && a.status() == StatusCode::UNAUTHORIZED)
        );
        let before = reply_state(&f, &id).await;
        assert_eq!(before.get_array("receipts").unwrap().len(), 1);
        assert!(
            before.get_array("receipts").unwrap()[0]
                .as_document()
                .unwrap()
                .get_bool("complete")
                .unwrap()
        );
        assert!(before.get_array("audits").unwrap().is_empty());
        assert!(matches!(
            before
                .get_document("diagnostics")
                .unwrap()
                .get("last_outbound_error"),
            Some(bson::Bson::Null)
        ));
        assert_eq!(
            post_thread_answer(&f.state, &f.row, &id, &headers)
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(reply_state(&f, &id).await, before);
        f.platform.verify().await;
        crate::handlers::channel_relay::TEST_REPLY_ADAPTERS
            .lock()
            .unwrap()
            .remove(&f.row.channel_bot_id);
        f.state.db.drop().await.unwrap();
    })
    .await;
}

async fn delayed_source_identity(newer_message: bool) {
    let f = Box::pin(Fixture::new("delayed_source_identity")).await;
    Mock::given(method("POST"))
        .and(path("/events/cmaeg1.ev.sealed-reference/replies"))
        .and(body_partial_json(json!({"text":"delayed"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"ok":true})))
        .expect(1)
        .mount(&f.gateway)
        .await;
    let (body, id) = f.input("first", ThreadAddress::Mention, false, true).await;
    assert!(f.send(&body, &id).await.contains("Here is your answer"));
    let event = f
        .state
        .db
        .collection::<NyxbotEvent>(EVENTS)
        .find_one(doc! {"event_id":&id})
        .await
        .unwrap()
        .unwrap();
    let mut origin = event.delivery.unwrap().origin;
    let conversation = event.conversation_id.unwrap();
    if newer_message {
        let (body, next) = f.input("newer", ThreadAddress::Mention, false, true).await;
        assert!(f.send(&body, &next).await.contains("Here is your answer"));
        let next = f
            .state
            .db
            .collection::<NyxbotEvent>(EVENTS)
            .find_one(doc! {"event_id":next})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(next.conversation_id.as_deref(), Some(conversation.as_str()));
        assert_ne!(
            next.delivery
                .unwrap()
                .origin
                .thread
                .unwrap()
                .source_message_id,
            id
        );
    } else {
        // Seed the retained ingress at its pre-admission boundary, then use the
        // real queue admission and committed-source projection.
        f.state.db.collection::<bson::Document>(EVENTS).update_one(doc!{"_id":&event.id},
            doc!{"$set":{"status":"running","turn_id":bson::Bson::Null,"delivery.state":"waiting"}}).await.unwrap();
        let mut work = crate::services::assistant_team_service::bound_event(
            "message",
            "queued question".into(),
            None,
            None,
        );
        work.source_event_ids = vec![event.id.clone()];
        work.reply_to = vec![origin.clone()];
        assert!(
            crate::services::channel_turn_delivery::enqueue(
                &f.state.db,
                OWNER,
                &conversation,
                work,
                None,
                false
            )
            .await
            .unwrap()
        );
        let mut tx = f.state.db.client().start_session().await.unwrap();
        tx.start_transaction().await.unwrap();
        origin = crate::services::channel_turn_delivery::queued_origin_in_session(
            &f.state.db,
            OWNER,
            &conversation,
            &event.id,
            &mut tx,
        )
        .await
        .unwrap()
        .unwrap();
        tx.commit_transaction().await.unwrap();
        assert!(origin.thread.as_ref().unwrap().queued);
        origin.native_event_id = Some("queue-bookkeeping".into());
    }
    gateway_threads::send(&f.state, &f.row, &origin, &conversation, "delayed")
        .await
        .unwrap();
    // A completed gateway refusal keeps main's NotFound error and adds only
    // bounded diagnostic evidence. No retry or delivery-state mutation occurs.
    for status in [429, 503] {
        let text = format!("temporary {status}");
        Mock::given(method("POST"))
            .and(path("/events/cmaeg1.ev.sealed-reference/replies"))
            .and(body_partial_json(json!({"text":text})))
            .respond_with(
                ResponseTemplate::new(status).set_body_json(json!({"error":"unavailable"})),
            )
            .expect(1)
            .mount(&f.gateway)
            .await;
        let before = f
            .state
            .db
            .collection::<NyxbotEvent>(EVENTS)
            .find_one(doc! {"_id":&event.id})
            .await
            .unwrap()
            .unwrap();
        let error = gateway_threads::send(&f.state, &f.row, &origin, &conversation, &text)
            .await
            .unwrap_err();
        assert!(matches!(error, AppError::NotFound(_)));
        let after = f
            .state
            .db
            .collection::<NyxbotEvent>(EVENTS)
            .find_one(doc! {"_id":&event.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            bson::to_document(&before).unwrap(),
            bson::to_document(&after).unwrap()
        );
        let bot = channel_bot_service::get_bot(&f.state.db, &f.row.channel_bot_id)
            .await
            .unwrap();
        assert_eq!(
            bot.diagnostics
                .last_outbound_error
                .unwrap()
                .thread_reason
                .as_deref(),
            Some("thread_delayed_reply_failed")
        );
    }
    // Expiry has its own closed, non-actionable recommendation.
    f.state.db.collection::<bson::Document>(EVENTS).update_one(doc!{"_id":&event.id},
        doc!{"$set":{"created_at":bson::DateTime::from_chrono(Utc::now()-ChronoDuration::minutes(30))}}).await.unwrap();
    assert!(
        gateway_threads::send(&f.state, &f.row, &origin, &conversation, "expired")
            .await
            .is_err()
    );
    let bot = channel_bot_service::get_bot(&f.state.db, &f.row.channel_bot_id)
        .await
        .unwrap();
    assert_eq!(
        bot.diagnostics
            .last_outbound_error
            .as_ref()
            .unwrap()
            .thread_reason
            .as_deref(),
        Some("thread_reply_reference_expired")
    );
    assert_eq!(
        crate::services::channel_bot_health::recommend(
            &crate::services::channel_bot_health::HealthFacts::for_bot(&bot, Utc::now(), true)
        )
        .action,
        "none"
    );
    f.gateway.verify().await;
    f.state.db.drop().await.unwrap();
}
#[tokio::test]
async fn delayed_thread_update_accepts_queued_origin_without_retargeting() {
    Box::pin(delayed_source_identity(false)).await;
}
#[tokio::test]
async fn delayed_thread_update_keeps_original_source_after_newer_message() {
    Box::pin(delayed_source_identity(true)).await;
}

#[tokio::test]
async fn thread_health_records_closed_failures_once_excludes_transients_and_clears_on_success() {
    use crate::services::channel_thread_service::gateway::{
        ReplyError, ReplyFailure, record_failure,
    };
    Box::pin(async {
        let f = Box::pin(Fixture::new("thread_health_classes")).await;
        let (notices, mut received) = tokio::sync::mpsc::unbounded_channel();
        crate::services::channel_bot_health::TEST_NOTICES
            .lock()
            .unwrap()
            .insert(f.row.channel_bot_id.clone(), notices);
        let before = reply_state(&f, "source").await;
        for error in [
            AppError::Unauthorized("Reply token already used".into()),
            AppError::Forbidden("invalid caller".into()),
            AppError::Internal("database/transport unavailable".into()),
            AppError::DatabaseError(mongodb::error::Error::custom("unavailable")),
            AppError::RateLimited,
            AppError::BillingProviderUnavailable("temporary".into()),
            AppError::ChannelPlatformError("provider (HTTP 503)".into()),
            AppError::ChannelPlatformError("provider (HTTP 429)".into()),
        ] {
            let failure = ReplyError::from(error);
            assert!(matches!(
                failure.class,
                ReplyFailure::Authorization | ReplyFailure::Transient
            ));
            record_failure(
                &f.state.db,
                &f.row.channel_bot_id,
                OWNER,
                "source",
                failure.class,
                &failure.error,
            )
            .await;
        }

        assert_eq!(reply_state(&f, "source").await, before);
        record_failure(
            &f.state.db,
            &f.row.channel_bot_id,
            OWNER,
            "source",
            ReplyFailure::Target,
            &AppError::Conflict("thread_target_unavailable".into()),
        )
        .await;
        assert_eq!(
            reply_state(&f, "source")
                .await
                .get_array("audits")
                .unwrap()
                .len(),
            1
        );
        let bot = channel_bot_service::get_bot(&f.state.db, &f.row.channel_bot_id)
            .await
            .unwrap();
        assert_eq!(
            crate::services::channel_bot_health::recommend(
                &crate::services::channel_bot_health::HealthFacts::for_bot(&bot, Utc::now(), true)
            )
            .action,
            "reconnect"
        );
        channel_bot_service::record_outbound_outcome(&f.state.db, &f.row.channel_bot_id, None)
            .await;
        let bot = channel_bot_service::get_bot(&f.state.db, &f.row.channel_bot_id)
            .await
            .unwrap();
        assert!(bot.diagnostics.last_outbound_error.is_none());
        assert_eq!(
            crate::services::channel_bot_health::recommend(
                &crate::services::channel_bot_health::HealthFacts::for_bot(&bot, Utc::now(), true)
            )
            .action,
            "gateway"
        );
        assert!(
            received.try_recv().is_err(),
            "outbound diagnostics do not transition bot status or notify_failure"
        );
        crate::services::channel_bot_health::TEST_NOTICES
            .lock()
            .unwrap()
            .remove(&f.row.channel_bot_id);
        f.state.db.drop().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn org_thread_projection_excludes_guest_other_actor_destroyed_and_superseded_lanes() {
    Box::pin(async {
        let f = Box::pin(Fixture::with_org("org_projection_bounds", true)).await;
        let challenge =
            crate::services::org_channel_service::links::issue(&f.state.db, OWNER, &f.row)
                .await
                .unwrap();
        assert!(
            crate::services::org_channel_service::links::receive(
                &f.state.db,
                &f.row,
                "human",
                challenge["code"].as_str().unwrap(),
                None
            )
            .await
            .unwrap()
        );
        crate::services::org_channel_service::links::confirm(
            &f.state.db,
            OWNER,
            &f.row,
            challenge["id"].as_str().unwrap(),
        )
        .await
        .unwrap();

        let (body, id) = f
            .input("mention", ThreadAddress::Mention, false, true)
            .await;
        assert!(f.send(&body, &id).await.contains("Here is your answer"));
        let event = f
            .state
            .db
            .collection::<NyxbotEvent>(EVENTS)
            .find_one(doc! {"event_id":id})
            .await
            .unwrap()
            .unwrap();
        let conversation = event.conversation_id.unwrap();
        let children = f.children().await;
        let channels = std::slice::from_ref(&f.row);
        assert_eq!(
            follow::actor_conversations(&f.state.db, OWNER, &children, channels)
                .await
                .unwrap()
                .get(&children[0].id),
            Some(&conversation)
        );
        assert!(
            follow::actor_conversations(&f.state.db, "different-viewer", &children, channels)
                .await
                .unwrap()
                .is_empty()
        );
        // A member lane's contents must still satisfy the non-guest identity.
        f.state
            .db
            .collection::<bson::Document>(CONVERSATIONS)
            .update_one(
                doc! {"_id":&conversation},
                doc! {"$set":{"guest_turn":true}},
            )
            .await
            .unwrap();
        assert!(
            follow::actor_conversations(&f.state.db, OWNER, &children, channels)
                .await
                .unwrap()
                .is_empty()
        );
        f.state
            .db
            .collection::<bson::Document>(CONVERSATIONS)
            .update_one(
                doc! {"_id":&conversation},
                doc! {"$set":{"guest_turn":false}},
            )
            .await
            .unwrap();
        let mut changed_channel = f.row.clone();
        changed_channel.follow_binding_generation += 1;
        assert!(
            follow::actor_conversations(
                &f.state.db,
                OWNER,
                &children,
                std::slice::from_ref(&changed_channel)
            )
            .await
            .unwrap()
            .is_empty()
        );
        let mut newer = children.clone();
        newer[0].follow.binding_generation += 1;
        assert!(
            follow::actor_conversations(&f.state.db, OWNER, &newer, channels)
                .await
                .unwrap()
                .is_empty()
        );
        let agent = children[0].follow.bound_agent_id.as_ref().unwrap();
        f.state
            .db
            .collection::<bson::Document>(crate::models::assistant_agent::COLLECTION_NAME)
            .update_one(
                doc! {"_id":agent},
                doc! {"$set":{"destroyed_at":bson::DateTime::now()}},
            )
            .await
            .unwrap();
        assert!(
            follow::actor_conversations(&f.state.db, OWNER, &children, channels)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            follow::actor_conversations(&f.state.db, OWNER, &[], channels)
                .await
                .unwrap()
                .is_empty()
        );
        f.state.db.drop().await.unwrap();
    })
    .await;
}

#[tokio::test]
async fn body_thread_reply_lark_card_consumes_before_platform_dispatch() {
    Box::pin(async {
        let f = Box::pin(Fixture::new("thread_body_card")).await;
        let (body, id) = f.input("first", ThreadAddress::Mention, false, true).await;
        assert!(f.send(&body, &id).await.contains("Here is your answer"));
        let posted = Arc::new(tokio::sync::Notify::new());
        let observed = posted.clone();
        Mock::given(method("POST"))
            .and(path("/open-apis/im/v1/messages/om_root/reply"))
            .and(body_partial_json(
                json!({"reply_in_thread":true,"msg_type":"interactive"}),
            ))
            .respond_with(move |_: &wiremock::Request| {
                observed.notify_one();
                ResponseTemplate::new(200).set_delay(std::time::Duration::from_millis(100))
                    .set_body_json(json!({"code":0,"data":{"message_id":"om_card"}}))
            })
            .expect(1)
            .mount(&f.platform)
            .await;
        let (headers, jti) = thread_reply_headers(&f.state, &f.row, &id);
        let card = json!({"text":null,"attachments":[],"metadata":{"card":{"elements":[]}}});
        let mut request = Box::pin(post_thread_body(&f.state, &f.row, &id, &headers, card.clone(), true));
        tokio::select! {
            response = &mut request => panic!("request ended before adapter POST: {}",response.status()),
            _ = posted.notified() => {}
        }
        assert_eq!(f.state.db.collection::<bson::Document>("reply_token_uses").count_documents(doc!{"_id":&jti}).await.unwrap(),1);
        let response = request.await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "{}",
            body_text(response).await
        );
        assert_eq!(
            f.state
                .db
                .collection::<bson::Document>("reply_token_uses")
                .count_documents(doc! {"_id":jti})
                .await
                .unwrap(),
            1
        );
        let before = reply_state(&f, &id).await;
        assert_eq!(
            post_thread_body(&f.state, &f.row, &id, &headers, card, true)
                .await
                .status(),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(reply_state(&f, &id).await, before);
        f.platform.verify().await;
        crate::handlers::channel_relay::TEST_REPLY_ADAPTERS
            .lock()
            .unwrap()
            .remove(&f.row.channel_bot_id);
        f.state.db.drop().await.unwrap();
    })
    .await;
}

async fn inbound_lookup_preserves_legacy_fallback(org: bool) {
    for (status, timeout, usable_body) in [
        (403, false, false),
        (500, false, false),
        (200, true, false),
        (403, false, true),
        (200, false, true),
    ] {
        let f = Box::pin(Fixture::with_org(
            &format!("inbound_lookup_{org}_{status}_{timeout}_{usable_body}"),
            org,
        ))
        .await;
        if org {
            use crate::services::org_channel_service::links;
            let challenge = links::issue(&f.state.db, OWNER, &f.row).await.unwrap();
            assert!(
                links::receive(
                    &f.state.db,
                    &f.row,
                    "human",
                    challenge["code"].as_str().unwrap(),
                    None
                )
                .await
                .unwrap()
            );
            links::confirm(
                &f.state.db,
                OWNER,
                &f.row,
                challenge["id"].as_str().unwrap(),
            )
            .await
            .unwrap();
        }
        let (mut body, id) = f
            .input(
                "thread lookup fallback",
                ThreadAddress::Mention,
                false,
                true,
            )
            .await;
        body["event_context"]["activity"]["thread"]
            .as_object_mut()
            .unwrap()
            .remove("root_id");
        let native = body["event_context"]["activity"]["thread"]["message_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let response_body = if usable_body {
            json!({"code":0,"data":{"items":[{"message_id":native,"chat_id":"oc_chat","root_id":"om_root","thread_id":"omt_thread"}]}})
        } else {
            json!({"code":999,"msg":"message history unavailable"})
        };
        let mut response = ResponseTemplate::new(status).set_body_json(response_body);
        if timeout {
            response = response.set_delay(Duration::from_secs(10));
        }
        Mock::given(method("GET"))
            .and(path(format!("/open-apis/im/v1/messages/{native}")))
            .respond_with(response)
            .mount(&f.platform)
            .await;
        let answer = f.send(&body, &id).await;
        assert!(answer.contains("Here is your answer"), "{answer}");
        // Main's bounded_response rejects non-success status before JSON is
        // parsed, even if the body would otherwise identify a valid thread.
        let resolved = status == 200 && usable_body && !timeout;
        assert_eq!(answer.contains("\"thread_reply\":true"), resolved);
        assert_eq!(f.children().await.len(), usize::from(resolved));
        assert_eq!(f.calls.lock().await.len(), 1);
        assert!(
            f.platform
                .received_requests()
                .await
                .unwrap()
                .iter()
                .any(|r| r.url.path().ends_with(&native))
        );
        if !resolved {
            // The same inconclusive lookup on the reply-only path preserves the
            // capability and cannot invent a closed authority rejection.
            let before = reply_state(&f, &id).await;
            let (headers, jti) = thread_reply_headers(&f.state, &f.row, &id);
            let response = post_thread_answer(&f.state, &f.row, &id, &headers).await;
            assert_eq!(response.status(), StatusCode::CONFLICT);
            assert_eq!(reply_state(&f, &id).await, before);
            assert_eq!(
                f.state
                    .db
                    .collection::<bson::Document>("reply_token_uses")
                    .count_documents(doc! {"_id":jti})
                    .await
                    .unwrap(),
                0
            );
        }
        crate::handlers::channel_relay::TEST_REPLY_ADAPTERS
            .lock()
            .unwrap()
            .remove(&f.row.channel_bot_id);
        f.state.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn personal_inbound_thread_lookup_refusal_timeout_and_http_body_keep_main_fallback() {
    Box::pin(inbound_lookup_preserves_legacy_fallback(false)).await;
}

#[tokio::test]
async fn org_inbound_thread_lookup_refusal_timeout_and_http_body_keep_main_fallback() {
    Box::pin(inbound_lookup_preserves_legacy_fallback(true)).await;
}

#[tokio::test]
async fn thread_send_platform_429_and_500_preserve_outbound_reason_and_add_one_thread_audit() {
    Box::pin(async {
        for (status, reason) in [(429, "rate_limited"), (500, "provider_unavailable")] {
            let f = Box::pin(Fixture::new(&format!("thread_send_status_{status}"))).await;
            Mock::given(method("POST")).and(path("/open-apis/im/v1/images"))
                .respond_with(ResponseTemplate::new(status).set_body_json(json!({"message":format!("refused (HTTP {status})")})))
                .expect(1).mount(&f.platform).await;
            let (body, id) = f.input("answer with image", ThreadAddress::Mention, false, true).await;
            assert!(f.send(&body, &id).await.contains("Here is your answer"));
            let (headers, jti) = thread_reply_headers(&f.state, &f.row, &id);
            let reply = json!({"text":null,"metadata":null,"attachments":[{"kind":"image","source":{"type":"base64","data":"aW1hZ2U="}}]});
            assert!(!post_thread_body(&f.state, &f.row, &id, &headers, reply, false).await.status().is_success());
            let bot = channel_bot_service::get_bot(&f.state.db, &f.row.channel_bot_id).await.unwrap();
            let error = bot.diagnostics.last_outbound_error.unwrap();
            assert_eq!(error.reason.as_deref(), Some(reason));
            assert_eq!(error.thread_reason.as_deref(), Some("thread_reply_failed"));
            let before = reply_state(&f, &id).await;
            assert_eq!(before.get_array("audits").unwrap().len(), 1);
            assert_eq!(before.get_array("receipts").unwrap().len(), 1);
            assert_eq!(post_thread_answer(&f.state, &f.row, &id, &headers).await.status(), StatusCode::UNAUTHORIZED);
            assert_eq!(reply_state(&f, &id).await, before);
            assert_eq!(f.state.db.collection::<bson::Document>("reply_token_uses").count_documents(doc!{"_id":jti}).await.unwrap(), 1);
            f.platform.verify().await;
            crate::handlers::channel_relay::TEST_REPLY_ADAPTERS.lock().unwrap().remove(&f.row.channel_bot_id);
            f.state.db.drop().await.unwrap();
        }
    }).await;
}

#[tokio::test]
async fn malformed_thread_reply_preserves_main_errors_token_and_health() {
    Box::pin(async {
        let f = Box::pin(Fixture::new("thread_component_errors")).await;
        let (body, id) = f.input("start", ThreadAddress::Mention, false, true).await;
        assert!(f.send(&body, &id).await.contains("Here is your answer"));
        let (headers, jti) = thread_reply_headers(&f.state, &f.row, &id);
        let before = reply_state(&f, &id).await;
        let full_text = "x"
            .repeat(crate::services::channel_text::TextLimit::for_platform("lark").budget() * 64);
        for (text, attachments, code) in [
            (String::new(), json!([]), 1008),
            (
                full_text.clone(),
                json!([{
                    "kind":"image", "source":{"type":"base64","data":"aW1hZ2U="}
                }]),
                10011,
            ),
            (
                full_text,
                json!([{
                    "kind":"image", "source":{"type":"base64","data":"aW1hZ2U="},
                    "caption":"one more text part"
                }]),
                10011,
            ),
        ] {
            let response = post_thread_body(
                &f.state,
                &f.row,
                &id,
                &headers,
                json!({"text":text,"attachments":attachments,"metadata":null}),
                false,
            )
            .await;
            assert_eq!(response.status(), StatusCode::BAD_REQUEST);
            let error: Value = serde_json::from_str(&body_text(response).await).unwrap();
            assert_eq!(error["error_code"], code);
            if code == 10011 {
                assert_eq!(error["error"], "channel_conversation_not_reachable");
            }
            assert_eq!(reply_state(&f, &id).await, before);
            assert_eq!(
                f.state
                    .db
                    .collection::<bson::Document>("reply_token_uses")
                    .count_documents(doc! {"_id":&jti})
                    .await
                    .unwrap(),
                0
            );
        }
        assert!(
            !f.platform
                .received_requests()
                .await
                .unwrap()
                .iter()
                .any(|request| {
                    request.url.path().ends_with("/reply")
                        || request.url.path().ends_with("/images")
                })
        );
        crate::handlers::channel_relay::TEST_REPLY_ADAPTERS
            .lock()
            .unwrap()
            .remove(&f.row.channel_bot_id);
        f.state.db.drop().await.unwrap();
    })
    .await;
}

async fn followed_result_row(
    f: &Fixture,
    child: &NyxbotThread,
) -> crate::models::assistant_conversation::AssistantConversation {
    let mut row = engine::get(
        &f.state.db,
        OWNER,
        child.conversation_id.as_deref().unwrap(),
    )
    .await
    .unwrap();
    settled_result_turn(&f.state, &mut row).await;
    row
}

pub(super) async fn settled_result_turn(
    state: &AppState,
    row: &mut crate::models::assistant_conversation::AssistantConversation,
) {
    let saved = state
        .db
        .collection::<bson::Document>(crate::models::assistant_message::COLLECTION_NAME)
        .find_one(doc! {"conversation_id":&row.id,"user_id":&row.user_id,"role":"assistant"})
        .sort(doc! {"seq":-1})
        .await
        .unwrap()
        .unwrap();
    row.active_turn=Some(bson::from_document(doc! {"turn_id":saved.get_str("turn_id").unwrap(),"origin":"event","started_at":bson::DateTime::now(),"stop_requested":false}).unwrap());
}

#[tokio::test]
async fn supplemental_result_window_followed_original_event_and_retention() {
    Box::pin(async {
        for case in ["late","expired","event_gone","inbound_gone","context_absent","context_bad"] {
            let f=Box::pin(Fixture::new("result_window_followed")).await;
            let (body,id)=Box::pin(f.input("start",ThreadAddress::Mention,false,true)).await;
            f.state.db.collection::<bson::Document>(MESSAGES).update_one(doc! {"_id":&id},doc! {"$set":{"thread_context":bson::to_bson(&body["event_context"]["activity"]["thread"]).unwrap()}}).await.unwrap();
            assert!(Box::pin(f.send(&body,&id)).await.contains("Here is your answer"));
            let child=f.children().await.remove(0);
            let row=followed_result_row(&f,&child).await;
            let filter=doc! {"channel_id":&f.row.id,"event_id":&id};
            let mut fields=doc! {"created_at":bson::DateTime::from_chrono(Utc::now()-if case=="expired" {ChronoDuration::hours(24)}else{ChronoDuration::minutes(30)})};
            if case=="context_absent" { fields.insert("event_context_ciphertext",bson::Bson::Null); }
            if case=="context_bad" { fields.insert("event_context_ciphertext",bson::Binary{subtype:bson::spec::BinarySubtype::Generic,bytes:vec![1,2,3]}); }
            f.state.db.collection::<bson::Document>(EVENTS).update_one(filter.clone(),doc! {"$set":fields}).await.unwrap();
            if case=="event_gone" { f.state.db.collection::<bson::Document>(EVENTS).delete_one(filter).await.unwrap(); }
            if case=="inbound_gone" { f.state.db.collection::<bson::Document>(MESSAGES).delete_one(doc! {"_id":&id}).await.unwrap(); }
            Mock::given(path("/open-apis/im/v1/messages/om_root/reply")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"code":0,"data":{"message_id":"late-result"}}))).mount(&f.platform).await;
            deliver_to_for(&f.state,&row,row.channel.as_ref().unwrap(),"late result",None,supplemental::Purpose::TeamResult).await;
            let sends=f.platform.received_requests().await.unwrap().into_iter().filter(|r|r.url.path().ends_with("/om_root/reply")).count();
            let eligible=matches!(case,"late"|"context_absent"|"context_bad");
            assert_eq!(sends,usize::from(eligible),"{case}");
            let audit=f.state.db.collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME).find_one(doc! {"event_type":"nyxbot_channel_supplemental_delivery"}).await.unwrap().unwrap();
            let data=audit.get_document("event_data").unwrap();
            if case=="expired" { assert_eq!(data.get_str("reason"),Ok("anchor_expired")); }
            if eligible {
                deliver_to_for(&f.state,&row,row.channel.as_ref().unwrap(),"late result",None,supplemental::Purpose::TeamResult).await;
                assert_eq!(f.platform.received_requests().await.unwrap().iter().filter(|r|r.url.path().ends_with("/om_root/reply")).count(),1);
            }
            assert!(f.gateway.received_requests().await.unwrap().iter().all(|r|!r.url.path().ends_with("/replies")));
            f.state.db.drop().await.unwrap();
        }
    }).await;
}

#[path = "nyxbot_response_read_tests.rs"]
mod response_read_tests;
