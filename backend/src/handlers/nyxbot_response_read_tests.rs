use super::*;
use crate::services::nyxbot_response_read as read;
use http_body_util::BodyExt;

async fn advertised(f: &Fixture) {
    relay_responses::clear_capabilities(&f.gateway.uri());
    Mock::given(method("GET"))
        .and(path("/channel-capabilities"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                json!({"relay_authoring":{"response_recovery_providers":["nyxbot"]}}),
            ),
        )
        .mount(&f.gateway)
        .await;
}
fn metadata(body: &mut Value, event: &str) {
    body["metadata"] = json!({"cmaeg.channel":&sha256_hex("cmaeg1.ch.test")[..16],
        "cmaeg.event":event,"cmaeg.partition":"0123456789abcdef","cmaeg.actor":"human"});
}
fn frames(text: &str) -> Vec<Value> {
    text.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|data| serde_json::from_str(data).ok())
        .collect()
}
async fn first(body: &mut axum::body::Body) -> String {
    String::from_utf8(
        body.frame()
            .await
            .unwrap()
            .unwrap()
            .into_data()
            .unwrap()
            .to_vec(),
    )
    .unwrap()
}

// Ported from CMA develop@0af4dcb3947097b5d36337963d51e2b94d7d0804:
// providers/frozen.rs::submit_frozen and recovery.rs::RecoveryIdentity::snapshot.
fn submit_frozen_fixture(
    status: StatusCode,
    headers: &HeaderMap,
    prefix: &str,
    metadata: &Value,
) -> Value {
    assert_eq!(status, StatusCode::OK);
    assert!(prefix.len() <= 1024 * 1024);
    assert_eq!(headers.get_all("x-cma-response-id").iter().count(), 1);
    assert_eq!(
        headers["content-type"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .trim(),
        "text/event-stream"
    );
    assert!(prefix.lines().any(|line| line == "id: 0"));
    assert!(prefix.lines().any(|line| line == "event: response.created"));
    let frame = frames(prefix).remove(0);
    assert_eq!(frame["type"], "response.created");
    assert_eq!(frame["sequence_number"].as_u64(), Some(0));
    let response = &frame["response"];
    assert_eq!(response["status"], "queued");
    assert_eq!(
        response["id"],
        headers["x-cma-response-id"].to_str().unwrap()
    );
    assert_eq!(response["object"], "response");
    assert!(response["output"].is_array());
    let id = response["conversation"]["id"].as_str().unwrap();
    assert!(!id.is_empty() && id.len() <= 512 && id != "." && id != "..");
    assert!(!id.bytes().any(|b| b.is_ascii_control()));
    assert_eq!(&response["metadata"], metadata);
    response.clone()
}
async fn snapshot(f: &Fixture, id: &str) -> Value {
    let response =
        native_responses::snapshot(State(f.state.clone()), Path(id.into()), bearer(&f.key)).await;
    assert_eq!(response.status(), StatusCode::OK);
    serde_json::from_str(&body_text(response).await).unwrap()
}
async fn terminal(f: &Fixture, id: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let value = snapshot(f, id).await;
            if value["status"] == "completed" {
                break value;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn response_read_2588_live_consumer_preserves_text_marker_and_completion() {
    let f = Box::pin(Fixture::with_output(
        "response_read_live",
        false,
        pretool_output(GATEWAY_LINK_REPLY),
    ))
    .await;
    advertised(&f).await;
    let (mut request, event) = f
        .input("live answer", ThreadAddress::Mention, false, true)
        .await;
    metadata(&mut request, &event);
    let response = Box::pin(respond(&f.state, &f.key, &request, &event)).await;
    let status = response.status();
    let headers = response.headers().clone();
    let mut body = response.into_body();
    let prefix = first(&mut body).await;
    let accepted = submit_frozen_fixture(status, &headers, &prefix, &request["metadata"]);
    assert_eq!(accepted["thread_reply"], true);
    let rest = String::from_utf8(body.collect().await.unwrap().to_bytes().to_vec()).unwrap();
    assert_gateway_link_frames(&frames(&rest));
    let id = accepted["id"].as_str().unwrap();
    let completed = terminal(&f, id).await;
    assert_eq!(completed["output"], json!([]));
    assert_eq!(completed["conversation"], accepted["conversation"]);
    assert_eq!(completed["metadata"], accepted["metadata"]);
    let raw: bson::Document = f
        .state
        .db
        .collection(EVENTS)
        .find_one(doc! {"channel_id":&f.row.id,"event_id":&event})
        .await
        .unwrap()
        .unwrap();
    assert!(!raw.contains_key("gateway_response_id"));
    assert!(!raw.contains_key("gateway_replay_claimed"));
    assert_eq!(
        raw.get_document("delivery")
            .unwrap()
            .get_str("state")
            .unwrap(),
        "streamed"
    );
    assert!(!raw.to_string().contains("booking.example"));
}

#[tokio::test]
async fn response_read_2588_replica_acceptance_lifecycle_and_fifo_receipt() {
    replica_fifo(false).await;
}

#[tokio::test]
async fn accepted_answer_delayed_submission_reuses_body_and_target() {
    replica_fifo(true).await;
}

async fn replica_fifo(primary: bool) {
    use std::sync::atomic::{AtomicBool, Ordering};
    let f = Box::pin(Fixture::with_output(
        "response_read_replica",
        false,
        pretool_output(GATEWAY_LINK_REPLY),
    ))
    .await;
    if primary {
        advertise_primary(&f).await;
    } else {
        advertised(&f).await;
    }
    let route = if primary {
        "/reply-targets/cmaeg1.rt.read/accepted-answer"
    } else {
        "/reply-targets/cmaeg1.rt.read/messages"
    };
    let parent_completed = Arc::new(AtomicBool::new(false));
    Mock::given(method("POST")).and(path("/events/cmaeg1.ev.sealed-reference/reply-target"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"reply_target_ref":"cmaeg1.rt.read", "expires_at":(Utc::now()+ChronoDuration::hours(23)).timestamp()})))
        .mount(&f.gateway).await;
    let gate = parent_completed.clone();
    Mock::given(method("POST"))
        .and(path(route))
        .respond_with(move |_: &wiremock::Request| {
            if gate.load(Ordering::SeqCst) {
                ResponseTemplate::new(200)
                    .set_body_json(json!({"delivery":{"outcome":"confirmed"}}))
            } else {
                ResponseTemplate::new(409)
                    .insert_header("Retry-After", "180")
                    .set_body_json(json!({"detail":"routed_reply_in_progress"}))
            }
        })
        .mount(&f.gateway)
        .await;
    let (mut request, event) = f
        .input("replica answer", ThreadAddress::Mention, false, true)
        .await;
    metadata(&mut request, &event);
    let blocked = f.calls.lock().await;
    let response = Box::pin(respond(&f.state, &f.key, &request, &event)).await;
    let status = response.status();
    let headers = response.headers().clone();
    let mut body = response.into_body();
    let accepted = submit_frozen_fixture(
        status,
        &headers,
        &first(&mut body).await,
        &request["metadata"],
    );
    let id = accepted["id"].as_str().unwrap();
    drop(body);
    assert_eq!(snapshot(&f, id).await["status"], "in_progress");
    let running = native_responses::events(
        State(f.state.clone()),
        Path(id.into()),
        axum::extract::Query(native_responses::Cursor {
            starting_after: None,
        }),
        bearer(&f.key),
    )
    .await;
    assert_eq!(running.status(), StatusCode::OK);
    let mut body = running.into_body();
    let created = first(&mut body).await;
    let progress = first(&mut body).await;
    assert_eq!(frames(&created)[0]["sequence_number"], 0);
    assert_eq!(
        frames(&created)[0]["response"]["thread_reply"],
        accepted["thread_reply"]
    );
    assert_eq!(frames(&progress)[0]["sequence_number"], 1);
    assert!(
        tokio::time::timeout(Duration::from_millis(80), body.frame())
            .await
            .is_err()
    );
    drop(body);
    let repeated = Box::pin(respond(&f.state, &f.key, &request, &event)).await;
    assert_eq!(repeated.status(), StatusCode::OK);
    let mut repeated = repeated.into_body();
    assert_eq!(
        frames(&first(&mut repeated).await)[0]["response"]["metadata"],
        request["metadata"]
    );
    drop(repeated);
    drop(blocked);
    let completed = terminal(&f, id).await;
    assert_eq!(completed["output"], json!([]));
    assert!(!completed.to_string().contains("booking.example"));
    assert_eq!(completed["conversation"], accepted["conversation"]);
    let saved: NyxbotEvent = f
        .state
        .db
        .collection(EVENTS)
        .find_one(doc! {"channel_id":&f.row.id,"event_id":&event})
        .await
        .unwrap()
        .unwrap();
    assert!(
        !relay_responses::claim_event_replay(&f.state.db, &f.row, &saved.id)
            .await
            .unwrap()
    );
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            late_delivery::process(&f.state, &saved.id).await;
            let row: NyxbotEvent = f
                .state
                .db
                .collection(EVENTS)
                .find_one(doc! {"_id":&saved.id})
                .await
                .unwrap()
                .unwrap();
            if row.delivery.as_ref().unwrap().state == "unknown" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    let sends = |requests: Vec<wiremock::Request>| {
        requests
            .into_iter()
            .filter(|r| r.url.path() == route)
            .collect::<Vec<_>>()
    };
    let first_send = sends(f.gateway.received_requests().await.unwrap()).remove(0);
    let message = first_send.body_json::<Value>().unwrap();
    let message = if primary {
        assert_eq!(message["response_id"], id);
        assert_eq!(message["item_id"], format!("msg_{id}"));
        let raw = f
            .state
            .db
            .collection::<bson::Document>(EVENTS)
            .find_one(doc! {"_id":&saved.id})
            .await
            .unwrap()
            .unwrap();
        let due = raw
            .get_document("delivery")
            .unwrap()
            .get_datetime("receipt_due_at")
            .unwrap()
            .to_chrono();
        assert!(due > Utc::now() + ChronoDuration::seconds(160));
        &message["message"]
    } else {
        &message
    };
    assert_eq!(message["thread_reply"], true);
    assert_eq!(message["text"], GATEWAY_LINK_REPLY);
    // The mock gateway closes only a parent accepted by submit_frozen whose
    // provider read is terminal. Its automatic replay has no chat effect.
    parent_completed.store(
        snapshot(&f, id).await["status"] == "completed",
        Ordering::SeqCst,
    );
    f.state
        .db
        .collection::<bson::Document>(EVENTS)
        .update_one(
            doc! {"_id":&saved.id},
            doc! {"$set":{"delivery.receipt_due_at":bson::DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    late_delivery::sweep(&f.state).await.unwrap();
    let sent: NyxbotEvent = f
        .state
        .db
        .collection(EVENTS)
        .find_one(doc! {"_id":&saved.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(sent.delivery.unwrap().state, "sent");
    let requests = sends(f.gateway.received_requests().await.unwrap());
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].body, first_send.body);
    assert_eq!(
        requests[1].headers.get("idempotency-key"),
        first_send.headers.get("idempotency-key")
    );
    for after in [None, Some("0"), Some("1"), Some("2")] {
        let response = native_responses::events(
            State(f.state.clone()),
            Path(id.into()),
            axum::extract::Query(native_responses::Cursor {
                starting_after: after.map(str::to_owned),
            }),
            bearer(&f.key),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = body_text(response).await;
        let actual = frames(&body);
        let start = after.map_or(0, |n| n.parse::<usize>().unwrap() + 1);
        assert_eq!(actual.len(), 3 - start);
        if start < 3 {
            assert_eq!(actual.last().unwrap()["response"], completed);
        }
        assert!(!body.contains("booking.example"));
    }
    let bad = native_responses::events(
        State(f.state.clone()),
        Path(id.into()),
        axum::extract::Query(native_responses::Cursor {
            starting_after: Some("3".into()),
        }),
        bearer(&f.key),
    )
    .await;
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);
    let repeat = Box::pin(respond(&f.state, &f.key, &request, &event)).await;
    assert_eq!(
        frames(&body_text(repeat).await).last().unwrap()["response"],
        completed
    );
    let live = load_channel(&f.state, OWNER, &f.row.id).await.unwrap();
    let lookup = dispatch_identity::lookup(
        &f.state.db,
        &f.state.encryption_keys,
        &live,
        &event,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert!(matches!(
        lookup,
        dispatch_identity::Lookup::Found(dispatch_identity::DispatchState::Finished {
            stored_response: false,
            ..
        })
    ));
}

#[tokio::test]
async fn response_read_2588_no_turn_link_reply_is_recovered_only_by_gateway_parent() {
    for live in [true, false] {
        let f = Box::pin(Fixture::new("response_read_notice")).await;
        advertised(&f).await;
        f.state.db.collection::<bson::Document>(CHANNELS).update_one(doc! {"_id":&f.row.id},doc! {
            "$set":{"link_code_hash":sha256_hex("test-link-code"),"link_code_expires_at":bson::DateTime::from_chrono(Utc::now()+ChronoDuration::minutes(5))}
        }).await.unwrap();
        let adapter = thread_follow::TEST_ADAPTERS
            .lock()
            .unwrap()
            .get(&f.row.channel_bot_id)
            .unwrap()
            .clone();
        crate::handlers::channel_relay::TEST_REPLY_ADAPTERS
            .lock()
            .unwrap()
            .insert(f.row.channel_bot_id.clone(), adapter);
        Mock::given(method("POST"))
            .and(path("/open-apis/im/v1/messages/om_root/reply"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"code":0,"data":{"message_id":"om_notice"}})),
            )
            .expect(0)
            .mount(&f.platform)
            .await;
        let (mut request, event) = f
            .input("test-link-code", ThreadAddress::Mention, false, true)
            .await;
        metadata(&mut request, &event);
        let response = Box::pin(respond(&f.state, &f.key, &request, &event)).await;
        let status = response.status();
        let headers = response.headers().clone();
        let mut body = response.into_body();
        let accepted = submit_frozen_fixture(
            status,
            &headers,
            &first(&mut body).await,
            &request["metadata"],
        );
        assert_eq!(accepted["thread_reply"], true);
        if live {
            let text =
                String::from_utf8(body.collect().await.unwrap().to_bytes().to_vec()).unwrap();
            assert!(text.contains("Linked."));
            assert_eq!(frames(&text).last().unwrap()["type"], "response.completed");
        } else {
            drop(body);
        }
        let id = accepted["id"].as_str().unwrap();
        let completed = snapshot(&f, id).await;
        assert!(
            completed["output"][0]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Linked.")
        );
        assert_eq!(completed["metadata"], request["metadata"]);
        // Full live consumption/read-ahead never consumes the recovery copy.
        for after in [None, Some("0"), Some("1"), Some("2"), Some("3")] {
            let response = native_responses::events(
                State(f.state.clone()),
                Path(id.into()),
                axum::extract::Query(native_responses::Cursor {
                    starting_after: after.map(str::to_owned),
                }),
                bearer(&f.key),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let frames = frames(&body_text(response).await);
            let start = after.map_or(0, |s| s.parse::<usize>().unwrap() + 1);
            assert_eq!(frames.len(), 4 - start);
            if start == 0 {
                assert_eq!(frames[0]["response"]["thread_reply"], true);
            }
            if start < 4 {
                assert_eq!(frames.last().unwrap()["response"], completed);
            }
        }
        let repeated = Box::pin(respond(&f.state, &f.key, &request, &event)).await;
        assert_eq!(
            frames(&body_text(repeated).await).last().unwrap()["response"],
            completed
        );
        let alias = Box::pin(respond(&f.state, &f.key, &request, "notice-alias")).await;
        let alias = frames(&body_text(alias).await);
        assert_eq!(alias[0]["response"]["thread_reply"], true);
        assert_eq!(alias.last().unwrap()["response"]["output"], json!([]));
        let raw: bson::Document = f
            .state
            .db
            .collection(EVENTS)
            .find_one(doc! {"channel_id":&f.row.id,"event_id":&event})
            .await
            .unwrap()
            .unwrap();
        assert!(!raw.to_string().contains("Linked."));
        assert!(raw.contains_key("response_reply"));
        assert!(
            !raw.contains_key("gateway_response_id") && !raw.contains_key("gateway_replay_claimed")
        );
        late_delivery::process(&f.state, raw.get_str("_id").unwrap()).await;
        late_delivery::sweep(&f.state).await.unwrap();
        assert!(f.calls.lock().await.is_empty());
        f.platform.verify().await;
        f.state
            .db
            .collection::<bson::Document>(EVENTS)
            .update_one(
                doc! {"_id":raw.get_str("_id").unwrap()},
                doc! {"$set":{"response_read.expires_at":bson::DateTime::from_millis(0)}},
            )
            .await
            .unwrap();
        assert_eq!(
            native_responses::snapshot(State(f.state.clone()), Path(id.into()), bearer(&f.key))
                .await
                .status(),
            StatusCode::NOT_FOUND
        );
        read::expire(&f.state.db).await.unwrap();
        let raw: bson::Document = f
            .state
            .db
            .collection(EVENTS)
            .find_one(doc! {"_id":raw.get_str("_id").unwrap()})
            .await
            .unwrap()
            .unwrap();
        assert!(!raw.contains_key("response_reply") && !raw.contains_key("response_read"));
        crate::handlers::channel_relay::TEST_REPLY_ADAPTERS
            .lock()
            .unwrap()
            .remove(&f.row.channel_bot_id);
    }
}

async fn prepared_thread_notice(f: &Fixture) -> (Value, String) {
    let (start, source) = f.input("start", ThreadAddress::Mention, false, true).await;
    assert!(
        f.send(&start, &source)
            .await
            .contains("Here is your answer")
    );
    let child = f.children().await.remove(0);
    settle(&f.state, child.conversation_id.as_deref().unwrap()).await;
    // This owner message reaches service selection after delivery preparation.
    // Its rejected selection rolls back turn admission in the followed child.
    f.input(
        "/service missing-connection\nRead my messages",
        ThreadAddress::NotAddressed,
        false,
        true,
    )
    .await
}

async fn deliver_prepared_notice(f: &Fixture, event: &str, lifecycle: &[Value]) {
    assert_eq!(lifecycle[0]["type"], "response.created");
    assert_eq!(lifecycle[0]["response"]["thread_reply"], true);
    let completed = lifecycle.last().unwrap();
    assert_eq!(completed["type"], "response.completed");
    let text = completed["response"]["output"][0]["content"][0]["text"]
        .as_str()
        .unwrap();
    assert!(text.starts_with("connection_unavailable:"), "{text}");
    let item = lifecycle
        .iter()
        .find(|f| f["type"] == "response.output_item.done")
        .unwrap();
    assert_eq!(item["item"], completed["response"]["output"][0]);

    let row: NyxbotEvent = f
        .state
        .db
        .collection(EVENTS)
        .find_one(doc! {"channel_id":&f.row.id,"event_id":event})
        .await
        .unwrap()
        .unwrap();
    let binding = row
        .delivery
        .as_ref()
        .unwrap()
        .origin
        .thread
        .as_ref()
        .unwrap();
    assert_eq!(binding.source_message_id, event);
    assert_eq!(row.resolved_thread_id.as_ref(), Some(&binding.child_id));
    assert!(row.resolved_conversation_id.is_some());
    assert!(row.conversation_id.is_none() && row.turn_id.is_none());
    assert_eq!(row.status, "refused");
    assert!(row.event_context_ciphertext.is_none());

    Mock::given(method("POST"))
        .and(path("/open-apis/im/v1/messages/om_root/reply"))
        .and(body_partial_json(
            json!({"reply_in_thread":true, "content":json!({"text":text}).to_string()}),
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"code":0,"data":{"message_id":"om_notice"}})),
        )
        .expect(1)
        .mount(&f.platform)
        .await;
    let (headers, _) = thread_reply_headers(&f.state, &f.row, event);
    let sent = Box::pin(post_thread_body(
        &f.state,
        &f.row,
        event,
        &headers,
        json!({"text":text}),
        false,
    ))
    .await;
    assert_eq!(sent.status(), StatusCode::OK);
    let receipt: Value = serde_json::from_str(&body_text(sent).await).unwrap();
    assert_eq!(receipt["platform_message_id"], "om_notice");
    f.platform.verify().await;
    crate::handlers::channel_relay::TEST_REPLY_ADAPTERS
        .lock()
        .unwrap()
        .remove(&f.row.channel_bot_id);
}

#[tokio::test]
async fn response_read_2588_live_prepared_no_turn_notice_reaches_original_thread() {
    for negotiated in [false, true] {
        let f = Box::pin(Fixture::new("prepared_notice_live")).await;
        let (mut request, event) = Box::pin(prepared_thread_notice(&f)).await;
        if negotiated {
            advertised(&f).await;
            metadata(&mut request, &event);
        }
        let original = Box::pin(respond(&f.state, &f.key, &request, &event)).await;
        assert_eq!(original.status(), StatusCode::OK);
        assert_eq!(
            original.headers().contains_key("x-cma-response-id"),
            negotiated
        );
        Box::pin(deliver_prepared_notice(
            &f,
            &event,
            &frames(&body_text(original).await),
        ))
        .await;
    }
}

#[tokio::test]
async fn response_read_2588_replica_prepared_no_turn_notice_reaches_original_thread() {
    let f = Box::pin(Fixture::new("prepared_notice_replica")).await;
    advertised(&f).await;
    let (mut request, event) = Box::pin(prepared_thread_notice(&f)).await;
    metadata(&mut request, &event);
    let original = Box::pin(respond(&f.state, &f.key, &request, &event)).await;
    let (parts, mut body) = original.into_parts();
    let accepted = submit_frozen_fixture(
        parts.status,
        &parts.headers,
        &first(&mut body).await,
        &request["metadata"],
    );
    drop(body);
    let id = accepted["id"].as_str().unwrap();
    let completed = snapshot(&f, id).await;
    assert_eq!(completed["status"], "completed");
    let replay = native_responses::events(
        State(f.state.clone()),
        Path(id.into()),
        axum::extract::Query(native_responses::Cursor {
            starting_after: None,
        }),
        bearer(&f.key),
    )
    .await;
    assert_eq!(replay.status(), StatusCode::OK);
    let lifecycle = frames(&body_text(replay).await);
    assert_eq!(lifecycle.last().unwrap()["response"], completed);
    Box::pin(deliver_prepared_notice(&f, &event, &lifecycle)).await;
}

#[tokio::test]
async fn response_read_2588_aliases_expiry_legacy_metadata_and_absence() {
    let f = Box::pin(Fixture::new("response_read_boundaries")).await;
    advertised(&f).await;
    let (mut request, event) = f.input("answer", ThreadAddress::Mention, false, true).await;
    request["metadata"] = json!({"cmaeg.actor":"human","cmaeg.event":event,"ignored":"never echo"});
    let response = Box::pin(respond(&f.state, &f.key, &request, &event)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers().get("x-cma-response-id").is_none());
    let body = body_text(response).await;
    assert!(!body.contains("id: 0\n"));
    assert_eq!(
        frames(&body)[0],
        json!({"type":"response.created","response":{"id":dispatch_identity::relay_response(&f.row.id,&event),"status":"in_progress","thread_reply":true}})
    );
    assert_eq!(
        body.split_once("\n\n").unwrap().0,
        format!(
            "event: response.created\ndata: {}",
            json!({"type":"response.created","response":{"id":dispatch_identity::relay_response(&f.row.id,&event),"status":"in_progress","thread_reply":true}})
        )
    );
    assert_eq!(
        f.gateway
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path() == "/channel-capabilities")
            .count(),
        0
    );
    let response_id = dispatch_identity::relay_response(&f.row.id, &event);
    let completed = terminal(&f, &response_id).await;
    assert_eq!(
        completed["metadata"],
        json!({"cmaeg.actor":"human","cmaeg.event":event})
    );
    let live = load_channel(&f.state, OWNER, &f.row.id).await.unwrap();
    let raw: bson::Document = f
        .state
        .db
        .collection(EVENTS)
        .find_one(doc! {"channel_id":&f.row.id,"event_id":&event})
        .await
        .unwrap()
        .unwrap();
    let saved = read::mapping(&raw).unwrap().unwrap();
    let alias = "another-provider-command";
    let repeat = Box::pin(respond(&f.state, &f.key, &request, alias)).await;
    assert_eq!(repeat.status(), StatusCode::OK);
    let replay = frames(&body_text(repeat).await);
    assert_eq!(
        replay.last().unwrap()["response"]["id"],
        dispatch_identity::relay_response(&f.row.id, alias)
    );
    assert_eq!(
        replay.last().unwrap()["response"]["conversation"],
        completed["conversation"]
    );
    let mut changed = request.clone();
    changed["metadata"]["cmaeg.actor"] = json!("someone-else");
    let response = Box::pin(respond(&f.state, &f.key, &changed, &event)).await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert!(
        body_text(response)
            .await
            .contains("response_command_changed")
    );
    let raw: bson::Document = f
        .state
        .db
        .collection(EVENTS)
        .find_one(doc! {"_id":raw.get_str("_id").unwrap()})
        .await
        .unwrap()
        .unwrap();
    let mapped = read::mapping(&raw).unwrap().unwrap();
    assert_eq!(mapped.expires_at, saved.expires_at);
    assert_eq!(mapped.commands.len(), 2);
    let mut wrong = live.clone();
    wrong.binding_id = Some("another-binding".into());
    assert!(
        read::load(&f.state.db, &wrong, &response_id)
            .await
            .unwrap()
            .is_none()
    );
    // A seven-day media event still has only a 24-hour response identity.
    f.state
        .db
        .collection::<bson::Document>(EVENTS)
        .update_one(
            doc! {"_id":raw.get_str("_id").unwrap()},
            doc! {"$set":{
                "response_read.expires_at":bson::DateTime::from_millis(0),
                "expires_at":bson::DateTime::from_chrono(Utc::now()+ChronoDuration::days(7))
            }},
        )
        .await
        .unwrap();
    assert_eq!(
        native_responses::snapshot(
            State(f.state.clone()),
            Path(response_id.clone()),
            bearer(&f.key)
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
    read::expire(&f.state.db).await.unwrap();
    assert!(
        !relay_responses::claim_event_replay(&f.state.db, &live, raw.get_str("_id").unwrap())
            .await
            .unwrap()
    );
    // A pre-upgrade admission cannot be retrofitted by a duplicate or a GET.
    f.state
        .db
        .collection::<bson::Document>(EVENTS)
        .update_one(
            doc! {"_id":raw.get_str("_id").unwrap()},
            doc! {"$unset":{"response_read_admitted":""}},
        )
        .await
        .unwrap();
    let duplicate = Box::pin(respond(&f.state, &f.key, &request, &event)).await;
    assert_eq!(duplicate.status(), StatusCode::OK);
    let _ = body_text(duplicate).await;
    assert!(
        read::load(&f.state.db, &live, &response_id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        native_responses::snapshot(
            State(f.state.clone()),
            Path("resp_never_admitted".into()),
            bearer(&f.key)
        )
        .await
        .status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn response_read_2588_no_storage_scope_and_advertisement_cost() {
    for mode in [
        "flag_off",
        "readiness",
        "negative",
        "unavailable",
        "no_binding",
    ] {
        let f = Box::pin(Fixture::new("response_read_scope")).await;
        relay_responses::clear_capabilities(&f.gateway.uri());
        f.state.db.collection::<bson::Document>(CHANNELS).update_one(doc! {"_id":&f.row.id},doc! {
            "$set":{"gateway_threads.enabled":false,"link_code_hash":sha256_hex("scope-link"),
                "link_code_expires_at":bson::DateTime::from_chrono(Utc::now()+ChronoDuration::minutes(5))}
        }).await.unwrap();
        if mode == "no_binding" {
            f.state
                .db
                .collection::<bson::Document>(CHANNELS)
                .update_one(doc! {"_id":&f.row.id}, doc! {"$unset":{"binding_id":""}})
                .await
                .unwrap();
        }
        if mode == "readiness" {
            enable_relay_response_recovery(&f.state).await;
        }
        let enabled = matches!(mode, "flag_off" | "readiness");
        Mock::given(method("GET"))
            .and(path("/channel-capabilities"))
            .respond_with(
                ResponseTemplate::new(if mode == "unavailable" { 503 } else { 200 }).set_body_json(
                    if enabled {
                        json!({"relay_authoring":{"response_recovery_providers":["nyxbot"]}})
                    } else {
                        json!({})
                    },
                ),
            )
            .expect(if mode == "no_binding" { 0 } else { 1 })
            .mount(&f.gateway)
            .await;
        let (mut request, event) = f
            .input("scope-link", ThreadAddress::Mention, false, true)
            .await;
        metadata(&mut request, &event);
        let response = Box::pin(respond(&f.state, &f.key, &request, &event)).await;
        assert_eq!(response.status(), StatusCode::OK, "{mode}");
        assert_eq!(
            response.headers().contains_key("x-cma-response-id"),
            enabled,
            "{mode}"
        );
        assert!(body_text(response).await.contains("Linked."));
        let id = dispatch_identity::relay_response(&f.row.id, &event);
        let snapshot = snapshot(&f, &id).await;
        assert_eq!(snapshot["status"], "completed");
        if enabled {
            assert!(
                snapshot["output"][0]["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("Linked.")
            );
        } else {
            assert_eq!(snapshot["output"], json!([]));
        }
        assert_eq!(snapshot["metadata"], request["metadata"]);
        assert_eq!(
            f.state
                .db
                .collection::<bson::Document>(
                    crate::models::nyxbot_gateway_response::COLLECTION_NAME
                )
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
        assert!(f.calls.lock().await.is_empty());
        f.gateway.verify().await;
    }
}

#[tokio::test]
async fn response_read_2588_failed_followed_turn_stays_empty_and_sends_failure_in_thread() {
    let f = Box::pin(Fixture::new("response_read_failed_follow")).await;
    advertised(&f).await;
    Mock::given(method("POST")).and(path("/events/cmaeg1.ev.sealed-reference/reply-target"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"reply_target_ref":"cmaeg1.rt.failure", "expires_at":(Utc::now()+ChronoDuration::hours(23)).timestamp()})))
        .mount(&f.gateway).await;
    Mock::given(method("POST"))
        .and(path("/reply-targets/cmaeg1.rt.failure/messages"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"delivery":{"outcome":"confirmed"}})),
        )
        .expect(1)
        .mount(&f.gateway)
        .await;
    let (mut request, event) = f
        .input("failed answer", ThreadAddress::Mention, false, true)
        .await;
    metadata(&mut request, &event);
    let response = Box::pin(respond(&f.state, &f.key, &request, &event)).await;
    let status = response.status();
    let headers = response.headers().clone();
    let mut body = response.into_body();
    let accepted = submit_frozen_fixture(
        status,
        &headers,
        &first(&mut body).await,
        &request["metadata"],
    );
    let id = accepted["id"].as_str().unwrap();
    let _ = terminal(&f, id).await;
    let saved: NyxbotEvent = f
        .state
        .db
        .collection(EVENTS)
        .find_one(doc! {"channel_id":&f.row.id,"event_id":&event})
        .await
        .unwrap()
        .unwrap();
    // Exercise the persisted failure branch while the original stream still
    // owns no output; the same turn/source and real follow binding remain.
    f.state
        .db
        .collection::<bson::Document>(crate::models::assistant_message::COLLECTION_NAME)
        .update_one(
            doc! {"turn_id":&saved.turn_id,"role":"assistant"},
            doc! {"$set":{"status":"failed","text":""}},
        )
        .await
        .unwrap();
    let completed = snapshot(&f, id).await;
    assert_eq!(completed["status"], "completed");
    assert_eq!(completed["output"], json!([]));
    assert!(completed.get("error").is_none());
    drop(body);
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            late_delivery::process(&f.state, &saved.id).await;
            let raw: NyxbotEvent = f
                .state
                .db
                .collection(EVENTS)
                .find_one(doc! {"_id":&saved.id})
                .await
                .unwrap()
                .unwrap();
            if raw.delivery.unwrap().state == "sent" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    let requests = f.gateway.received_requests().await.unwrap();
    let sent = requests
        .iter()
        .find(|r| r.url.path().ends_with("/messages"))
        .unwrap()
        .body_json::<Value>()
        .unwrap();
    assert_eq!(
        sent,
        json!({"text":"The previous operation may have taken effect. Check its result before trying again.","thread_reply":true})
    );
    let events = native_responses::events(
        State(f.state.clone()),
        Path(id.into()),
        axum::extract::Query(native_responses::Cursor {
            starting_after: Some("1".into()),
        }),
        bearer(&f.key),
    )
    .await;
    assert_eq!(
        frames(&body_text(events).await).last().unwrap()["response"],
        completed
    );
    let repeat = Box::pin(respond(&f.state, &f.key, &request, &event)).await;
    assert_eq!(
        frames(&body_text(repeat).await).last().unwrap()["response"],
        completed
    );
}

#[path = "nyxbot_org_thread_notice_tests.rs"]
mod org_thread_notice_tests;

#[tokio::test]
async fn followed_turn_snapshot_keeps_accepted_thread_choice() {
    let f = Box::pin(Fixture::new("thread_snapshot_2460")).await;
    advertised(&f).await;
    let (mut request, event) = f.input("answer", ThreadAddress::Mention, false, true).await;
    metadata(&mut request, &event);
    let blocked = f.calls.lock().await;
    let response = Box::pin(respond(&f.state, &f.key, &request, &event)).await;
    let mut body = response.into_body();
    let created = frames(&first(&mut body).await).remove(0);
    let id = created["response"]["id"].as_str().unwrap();
    assert_eq!(created["response"]["thread_reply"], true);
    assert_eq!(snapshot(&f, id).await["thread_reply"], true);
    drop(blocked);
    body.collect().await.unwrap();
    let completed = terminal(&f, id).await;
    assert_eq!(completed["thread_reply"], true);
    assert_eq!(completed["output"], json!([]));
}

#[tokio::test]
async fn followed_answer_delivery_health_tracks_the_answer_receipt() {
    let f = Box::pin(Fixture::new("answer_health_2460")).await;
    let (request, event) = f.input("answer", ThreadAddress::Mention, false, true).await;
    let response = Box::pin(respond(&f.state, &f.key, &request, &event)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert!(body_text(response).await.contains("Here is your answer"));
    let bot = crate::services::channel_bot_service::get_bot(&f.state.db, &f.row.channel_bot_id)
        .await
        .unwrap();
    let health = Box::pin(crate::handlers::channel_bots::health_loaded(
        &f.state, &bot, true, true,
    ))
    .await
    .unwrap();
    let health = serde_json::to_value(health).unwrap();
    assert_eq!(health["answer_delivery"]["state"], "unconfirmed");
    assert_eq!(
        health["answer_delivery"]["reason"],
        "gateway_does_not_confirm"
    );
    assert_eq!(health["recommended_action"], "none");
    assert!(
        health["recommended_action_text"]
            .as_str()
            .unwrap()
            .contains("receipt")
    );
    assert!(!health["answer_delivery"].to_string().contains(&event));
    assert!(
        !health["answer_delivery"]
            .to_string()
            .contains("Here is your answer")
    );
}

async fn advertise_primary(f: &Fixture) {
    crate::services::security_readiness_service::ready_test_replica(&f.state.db).await;
    crate::services::security_readiness_service::observe_test_admission_readiness(&f.state.db)
        .await;
    relay_responses::clear_capabilities(&f.gateway.uri());
    Mock::given(method("GET"))
        .and(path("/channel-capabilities"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "relay_authoring":{"response_recovery_providers":["nyxbot"]},
            "source_features":["accepted_answer_delivery_receipts_v1"]})))
        .mount(&f.gateway)
        .await;
}

async fn answer_health(f: &Fixture) -> Value {
    let bot = crate::services::channel_bot_service::get_bot(&f.state.db, &f.row.channel_bot_id)
        .await
        .unwrap();
    let health = Box::pin(crate::handlers::channel_bots::health_loaded(
        &f.state, &bot, true, true,
    ))
    .await
    .unwrap();
    serde_json::to_value(health).unwrap()["answer_delivery"].clone()
}

#[tokio::test]
async fn accepted_answer_live_replay_and_receipt_recovery() {
    use crate::services::accepted_answer_receipt::reconcile;
    use wiremock::matchers::{body_json, header};
    let f = Box::pin(Fixture::with_output(
        "primary_follow",
        false,
        pretool_output(GATEWAY_LINK_REPLY),
    ))
    .await;
    advertise_primary(&f).await;
    let (mut request, event) = f.input("answer", ThreadAddress::Mention, false, true).await;
    metadata(&mut request, &event);
    let response = Box::pin(respond(&f.state, &f.key, &request, &event)).await;
    let id = response.headers()["x-cma-response-id"]
        .to_str()
        .unwrap()
        .to_owned();
    let live = frames(&body_text(response).await);
    assert_eq!(live[0]["response"]["thread_reply"], true);
    let done = live
        .iter()
        .find(|frame| frame["type"] == "response.output_item.done")
        .unwrap();
    assert_eq!(done["item"]["cmaeg_delivery"], "primary_v1");
    assert_eq!(
        live.iter()
            .filter(|f| f["item"]["cmaeg_delivery"] == "primary_v1")
            .count(),
        1
    );
    let replay = native_responses::events(
        State(f.state.clone()),
        Path(id.clone()),
        axum::extract::Query(native_responses::Cursor {
            starting_after: None,
        }),
        bearer(&f.key),
    )
    .await;
    assert_eq!(frames(&body_text(replay).await), live);
    let events = f.state.db.collection::<bson::Document>(EVENTS);
    let saved = events
        .find_one(doc! {"channel_id":&f.row.id,"event_id":&event})
        .await
        .unwrap()
        .unwrap();
    let row_id = saved.get_str("_id").unwrap();
    let expected = json!({"channel_id":"cmaeg1.ch.test","binding_id":"bnd_chats","event_id":event,"response_id":id,"item_id":done["item"]["id"]});
    let lookup = || {
        Mock::given(method("POST"))
            .and(path("/accepted-answer-receipts/lookup"))
            .and(header("authorization", format!("Bearer {}", f.key)))
            .and(body_json(&expected))
    };
    let alias = Box::pin(respond(&f.state, &f.key, &request, "primary-alias")).await;
    let alias_frames = frames(&body_text(alias).await);
    assert_eq!(
        alias_frames.last().unwrap()["response"]["output"],
        json!([])
    );
    assert_eq!(
        events
            .count_documents(doc! {"channel_id":&f.row.id,"event_id":&event})
            .await
            .unwrap(),
        1
    );
    let nturns = f.calls.lock().await.len();
    // Lose the response after the gateway has settled. A new worker only
    // receives the durable event id and can recover after the lease expires.
    lookup()
        .respond_with(ResponseTemplate::new(200).set_body_raw("{", "application/json"))
        .up_to_n_times(1)
        .expect(1)
        .mount(&f.gateway)
        .await;
    reconcile(&f.state, row_id).await.unwrap();
    assert_eq!(answer_health(&f).await["state"], "unconfirmed");
    let mut previous = saved.clone();
    previous.insert("_id", "newer-answer");
    previous.insert("event_id", "newer");
    previous.insert(
        "created_at",
        bson::DateTime::from_chrono(Utc::now() + ChronoDuration::seconds(1)),
    );
    previous.remove("accepted_answer");
    previous.remove("response_read");
    previous.remove("dispatch_identity");
    events.insert_one(previous).await.unwrap();
    let receipt = json!({"answer":expected,"result":{"delivery_id":"opaque-delivery-canary","settled_at":Utc::now().timestamp(),
        "dispatch":"attempted","outcome":"unknown","reason":"partial_delivery","detail":"private-platform-canary"}});
    lookup()
        .respond_with(ResponseTemplate::new(200).set_body_json(receipt))
        .expect(1)
        .mount(&f.gateway)
        .await;
    events
        .update_one(
            doc! {"_id":row_id},
            doc! {"$set":{"accepted_answer.due":bson::DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    let observations = futures::future::join_all((0..8).map(|_| reconcile(&f.state, row_id))).await;
    assert!(observations.iter().all(Result::is_ok));
    let saved = events.find_one(doc! {"_id":row_id}).await.unwrap().unwrap();
    let result = saved
        .get_document("accepted_answer")
        .unwrap()
        .get_document("result")
        .unwrap();
    assert_eq!(result.get_str("reason"), Ok("partial_delivery"));
    assert_eq!(
        answer_health(&f).await["reason"],
        "gateway_does_not_confirm"
    );
    events
        .delete_one(doc! {"_id":"newer-answer"})
        .await
        .unwrap();
    let health = answer_health(&f).await;
    assert_eq!(health["state"], "partial");
    assert_eq!(health["reason"], "partial_delivery");
    assert!(health["settled_at"].is_string());
    assert_eq!(health.as_object().unwrap().len(), 3);
    for private in [
        &f.key,
        "opaque-delivery-canary",
        "private-platform-canary",
        GATEWAY_LINK_REPLY,
        "cmaeg1.ev.sealed-reference",
    ] {
        assert!(!health.to_string().contains(private));
        assert!(!result.to_string().contains(private));
    }
    reconcile(&f.state, row_id).await.unwrap();
    assert_eq!(f.calls.lock().await.len(), nturns);
    let requests = f.gateway.received_requests().await.unwrap();
    assert!(
        !requests
            .iter()
            .any(|r| r.url.path().ends_with("/accepted-answer")
                || r.url.path().ends_with("/messages"))
    );
}
