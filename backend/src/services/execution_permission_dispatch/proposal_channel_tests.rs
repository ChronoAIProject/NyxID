use super::*;
use crate::models::{
    assistant_conversation::{ChannelOrigin, ChannelTurnContext},
    execution_permission_channel::{COLLECTION_NAME as DELIVERIES, Delivery},
    nyxbot_channel::{ChannelTurnDelivery, NyxbotEvent},
};
use crate::services::{
    channel_bot_record, channel_credential_continuity, credential_record_service,
    execution_permission_channel as channel, nyxbot_channel_key as channel_key,
    nyxbot_event_record as event_record,
    security_readiness_service::refresh_test_replica_heartbeat,
};
use serde_json::Value;

#[path = "proposal_owner_continuation_tests.rs"]
mod owner_continuation_tests;

pub(super) async fn channel_turn(
    name: &str,
    native: bool,
) -> (Fixture, AssistantConversation, String) {
    channel_turn_transport(name, if native { "native" } else { "gateway" }).await
}
async fn channel_turn_transport(
    name: &str,
    transport: &str,
) -> (Fixture, AssistantConversation, String) {
    channel_turn_transport_with_expiry(name, transport, None).await
}

async fn channel_turn_transport_with_expiry(
    name: &str,
    transport: &str,
    lifetime: Option<chrono::Duration>,
) -> (Fixture, AssistantConversation, String) {
    let whatsapp = transport == "native-whatsapp";
    let native = transport == "native" || whatsapp;
    let platform = if whatsapp {
        "whatsapp"
    } else if native {
        "discord"
    } else {
        "telegram"
    };
    let sealed = transport == "sealed";
    let transport = if native || sealed {
        "gateway"
    } else {
        transport
    };
    let (mut f, previous) = assistant_for_cohort(name, true).await;
    channel::deliveries::ensure_indexes(&f.state.db)
        .await
        .unwrap();
    finish(&f, &previous, "Prior web turn").await;
    let id = Uuid::new_v4().to_string();
    let bot = Uuid::new_v4().to_string();
    let route = Uuid::new_v4().to_string();
    let thread = Uuid::new_v4().to_string();
    let event = Uuid::new_v4().to_string();
    let partition = if transport == "direct" {
        crate::handlers::nyxbot::chats::direct_partition("200", "7", Some("77"))
    } else {
        "original-chat".into()
    };
    let now = bson::DateTime::now();
    let db = &f.state.db;
    let keys = &f.state.encryption_keys;
    let mut token_versions = Default::default();
    let token = if native {
        vec![1]
    } else {
        let field = channel_credential_continuity::TOKEN;
        credential_record_service::mark_version(&mut token_versions, keys, field);
        channel_bot_record::encrypt(keys, &bot, &f.owner, field, "test-token")
            .await
            .unwrap()
    };
    db.collection::<Document>("channel_bots").insert_one(doc!{"_id":&bot,"user_id":&f.owner,"platform":platform,"platform_bot_id":if whatsapp {"333"} else {"100"},"label":"Owner bot","platform_bot_username":"owner_bot","webhook_registered":true,"webhook_secret_hash":"hash","secret_context_versions":bson::to_bson(&token_versions).unwrap(),"bot_token_encrypted":bson::Binary{subtype:bson::spec::BinarySubtype::Generic,bytes:token},"is_active":true,"status":"active","created_at":now,"updated_at":now}).await.unwrap();
    db.collection::<Document>("channel_conversations").insert_one(doc!{"_id":&route,"user_id":&f.owner,"channel_bot_id":&bot,"platform":platform,"platform_conversation_id":if whatsapp {"7"} else {"200"},"platform_conversation_type":"private","agent_api_key_id":&f.key,"is_active":true,"created_at":now,"updated_at":now}).await.unwrap();
    let mut c = doc! {"_id":&id,"user_id":&f.owner,"channel_bot_id":&bot,"platform":platform,"bot_label":"Owner bot","status":"active","transport":transport,"route_api_key_id":&f.key,"route_id":&route,"owner_sender_ids":["7"],"agent_id":&previous.agent_id,"created_at":now,"updated_at":now};
    c.insert("agent_api_key_id", &f.key);
    let agent_key = channel_key::seal(keys, &id, &f.owner, &f.key, &f.raw)
        .await
        .unwrap();
    let mut versions = Default::default();
    credential_record_service::mark_version(&mut versions, keys, channel_key::FIELD);
    c.insert("secret_context_versions", bson::to_bson(&versions).unwrap());
    c.insert(
        channel_key::FIELD,
        bson::Binary {
            subtype: bson::spec::BinarySubtype::Generic,
            bytes: agent_key,
        },
    );
    c.insert("binding_id", "bound");
    if native {
        c.insert(
            "gateway_source",
            if whatsapp {
                doc! {"type":"whatsapp","app_id":"111","waba_id":"222","phone_number_id":"333"}
            } else {
                doc! {"type":"discord","bot_id":"100"}
            },
        );
        c.insert("gateway_native_phase", "ready");
        c.insert("gateway_channel_id", "native-channel");
        c.insert("gateway_bot_id", if whatsapp { "333" } else { "100" });
    }
    db.collection::<Document>("nyxbot_channels")
        .insert_one(c)
        .await
        .unwrap();
    db.collection::<Document>("nyxbot_threads").insert_one(doc!{"_id":&thread,"user_id":&f.owner,"channel_id":&id,"partition":&partition,"conversation_id":&previous.id,"kind":"private","owner_chat":true,"created_at":now,"updated_at":now}).await.unwrap();
    let origin = ChannelOrigin {
        org_execution: None,
        native_event_id: native.then(|| event.clone()),
        thread: None,
        nyxbot_channel_id: id.clone(),
        partition: partition.clone(),
        platform: platform.into(),
    };
    let delivery = ChannelTurnDelivery {
        restart_owner_verified: false,
        notice_language: None,
        execution_source_bound: false,
        execution_owner_verified: true,
        sender_kind: Some(crate::models::channel_thread::ThreadSenderKind::Human),
        version: 1,
        state: if native { "replay" } else { "streamed" }.into(),
        origin: origin.clone(),
        sender_id: "7".into(),
        guest: false,
        addressed: true,
        transport: transport.into(),
        source_route_id: Some(route.clone()),
        source_route_api_key_id: Some(f.key.clone()),
        stream_deadline: Utc::now() + chrono::Duration::seconds(570),
        checked_at: Utc::now(),
        claim_id: None,
        target_context_version: None,
        target_ciphertext: None,
        target_expires_at: None,
    };
    db.collection::<Document>("nyxbot_events").insert_one(doc!{"_id":&event,"channel_id":&id,"user_id":&f.owner,"partition":&partition,"event_id":"original-provider-event","delivery":bson::to_bson(&delivery).unwrap(),"status":"running","created_at":now,"expires_at":bson::DateTime::from_chrono(Utc::now()+lifetime.unwrap_or(chrono::Duration::hours(24)))}).await.unwrap();

    if sealed {
        let target = event_record::seal(
            keys,
            &event,
            &f.owner,
            &[event_record::TARGET, &id],
            b"original-target",
        )
        .await
        .unwrap();
        let update = event_record::set_material(
            doc! {
                "created_at":bson::DateTime::from_chrono(Utc::now()-chrono::Duration::hours(1)),
                "delivery.target_ciphertext":bson::Binary{subtype:bson::spec::BinarySubtype::Generic,bytes:target},
                "delivery.target_expires_at":bson::DateTime::from_chrono(Utc::now()+chrono::Duration::hours(22))
            },
            "delivery.target_context_version",
            event_record::version(keys),
        );
        db.collection::<Document>("nyxbot_events")
            .update_one(doc! {"_id":&event}, update)
            .await
            .unwrap();
    }
    let context = if whatsapp {
        // Exercise multipart receipt recovery with explicitly seeded retained
        // owner evidence. This fixture does not exercise WhatsApp admission.
        json!({"schema_version":1,"channel_id":"native-channel","event_ref":"original-native-ref",
            "activity":{"schema_version":1,"event_id":"wamid.original",
                "source":{"type":"whatsapp","app_id":"111","waba_id":"222","phone_number_id":"333"},
                "actor":{"kind":"unknown","id":"7"},"conversation":{"kind":"private","id":"7"},
                "kind":{"type":"message","text":"Update sheet","attachments":[]}}})
    } else if native {
        json!({"schema_version":1,"channel_id":"native-channel","event_ref":"original-native-ref","activity":{"schema_version":1,"event_id":"discord:100:500","source":{"type":"discord","bot_id":"100"},"actor":{"kind":"human","id":"7"},"conversation":{"kind":"private","id":"200","thread_id":null},"kind":{"type":"message","text":"Update sheet","mentions_bot":false,"attachments":[]}}})
    } else {
        json!({"event_ref":"original-relay-ref"})
    };
    let cipher = event_record::seal(
        keys,
        &event,
        &f.owner,
        &[event_record::CONTEXT, &id],
        &serde_json::to_vec(&context).unwrap(),
    )
    .await
    .unwrap();
    let update = event_record::set_material(
        doc! {event_record::CONTEXT:bson::Binary{subtype:bson::spec::BinarySubtype::Generic,bytes:cipher}},
        "event_context_version",
        event_record::version(keys),
    );
    db.collection::<Document>("nyxbot_events")
        .update_one(doc! {"_id":&event}, update)
        .await
        .unwrap();
    if native {
        native_response(&f, &id, &event, "original-response", &previous.id).await;
    }
    if !native {
        db.collection::<Document>("channel_messages").insert_one(doc!{"_id":"original-provider-event","conversation_id":&route,"channel_bot_id":&bot,"user_id":&f.owner,"direction":"inbound","platform":"telegram","platform_conversation_id":"200","platform_message_id":"500","sender_platform_id":"7","agent_api_key_id":&f.key,"content_type":"text","thread_id":"77","created_at":now}).await.unwrap();
    }
    if !native {
        db.collection::<Document>("nyxbot_events")
            .update_one(
                doc! {"_id":&event},
                doc! {"$set":{"relay_message_id":"original-provider-event"}},
            )
            .await
            .unwrap();
        db.collection::<Document>("nyxbot_threads")
            .update_one(
                doc! {"_id":&thread},
                doc! {"$set":{"platform_chat_id":"200","platform_thread_id":"77"}},
            )
            .await
            .unwrap();
    }
    let request = engine::TurnRequest {
        conversation_id: Some(previous.id.clone()),
        text: "Update this sheet".into(),
        acknowledgement_id: None,
        retry_of: None,
        attachment_ids: vec![],
        agent_id: None,
        model: None,
        access_mode: None,
    };
    let mut start: engine::TurnStart = (&request).into();
    start.origin = TurnOrigin::Channel;
    start.execution_enrollment = true;
    start.channel_event_id = Some(event.clone());
    start.reply_channel = Some(origin);
    refresh_test_replica_heartbeat(db).await;
    let row = engine::begin_turn(db, &f.owner, start, &f.state.encryption_keys)
        .await
        .unwrap();
    f.key = row.credential_api_key_id.clone();
    assert!(
        row.active_turn
            .as_ref()
            .unwrap()
            .execution_task
            .as_ref()
            .unwrap()
            .channel_source
            .is_some()
    );
    (f, row, event)
}

async fn channel_proposal(f: &Fixture) -> ApprovalRequest {
    f.state
        .db
        .collection::<ApprovalRequest>("approval_requests")
        .find_one(doc! {"execution_proposal.version":4})
        .await
        .unwrap()
        .unwrap()
}
async fn approve(f: &Fixture, request: &ApprovalRequest, choice: &str) {
    refresh_test_replica_heartbeat(&f.state.db).await;
    let response = crate::handlers::approvals::decide_execution_request(
        axum::extract::State(f.state.clone()),
        test_utils::test_auth_user(&f.owner),
        axum::extract::Path(request.id.clone()),
        axum::Json(decision(request, choice)),
    )
    .await
    .unwrap();
    assert_eq!(response.0.id, request.id);
    assert_eq!(response.0.status, "approved");
}
async fn delivery(f: &Fixture) -> Delivery {
    f.state
        .db
        .collection::<Delivery>(DELIVERIES)
        .find_one(doc! {})
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn migration_channel_review_resume_and_result_occurrence_keep_original_source() {
    let (f, row, event) = channel_turn("migration_channel_review", false).await;
    let original = f
        .state
        .db
        .collection::<NyxbotEvent>("nyxbot_events")
        .find_one(doc! {"_id":&event})
        .await
        .unwrap()
        .unwrap();
    let original_delivery = bson::to_bson(&original.delivery).unwrap();
    let (status, body) = write_call(&f).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap()["error_code"],
        7000,
        "{body}"
    );
    let request = channel_proposal(&f).await;
    let p = proposals::proposal(&request).unwrap();
    assert!(matches!(
        p.contract.context.audience,
        Audience::Channel { revision: 1, .. }
    ));
    assert_eq!(
        p.choices.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
        ["operation", "task", "window", "persistent"]
    );
    assert!(p.review.audience.contains("everyone"));
    assert!(f.server.received_requests().await.unwrap().is_empty());
    assert_eq!(count(&f, "assistant_acknowledgements").await, 0);
    assert!(
        crate::services::assistant_platform_reply_decision::decide_owner_reply(
            &f.state.db,
            &f.owner,
            &row.id,
            "yes",
            None,
        )
        .await
        .unwrap()
        .is_none()
    );
    assert_eq!(channel_proposal(&f).await.status, "pending");
    approve(&f, &request, "operation").await;
    finish(&f, &row, "Review in NyxID").await;
    assert_eq!(
        count(&f, DELIVERIES).await,
        0,
        "initial response retains original delivery"
    );
    let resumed = event_turn(&f, &row).await;
    let text = resume(&f, &resumed).await;
    assert!(text.contains("HTTP 200"), "{text}");
    assert_eq!(resume(&f, &resumed).await, text);
    assert_eq!(f.server.received_requests().await.unwrap().len(), 1);
    finish(&f, &resumed, &text).await;
    let d = delivery(&f).await;
    assert_eq!(d.task.channel_source.as_ref().unwrap().event_id, event);
    let (a, b) = tokio::join!(
        channel::deliveries::lease(&f.state.db, &d.id),
        channel::deliveries::lease(&f.state.db, &d.id)
    );
    let claimed = a.unwrap().or(b.unwrap()).unwrap();
    assert!(
        channel::deliveries::claim(&f.state.db, &claimed)
            .await
            .unwrap()
    );
    assert!(
        !channel::deliveries::claim(&f.state.db, &claimed)
            .await
            .unwrap()
    );
    channel::deliveries::finish(&f.state.db, &claimed, "unknown")
        .await
        .unwrap();
    assert!(
        channel::deliveries::lease(&f.state.db, &d.id)
            .await
            .unwrap()
            .is_none()
    );
    // A replayed settlement must reuse the same UUID occurrence and preserve
    // its irreversible terminal state, even though enqueue generates a new ID.
    let message = f
        .state
        .db
        .collection::<crate::models::assistant_message::AssistantMessage>("assistant_messages")
        .find_one(doc! {"_id":&d.message_id})
        .await
        .unwrap()
        .unwrap();
    let mut session = f.state.db.client().start_session().await.unwrap();
    channel::deliveries::enqueue(
        &f.state.db,
        &mut session,
        &resumed,
        resumed.active_turn.as_ref().unwrap(),
        &message,
    )
    .await
    .unwrap();
    assert_eq!(count(&f, DELIVERIES).await, 1);
    let replay = delivery(&f).await;
    assert_eq!(replay.id, d.id);
    assert_eq!(replay.state, "unknown");
    let final_event = f
        .state
        .db
        .collection::<NyxbotEvent>("nyxbot_events")
        .find_one(doc! {"_id":&event})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        bson::to_bson(&final_event.delivery).unwrap(),
        original_delivery
    );
    f.cleanup().await;
}

#[tokio::test]
async fn migration_channel_source_drift_refuses_decision_and_leaves_effect_unsent() {
    for (collection, filter, update) in [
        (
            "nyxbot_channels",
            doc! {},
            doc! {"$set":{"owner_sender_ids":[]}},
        ),
        (
            "nyxbot_channels",
            doc! {},
            doc! {"$inc":{"execution_policy_revision":1_i64}},
        ),
        (
            "nyxbot_threads",
            doc! {},
            doc! {"$inc":{"execution_policy_revision":1_i64}},
        ),
        (
            "channel_conversations",
            doc! {},
            doc! {"$set":{"is_active":false}},
        ),
        ("channel_bots", doc! {}, doc! {"$set":{"is_active":false}}),
        (
            "nyxbot_events",
            doc! {},
            doc! {"$set":{"delivery.execution_owner_verified":false}},
        ),
        ("api_keys", doc! {}, doc! {"$set":{"is_active":false}}),
        (
            "assistant_agents",
            doc! {},
            doc! {"$set":{"destroyed_at":bson::DateTime::now()}},
        ),
        (
            "users",
            doc! {"user_type":"person"},
            doc! {"$set":{"is_active":false}},
        ),
        (
            "nyxbot_threads",
            doc! {},
            doc! {"$set":{"conversation_id":"different"}},
        ),
        (
            "nyxbot_events",
            doc! {},
            doc! {"$set":{"expires_at":bson::DateTime::from_chrono(Utc::now()-chrono::Duration::seconds(1))}},
        ),
    ] {
        let (f, _row, _) = channel_turn("migration_channel_drift", false).await;
        write_call(&f).await;
        let request = channel_proposal(&f).await;
        f.state
            .db
            .collection::<Document>(collection)
            .update_many(filter, update)
            .await
            .unwrap();
        assert!(
            proposals::decide(
                &f.state,
                &f.owner,
                &request.id,
                &decision(&request, "operation")
            )
            .await
            .is_err(),
            "{collection}"
        );
        assert!(f.server.received_requests().await.unwrap().is_empty());
        assert_eq!(count(&f, "approval_grants").await, 0);
        f.cleanup().await;
    }
}

#[tokio::test]
async fn migration_channel_result_expiry_and_cancelled_epoch_do_not_reopen_task() {
    let (f, row, _) = channel_turn("migration_channel_receipt_cancel", false).await;
    write_call(&f).await;
    let request = channel_proposal(&f).await;
    approve(&f, &request, "operation").await;
    finish(&f, &row, "Review").await;
    let resumed = event_turn(&f, &row).await;
    let text = resume(&f, &resumed).await;
    finish(&f, &resumed, &text).await;
    let d = delivery(&f).await;
    let first = channel::deliveries::lease(&f.state.db, &d.id)
        .await
        .unwrap()
        .unwrap();
    f.state.db.collection::<Document>(DELIVERIES).update_one(doc!{"_id":&d.id},doc!{"$set":{"lease_expires_at":bson::DateTime::from_chrono(Utc::now()-chrono::Duration::seconds(1))}}).await.unwrap();
    let next = channel::deliveries::lease(&f.state.db, &d.id)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(first.claim_id, next.claim_id);
    assert!(
        !channel::deliveries::claim(&f.state.db, &first)
            .await
            .unwrap()
    );
    f.state
        .db
        .collection::<Document>(tasks::collection(&d.task.task))
        .update_one(
            doc! {"_id":&d.task.task.root_id},
            doc! {"$inc":{"execution_task.epoch":1_i64}},
        )
        .await
        .unwrap();
    assert!(
        channel::deliveries::claim(&f.state.db, &next)
            .await
            .is_err()
    );
    assert_eq!(f.server.received_requests().await.unwrap().len(), 1);
    f.cleanup().await;
}

#[test]
fn migration_channel_source_is_additive_and_redacted() {
    #[derive(serde::Deserialize)]
    struct OldEnvelope {
        version: u32,
        v1: Option<serde_json::Value>,
        v2: Option<serde_json::Value>,
        v3: Option<serde_json::Value>,
    }
    let old: OldEnvelope =
        serde_json::from_value(json!({"version":4,"v4":{"channel_source":"secret-source"}}))
            .unwrap();
    assert_eq!(old.version, 4);
    assert!(old.v1.is_none() && old.v2.is_none() && old.v3.is_none());
    let source = crate::models::execution_permission_channel::ChannelSource {
        version: 4,
        event_id: "secret-source".into(),
        actor_user_id: "owner".into(),
        agent_id: "agent".into(),
        conversation_id: "conversation".into(),
        key_id: "secret-key".into(),
        original_turn_id: "turn".into(),
        channel_id: "channel".into(),
        thread_id: "thread".into(),
        settings_thread_id: "settings".into(),
        channel_revision: 0,
        thread_revision: 0,
        audience_id: "audience".into(),
        audience_label: "Original chat".into(),
        policy_digest: "digest".into(),
        expires_at: Utc::now(),
    };
    let debug = format!("{source:?}");
    assert!(!debug.contains("secret-source") && !debug.contains("secret-key"));
}

async fn native_response(
    f: &Fixture,
    channel: &str,
    event: &str,
    response: &str,
    conversation: &str,
) {
    f.state.db.collection::<Document>("nyxbot_gateway_responses").insert_one(doc! {
        "_id": Uuid::new_v4().to_string(), "response_id": response, "user_id": &f.owner,
        "channel_id": channel, "binding_id": "bound", "partition": "original-chat",
        "event_key": event, "request_hash": "hash", "conversation_id": conversation,
        "terminal": false, "revision": 1_i64,
        "payload_ciphertext": bson::Binary { subtype: bson::spec::BinarySubtype::Generic, bytes: vec![1] },
        "created_at": bson::DateTime::now(),
        "expires_at": bson::DateTime::from_chrono(Utc::now() + chrono::Duration::hours(24)),
    }).await.unwrap();
}

async fn another_channel_turn(
    f: &Fixture,
    row: &AssistantConversation,
    event_id: &str,
) -> AssistantConversation {
    another_channel_turn_with_context(f, row, event_id, false).await
}

async fn another_channel_turn_with_context(
    f: &Fixture,
    row: &AssistantConversation,
    event_id: &str,
    include_context: bool,
) -> AssistantConversation {
    let mut event = f
        .state
        .db
        .collection::<NyxbotEvent>("nyxbot_events")
        .find_one(doc! {"_id":event_id})
        .await
        .unwrap()
        .unwrap();
    // Contextual records must be opened under their old identity before a new
    // synthetic event is created; ciphertext never moves between event IDs.
    let context = match event.event_context_ciphertext.as_deref() {
        Some(bytes) => Some(
            event_record::event_context(&f.state.encryption_keys, &event, bytes)
                .await
                .unwrap(),
        ),
        None => None,
    };
    let target = match event.delivery.as_ref().and_then(|delivery| {
        delivery
            .target_ciphertext
            .as_deref()
            .map(|bytes| (delivery, bytes))
    }) {
        Some((delivery, bytes)) => Some(
            event_record::delivery_target(&f.state.encryption_keys, &event, delivery, bytes)
                .await
                .unwrap(),
        ),
        None => None,
    };
    event.id = Uuid::new_v4().to_string();
    event.event_id = Uuid::new_v4().to_string();
    event.turn_id = None;
    event.conversation_id = None;
    event.status = "running".into();
    event.created_at = Utc::now();
    let id = event.id.clone();
    if let Some(context) = context {
        event.event_context_ciphertext = Some(
            event_record::seal(
                &f.state.encryption_keys,
                &id,
                &event.user_id,
                &[event_record::CONTEXT, &event.channel_id],
                &context,
            )
            .await
            .unwrap(),
        );
        event.event_context_version = event_record::version(&f.state.encryption_keys);
    }
    let delivery = event.delivery.as_mut().unwrap();
    if let Some(target) = target {
        delivery.target_ciphertext = Some(
            event_record::seal(
                &f.state.encryption_keys,
                &id,
                &event.user_id,
                &[event_record::TARGET, &event.channel_id],
                &target,
            )
            .await
            .unwrap(),
        );
        delivery.target_context_version = event_record::version(&f.state.encryption_keys);
    }
    delivery.execution_source_bound = false;
    if delivery.origin.native_event_id.is_some() {
        delivery.origin.native_event_id = Some(id.clone());
        native_response(f, &event.channel_id, &id, &event.event_id, &row.id).await;
    }
    if let Some(relay_id) = &mut event.relay_message_id {
        let messages = f.state.db.collection::<Document>("channel_messages");
        let mut inbound = messages
            .find_one(doc! {"_id": &*relay_id})
            .await
            .unwrap()
            .unwrap();
        relay_id.clone_from(&event.event_id);
        inbound.insert("_id", &event.event_id);
        inbound.insert(
            "platform_message_id",
            Uuid::new_v4().as_fields().0.to_string(),
        );
        messages.insert_one(inbound).await.unwrap();
    }
    let origin = delivery.origin.clone();
    let channel_context = if include_context {
        let channel = f
            .state
            .db
            .collection::<Document>("nyxbot_channels")
            .find_one(doc! {"_id":&event.channel_id,"user_id":&f.owner})
            .await
            .unwrap()
            .unwrap();
        Some(ChannelTurnContext {
            sender_id: None,
            source_message: None,
            source_attachment_ids: Vec::new(),
            channel_guest: None,
            meta_grant: None,
            text_completeness: None,
            org_origin: None,
            display_name: None,
            conversation_label: None,
            followed: origin.thread.is_some(),
            source_event_id: id.clone(),
            channel_id: event.channel_id.clone(),
            channel_bot_id: channel.get_str("channel_bot_id").unwrap().into(),
            conversation_kind: "private".into(),
            sender_kind: delivery.sender_kind.unwrap(),
            guest: delivery.guest,
            original_message: true,
        })
    } else {
        None
    };
    f.state
        .db
        .collection::<NyxbotEvent>("nyxbot_events")
        .insert_one(event)
        .await
        .unwrap();
    let request = engine::TurnRequest {
        conversation_id: Some(row.id.clone()),
        text: "Another update".into(),
        acknowledgement_id: None,
        retry_of: None,
        attachment_ids: vec![],
        agent_id: None,
        model: None,
        access_mode: None,
    };
    let mut start: engine::TurnStart = (&request).into();
    start.origin = TurnOrigin::Channel;
    start.execution_enrollment = true;
    start.channel_event_id = Some(id);
    start.channel_context = channel_context;
    start.reply_channel = Some(origin);
    engine::begin_turn(&f.state.db, &f.owner, start, &f.state.encryption_keys)
        .await
        .unwrap()
}

#[tokio::test]
async fn migration_channel_persistent_permission_is_audience_bound_and_zero_prompt_when_covered() {
    let (f, row, event) = channel_turn("migration_channel_preapproved", false).await;
    write_call(&f).await;
    let request = channel_proposal(&f).await;
    approve(&f, &request, "persistent").await;
    finish(&f, &row, "Review").await;
    let resumed = event_turn(&f, &row).await;
    let text = resume(&f, &resumed).await;
    finish(&f, &resumed, &text).await;
    let second = another_channel_turn(&f, &row, &event).await;
    assert_eq!(write_call(&f).await.0, StatusCode::OK);
    assert_eq!(count(&f, "approval_requests").await, 1);
    assert_eq!(count(&f, "assistant_acknowledgements").await, 0);
    finish(&f, &second, "Done").await;
    let third = another_channel_turn(&f, &row, &event).await;
    // Changed exact input is outside the displayed contract.
    let response = f
        .router()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/proxy/s/execution-fixture/status")
                .header("x-api-key", &f.raw)
                .header("content-type", "application/json")
                .body(Body::from(r#"{"title":"Different"}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let error: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(status, StatusCode::FORBIDDEN, "{error}");
    assert_eq!(error["error_code"], 7000, "{error}");
    assert_eq!(count(&f, "approval_requests").await, 2);
    assert_eq!(f.server.received_requests().await.unwrap().len(), 2);
    tasks::stop(&f.state.db, &third).await.unwrap();
    f.cleanup().await;
}

#[tokio::test]
async fn migration_channel_readiness_loss_after_review_never_downgrades() {
    let (mut f, row, _) = channel_turn("migration_channel_readiness", false).await;
    write_call(&f).await;
    let request = channel_proposal(&f).await;
    if let Some(task) = f.heartbeat.take() {
        task.abort();
        let _ = task.await;
    }
    f.state.db.collection::<Document>("security_replicas").update_many(doc!{},doc!{"$pull":{"capabilities":channel::READINESS},"$set":{"observed_at":bson::DateTime::now()}}).await.unwrap();
    assert!(
        proposals::decide(
            &f.state,
            &f.owner,
            &request.id,
            &decision(&request, "operation")
        )
        .await
        .is_err()
    );
    assert_ne!(write_call(&f).await.0, StatusCode::OK);
    assert!(f.server.received_requests().await.unwrap().is_empty());
    assert_eq!(count(&f, "assistant_acknowledgements").await, 0);
    assert!(
        row.active_turn
            .unwrap()
            .execution_task
            .unwrap()
            .channel_source
            .is_some()
    );
    f.cleanup().await;
}

async fn result_ready(f: &Fixture, row: &AssistantConversation) -> Delivery {
    refresh_test_replica_heartbeat(&f.state.db).await;
    assert_eq!(write_call(f).await.0, StatusCode::FORBIDDEN);
    let request = channel_proposal(f).await;
    approve(f, &request, "operation").await;
    finish(f, row, "Review").await;
    let resumed = event_turn(f, row).await;
    let text = resume(f, &resumed).await;
    assert!(text.contains("HTTP 200"), "{text}");
    finish(f, &resumed, &text).await;
    delivery(f).await
}
async fn gateway(f: &Fixture, native: bool, outcome: &str) -> wiremock::MockServer {
    let server = wiremock::MockServer::start().await;
    let mut service = crate::models::downstream_service::test_helpers::dummy_service();
    service.id = Uuid::new_v4().to_string();
    service.slug = "cmaeg".into();
    service.base_url = server.uri();
    f.state
        .db
        .collection::<crate::models::downstream_service::DownstreamService>("downstream_services")
        .insert_one(service)
        .await
        .unwrap();
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path(if native {
            "/events/original-native-ref/replies"
        } else {
            "/events/original-relay-ref/replies"
        }))
        .respond_with(
            wiremock::ResponseTemplate::new(200)
                .set_body_json(json!({"delivery":{"outcome":outcome}})),
        )
        .mount(&server)
        .await;
    server
}
#[tokio::test]
async fn migration_channel_native_result_claims_once_and_retains_original_event() {
    for outcome in ["confirmed", "rejected", "unknown"] {
        let (f, row, event) = channel_turn("migration_channel_result_send", true).await;
        let server = gateway(&f, true, outcome).await;
        let d = result_ready(&f, &row).await;
        let before = f
            .state
            .db
            .collection::<Document>("nyxbot_events")
            .find_one(doc! {"_id":&event})
            .await
            .unwrap()
            .unwrap();
        // Newer chat traffic cannot redirect a retained occurrence.
        f.state
            .db
            .collection::<Document>("nyxbot_threads")
            .update_many(doc! {}, doc! {"$set":{"last_message_id":"newer-source"}})
            .await
            .unwrap();
        let (a, b) = tokio::join!(
            crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id),
            crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id)
        );
        a.unwrap();
        b.unwrap();
        crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id)
            .await
            .unwrap();
        let sends = server.received_requests().await.unwrap();
        assert_eq!(sends.len(), 2, "native, {}", delivery(&f).await.state);
        assert_eq!(sends[0].method.as_str(), "GET");
        assert_eq!(
            sends[0].url.path(),
            "/events/original-native-ref/side-messages"
        );
        let stored = delivery(&f).await;
        assert_eq!(stored.state, outcome);
        assert_eq!(stored.version, 5);
        assert_eq!(
            sends[1]
                .headers
                .get("idempotency-key")
                .unwrap()
                .to_str()
                .unwrap(),
            format!("{}:0", d.id)
        );
        assert_eq!(f.server.received_requests().await.unwrap().len(), 1);
        let after = f
            .state
            .db
            .collection::<Document>("nyxbot_events")
            .find_one(doc! {"_id":&event})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(before.get("delivery"), after.get("delivery"));
        f.cleanup().await;
    }
}

#[tokio::test]
async fn supplemental_native_side_messages_permission_occurrence_is_claimed_once() {
    for outcome in ["confirmed", "unknown"] {
        let (f, row, event) = channel_turn("native_permission_side_message", true).await;
        let server = gateway(&f, true, "rejected").await;
        let side = "/events/original-native-ref/side-messages";
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(side))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(json!({"available":true})),
            )
            .expect(1)
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path(side))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(json!({"delivery":{"outcome":outcome}})),
            )
            .expect(1)
            .mount(&server)
            .await;
        let d = result_ready(&f, &row).await;
        let events = f.state.db.collection::<Document>("nyxbot_events");
        let before = events.find_one(doc! {"_id":&event}).await.unwrap().unwrap();
        let process = || crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id);
        let (a, b) = tokio::join!(process(), process());
        a.unwrap();
        b.unwrap();
        process().await.unwrap();
        let saved = delivery(&f).await;
        assert_eq!(saved.state, outcome);
        assert_eq!(
            saved.version,
            if outcome == "confirmed" {
                channel::deliveries::SIDE_MESSAGE_VERSION
            } else {
                5
            },
        );
        server.verify().await;
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 2);
        for request in &requests {
            assert_eq!(request.url.path(), side);
            assert_eq!(
                request.headers["authorization"].to_str().unwrap(),
                format!("Bearer {}", f.raw)
            );
        }
        let expected_key = crate::services::channel_supplemental_delivery::side_message_key(
            &("permission_result", d.id.as_str()),
            0,
        );
        assert_eq!(
            requests[1].headers["idempotency-key"].to_str().unwrap(),
            expected_key
        );
        let body: Value = requests[1].body_json().unwrap();
        assert_eq!(body.as_object().unwrap().len(), 1);
        let text = body["text"].as_str().unwrap();
        assert!(text.contains("HTTP 200"));
        let after = events.find_one(doc! {"_id":&event}).await.unwrap().unwrap();
        assert_eq!(before.get("delivery"), after.get("delivery"));
        let audit = f
            .state
            .db
            .collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
            .find_one(doc! {
                "event_type":"nyxbot_channel_supplemental_delivery",
                "event_data.purpose":"permission_result",
                "event_data.egress":"gateway_side_message",
                "event_data.outcome":outcome,
            })
            .await
            .unwrap()
            .unwrap()
            .to_string();
        for secret in ["original-native-ref", &expected_key, &f.raw, text] {
            assert!(!audit.contains(secret));
        }
        f.cleanup().await;
    }
}

#[tokio::test]
async fn supplemental_native_side_messages_permission_pre_effect_refusal_is_a_skipped_audit() {
    for refusal in ["probe", "recheck"] {
        let (f, row, _) = channel_turn("native_permission_pre_effect_refusal", true).await;
        let server = gateway(&f, true, "confirmed").await;
        let side = "/events/original-native-ref/side-messages";
        let capability = if refusal == "probe" {
            wiremock::ResponseTemplate::new(403)
        } else {
            wiremock::ResponseTemplate::new(200).set_body_json(json!({"available":true}))
        };
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(side))
            .respond_with(capability)
            .expect(1)
            .mount(&server)
            .await;
        let d = result_ready(&f, &row).await;
        let process = || crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id);
        if refusal == "probe" {
            process().await.unwrap();
        } else {
            crate::services::durable_wake_tests::resume_after(
                "native_side_message_before_authority",
                async { process().await.unwrap() },
                async {
                    f.state
                        .db
                        .collection::<Document>("nyxbot_channels")
                        .update_one(
                            doc! {"_id":&d.task.channel_source.as_ref().unwrap().channel_id},
                            doc! {"$set":{"gateway_native_phase":"preparing"}},
                        )
                        .await
                        .unwrap();
                },
            )
            .await;
        }
        process().await.unwrap();
        server.verify().await;
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
        let stored = delivery(&f).await;
        assert_eq!(stored.state, "refused");
        assert_eq!(stored.preparation.unwrap().next, 0);
        let audit = f.state.db.collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
            .find_one(doc!{"event_type":"nyxbot_channel_supplemental_delivery","event_data.turn_id":&d.turn_id})
            .await.unwrap().unwrap();
        let data = audit.get_document("event_data").unwrap();
        assert_eq!(data.get_str("egress"), Ok("skipped"));
        assert_eq!(data.get_str("outcome"), Ok("skipped"));
        assert_eq!(data.get_str("reason"), Ok("authority_refused"));
        f.cleanup().await;
    }
}

#[tokio::test]
async fn supplemental_native_side_messages_permission_side_recheck_db_error_is_recoverable() {
    let (f, row, _) = channel_turn("native_permission_pre_effect_db_error", true).await;
    let server = gateway(&f, true, "confirmed").await;
    let side = "/events/original-native-ref/side-messages";
    wiremock::Mock::given(wiremock::matchers::method("GET"))
        .and(wiremock::matchers::path(side))
        .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({"available":true})))
        .expect(2)
        .mount(&server)
        .await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path(side))
        .respond_with(
            wiremock::ResponseTemplate::new(200)
                .set_body_json(json!({"delivery":{"outcome":"confirmed"}})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let d = result_ready(&f, &row).await;
    let process = || crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id);
    let channels = f.state.db.collection::<Document>("nyxbot_channels");
    let source = doc! {"_id":&d.task.channel_source.as_ref().unwrap().channel_id};
    crate::services::durable_wake_tests::resume_after(
        "native_side_message_before_authority",
        async {
            assert!(matches!(process().await, Err(AppError::DatabaseError(_))));
        },
        async {
            channels
                .update_one(source.clone(), doc! {"$set":{"owner_sender_ids":17}})
                .await
                .unwrap();
        },
    )
    .await;
    let stored = delivery(&f).await;
    assert_eq!(stored.state, "preparing");
    assert_eq!(stored.preparation.unwrap().next, 0);
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    let audits = f
        .state
        .db
        .collection::<Document>(crate::models::audit_log::COLLECTION_NAME);
    let filter =
        doc! {"event_type":"nyxbot_channel_supplemental_delivery","event_data.turn_id":&d.turn_id};
    assert_eq!(audits.count_documents(filter.clone()).await.unwrap(), 0);
    channels
        .update_one(source, doc! {"$set":{"owner_sender_ids":["7"]}})
        .await
        .unwrap();
    expire_result(&f, &d.id).await;
    process().await.unwrap();
    server.verify().await;
    assert_eq!(server.received_requests().await.unwrap().len(), 3);
    assert_eq!(delivery(&f).await.state, "confirmed");
    assert_eq!(
        audits
            .find_one(filter)
            .await
            .unwrap()
            .unwrap()
            .get_document("event_data")
            .unwrap()
            .get_str("outcome"),
        Ok("confirmed")
    );
    f.cleanup().await;
}

#[tokio::test]
async fn supplemental_native_side_messages_permission_multipart_resume_keeps_its_route() {
    for side_message in [false, true] {
        let (f, row, _) =
            channel_turn_transport("native_permission_multipart_resume", "native-whatsapp").await;
        let server = gateway(&f, true, "confirmed").await;
        let side = "/events/original-native-ref/side-messages";
        let replies = "/events/original-native-ref/replies";
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(side))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(json!({"available":side_message})),
            )
            .expect(1)
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path(side))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(json!({"delivery":{"outcome":"confirmed"}})),
            )
            .expect(u64::from(side_message))
            .mount(&server)
            .await;
        let d = result_ready(&f, &row).await;
        let text = format!("{}\n\n{}", "a".repeat(3000), "b".repeat(3000));
        f.state
            .db
            .collection::<Document>("assistant_messages")
            .update_one(doc! {"_id":&d.message_id}, doc! {"$set":{"text":text}})
            .await
            .unwrap();
        let process = || crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id);
        crate::services::durable_wake_tests::drop_after(
            "execution_result_receipt_committed",
            process(),
        )
        .await;
        server.verify().await;
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[1].url.path(),
            if side_message { side } else { replies }
        );
        let prefix: Value = requests[1].body_json().unwrap();
        assert!(prefix["text"].as_str().unwrap().contains('a'));
        let pending = delivery(&f).await;
        assert_eq!(pending.state, "preparing");
        let prepared = pending.preparation.unwrap();
        assert_eq!((prepared.total, prepared.next), (2, 1));
        assert_eq!(prepared.receipts.len(), 1);

        expire_result(&f, &d.id).await;
        server.reset().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(side))
            .respond_with(wiremock::ResponseTemplate::new(503))
            .expect(u64::from(side_message))
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path(replies))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_body_json(json!({"delivery":{"outcome":"confirmed"}})),
            )
            .expect(u64::from(!side_message))
            .mount(&server)
            .await;
        process().await.unwrap();
        process().await.unwrap();
        server.verify().await;
        let resumed = server.received_requests().await.unwrap();
        assert_eq!(resumed.len(), 1);
        let persisted = delivery(&f).await;
        if side_message {
            assert_eq!(resumed[0].method.as_str(), "GET");
            assert_eq!(persisted.state, "refused");
            assert_eq!(persisted.preparation.unwrap().next, 1);
        } else {
            assert_eq!(persisted.state, "confirmed");
            assert_eq!(persisted.preparation.unwrap().next, 2);
            let suffix: Value = resumed[0].body_json().unwrap();
            assert!(
                suffix["text"]
                    .as_str()
                    .unwrap()
                    .chars()
                    .all(|c| c == 'b' || c.is_whitespace())
            );
            assert_eq!(
                resumed[0].headers["idempotency-key"].to_str().unwrap(),
                format!("{}:part:1:0", d.id)
            );
        }
        f.cleanup().await;
    }
}

#[tokio::test]
async fn supplemental_native_side_messages_mixed_permission_workers_preserve_confirmed_prefix() {
    use channel::deliveries;

    for side_message in [true, false] {
        let (f, row, _) = channel_turn("native_result_mixed_side_workers", true).await;
        let d = result_ready(&f, &row).await;
        let mut claim = deliveries::lease(&f.state.db, &d.id)
            .await
            .unwrap()
            .unwrap();
        deliveries::plan(&f.state.db, &claim, "unchanged-text-plan", 2)
            .await
            .unwrap();
        deliveries::before_effect(&f.state.db, &claim, 0)
            .await
            .unwrap();
        let receipt = crate::models::channel_turn_preparation::Receipt::default();
        assert!(
            deliveries::accepted(&f.state.db, &mut claim, 0, 2, &receipt, side_message)
                .await
                .unwrap()
        );
        expire_result(&f, &d.id).await;
        let rows = f.state.db.collection::<Delivery>(DELIVERIES);
        // Selector and preparation acquisition used by dev's version 5 worker.
        let old = rows
            .find_one_and_update(
                doc! {
                    "_id":&d.id,"version":{"$in":[4,5]},"expires_at":{"$type":"date"},
                    "$expr":{"$gt":["$expires_at","$$NOW"]},"$or":[
                        {"state":"pending"},
                        {"state":"preparing","$expr":{"$and":[
                            {"$eq":[{"$type":"$lease_expires_at"},"date"]},
                            {"$lte":["$lease_expires_at","$$NOW"]}
                        ]}}
                    ]
                },
                vec![
                    doc! {"$set":{"version":5,"state":"preparing","claim_id":"old-worker",
                    "lease_expires_at":{"$min":[{"$add":["$$NOW",180_000]},"$expires_at"]}}},
                ],
            )
            .return_document(mongodb::options::ReturnDocument::After)
            .await
            .unwrap();
        let mut lease = if side_message {
            assert!(old.is_none());
            let lease = deliveries::lease(&f.state.db, &d.id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(lease.version, deliveries::SIDE_MESSAGE_VERSION);
            lease
        } else {
            let lease = old.expect("v5 can resume its legacy reply prefix");
            assert_eq!(lease.version, 5);
            lease
        };
        let prepared = deliveries::plan(&f.state.db, &lease, "unchanged-text-plan", 2)
            .await
            .unwrap();
        assert_eq!(prepared.next, 1);
        assert_eq!(prepared.receipts.len(), 1);
        deliveries::before_effect(&f.state.db, &lease, 1)
            .await
            .unwrap();
        assert!(
            deliveries::accepted(&f.state.db, &mut lease, 1, 2, &receipt, side_message,)
                .await
                .unwrap()
        );
        assert_eq!(delivery(&f).await.state, "confirmed");
        f.cleanup().await;
    }
}

#[tokio::test]
async fn migration_channel_result_source_drift_withholds_stored_answer() {
    for mutation in [
        doc! {"$set":{"owner_sender_ids":[]}},
        doc! {"$inc":{"execution_policy_revision":1_i64}},
    ] {
        let (f, row, _) = channel_turn("migration_channel_result_drift", false).await;
        let server = gateway(&f, false, "confirmed").await;
        let d = result_ready(&f, &row).await;
        f.state
            .db
            .collection::<Document>("nyxbot_channels")
            .update_many(doc! {}, mutation)
            .await
            .unwrap();
        crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id)
            .await
            .unwrap();
        assert_eq!(delivery(&f).await.state, "refused");
        assert!(server.received_requests().await.unwrap().is_empty());
        assert_eq!(f.server.received_requests().await.unwrap().len(), 1);
        f.cleanup().await;
    }
}
#[tokio::test]
async fn migration_channel_expired_source_and_crashed_dispatch_never_send() {
    for dispatched in [false, true] {
        let (f, row, _) = channel_turn("migration_channel_result_expiry", true).await;
        let server = gateway(&f, true, "confirmed").await;
        let d = result_ready(&f, &row).await;
        if dispatched {
            let lease = channel::deliveries::lease(&f.state.db, &d.id)
                .await
                .unwrap()
                .unwrap();
            assert!(
                channel::deliveries::claim(&f.state.db, &lease)
                    .await
                    .unwrap()
            );
            f.state.db.collection::<Document>(DELIVERIES).update_one(doc!{"_id":&d.id},doc!{"$set":{"lease_expires_at":bson::DateTime::from_chrono(Utc::now()-chrono::Duration::seconds(1))}}).await.unwrap();
        } else {
            f.state.db.collection::<Document>(DELIVERIES).update_one(doc!{"_id":&d.id},doc!{"$set":{"expires_at":bson::DateTime::from_chrono(Utc::now()-chrono::Duration::seconds(1))}}).await.unwrap();
        }
        assert!(
            channel::deliveries::due(&f.state.db)
                .await
                .unwrap()
                .is_empty()
        );
        crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id)
            .await
            .unwrap();
        assert_eq!(
            delivery(&f).await.state,
            if dispatched { "unknown" } else { "expired" }
        );
        assert!(server.received_requests().await.unwrap().is_empty());
        f.cleanup().await;
    }
}

#[tokio::test]
async fn migration_channel_direct_result_uses_original_reply_and_topic_once() {
    let (f, row, event) = channel_turn_transport("migration_channel_direct_reply", "direct").await;
    let bot = f
        .state
        .db
        .collection::<Document>("nyxbot_channels")
        .find_one(doc! {})
        .await
        .unwrap()
        .unwrap()
        .get_str("channel_bot_id")
        .unwrap()
        .to_owned();
    let server = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/bottest-token/sendMessage"))
        .respond_with(
            wiremock::ResponseTemplate::new(200)
                .set_body_json(json!({"ok":true,"result":{"message_id":501,"chat":{"id":200}}})),
        )
        .mount(&server)
        .await;
    crate::handlers::channel_relay::TEST_REPLY_ADAPTERS
        .lock()
        .unwrap()
        .insert(
            bot.clone(),
            std::sync::Arc::new(
                crate::services::channel_adapters::telegram::TelegramAdapter::media_test_adapter(
                    &server.uri(),
                ),
            ),
        );
    let d = result_ready(&f, &row).await;
    crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id)
        .await
        .unwrap();
    crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id)
        .await
        .unwrap();
    let sends = server.received_requests().await.unwrap();
    assert_eq!(sends.len(), 1, "{}", delivery(&f).await.state);
    let body: serde_json::Value = serde_json::from_slice(&sends[0].body).unwrap();
    assert_eq!(body["chat_id"], "200");
    assert_eq!(body["message_thread_id"], 77);
    assert_eq!(body["reply_to_message_id"], 500);
    assert_eq!(delivery(&f).await.state, "confirmed");
    assert_eq!(
        f.state
            .db
            .collection::<Document>("nyxbot_events")
            .find_one(doc! {"_id":event})
            .await
            .unwrap()
            .unwrap()
            .get_document("delivery")
            .unwrap()
            .get_str("state")
            .unwrap(),
        "streamed"
    );
    crate::handlers::channel_relay::TEST_REPLY_ADAPTERS
        .lock()
        .unwrap()
        .remove(&bot);
    f.cleanup().await;
}

#[tokio::test]
async fn migration_channel_policy_restoration_does_not_restore_old_review() {
    let (f, _row, _) = channel_turn("migration_channel_restore", false).await;
    write_call(&f).await;
    let request = channel_proposal(&f).await;
    let source = proposals::proposal(&request)
        .unwrap()
        .task
        .channel_source
        .as_ref()
        .unwrap()
        .clone();
    for allow in [true, false] {
        crate::services::channel_thread_follow_service::update_settings_as(
            &f.state.db,
            &f.owner,
            &f.owner,
            &source.channel_id,
            &source.settings_thread_id,
            doc! {"$set":{"allow_posts":allow}},
            false,
            false,
        )
        .await
        .unwrap();
    }
    assert!(
        proposals::decide(
            &f.state,
            &f.owner,
            &request.id,
            &decision(&request, "operation")
        )
        .await
        .is_err()
    );
    assert!(f.server.received_requests().await.unwrap().is_empty());
    f.cleanup().await;
}

#[tokio::test]
async fn migration_channel_readback_is_separately_authorized_and_counted() {
    let (f, row, _) = channel_turn("migration_channel_readback", false).await;
    let gateway = gateway(&f, false, "confirmed").await;
    let server = local_result_platform(&f, "confirmed").await;
    write_call(&f).await;
    let request = channel_proposal(&f).await;
    approve(&f, &request, "operation").await;
    finish(&f, &row, "Review").await;
    let resumed = event_turn(&f, &row).await;
    let write = resume(&f, &resumed).await;
    assert!(write.contains("HTTP 200"));
    assert_eq!(f.server.received_requests().await.unwrap().len(), 1);
    let response = f
        .router()
        .oneshot(
            Request::builder()
                .uri("/proxy/s/execution-fixture/status")
                .header("x-api-key", &f.raw)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let error: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(status, StatusCode::FORBIDDEN, "{error}");
    assert_eq!(error["error_code"], 7000, "{error}");
    assert_eq!(
        f.server.received_requests().await.unwrap().len(),
        1,
        "write grant cannot authorize readback"
    );
    let read = f
        .state
        .db
        .collection::<ApprovalRequest>("approval_requests")
        .find_one(doc! {"execution_proposal.version":4,"status":"pending"})
        .await
        .unwrap()
        .unwrap();
    assert_ne!(request.id, read.id);
    approve(&f, &read, "operation").await;
    finish(&f, &resumed, "Write completed; readback needs review").await;
    let next = event_turn(&f, &row).await;
    let result = resume(&f, &next).await;
    assert!(result.contains("HTTP 200"));
    finish(&f, &next, &result).await;
    let sent = f.server.received_requests().await.unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].method.as_str(), "POST");
    assert_eq!(sent[1].method.as_str(), "GET");
    assert_eq!(count(&f, "approval_requests").await, 2);
    assert_eq!(count(&f, "assistant_acknowledgements").await, 0);
    let receipts: Vec<Delivery> = f
        .state
        .db
        .collection::<Delivery>(DELIVERIES)
        .find(doc! {})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(receipts.len(), 2);
    for receipt in receipts {
        crate::handlers::nyxbot::execution_delivery::process(&f.state, &receipt.id)
            .await
            .unwrap();
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
    assert!(gateway.received_requests().await.unwrap().is_empty());
    f.cleanup().await;
}

#[tokio::test]
async fn migration_channel_delegation_retains_audience_and_refuses_guest_descendant() {
    let (f, row, _) = channel_turn("migration_channel_delegation", false).await;
    let (agent, _) = crate::services::assistant_team_service::create_specialist(
        &f.state.db,
        &f.state.encryption_keys,
        &f.owner,
        crate::services::assistant_team_service::CreateRequest {
            name: "channel-helper".into(),
            description: "Channel specialist".into(),
            display_name: None,
            persona: None,
            voice_instructions: None,
            targets: crate::services::assistant_team_service::GrantTargets {
                service_ids: vec![f.connection.clone()],
                ..Default::default()
            },
            account_read: false,
            specialty: None,
            created_by: "user",
            machines: None,
            logins: None,
        },
    )
    .await
    .unwrap()
    .unwrap();
    let chat = acks::for_key(&f.state.db, &f.owner, Some(&row.credential_api_key_id))
        .await
        .unwrap()
        .unwrap();
    let request = engine::TurnRequest {
        conversation_id: None,
        text: "Help with the same approved task".into(),
        agent_id: Some(agent.id),
        acknowledgement_id: None,
        retry_of: None,
        attachment_ids: vec![],
        model: None,
        access_mode: None,
    };
    let mut start: engine::TurnStart = (&request).into();
    start.origin = TurnOrigin::Orchestrator;
    start.execution_parent = tasks::parent(&chat);
    start.report_to = Some(row.id.clone());
    let child = engine::begin_turn(
        &f.state.db,
        &f.owner,
        start.clone(),
        &f.state.encryption_keys,
    )
    .await
    .unwrap();
    let turn = child.active_turn.as_ref().unwrap();
    assert_eq!(
        turn.execution_task.as_ref().unwrap().channel_source,
        row.active_turn
            .as_ref()
            .unwrap()
            .execution_task
            .as_ref()
            .unwrap()
            .channel_source
    );
    assert_eq!(turn.report_to.as_deref(), Some(row.id.as_str()));
    assert!(!channel::deliveries::owns_result(&child, turn));
    start.guest = true;
    assert!(
        engine::begin_turn(&f.state.db, &f.owner, start, &f.state.encryption_keys)
            .await
            .is_err()
    );
    assert!(f.server.received_requests().await.unwrap().is_empty());
    f.cleanup().await;
}

#[tokio::test]
async fn migration_channel_silent_initial_answer_retains_only_its_bound_reply_source() {
    let (f, row, event) = channel_turn("migration_channel_silent", false).await;
    let gateway = gateway(&f, false, "confirmed").await;
    let server = local_result_platform(&f, "confirmed").await;
    write_call(&f).await;
    let request = channel_proposal(&f).await;
    finish(&f, &row, "").await;
    f.state
        .db
        .collection::<Document>("nyxbot_events")
        .update_one(
            doc! {"_id":&event},
            doc! {"$set":{"delivery.state":"waiting"}},
        )
        .await
        .unwrap();
    assert!(
        crate::services::channel_turn_delivery::silence(&f.state.db, &event)
            .await
            .unwrap()
    );
    let before = f
        .state
        .db
        .collection::<Document>("nyxbot_events")
        .find_one(doc! {"_id":&event})
        .await
        .unwrap()
        .unwrap();
    assert!(before.get("event_context_ciphertext").is_some());
    // Exercise the decision transaction here; the handler's automatic wake is
    // covered above while its source turn is live. This case resumes explicitly.
    proposals::decide(
        &f.state,
        &f.owner,
        &request.id,
        &decision(&request, "operation"),
    )
    .await
    .unwrap();
    let next = event_turn(&f, &row).await;
    let result = resume(&f, &next).await;
    finish(&f, &next, &result).await;
    let d = delivery(&f).await;
    crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id)
        .await
        .unwrap();
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    assert_eq!(delivery(&f).await.state, "confirmed");
    let after = f
        .state
        .db
        .collection::<Document>("nyxbot_events")
        .find_one(doc! {"_id":&event})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(before.get("delivery"), after.get("delivery"));
    // The existing nonparticipating silence path still removes its capability.
    f.state
        .db
        .collection::<Document>("nyxbot_events")
        .update_one(
            doc! {"_id":&event},
            doc! {"$set":{"delivery.state":"waiting","delivery.execution_source_bound":false}},
        )
        .await
        .unwrap();
    assert!(
        crate::services::channel_turn_delivery::silence(&f.state.db, &event)
            .await
            .unwrap()
    );
    let cleared = f
        .state
        .db
        .collection::<Document>("nyxbot_events")
        .find_one(doc! {"_id":&event})
        .await
        .unwrap()
        .unwrap();
    assert!(cleared.get("event_context_ciphertext").is_none());
    assert!(gateway.received_requests().await.unwrap().is_empty());
    f.cleanup().await;
}

#[tokio::test]
async fn migration_channel_gateway_sealed_target_outlives_event_window_without_retargeting() {
    let (f, row, _) = channel_turn_transport("migration_channel_sealed_target", "sealed").await;
    let server = gateway(&f, false, "confirmed").await;
    let platform = local_result_platform(&f, "confirmed").await;
    let d = result_ready(&f, &row).await;
    assert!(d.task.hard_deadline > Utc::now() + chrono::Duration::hours(20));
    f.state
        .db
        .collection::<Document>("nyxbot_events")
        .update_many(
            doc! {},
            doc! {"$unset":{"event_context_ciphertext":"","event_context_version":""}},
        )
        .await
        .unwrap();
    crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id)
        .await
        .unwrap();
    assert!(server.received_requests().await.unwrap().is_empty());
    let sent = platform.received_requests().await.unwrap();
    assert_eq!(sent.len(), 1);
    let body: Value = serde_json::from_slice(&sent[0].body).unwrap();
    assert_eq!(body["reply_to_message_id"], 500);
    assert_eq!(delivery(&f).await.state, "confirmed");
    f.cleanup().await;
}

#[tokio::test]
async fn migration_channel_nonretainable_effect_never_falls_back_to_private_or_legacy_review() {
    let (f, _row, _) = channel_turn("migration_channel_nonretainable", false).await;
    let response = f
        .router()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/proxy/s/execution-fixture/status")
                .header("x-api-key", &f.raw)
                .header("content-type", "application/octet-stream")
                .body(Body::from(vec![0xff, 0x00, 0x7f]))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    assert!(
        String::from_utf8(body.to_vec())
            .unwrap()
            .contains("use the NyxID web thread")
    );
    assert_eq!(count(&f, "approval_requests").await, 0);
    assert_eq!(count(&f, "assistant_acknowledgements").await, 0);
    assert!(f.server.received_requests().await.unwrap().is_empty());
    f.cleanup().await;
}

#[tokio::test]
async fn migration_channel_gateway_server_failure_is_unknown_and_never_sent_twice() {
    for native in [false, true] {
        let (f, row, _) = channel_turn("migration_channel_gateway_5xx", native).await;
        let gateway = gateway(&f, native, "confirmed").await;
        let local = local_result_platform(&f, "confirmed").await;
        let server = if native { &gateway } else { &local };
        server.reset().await;
        wiremock::Mock::given(wiremock::matchers::method("POST"))
            .respond_with(wiremock::ResponseTemplate::new(503))
            .mount(server)
            .await;
        let d = result_ready(&f, &row).await;
        crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id)
            .await
            .unwrap();
        crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id)
            .await
            .unwrap();
        assert_eq!(delivery(&f).await.state, "unknown", "native={native}");
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            1 + usize::from(native)
        );
        assert_eq!(f.server.received_requests().await.unwrap().len(), 1);
        if !native {
            assert!(gateway.received_requests().await.unwrap().is_empty());
        }
        f.cleanup().await;
    }
}

async fn sheet_call(
    f: &Fixture,
    method: &str,
    range: &str,
    body: Option<&serde_json::Value>,
) -> (StatusCode, String) {
    let mut path = format!("/proxy/s/execution-fixture/v4/spreadsheets/book/values/{range}");
    if method == "PUT" {
        path.push_str("?valueInputOption=RAW");
    }
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("x-api-key", &f.raw);
    let body = match body {
        Some(value) => {
            builder = builder.header("content-type", "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = f
        .router()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

#[tokio::test]
async fn migration_channel_sheets_range_inputs_review_readback_and_exact_original_reply() {
    for transport in ["direct", "gateway", "native"] {
        let (f, row, event) =
            channel_turn_transport("migration_channel_sheets_inputs", transport).await;
        let native = transport == "native";
        let mut direct_bot = None;
        let gateway = gateway(&f, native, "confirmed").await;
        let relay = if !native {
            let bot = f
                .state
                .db
                .collection::<Document>("nyxbot_channels")
                .find_one(doc! {})
                .await
                .unwrap()
                .unwrap()
                .get_str("channel_bot_id")
                .unwrap()
                .to_owned();
            let server = wiremock::MockServer::start().await;
            wiremock::Mock::given(wiremock::matchers::method("POST"))
                .and(wiremock::matchers::path("/bottest-token/sendMessage"))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(
                    json!({"ok":true,"result":{"message_id":501,"chat":{"id":200}}}),
                ))
                .mount(&server)
                .await;
            crate::handlers::channel_relay::TEST_REPLY_ADAPTERS.lock().unwrap().insert(bot.clone(),
                std::sync::Arc::new(crate::services::channel_adapters::telegram::TelegramAdapter::media_test_adapter(&server.uri())));
            direct_bot = Some(bot);
            server
        } else {
            gateway
        };
        let range_path = "/v4/spreadsheets/book/values/Sheet1!A1:B2";
        let cells = std::sync::Arc::new(std::sync::Mutex::new(None));
        let written = cells.clone();
        f.server.reset().await;
        wiremock::Mock::given(wiremock::matchers::method("PUT"))
            .and(wiremock::matchers::path(range_path))
            .and(wiremock::matchers::query_param("valueInputOption", "RAW"))
            .respond_with(move |request: &wiremock::Request| {
                *written.lock().unwrap() = Some(request.body_json::<Value>().unwrap());
                wiremock::ResponseTemplate::new(200).set_body_json(json!({"updatedCells":4}))
            })
            .mount(&f.server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(range_path))
            .respond_with(move |_: &wiremock::Request| match &*cells.lock().unwrap() {
                Some(stored) => wiremock::ResponseTemplate::new(200).set_body_json(stored),
                None => wiremock::ResponseTemplate::new(404),
            })
            .mount(&f.server)
            .await;
        let values = json!({"range":"Sheet1!A1:B2","majorDimension":"ROWS","values":[["Type","Amount"],["Receipt",12]]});
        let (status, error) = sheet_call(&f, "PUT", "Sheet1!A1:B2", Some(&values)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{error}");
        let write = channel_proposal(&f).await;
        let proposal = proposals::proposal(&write).unwrap();
        assert!(
            proposal
                .choices
                .iter()
                .any(|choice| choice.id == "persistent")
        );
        let scope = &proposal.contract.operations;
        assert_eq!(scope.operations.len(), 1);
        assert_eq!(
            scope.operations[0].rule.path_template,
            "/{segment0}/{segment1}/{segment2}/{segment3}/{segment4}"
        );
        assert_eq!(
            scope.operations[0].inputs.as_ref().unwrap().path["segment4"],
            nyxid_permissions::ValueRule::Exact {
                value: json!("Sheet1!A1:B2")
            }
        );
        assert!(f.server.received_requests().await.unwrap().is_empty());
        approve(&f, &write, "persistent").await;
        finish(&f, &row, "Review in NyxID").await;
        let resumed = event_turn(&f, &row).await;
        let capture = super::super::migration_tests::Capture::default();
        let result = tracing::instrument::WithSubscriber::with_subscriber(
            resume(&f, &resumed),
            capture.subscriber(),
        )
        .await;
        assert!(
            result.contains("HTTP 200"),
            "{result}; metadata: {:?}",
            capture.0.lock().unwrap()
        );
        assert_eq!(f.server.received_requests().await.unwrap().len(), 1);
        // The same valid permission cannot authorize an independent readback.
        assert_eq!(
            sheet_call(&f, "GET", "Sheet1!A1:B2", None).await.0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(f.server.received_requests().await.unwrap().len(), 1);
        let read = f
            .state
            .db
            .collection::<ApprovalRequest>("approval_requests")
            .find_one(doc! {"execution_proposal.version":4,"status":"pending"})
            .await
            .unwrap()
            .unwrap();
        approve(&f, &read, "persistent").await;
        finish(&f, &resumed, "Write complete; readback needs review").await;
        let next = event_turn(&f, &row).await;
        let result = resume(&f, &next).await;
        assert!(result.contains(&values.to_string()), "{result}");
        let sent = f.server.received_requests().await.unwrap();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].method.as_str(), "PUT");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&sent[0].body).unwrap(),
            values
        );
        assert_eq!(sent[0].url.query(), Some("valueInputOption=RAW"));
        assert_eq!(sent[1].method.as_str(), "GET");
        assert_eq!(sent[1].url.query(), None);
        assert_eq!(count(&f, "approval_requests").await, 2);
        // A changed range is outside the reviewed persistent contract.
        assert_eq!(
            sheet_call(&f, "PUT", "Sheet2!A1:B2", Some(&values)).await.0,
            StatusCode::FORBIDDEN
        );
        let changed = json!({"range":"Sheet1!A1:B2","majorDimension":"ROWS","values":[["Type","Amount"],["Receipt",999]]});
        assert_eq!(
            sheet_call(&f, "PUT", "Sheet1!A1:B2", Some(&changed))
                .await
                .0,
            StatusCode::FORBIDDEN
        );
        assert_eq!(f.server.received_requests().await.unwrap().len(), 2);
        assert_eq!(count(&f, "assistant_acknowledgements").await, 0);
        finish(&f, &next, &result).await;
        let receipts: Vec<Delivery> = f
            .state
            .db
            .collection::<Delivery>(DELIVERIES)
            .find(doc! {})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(receipts.len(), 2);
        for d in receipts {
            crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id)
                .await
                .unwrap();
            crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id)
                .await
                .unwrap();
            let stored = f
                .state
                .db
                .collection::<Delivery>(DELIVERIES)
                .find_one(doc! {"_id":d.id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(stored.state, "confirmed");
        }
        let replies: Vec<_> = relay
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|request| request.method.as_str() == "POST")
            .collect();
        assert_eq!(replies.len(), 2);
        if let Some(bot) = direct_bot {
            for reply in replies {
                let body: serde_json::Value = serde_json::from_slice(&reply.body).unwrap();
                assert_eq!(body["chat_id"], "200");
                assert_eq!(body["message_thread_id"], 77);
                assert_eq!(body["reply_to_message_id"], 500);
            }
            crate::handlers::channel_relay::TEST_REPLY_ADAPTERS
                .lock()
                .unwrap()
                .remove(&bot);
        }
        let fresh = another_channel_turn(&f, &row, &event).await;
        let prior_requests = count(&f, "approval_requests").await;
        let (status, body) = sheet_call(&f, "PUT", "Sheet1!A1:B2", Some(&values)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let (status, body) = sheet_call(&f, "GET", "Sheet1!A1:B2", None).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(serde_json::from_str::<Value>(&body).unwrap(), values);
        let sent = f.server.received_requests().await.unwrap();
        assert_eq!(sent.len(), 4);
        assert_eq!(sent[2].method.as_str(), "PUT");
        assert_eq!(sent[3].method.as_str(), "GET");
        assert_eq!(count(&f, "approval_requests").await, prior_requests);
        assert_eq!(count(&f, "assistant_acknowledgements").await, 0);
        assert_eq!(count(&f, "assistant_agent_consents").await, 0);
        finish(&f, &fresh, &body).await;
        f.cleanup().await;
    }
}

#[tokio::test]
async fn migration_channel_multiple_decisions_coalesce_into_one_result_occurrence() {
    let (f, row, _) = channel_turn("migration_channel_coalesced_results", false).await;
    let gateway = gateway(&f, false, "confirmed").await;
    let server = local_result_platform(&f, "confirmed").await;
    assert_eq!(write_call(&f).await.0, StatusCode::FORBIDDEN);
    let response = f
        .router()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/proxy/s/execution-fixture/status")
                .header("x-api-key", &f.raw)
                .header("content-type", "application/json")
                .body(Body::from(
                    r#"{"title":"Second separately reviewed write"}"#,
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let requests: Vec<ApprovalRequest> = f
        .state
        .db
        .collection::<ApprovalRequest>("approval_requests")
        .find(doc! {"execution_proposal.version":4})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(requests.len(), 2);
    for request in &requests {
        approve(&f, request, "operation").await;
    }
    assert!(f.server.received_requests().await.unwrap().is_empty());
    finish(&f, &row, "Review in NyxID").await;
    let resumed = event_turn(&f, &row).await;
    let result = resume(&f, &resumed).await;
    assert!(result.contains("HTTP 200"), "{result}");
    assert_eq!(f.server.received_requests().await.unwrap().len(), 2);
    finish(&f, &resumed, &result).await;
    assert_eq!(count(&f, DELIVERIES).await, 1);
    let d = delivery(&f).await;
    let (a, b) = tokio::join!(
        crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id),
        crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id)
    );
    a.unwrap();
    b.unwrap();
    assert_eq!(delivery(&f).await.state, "confirmed");
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    assert_eq!(f.server.received_requests().await.unwrap().len(), 2);
    assert!(gateway.received_requests().await.unwrap().is_empty());
    f.cleanup().await;
}

#[tokio::test]
async fn migration_channel_excluded_fresh_lanes_add_zero_commands() {
    use mongodb::event::{EventHandler, command::CommandEvent};
    use std::sync::{Arc, Mutex};
    let (f, original) = assistant_for_cohort("migration_channel_excluded_reads", true).await;
    let captured = Arc::new(Mutex::new(Vec::new()));
    let events = captured.clone();
    let name = f.state.db.name().to_owned();
    let mut options =
        mongodb::options::ClientOptions::parse(std::env::var("NYXID_TEST_DATABASE_URL").unwrap())
            .await
            .unwrap();
    options.command_event_handler = Some(EventHandler::callback(move |event| {
        if let CommandEvent::Started(event) = event
            && event.db == name
        {
            events.lock().unwrap().push(event.command_name);
        }
    }));
    let db = mongodb::Client::with_options(options)
        .unwrap()
        .database(f.state.db.name());
    let mut session = db.client().start_session().await.unwrap();
    let request = engine::TurnRequest {
        conversation_id: Some(original.id.clone()),
        text: "Fresh channel message".into(),
        acknowledgement_id: None,
        retry_of: None,
        attachment_ids: vec![],
        agent_id: None,
        model: None,
        access_mode: None,
    };
    let ids = engine::OwnerTurnIds {
        artifact_budget: Default::default(),
        conversation_id: original.id.clone(),
        turn_id: original.active_turn.as_ref().unwrap().turn_id.clone(),
        message_id: Uuid::new_v4().to_string(),
    };
    for lane in ["org", "shared", "group", "unmarked"] {
        let mut row = original.clone();
        row.active_turn.as_mut().unwrap().execution_task = None;
        row.agent_owner_id = (lane == "org").then(|| "organization".into());
        row.shared_agent_thread = lane == "shared";
        row.group_id = (lane == "group").then(|| "group".into());
        let mut start: engine::TurnStart = (&request).into();
        start.origin = TurnOrigin::Channel;
        start.execution_enrollment = lane != "unmarked";
        tasks::admit(&db, &mut session, &mut row, &start, &ids)
            .await
            .unwrap();
        assert!(
            row.active_turn.as_ref().unwrap().execution_task.is_none(),
            "{lane}"
        );
        assert!(captured.lock().unwrap().is_empty(), "{lane}");
    }
    f.cleanup().await;
}

#[tokio::test]
async fn migration_channel_no_permission_floor_still_fences_original_source() {
    let (f, _row, event) = channel_turn("migration_channel_no_floor_fence", false).await;
    assistant_settings_service::update(
        &f.state.db,
        &f.owner,
        assistant_settings_service::Update {
            access_mode: Some(AccessMode::Autopilot),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    f.state
        .db
        .collection::<Document>("service_approval_configs")
        .update_many(doc! {}, doc! {"$set":{"approval_required":false}})
        .await
        .unwrap();
    let before = f
        .state
        .db
        .collection::<Document>("nyxbot_events")
        .find_one(doc! {"_id":&event})
        .await
        .unwrap()
        .unwrap();
    let (status, body) = f.call("/proxy/s/execution-fixture/status").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(count(&f, "approval_requests").await, 0);
    assert_eq!(count(&f, "assistant_acknowledgements").await, 0);
    let after = f
        .state
        .db
        .collection::<Document>("nyxbot_events")
        .find_one(doc! {"_id":&event})
        .await
        .unwrap()
        .unwrap();
    assert!(
        after.get_i64("execution_source_fence").unwrap()
            > before.get_i64("execution_source_fence").unwrap()
    );
    f.state
        .db
        .collection::<Document>("nyxbot_channels")
        .update_many(doc! {}, doc! {"$inc":{"execution_policy_revision":1_i64}})
        .await
        .unwrap();
    assert_ne!(
        f.call("/proxy/s/execution-fixture/status").await.0,
        StatusCode::OK
    );
    assert_eq!(f.server.received_requests().await.unwrap().len(), 1);
    f.cleanup().await;
}

#[tokio::test]
async fn migration_channel_conversation_deletion_removes_receipt_and_reply_material() {
    let (f, row, event_id) = channel_turn_transport("migration_channel_delete", "sealed").await;
    let d = result_ready(&f, &row).await;
    let original = f
        .state
        .db
        .collection::<NyxbotEvent>("nyxbot_events")
        .find_one(doc! {"_id": &event_id})
        .await
        .unwrap()
        .unwrap();
    assert!(original.event_context_ciphertext.is_some());
    assert!(
        original
            .delivery
            .as_ref()
            .unwrap()
            .target_ciphertext
            .is_some()
    );
    let original_state = original.delivery.unwrap().state;
    engine::delete(&f.state.db, &f.owner, &row.id)
        .await
        .unwrap();
    assert_eq!(count(&f, DELIVERIES).await, 0);
    assert!(
        channel::deliveries::lease(&f.state.db, &d.id)
            .await
            .unwrap()
            .is_none()
    );
    let event = f
        .state
        .db
        .collection::<NyxbotEvent>("nyxbot_events")
        .find_one(doc! {"_id": &event_id})
        .await
        .unwrap()
        .unwrap();
    assert!(event.event_context_ciphertext.is_none());
    let delivery = event.delivery.unwrap();
    assert!(!delivery.execution_source_bound);
    assert!(delivery.target_ciphertext.is_none());
    assert!(delivery.target_expires_at.is_none());
    assert_eq!(delivery.state, original_state);
    assert_eq!(f.server.received_requests().await.unwrap().len(), 1);
    f.cleanup().await;
}

async fn local_result_platform(f: &Fixture, outcome: &str) -> wiremock::MockServer {
    let bot = f
        .state
        .db
        .collection::<Document>("nyxbot_channels")
        .find_one(doc! {})
        .await
        .unwrap()
        .unwrap()
        .get_str("channel_bot_id")
        .unwrap()
        .to_owned();
    let server = wiremock::MockServer::start().await;
    let response = match outcome {
        "rejected" => wiremock::ResponseTemplate::new(400)
            .set_body_json(json!({"ok":false,"error_code":400,"description":"refused"})),
        "unknown" => wiremock::ResponseTemplate::new(200).set_body_string("{incomplete"),
        _ => wiremock::ResponseTemplate::new(200)
            .set_body_json(json!({"ok":true,"result":{"message_id":501}})),
    };
    wiremock::Mock::given(wiremock::matchers::path("/bottest-token/sendMessage"))
        .respond_with(response)
        .mount(&server)
        .await;
    crate::handlers::channel_relay::TEST_REPLY_ADAPTERS
        .lock()
        .unwrap()
        .insert(
            bot,
            std::sync::Arc::new(
                crate::services::channel_adapters::telegram::TelegramAdapter::media_test_adapter(
                    &server.uri(),
                ),
            ),
        );
    server
}

#[tokio::test]
async fn supplemental_permission_result_uses_original_relay_or_refuses_missing_source() {
    Box::pin(async {
        for outcome in ["confirmed", "rejected", "unknown", "missing"] {
            let (f,row,event) = channel_turn("supplemental_permission_result",false).await;
            let gateway = gateway(&f,false,"confirmed").await;
            let platform = local_result_platform(&f,outcome).await;
            let d = result_ready(&f,&row).await;
            let before = f.state.db.collection::<Document>("nyxbot_events").find_one(doc!{"_id":&event}).await.unwrap().unwrap();
            if outcome=="missing" { f.state.db.collection::<Document>("channel_messages").delete_one(doc!{"_id":"original-provider-event"}).await.unwrap(); }
            f.state.db.collection::<Document>("nyxbot_threads").update_many(doc!{},doc!{"$set":{"last_relay_message_id":"newer-source","last_message_id":"newer-source"}}).await.unwrap();
            let (a,b)=tokio::join!(crate::handlers::nyxbot::execution_delivery::process(&f.state,&d.id),crate::handlers::nyxbot::execution_delivery::process(&f.state,&d.id));
            a.unwrap();b.unwrap();
            crate::handlers::nyxbot::execution_delivery::process(&f.state,&d.id).await.unwrap();
            assert_eq!(delivery(&f).await.state,if outcome=="missing" {"refused"} else {outcome});
            let requests=platform.received_requests().await.unwrap();
            assert_eq!(requests.len(),usize::from(outcome!="missing"));
            if let Some(request)=requests.first() { let body:Value=serde_json::from_slice(&request.body).unwrap();assert_eq!(body["reply_to_message_id"],500);assert_eq!(body["message_thread_id"],77); }
            assert!(gateway.received_requests().await.unwrap().is_empty());
            let after = f.state.db.collection::<Document>("nyxbot_events").find_one(doc!{"_id":&event}).await.unwrap().unwrap();
            assert_eq!(before.get("delivery"),after.get("delivery"));
            let audits:Vec<Document>=f.state.db.collection::<Document>(crate::models::audit_log::COLLECTION_NAME).find(doc!{"event_type":"nyxbot_channel_supplemental_delivery"}).await.unwrap().try_collect().await.unwrap();
            assert_eq!(audits.len(),1);
            if outcome=="missing" {assert_eq!(audits[0].get_document("event_data").unwrap().get_str("reason"),Ok("missing_anchor"));}
            f.cleanup().await;
        }
    }).await;
}

#[tokio::test]
async fn supplemental_permission_retry_errors_do_not_audit_until_success() {
    for failure in [
        crate::handlers::nyxbot::execution_delivery::TestProcessFailure::Preparation,
        crate::handlers::nyxbot::execution_delivery::TestProcessFailure::Claim,
    ] {
        let (f, row, _) = channel_turn_transport("supplemental_permission_retry", "gateway").await;
        let _platform = local_result_platform(&f, "confirmed").await;
        let occurrence = result_ready(&f, &row).await;
        let error = crate::handlers::nyxbot::execution_delivery::process_with_test_failure(
            &f.state,
            &occurrence.id,
            failure,
        )
        .await
        .expect_err("injected retryable failure");
        assert!(error.error_code() > 0);
        assert_eq!(
            f.state
                .db
                .collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
                .count_documents(doc! {"event_type":"nyxbot_channel_supplemental_delivery"})
                .await
                .unwrap(),
            0
        );
        f.state
            .db
            .collection::<Document>(DELIVERIES)
            .update_one(
                doc! {"_id":&occurrence.id},
                doc! {"$set":{"state":"pending"},"$unset":{"claim_id":"","lease_expires_at":""}},
            )
            .await
            .unwrap();
        crate::handlers::nyxbot::execution_delivery::process(&f.state, &occurrence.id)
            .await
            .unwrap();
        assert_eq!(
            f.state
                .db
                .collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
                .count_documents(doc! {"event_type":"nyxbot_channel_supplemental_delivery"})
                .await
                .unwrap(),
            1
        );
        assert_eq!(delivery(&f).await.state, "confirmed");
        f.cleanup().await;
    }
}

async fn preparation_crash_survivor_delivers_once(transport: &str) {
    let (f, row, _) = channel_turn_transport("result_preparation_crash", transport).await;
    let server = if transport == "native" {
        gateway(&f, true, "confirmed").await
    } else {
        local_result_platform(&f, "confirmed").await
    };
    let d = result_ready(&f, &row).await;
    crate::services::durable_wake_tests::drop_after(
        "execution_result_transport_preparation",
        crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id),
    )
    .await;
    assert!(server.received_requests().await.unwrap().is_empty());
    f.state
        .db
        .collection::<Document>(DELIVERIES)
        .update_one(
            doc! {"_id":&d.id},
            doc! {"$set":{"lease_expires_at":bson::DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    for id in channel::deliveries::due(&f.state.db).await.unwrap() {
        crate::handlers::nyxbot::execution_delivery::process(&f.state, &id)
            .await
            .unwrap();
    }
    crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id)
        .await
        .unwrap();
    assert_eq!(
        server.received_requests().await.unwrap().len(),
        1 + usize::from(transport == "native"),
        "{transport}: survivor must deliver a result lost during preparation once"
    );
    assert_eq!(delivery(&f).await.state, "confirmed");
    f.cleanup().await;
}

#[tokio::test]
async fn execution_result_direct_preparation_crash_survivor_delivers_once() {
    preparation_crash_survivor_delivers_once("direct").await;
}
#[tokio::test]
async fn execution_result_relay_preparation_crash_survivor_delivers_once() {
    preparation_crash_survivor_delivers_once("gateway").await;
}
#[tokio::test]
async fn execution_result_native_preparation_crash_survivor_delivers_once() {
    preparation_crash_survivor_delivers_once("native").await;
}
#[tokio::test]
async fn execution_result_sealed_preparation_crash_survivor_delivers_once() {
    preparation_crash_survivor_delivers_once("sealed").await;
}

#[tokio::test]
async fn permission_result_claim_binds_the_completed_continuation() {
    let (fixture, original, _) = channel_turn_transport("permission_result_claim", "direct").await;
    let platform = local_result_platform(&fixture, "confirmed").await;
    let expected = result_ready(&fixture, &original).await;
    assert_ne!(
        expected.turn_id,
        original.active_turn.as_ref().unwrap().turn_id
    );
    let process =
        || crate::handlers::nyxbot::execution_delivery::process(&fixture.state, &expected.id);
    crate::services::durable_wake_tests::resume_after(
        "execution_result_dispatch_committed",
        async { process().await.unwrap() },
        async {
            let claimed = delivery(&fixture).await;
            assert_eq!(claimed.id, expected.id);
            assert_eq!(claimed.turn_id, expected.turn_id);
            assert_eq!(claimed.message_id, expected.message_id);
            assert_eq!(claimed.occurrence_key, expected.occurrence_key);
            assert!(claimed.claim_id.is_some());
            assert_eq!(claimed.state, "dispatching");
            process().await.unwrap();
            assert!(platform.received_requests().await.unwrap().is_empty());
        },
    )
    .await;
    process().await.unwrap();
    let completed = delivery(&fixture).await;
    assert_eq!(completed.state, "confirmed");
    assert_eq!(completed.preparation.unwrap().receipts.len(), 1);
    assert_eq!(platform.received_requests().await.unwrap().len(), 1);
    fixture.cleanup().await;
}

#[tokio::test]
async fn execution_result_normal_send_command_counts() {
    for transport in ["direct", "native"] {
        let (mut f, row, _) = channel_turn_transport("result_command_counts", transport).await;
        let server = if transport == "native" {
            gateway(&f, true, "confirmed").await
        } else {
            local_result_platform(&f, "confirmed").await
        };
        let d = result_ready(&f, &row).await;
        let (db, commands) = crate::services::durable_wake_tests::monitored(&f.state.db).await;
        f.state.db = db;
        crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id)
            .await
            .unwrap();
        let counts = crate::services::durable_wake_tests::take(&commands);
        println!(
            "EXECUTION_RESULT_COMMANDS {transport} total={} {counts:?}",
            counts.values().sum::<usize>()
        );
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            1 + usize::from(transport == "native")
        );
        assert_eq!(delivery(&f).await.state, "confirmed");
        f.cleanup().await;
    }
}

async fn expire_result(f: &Fixture, id: &str) {
    f.state
        .db
        .collection::<Document>(DELIVERIES)
        .update_one(
            doc! {"_id":id},
            doc! {"$set":{"lease_expires_at":bson::DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn execution_result_slow_original_is_fenced_and_two_survivors_send_once() {
    let (f, row, _) = channel_turn_transport("result_claim_race", "direct").await;
    let server = local_result_platform(&f, "confirmed").await;
    let d = result_ready(&f, &row).await;
    crate::services::durable_wake_tests::resume_after(
        "execution_result_transport_preparation",
        async {
            let _ = crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id).await;
        },
        async {
            expire_result(&f, &d.id).await;
            let state = f.state.clone();
            let id = d.id.clone();
            state
                .shutdown
                .clone()
                .spawn(async move {
                    let (a, b) = tokio::join!(
                        crate::handlers::nyxbot::execution_delivery::process(&state, &id),
                        crate::handlers::nyxbot::execution_delivery::process(&state, &id)
                    );
                    a.unwrap();
                    b.unwrap();
                })
                .await
                .unwrap();
        },
    )
    .await;
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    assert_eq!(delivery(&f).await.state, "confirmed");
    f.cleanup().await;
}

#[tokio::test]
async fn execution_result_confirmed_prefix_recovers_and_uncertain_boundaries_never_resend() {
    for (site, prefix, recover) in [
        ("execution_result_receipt_committed", 1, true),
        ("execution_result_dispatch_committed", 0, false),
        ("execution_result_accepted_before_receipt", 1, false),
    ] {
        let (f, row, _) = channel_turn_transport("result_prefix_crash", "direct").await;
        let server = local_result_platform(&f, "confirmed").await;
        let d = result_ready(&f, &row).await;
        let text: String = (0..400)
            .map(|i| format!("Saved result paragraph {i}.\n\n"))
            .collect();
        f.state
            .db
            .collection::<Document>("assistant_messages")
            .update_one(doc! {"_id":&d.message_id}, doc! {"$set":{"text":&text}})
            .await
            .unwrap();
        crate::services::durable_wake_tests::drop_after(
            site,
            crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id),
        )
        .await;
        assert_eq!(server.received_requests().await.unwrap().len(), prefix);
        expire_result(&f, &d.id).await;
        let (a, b) = tokio::join!(
            channel::deliveries::due(&f.state.db),
            channel::deliveries::due(&f.state.db)
        );
        for id in a.unwrap().into_iter().chain(b.unwrap()) {
            crate::handlers::nyxbot::execution_delivery::process(&f.state, &id)
                .await
                .unwrap();
        }
        let sent = server.received_requests().await.unwrap();
        if recover {
            assert!(sent.len() > 1);
            assert_eq!(sent.iter().filter(|r| r.body == sent[0].body).count(), 1);
            let actual: String = sent
                .iter()
                .map(|r| {
                    serde_json::from_slice::<Value>(&r.body).unwrap()["text"]
                        .as_str()
                        .unwrap()
                        .to_owned()
                })
                .collect();
            // CommonMark rendering preserves every paragraph; no accepted prefix is repeated.
            for i in 0..400 {
                assert_eq!(
                    actual
                        .matches(&format!("Saved result paragraph {i}."))
                        .count(),
                    1
                );
            }
        } else {
            assert_eq!(sent.len(), prefix);
        }
        assert_eq!(
            delivery(&f).await.state,
            if recover { "confirmed" } else { "unknown" }
        );
        crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id)
            .await
            .unwrap();
        assert_eq!(server.received_requests().await.unwrap().len(), sent.len());
        f.cleanup().await;
    }
}

#[tokio::test]
async fn execution_result_rechecks_task_authority_between_confirmed_parts() {
    let (f, row, _) = channel_turn_transport("result_between_parts", "direct").await;
    let server = local_result_platform(&f, "confirmed").await;
    let d = result_ready(&f, &row).await;
    f.state
        .db
        .collection::<Document>("assistant_messages")
        .update_one(
            doc! {"_id":&d.message_id},
            doc! {"$set":{"text":"Saved result paragraph.\n\n".repeat(600)}},
        )
        .await
        .unwrap();
    crate::services::durable_wake_tests::resume_after(
        "execution_result_receipt_committed",
        async {
            crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id)
                .await
                .unwrap();
        },
        async {
            f.state
                .db
                .collection::<Document>(tasks::collection(&d.task.task))
                .update_one(
                    doc! {"_id":&d.task.task.root_id},
                    doc! {"$inc":{"execution_task.epoch":1_i64}},
                )
                .await
                .unwrap();
        },
    )
    .await;
    assert_eq!(server.received_requests().await.unwrap().len(), 1);
    let saved = delivery(&f).await;
    assert_eq!(saved.state, "refused");
    assert_eq!(saved.preparation.unwrap().next, 1);
    f.cleanup().await;
}

#[tokio::test]
async fn execution_result_mixed_workers_promote_only_proven_unsent_and_use_database_time() {
    for state in ["pending", "preparing", "dispatching"] {
        let (f, row, _) = channel_turn_transport("result_mixed_workers", "direct").await;
        let d = result_ready(&f, &row).await;
        f.state.db.collection::<Document>(DELIVERIES).update_one(doc!{"_id":&d.id},
            doc!{"$set":{"version":4,"state":state,"lease_expires_at":bson::DateTime::from_millis(0)}}).await.unwrap();
        let leased = channel::deliveries::lease(&f.state.db, &d.id)
            .await
            .unwrap();
        if state == "dispatching" {
            assert!(leased.is_none());
            assert!(
                channel::deliveries::due(&f.state.db)
                    .await
                    .unwrap()
                    .is_empty()
            );
            let saved = delivery(&f).await;
            assert_eq!(saved.state, "unknown");
            assert_eq!(saved.version, 4);
        } else {
            let leased = leased.unwrap();
            assert_eq!(leased.version, 5);
            assert!(
                channel::deliveries::lease(&f.state.db, &d.id)
                    .await
                    .unwrap()
                    .is_none()
            );
            let raw = f
                .state
                .db
                .collection::<Document>(DELIVERIES)
                .find_one(doc! {"_id":&d.id,
                "$expr":{"$and":[{"$gt":["$lease_expires_at","$$NOW"]},
                    {"$lte":["$lease_expires_at",{"$add":["$$NOW",180000]}]}]}})
                .await
                .unwrap();
            assert!(raw.is_some());
            // Exact predicate used by the old binary excludes a promoted row.
            assert_eq!(
                f.state
                    .db
                    .collection::<Document>(DELIVERIES)
                    .update_one(
                        doc! {"_id":&d.id,"version":4,"state":"preparing"},
                        doc! {"$set":{"state":"dispatching"}}
                    )
                    .await
                    .unwrap()
                    .matched_count,
                0
            );
            f.state
                .db
                .collection::<Document>(DELIVERIES)
                .update_one(
                    doc! {"_id":&d.id},
                    doc! {"$set":{"lease_expires_at":"invalid"}},
                )
                .await
                .unwrap();
            assert!(
                channel::deliveries::due(&f.state.db)
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert!(
                channel::deliveries::lease(&f.state.db, &d.id)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        f.cleanup().await;
    }
}

#[tokio::test]
async fn execution_result_idle_recovery_is_one_indexed_read() {
    let (f, _, _) = channel_turn_transport("result_idle_commands", "direct").await;
    channel::deliveries::ensure_indexes(&f.state.db)
        .await
        .unwrap();
    let (db, commands) = crate::services::durable_wake_tests::monitored(&f.state.db).await;
    assert!(channel::deliveries::due(&db).await.unwrap().is_empty());
    let counts = crate::services::durable_wake_tests::take(&commands);
    assert_eq!(counts.values().sum::<usize>(), 1);
    assert_eq!(counts.get(&format!("aggregate:{DELIVERIES}")), Some(&1));
    println!("EXECUTION_RESULT_IDLE_COMMANDS {counts:?}");
    let explain = f
        .state
        .db
        .run_command(doc! {"explain":{"aggregate":DELIVERIES,
        "pipeline":channel::deliveries::due_pipeline(),"cursor":{}},"verbosity":"queryPlanner"})
        .await
        .unwrap();
    let explain = serde_json::to_value(explain).unwrap();
    let winning = explain
        .pointer("/queryPlanner/winningPlan")
        .or_else(|| explain.pointer("/stages/0/$cursor/queryPlanner/winningPlan"))
        .unwrap();
    let explained = serde_json::to_string(winning).unwrap();
    assert!(!explained.contains("COLLSCAN"), "{explained}");
    assert!(explained.contains("IXSCAN"), "{explained}");
    println!("EXECUTION_RESULT_DUE_PLAN {explained}");
    f.cleanup().await;
}

#[tokio::test]
async fn execution_result_unsupported_plan_retires_without_provider_effect_or_retry() {
    let (f, row, _) = channel_turn_transport("result_invalid_plan", "direct").await;
    let server = local_result_platform(&f, "confirmed").await;
    let d = result_ready(&f, &row).await;
    f.state
        .db
        .collection::<Document>("assistant_messages")
        .update_one(
            doc! {"_id":&d.message_id},
            doc! {"$set":{"text":"Result paragraph.\n\n".repeat(20000)}},
        )
        .await
        .unwrap();
    crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id)
        .await
        .unwrap();
    assert_eq!(delivery(&f).await.state, "refused");
    assert!(
        channel::deliveries::due(&f.state.db)
            .await
            .unwrap()
            .is_empty()
    );
    crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id)
        .await
        .unwrap();
    assert!(server.received_requests().await.unwrap().is_empty());
    f.cleanup().await;
}

async fn lark_private_channel_turn(
    name: &str,
) -> (
    Fixture,
    AssistantConversation,
    String,
    String,
    wiremock::MockServer,
) {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let (mut f, previous) = assistant_for_cohort(name, true).await;
    channel::deliveries::ensure_indexes(&f.state.db)
        .await
        .unwrap();
    finish(&f, &previous, "Prior web turn").await;
    let id = Uuid::new_v4().to_string();
    let bot = Uuid::new_v4().to_string();
    let route = Uuid::new_v4().to_string();
    let thread = Uuid::new_v4().to_string();
    let event = Uuid::new_v4().to_string();
    let partition =
        crate::handlers::nyxbot::chats::direct_partition("oc_private_chat", "ou_owner", None);
    let now = bson::DateTime::now();
    let db = &f.state.db;
    let keys = &f.state.encryption_keys;
    let mut token_versions = Default::default();
    let field = channel_credential_continuity::TOKEN;
    credential_record_service::mark_version(&mut token_versions, keys, field);
    let token = channel_bot_record::encrypt(keys, &bot, &f.owner, field, "cli_app:cli_secret")
        .await
        .unwrap();
    db.collection::<Document>("channel_bots")
        .insert_one(doc! {
            "_id": &bot,
            "user_id": &f.owner,
            "platform": "lark",
            "platform_bot_id": "cli_app",
            "label": "Camera Lark bot",
            "platform_bot_username": "camera_bot",
            "webhook_registered": true,
            "webhook_secret_hash": "hash",
            "secret_context_versions": bson::to_bson(&token_versions).unwrap(),
            "bot_token_encrypted": bson::Binary {
                subtype: bson::spec::BinarySubtype::Generic,
                bytes: token,
            },
            "is_active": true,
            "status": "active",
            "created_at": now,
            "updated_at": now,
        })
        .await
        .unwrap();
    // Wildcard private route (`*`) matching the issue setup; concrete chat ID lives on channel_messages.
    db.collection::<Document>("channel_conversations")
        .insert_one(doc! {
            "_id": &route,
            "user_id": &f.owner,
            "channel_bot_id": &bot,
            "platform": "lark",
            "platform_conversation_id": "*",
            "platform_conversation_type": "private",
            "agent_api_key_id": &f.key,
            "is_active": true,
            "created_at": now,
            "updated_at": now,
        })
        .await
        .unwrap();
    let agent_key = channel_key::seal(keys, &id, &f.owner, &f.key, &f.raw)
        .await
        .unwrap();
    let mut versions = Default::default();
    credential_record_service::mark_version(&mut versions, keys, channel_key::FIELD);
    db.collection::<Document>("nyxbot_channels")
        .insert_one(doc! {
            "_id": &id,
            "user_id": &f.owner,
            "channel_bot_id": &bot,
            "platform": "lark",
            "bot_label": "Camera Lark bot",
            "status": "active",
            "transport": "direct",
            "route_api_key_id": &f.key,
            "route_id": &route,
            "agent_api_key_id": &f.key,
            "secret_context_versions": bson::to_bson(&versions).unwrap(),
            channel_key::FIELD: bson::Binary {
                subtype: bson::spec::BinarySubtype::Generic,
                bytes: agent_key,
            },
            "owner_sender_ids": ["ou_owner"],
            "agent_id": &previous.agent_id,
            "created_at": now,
            "updated_at": now,
        })
        .await
        .unwrap();
    db.collection::<Document>("nyxbot_threads")
        .insert_one(doc! {
            "_id": &thread,
            "user_id": &f.owner,
            "channel_id": &id,
            "partition": &partition,
            "conversation_id": &previous.id,
            "platform_chat_id": "oc_private_chat",
            "kind": "private",
            "owner_chat": true,
            "created_at": now,
            "updated_at": now,
        })
        .await
        .unwrap();
    let origin = ChannelOrigin {
        org_execution: None,
        native_event_id: None,
        thread: None,
        nyxbot_channel_id: id.clone(),
        partition: partition.clone(),
        platform: "lark".into(),
    };
    let inbound_id = format!("om_inbound_{}", Uuid::new_v4());
    let delivery = ChannelTurnDelivery {
        restart_owner_verified: false,
        notice_language: None,
        execution_source_bound: false,
        execution_owner_verified: true,
        sender_kind: Some(crate::models::channel_thread::ThreadSenderKind::Human),
        version: 1,
        state: "sent".into(),
        origin: origin.clone(),
        sender_id: "ou_owner".into(),
        guest: false,
        addressed: true,
        transport: "direct".into(),
        source_route_id: Some(route.clone()),
        source_route_api_key_id: Some(f.key.clone()),
        stream_deadline: Utc::now() + chrono::Duration::seconds(570),
        checked_at: Utc::now(),
        claim_id: None,
        target_context_version: None,
        target_ciphertext: None,
        target_expires_at: None,
    };
    db.collection::<Document>("nyxbot_events")
        .insert_one(doc! {
            "_id": &event,
            "channel_id": &id,
            "user_id": &f.owner,
            "partition": &partition,
            "event_id": &inbound_id,
            "relay_message_id": &inbound_id,
            "delivery": bson::to_bson(&delivery).unwrap(),
            "status": "running",
            "created_at": now,
            "expires_at": bson::DateTime::from_chrono(Utc::now() + chrono::Duration::hours(24)),
        })
        .await
        .unwrap();
    db.collection::<Document>("channel_messages")
        .insert_one(doc! {
            "_id": &inbound_id,
            "conversation_id": &route,
            "channel_bot_id": &bot,
            "user_id": &f.owner,
            "direction": "inbound",
            "platform": "lark",
            "platform_conversation_id": "oc_private_chat",
            "platform_message_id": "om_lark_msg_1",
            "sender_platform_id": "ou_owner",
            "agent_api_key_id": &f.key,
            "content_type": "text",
            "created_at": now,
        })
        .await
        .unwrap();

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/open-apis/auth/v3/tenant_access_token/internal"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                json!({"code": 0, "tenant_access_token": "tenant-tok", "expire": 7200}),
            ),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/open-apis/im/v1/images"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"code": 0, "data": {"image_key": "img_camera_1"}})),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/open-apis/im/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"code": 0, "data": {"message_id": "om_reply_1"}})),
        )
        .mount(&server)
        .await;
    crate::handlers::channel_relay::TEST_REPLY_ADAPTERS
        .lock()
        .unwrap()
        .insert(
            bot.clone(),
            std::sync::Arc::new(
                crate::services::channel_adapters::lark::LarkFamilyAdapter::media_test_adapter(
                    &server.uri(),
                    "lark",
                ),
            ),
        );

    let request = engine::TurnRequest {
        conversation_id: Some(previous.id.clone()),
        text: "Show me the latest front door camera snapshot".into(),
        acknowledgement_id: None,
        retry_of: None,
        attachment_ids: vec![],
        agent_id: None,
        model: None,
        access_mode: None,
    };
    let mut start: engine::TurnStart = (&request).into();
    start.origin = TurnOrigin::Channel;
    start.execution_enrollment = true;
    start.channel_event_id = Some(event.clone());
    start.reply_channel = Some(origin);
    refresh_test_replica_heartbeat(db).await;
    let row = engine::begin_turn(db, &f.owner, start, &f.state.encryption_keys)
        .await
        .unwrap();
    f.key = row.credential_api_key_id.clone();
    assert!(row.channel.is_none(), "specialist uses its home thread");
    assert!(row.reply_channel.is_some());
    assert!(
        row.active_turn
            .as_ref()
            .unwrap()
            .execution_task
            .as_ref()
            .unwrap()
            .channel_source
            .is_some()
    );
    (f, row, event, bot, server)
}

async fn continue_after_approved_card(
    f: &Fixture,
    turn1_row: &AssistantConversation,
) -> AssistantConversation {
    let db = &f.state.db;
    let card_id = Uuid::new_v4().to_string();
    let task = turn1_row
        .active_turn
        .as_ref()
        .unwrap()
        .execution_task
        .clone()
        .unwrap();
    let now = bson::DateTime::now();
    let expires = bson::DateTime::from_chrono(Utc::now() + chrono::Duration::minutes(15));
    db.collection::<Document>(crate::models::assistant_acknowledgement::COLLECTION_NAME)
        .insert_one(doc! {
            "_id": &card_id,
            "user_id": &f.owner,
            "conversation_id": &turn1_row.id,
            "api_key_id": &turn1_row.credential_api_key_id,
            "kind": "action",
            "status": "allowed",
            "confirmation": {
                "risk": "read",
                "reason": "policy",
            },
            "service_id": "camera-service",
            "service_slug": "camera",
            "service_name": "Camera",
            "tool_name": "nyxid.service_execution",
            "summary": "Read front door camera snapshot",
            "execution_task": bson::to_bson(&task).unwrap(),
            "eligibility_revision": turn1_row.member_use.eligibility_revision,
            "created_at": now,
            "decided_at": now,
            "decided_by": "user",
            "expires_at": expires,
        })
        .await
        .unwrap();
    finish(
        f,
        turn1_row,
        "Please approve the camera snapshot card in NyxID.",
    )
    .await;

    // Browser continuation after owner approves card: TurnOrigin::User + acknowledgement_id.
    let request = engine::TurnRequest {
        conversation_id: Some(turn1_row.id.clone()),
        text: "Continue with the approved action.".into(),
        acknowledgement_id: Some(card_id),
        retry_of: None,
        attachment_ids: vec![],
        agent_id: None,
        model: None,
        access_mode: None,
    };
    let start: engine::TurnStart = (&request).into();
    assert_eq!(start.origin, TurnOrigin::User);
    refresh_test_replica_heartbeat(db).await;
    let continued = engine::begin_turn(db, &f.owner, start, &f.state.encryption_keys)
        .await
        .unwrap();
    assert!(continued.reply_channel.is_none());
    assert_eq!(
        continued.active_turn.as_ref().unwrap().origin,
        TurnOrigin::User
    );
    continued
}

#[tokio::test]
async fn lark_private_continuation_after_approved_card_delivers_tool_image_before_text() {
    let (f, turn1_row, _event, bot, server) =
        lark_private_channel_turn("lark_continuation_image_delivery").await;
    let continued = continue_after_approved_card(&f, &turn1_row).await;

    // Produce a camera snapshot JPEG (chat_delivery: true) and a computer-use screenshot (chat_delivery: false).
    let jpeg_bytes = b"\xff\xd8\xff\xe0camera-snapshot-jpeg-bytes";
    let attached = engine::attach_routed_image(
        &f.state.db,
        &f.state.encryption_keys,
        &f.owner,
        &continued.id,
        "camera_snapshot",
        "image/jpeg",
        jpeg_bytes,
        true,
    )
    .await
    .unwrap()
    .expect("camera JPEG attached");
    let desktop = engine::attach_routed_image(
        &f.state.db,
        &f.state.encryption_keys,
        &f.owner,
        &continued.id,
        "Machine screenshot",
        "image/png",
        b"\x89PNGcomputer-use-screenshot",
        false,
    )
    .await
    .unwrap()
    .expect("computer-use screenshot attached");

    let (destination, supported) = crate::handlers::mcp_transport::resolved_image_destination(
        &f.state,
        &f.owner,
        &attached.routing,
    )
    .await;
    assert_eq!(
        destination,
        crate::handlers::mcp_transport::ImageNoteDestination::Chat {
            platform: "lark".into(),
            threads: 1,
        },
        "continuation turn tool image must know NyxID will send it to Lark"
    );
    assert!(supported, "Lark supports outbound image delivery");

    let continued = engine::get(&f.state.db, &f.owner, &continued.id)
        .await
        .unwrap();
    finish(&f, &continued, "Front door camera snapshot attached.").await;

    let d = delivery(&f).await;
    crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id)
        .await
        .unwrap();
    assert_eq!(delivery(&f).await.state, "confirmed");

    let requests = server.received_requests().await.unwrap();
    let image_uploads: Vec<_> = requests
        .iter()
        .filter(|req| req.url.path() == "/open-apis/im/v1/images")
        .collect();
    let messages: Vec<_> = requests
        .iter()
        .filter(|req| req.url.path() == "/open-apis/im/v1/messages")
        .collect();
    assert_eq!(
        image_uploads.len(),
        1,
        "camera JPEG must be uploaded once and computer-use screenshot must stay in app"
    );
    assert_eq!(
        messages.len(),
        2,
        "Lark must receive image message before text reply"
    );
    let first: Value = serde_json::from_slice(&messages[0].body).unwrap();
    let second: Value = serde_json::from_slice(&messages[1].body).unwrap();
    assert_eq!(first["msg_type"], "image");
    assert_eq!(first["receive_id"], "oc_private_chat");
    assert_eq!(second["msg_type"], "text");
    assert_eq!(second["receive_id"], "oc_private_chat");
    let text_content = second["content"].as_str().unwrap_or_default();
    assert!(text_content.contains("Front door camera snapshot attached."));
    assert!(
        !text_content.contains("Attachments are available in the NyxID thread."),
        "deliverable image should not emit text-only attachment fallback: {text_content}"
    );

    // v2 claim recorded for JPEG, none for computer-use screenshot.
    let claims = f
        .state
        .db
        .collection::<crate::models::nyxbot_image_delivery::NyxbotImageDelivery>(
            crate::models::nyxbot_image_delivery::COLLECTION_NAME,
        );
    let camera_claim = claims
        .find_one(doc! {"attachment_id": &attached.attachment.id})
        .await
        .unwrap()
        .expect("v2 claim must be written for delivered camera image");
    assert_eq!(
        camera_claim.state,
        crate::models::nyxbot_image_delivery::ImageDeliveryState::Sent
    );
    assert!(
        claims
            .find_one(doc! {"attachment_id": &desktop.attachment.id})
            .await
            .unwrap()
            .is_none(),
        "chat_delivery:false image must never be claimed for chat delivery"
    );

    // Re-running delivery must not resend either image or text.
    crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id)
        .await
        .unwrap();
    let after = server.received_requests().await.unwrap();
    assert_eq!(
        after
            .iter()
            .filter(|req| req.url.path() == "/open-apis/im/v1/images")
            .count(),
        1
    );
    assert_eq!(
        after
            .iter()
            .filter(|req| req.url.path() == "/open-apis/im/v1/messages")
            .count(),
        2
    );

    crate::handlers::channel_relay::TEST_REPLY_ADAPTERS
        .lock()
        .unwrap()
        .remove(&bot);
    f.cleanup().await;
}

#[tokio::test]
async fn lark_private_continuation_image_never_resends_uncertain_or_revoked() {
    // 1. Pre-existing uncertain v2 claim must never be resent on retry.
    let (f, turn1_row, _event, bot, server) =
        lark_private_channel_turn("lark_continuation_uncertain_claim").await;
    let continued = continue_after_approved_card(&f, &turn1_row).await;
    let attached = engine::attach_routed_image(
        &f.state.db,
        &f.state.encryption_keys,
        &f.owner,
        &continued.id,
        "camera_snapshot",
        "image/jpeg",
        b"\xff\xd8\xff\xe0uncertain-camera-bytes",
        true,
    )
    .await
    .unwrap()
    .unwrap();
    let audience = crate::services::channel_image_audience::resolve(
        &bot,
        "lark",
        "oc_private_chat",
        &crate::services::channel_platform::OutboundReply {
            text: None,
            metadata: None,
            attachments: vec![],
            reply_to_platform_message_id: Some("om_lark_msg_1".into()),
        },
    );
    let claim_id = crate::services::channel_image_delivery::image_delivery_id(
        &f.owner,
        &attached.attachment.id,
        &audience,
    );
    f.state
        .db
        .collection::<crate::models::nyxbot_image_delivery::NyxbotImageDelivery>(
            crate::models::nyxbot_image_delivery::COLLECTION_NAME,
        )
        .insert_one(crate::models::nyxbot_image_delivery::NyxbotImageDelivery {
            id: claim_id,
            user_id: f.owner.clone(),
            conversation_id: continued.id.clone(),
            attachment_id: attached.attachment.id.clone(),
            audience_key: audience,
            state: crate::models::nyxbot_image_delivery::ImageDeliveryState::Unknown,
            attempt: Some("prior-attempt".into()),
            code: None,
            created_at: Utc::now(),
            preparation: None,
        })
        .await
        .unwrap();
    let continued = engine::get(&f.state.db, &f.owner, &continued.id)
        .await
        .unwrap();
    finish(&f, &continued, "Snapshot ready.").await;
    let d = delivery(&f).await;
    crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id)
        .await
        .unwrap();
    let requests = server.received_requests().await.unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|req| req.url.path() == "/open-apis/im/v1/images")
            .count(),
        0,
        "uncertain prior v2 claim must never be resent"
    );
    assert_eq!(
        requests
            .iter()
            .filter(|req| req.url.path() == "/open-apis/im/v1/messages")
            .count(),
        1,
        "text still delivers once"
    );
    crate::handlers::channel_relay::TEST_REPLY_ADAPTERS
        .lock()
        .unwrap()
        .remove(&bot);
    f.cleanup().await;

    // 2. Cancelled execution task must refuse both image and text delivery.
    let (f, turn1_row, _event, bot, server) =
        lark_private_channel_turn("lark_continuation_revoked_authority").await;
    let continued = continue_after_approved_card(&f, &turn1_row).await;
    engine::attach_routed_image(
        &f.state.db,
        &f.state.encryption_keys,
        &f.owner,
        &continued.id,
        "camera_snapshot",
        "image/jpeg",
        b"\xff\xd8\xff\xe0revoked-camera-bytes",
        true,
    )
    .await
    .unwrap()
    .unwrap();
    let continued = engine::get(&f.state.db, &f.owner, &continued.id)
        .await
        .unwrap();
    finish(&f, &continued, "Snapshot ready.").await;
    let d = delivery(&f).await;
    let root_collection =
        crate::services::execution_permission_dispatch::tasks::collection(&d.task.task);
    f.state
        .db
        .collection::<Document>(root_collection)
        .update_one(
            doc! {"_id": &d.task.task.root_id},
            doc! {"$set": {"execution_task.cancelled": true}},
        )
        .await
        .unwrap();
    crate::handlers::nyxbot::execution_delivery::process(&f.state, &d.id)
        .await
        .unwrap();
    assert_eq!(delivery(&f).await.state, "refused");
    assert!(
        server.received_requests().await.unwrap().is_empty(),
        "cancelled task must not upload image or send text"
    );
    crate::handlers::channel_relay::TEST_REPLY_ADAPTERS
        .lock()
        .unwrap()
        .remove(&bot);
    f.cleanup().await;
}

/// Constructor-level regression with two independently admitted channel sources.
/// A pending review retains the original task; the later live owner turn is the
/// product assignment constructor's parent. The child shell tests source capture,
/// not delegation admission or a synthetic decision-event transition.
#[tokio::test]
async fn migration_channel_supervisor_assignment_constructor_retains_independent_proofs() {
    use crate::models::assistant_conversation::AgentRole;
    use crate::services::supervisor_write;

    let (f, original, original_event) =
        channel_turn("migration_channel_assignment_constructor", true).await;
    let task = original
        .active_turn
        .as_ref()
        .unwrap()
        .execution_task
        .clone()
        .unwrap();
    let root_source = task.channel_source.as_ref().unwrap();
    assert!(!root_source.audience_label.is_empty());
    let (status, _) = write_call(&f).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let waiting = channel_proposal(&f).await;
    assert_eq!(waiting.status, "pending");
    assert_eq!(proposals::proposal(&waiting).unwrap().task, task);
    finish(&f, &original, "Original task waits").await;
    tasks::check(&f.state.db, &task).await.unwrap();
    let parent = another_channel_turn_with_context(&f, &original, &original_event, true).await;
    let later_source = parent
        .active_turn
        .as_ref()
        .unwrap()
        .execution_task
        .as_ref()
        .unwrap()
        .channel_source
        .as_ref()
        .unwrap()
        .clone();
    assert_ne!(root_source.event_id, later_source.event_id);
    assert_ne!(root_source.original_turn_id, later_source.original_turn_id);
    let assigning = parent.active_turn.as_ref().unwrap();
    assert_eq!(assigning.origin, TurnOrigin::Channel);
    let later_task = assigning.execution_task.as_ref().unwrap();
    assert_ne!(later_task.task, task.task);
    tasks::check(&f.state.db, later_task).await.unwrap();
    let chat = acks::chat_for_conversation(&f.state.db, &parent)
        .await
        .unwrap()
        .unwrap();
    let causal = supervisor_write::parent(&chat).unwrap();
    // assign only mutates the engine's not-yet-persisted child. A child shell is
    // sufficient to exercise that constructor without launching another model.
    let mut child = parent.clone();
    child.id = Uuid::new_v4().to_string();
    child.role = AgentRole::Subagent;
    let turn = child.active_turn.as_mut().unwrap();
    turn.origin = TurnOrigin::Orchestrator;
    turn.report_to = Some(parent.id.clone());
    turn.execution_task = Some(task.clone());
    turn.channel_event_id = None;
    turn.channel_context = None;
    turn.supervisor_source = None;
    let mut tx = f.state.db.client().start_session().await.unwrap();
    tx.start_transaction().await.unwrap();
    supervisor_write::assign(&f.state.db, &mut tx, &mut child, Some(&causal))
        .await
        .unwrap();
    tx.commit_transaction().await.unwrap();
    let assigned = child
        .active_turn
        .as_ref()
        .unwrap()
        .supervisor_source
        .as_ref()
        .unwrap();
    assert_eq!(assigned.channel.event_id, later_source.event_id);
    assert_eq!(
        assigned.channel.original_turn_id,
        later_source.original_turn_id
    );
    assert_eq!(assigned.assigning_turn, assigning.turn_id);
    assert_eq!(assigned.channel.original_turn_id, assigned.assigning_turn);
    assert_ne!(assigned.assigning_turn, root_source.original_turn_id);
    assert_ne!(assigned.channel.policy_digest, root_source.policy_digest);
    assert_ne!(assigned.channel.expires_at, root_source.expires_at);
    assert!(assigned.channel.audience_label.is_empty());
    assert_eq!(
        child.active_turn.as_ref().unwrap().execution_task.as_ref(),
        Some(&task)
    );
    tasks::check(&f.state.db, &task).await.unwrap();
    channel::validate_supervisor(&f.state.db, &mut tx, &assigned.channel, false)
        .await
        .unwrap();
    // Each proof's own deadline and event binding remains mandatory.
    let mut expired_assignment = assigned.channel.clone();
    expired_assignment.expires_at = Utc::now() - chrono::Duration::seconds(1);
    assert!(
        channel::validate_supervisor(&f.state.db, &mut tx, &expired_assignment, false)
            .await
            .is_err()
    );
    let mut expired_task = task.clone();
    expired_task.hard_deadline = Utc::now() - chrono::Duration::seconds(1);
    assert!(tasks::check(&f.state.db, &expired_task).await.is_err());
    let mut drift = assigned.channel.clone();
    drift.original_turn_id = root_source.original_turn_id.clone();
    assert!(
        channel::validate_supervisor(&f.state.db, &mut tx, &drift, false)
            .await
            .is_err()
    );
    // Revoking the root event leaves the later assignment proof independently
    // readable; it still revokes this task and cannot substitute that proof.
    f.state.db.collection::<Document>("nyxbot_events").update_one(
        doc! {"_id":&root_source.event_id},
        doc! {"$set":{"expires_at":bson::DateTime::from_chrono(Utc::now()-chrono::Duration::seconds(1))}}
    ).await.unwrap();
    assert!(tasks::check(&f.state.db, &task).await.is_err());
    channel::validate_supervisor(&f.state.db, &mut tx, &assigned.channel, false)
        .await
        .unwrap();
    assert!(f.server.received_requests().await.unwrap().is_empty());
    finish(&f, &parent, "Constructor regression complete").await;
    f.cleanup().await;
}
