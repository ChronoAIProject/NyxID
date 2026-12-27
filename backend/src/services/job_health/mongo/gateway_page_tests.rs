use super::*;
use crate::{
    handlers::nyxbot::check_deliveries,
    models::{
        nyxbot_channel::{COLLECTION_NAME as CHANNELS, THREADS_COLLECTION_NAME as THREADS},
        org_membership::OrgRole,
        user::UserType,
    },
    services::feature_flag_service::NYXBOT_THREAD_FOLLOW_FLAG_KEY,
};

fn route(i: usize, platform: &str) -> Document {
    let now = bson::DateTime::now();
    doc! {"_id":id(i),"user_id":id(i),"platform":platform,"bot_label":"test","channel_bot_id":id(i),
    "transport":"gateway","status":"active","route_api_key_id":id(i),"route_id":id(i),
    "gateway_channel_id":id(i),"gateway_bot_mentions":{"checked_at":now},
    "gateway_no_progress":true,"created_at":now,"updated_at":now}
}

fn chat(i: usize) -> Document {
    let now = bson::DateTime::now();
    doc! {"_id":id(i),"user_id":id(i),"channel_id":id(i),"partition":id(i),"kind":"group",
    "platform_chat_id":id(i),"created_at":now,"updated_at":now}
}

#[tokio::test]
async fn gateway_delivery_reads_quiet_routes_in_pages() {
    for (case, platform, limit) in [
        ("relay", "telegram", 7),
        ("source", "telegram", 6),
        ("native", "discord", 9),
        ("threads", "lark", 9),
        ("org", "telegram", 10),
    ] {
        let db = database("gateway_pages").await;
        let state = t::test_app_state(db.clone());
        let org = id(500);
        flag(&db, NYXBOT_THREAD_FOLLOW_FLAG_KEY, true).await;
        db.collection("users")
            .insert_one(t::test_user(&org, UserType::Org))
            .await
            .unwrap();
        budget(DbJob::ChannelDelivery, check_deliveries(&state), 1)
            .await
            .unwrap();
        for (from, to) in [(0, 1), (1, 100), (100, 300)] {
            let now = bson::DateTime::now();
            add(
                &db,
                "channel_bots",
                (from..to).map(|i| {
                    let mut b = bot(i, platform);
                    if case == "org" {
                        b.insert("user_id", &org);
                    }
                    b
                }),
            )
            .await;
            if case == "org" {
                db.collection("org_memberships")
                    .insert_many(
                        (from..to).map(|i| t::test_membership(&org, &id(i), OrgRole::Admin, None)),
                    )
                    .await
                    .unwrap();
                add(
                    &db,
                    "assistant_agents",
                    (from..to).map(|i| doc! {"_id":id(i),"user_id":&org,"kind":"specialist"}),
                )
                .await;
            }
            add(&db, THREADS, (from..to).map(chat)).await;
            add(&db, CHANNELS, (from..to).map(|i| {
                let mut row = route(i,platform);
                match case {
                    // With a channel ID, native status polling is always due.
                    "source" => {
                        row.remove("gateway_channel_id");
                        row.insert("gateway_source", doc!{"type":"telegram"});
                    }
                    "native" => {
                        row.remove("gateway_channel_id");
                        row.insert("gateway_source", doc!{"type":"discord","bot_id":id(i)});
                        row.insert("binding_id",id(i));
                        row.insert("gateway_intake",doc!{"binding_id":id(i),"last_inbound_at":now});
                    }
                    "threads" => {
                        row.insert("gateway_bot_id","ou_bot");
                        row.insert("gateway_threads",doc!{"checked_at":now,"supported":true,"enabled":true,"version":1,"follow_chat_ids":[id(i)]});
                    }
                    "org" => {
                        row.insert("bot_owner_id",&org);
                        row.insert("agent_id",id(i));
                        row.insert("org_specialist",doc!{"version":1,"org_id":&org,"revision":id(i)});
                    }
                    _ => {}
                }
                row
            })).await;
            eprintln!("gateway {case} {to}");
            budget(DbJob::ChannelDelivery, check_deliveries(&state), limit)
                .await
                .unwrap();
        }
        db.drop().await.unwrap();
    }
}

async fn gateway(db: &Database) -> wiremock::MockServer {
    use crate::models::downstream_service::{COLLECTION_NAME, test_helpers::dummy_service};
    let server = wiremock::MockServer::start().await;
    let mut service = dummy_service();
    service.id = id(501);
    service.slug = "cmaeg".into();
    service.requires_user_credential = false;
    service.service_category = "internal".into();
    service.base_url = server.uri();
    db.collection(COLLECTION_NAME)
        .insert_one(service)
        .await
        .unwrap();
    server
}

#[tokio::test]
async fn gateway_delivery_polls_every_native_source_and_refreshes_discovery_during_backoff() {
    use wiremock::{
        Mock, ResponseTemplate,
        matchers::{method, path},
    };
    let db = database("gateway_discovery").await;
    let state = t::test_app_state(db.clone());
    let server = gateway(&db).await;
    let channels = db.collection::<Document>(CHANNELS);
    Mock::given(method("GET"))
        .and(path("/channel-capabilities"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"source_features":["native_bot_mentions_v1"]})),
        )
        .expect(2)
        .mount(&server)
        .await;
    for (i, platform) in [
        "telegram", "discord", "telegram", "lark", "feishu", "telegram",
    ]
    .into_iter()
    .enumerate()
    {
        let mut row = route(i, platform);
        row.insert(
            "gateway_groups_retry_at",
            bson::DateTime::from_chrono(chrono::Utc::now() + chrono::Duration::hours(1)),
        );
        match i {
            0 => {
                row.insert("gateway_source", doc! {"type":"telegram"});
            }
            1 => {
                row.insert("gateway_source", doc! {"type":"discord","bot_id":id(i)});
            }
            2 => {
                row.remove("gateway_bot_mentions");
            }
            3 | 4 => {
                row.insert("gateway_bot_id", "ou_bot");
                if i == 4 {
                    row.insert(
                        "gateway_threads",
                        doc! {"checked_at":bson::DateTime::from_millis(0)},
                    );
                }
            }
            _ => {
                row.insert(
                    "gateway_bot_mentions",
                    doc! {"checked_at":bson::DateTime::from_millis(0)},
                );
            }
        }
        if matches!(i, 0 | 1 | 3 | 4) {
            Mock::given(method("GET")).and(path(format!("/channels/{}",id(i)))).respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "version":2,"thread_contract_versions":[1],"native_discord_activation":{"state":"selected"}
                }))
            ).expect(if i<2 {2u64} else {1}).mount(&server).await;
        }
        channels.insert_one(row).await.unwrap();
        db.collection("channel_bots")
            .insert_one(bot(i, platform))
            .await
            .unwrap();
    }
    check_deliveries(&state).await.unwrap();
    for (i, changed) in [
        (
            1,
            doc! {"gateway_native_activation":"selected","delivery_status":"unconfirmed"},
        ),
        (2, doc! {"gateway_bot_mentions.supported":true}),
        (3, doc! {"gateway_threads.supported":true}),
        (4, doc! {"gateway_threads.supported":true}),
        (5, doc! {"gateway_bot_mentions.supported":true}),
    ] {
        let mut filter = changed;
        filter.insert("_id", id(i));
        assert!(channels.find_one(filter).await.unwrap().is_some(), "{i}");
    }
    assert_eq!(server.received_requests().await.unwrap().len(), 6);
    check_deliveries(&state).await.unwrap();
    server.verify().await;
    db.drop().await.unwrap();
}

#[tokio::test]
async fn gateway_delivery_detects_policy_changes_and_retries_only_when_due() {
    use wiremock::{Mock, ResponseTemplate, matchers::method};
    let db = database("gateway_policy").await;
    let state = t::test_app_state(db.clone());
    let server = gateway(&db).await;
    Mock::given(method("PUT"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    let channels = db.collection::<Document>(CHANNELS);
    let now = bson::DateTime::now();
    flag(&db, NYXBOT_THREAD_FOLLOW_FLAG_KEY, true).await;
    let reasons = [
        "answer all",
        "chat listens",
        "channel listens",
        "mention identity",
        "proof missing",
        "flag enabled",
        "expired child",
        "explicit exclusion",
        "new child",
        "unsupported",
        "retry due",
        "retry pending",
    ];
    for (i, reason) in reasons.iter().enumerate() {
        let platform = if (5..=9).contains(&i) {
            "lark"
        } else {
            "telegram"
        };
        let mut b = bot(i, platform);
        let mut row = route(i, platform);
        row.insert("gateway_version", 1_i64);
        if platform == "lark" {
            row.insert("gateway_bot_id", "ou_bot");
            row.insert(
                "gateway_threads",
                doc! {"checked_at":now,"supported":true,"version":1,"enabled":true},
            );
        }
        let mut parent = chat(i);
        match *reason {
            "answer all" => {
                parent.insert("reply_mode", "all");
            }
            "chat listens" => {
                parent.insert("listen_only", true);
            }
            "channel listens" => {
                row.insert("listen_only", true);
            }
            "mention identity" => {
                row.insert(
                    "gateway_bot_mentions",
                    doc! {"supported":true,"checked_at":now},
                );
                b.insert("platform_bot_id", "12345");
                b.insert("platform_bot_username", "@test_bot");
            }
            "proof missing" => {
                row.insert("gateway_no_progress", false);
            }
            "flag enabled" => {
                row.get_document_mut("gateway_threads")
                    .unwrap()
                    .insert("enabled", false);
            }
            "expired child" | "new child" => {
                let expires = if i == 6 {
                    row.get_document_mut("gateway_threads")
                        .unwrap()
                        .insert("follow_chat_ids", vec![id(i)]);
                    bson::DateTime::from_millis(0)
                } else {
                    bson::DateTime::from_chrono(chrono::Utc::now() + chrono::Duration::hours(1))
                };
                parent.insert(
                    "record_scope",
                    crate::services::channel_thread_follow_service::SCOPE,
                );
                parent.insert("follow_state", "active");
                parent.insert("follow_expires_at", expires);
            }
            "explicit exclusion" => {
                parent.insert("threads", "off");
            }
            "unsupported" => {
                row.get_document_mut("gateway_threads")
                    .unwrap()
                    .insert("supported", false);
            }
            "retry due" | "retry pending" => {
                row.insert("gateway_groups", "all");
                let retry = if i == 10 {
                    bson::DateTime::from_millis(0)
                } else {
                    bson::DateTime::from_chrono(chrono::Utc::now() + chrono::Duration::hours(1))
                };
                row.insert("gateway_groups_retry_at", retry);
            }
            _ => unreachable!(),
        }
        if matches!(i, 0 | 1 | 6 | 7 | 8) {
            db.collection(THREADS).insert_one(parent).await.unwrap();
        }
        channels.insert_one(row).await.unwrap();
        db.collection("channel_bots").insert_one(b).await.unwrap();
    }
    check_deliveries(&state).await.unwrap();
    let sent = server.received_requests().await.unwrap();
    for (i, reason) in reasons.iter().enumerate() {
        let path = format!("/channels/{}", id(i));
        assert_eq!(
            sent.iter()
                .filter(|r| r.method == "PUT" && r.url.path() == path)
                .count(),
            usize::from(i != 11),
            "{reason}"
        );
    }
    assert_eq!(
        channels
            .count_documents(doc! {"gateway_groups_retry_at":{"$gt":now}})
            .await
            .unwrap(),
        reasons.len() as u64
    );
    budget(DbJob::ChannelDelivery, check_deliveries(&state), 6)
        .await
        .unwrap();
    assert_eq!(server.received_requests().await.unwrap().len(), sent.len());
    db.drop().await.unwrap();
}

#[tokio::test]
async fn gateway_delivery_finds_lost_and_redirected_messages_during_policy_backoff() {
    let db = database("gateway_messages").await;
    t::init_test_audit_chain_hmac_key();
    let state = t::test_app_state(db.clone());
    let channels = db.collection::<Document>(CHANNELS);
    let ago =
        |secs| bson::DateTime::from_chrono(chrono::Utc::now() - chrono::Duration::seconds(secs));
    add(&db, "channel_bots", (0..100).map(|i| bot(i, "telegram"))).await;
    add(
        &db,
        CHANNELS,
        (0..100).map(|i| {
            let mut row = route(i, "telegram");
            row.insert("delivery_seen_at", ago(300));
            row.insert("gateway_groups_retry_at", ago(-600));
            row
        }),
    )
    .await;
    add(&db,"channel_messages",(98..100).map(|i|doc!{"_id":id(i),"user_id":id(i),"channel_bot_id":id(i),
        "conversation_id":if i==98 {id(i)} else {id(900)},"sender_platform_id":"7","platform_conversation_id":"7",
        "platform":"telegram","direction":"inbound","content_type":"text","callback_status":"delivered","created_at":ago(180)})).await;
    check_deliveries(&state).await.unwrap();
    for (i, error) in [(98, "not_received"), (99, "routed_elsewhere")] {
        assert!(
            channels
                .find_one(doc! {"_id":id(i),"delivery_error":error})
                .await
                .unwrap()
                .is_some(),
            "{error}"
        );
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn gateway_delivery_rechecks_organization_access_before_any_release() {
    let db = database("gateway_org").await;
    t::init_test_audit_chain_hmac_key();
    let state = t::test_app_state(db.clone());
    let channels = db.collection::<Document>(CHANNELS);
    let org = id(9);
    db.collection("users")
        .insert_one(t::test_user(&org, UserType::Org))
        .await
        .unwrap();
    db.collection("org_memberships")
        .insert_many((0..4).map(|i| t::test_membership(&org, &id(i), OrgRole::Admin, None)))
        .await
        .unwrap();
    for i in 0..4 {
        let mut row = route(i, "telegram");
        row.insert("bot_owner_id", &org);
        row.remove("gateway_channel_id");
        let mut b = bot(i, "telegram");
        b.insert("user_id", &org);
        if i == 1 {
            row.insert("agent_id", id(i));
            row.insert(
                "org_specialist",
                doc! {"version":1,"org_id":&org,"revision":id(i)},
            );
        }
        if i == 2 {
            b.insert("platform_profile_id", id(20));
        }
        if i == 3 {
            row.insert("gateway_no_progress", false);
        }
        db.collection("channel_bots").insert_one(b).await.unwrap();
        channels.insert_one(row).await.unwrap();
    }
    db.collection::<Document>("org_memberships")
        .update_one(
            doc! {"member_user_id":id(0)},
            doc! {"$set":{"role":"member"}},
        )
        .await
        .unwrap();
    check_deliveries(&state).await.unwrap();
    for i in 0..3 {
        assert!(
            channels
                .find_one(doc! {"_id":id(i),"last_error":"org_access_lost","status":"failed"})
                .await
                .unwrap()
                .is_some(),
            "{i}"
        );
    }
    assert!(
        channels
            .find_one(
                doc! {"_id":id(3),"status":"active","gateway_groups_retry_at":{"$type":"date"}}
            )
            .await
            .unwrap()
            .is_some()
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn gateway_delivery_checks_other_routes_when_a_chat_cannot_be_read() {
    let db = database("gateway_fallback").await;
    let state = t::test_app_state(db.clone());
    let channels = db.collection::<Document>(CHANNELS);
    let now = bson::DateTime::now();
    flag(&db, NYXBOT_THREAD_FOLLOW_FLAG_KEY, true).await;
    for i in 0..2 {
        let mut row = route(i, "lark");
        row.insert("gateway_bot_id", "ou_bot");
        row.insert(
            "gateway_threads",
            doc! {"checked_at":now,"supported":true,"version":1,"enabled":true},
        );
        let mut settings = chat(i);
        if i == 0 {
            settings.insert("threads", false);
        }
        channels.insert_one(row).await.unwrap();
        db.collection(THREADS).insert_one(settings).await.unwrap();
        db.collection("channel_bots")
            .insert_one(bot(i, "lark"))
            .await
            .unwrap();
    }
    check_deliveries(&state).await.unwrap();
    assert_eq!(
        channels
            .count_documents(doc! {"delivery_checked_at":{"$type":"date"},"status":"active"})
            .await
            .unwrap(),
        2
    );
    assert!(
        channels
            .find_one(doc! {"_id":id(0),"gateway_groups_retry_at":null})
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        channels
            .find_one(doc! {"_id":id(1),"gateway_groups_retry_at":{"$gt":now}})
            .await
            .unwrap()
            .is_some()
    );
    db.drop().await.unwrap();
}
