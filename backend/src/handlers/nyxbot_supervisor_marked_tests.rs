//! Enrolled owner ingress, real execution choices and typed retained dispatch.
use super::*;
use crate::services::execution_permission_dispatch::{phase_b_tests, proposals};
use crate::test_utils::TEST_WAIT_TIMEOUT;

#[test]
fn supervisor_write_retained_readback_missing_or_mismatched_target_cannot_verify_selected_row() {
    assert!(retained_readback_target("Independently read this exact record").is_none());
    let input = "NyxID has settled the retained write attempt for Base baseOther, table tableOther, record recControl. Independently read this exact record";
    let (base, table, record) = retained_readback_target(input).unwrap();
    let result = json!({"content":[{"type":"text","text":json!({"code":0,"data":{"items":[
        {"record_id":"recControl","fields":{"Status":"Untouched","Observation":"provider-only:recControl"}}
    ]}}).to_string()}]});
    let observation = row_observation_at(&result, &base, &table, &record).unwrap();
    assert_eq!(
        checked_report(Some(&observation), "recSelected"),
        NO_CONFIRMATION
    );
    assert!(row_observation_at(&result, &base, &table, "recMissing").is_none());
}

async fn marked_journey(proxy: bool) -> Journey {
    marked_transport(proxy, "relay").await
}

async fn full_access(j: &Journey) {
    agent_mode(j, crate::models::assistant_settings::AccessMode::Autopilot).await;
}

async fn agent_mode(j: &Journey, mode: crate::models::assistant_settings::AccessMode) {
    let agent = j
        .state
        .db
        .collection::<Document>("assistant_agents")
        .find_one(doc! {"user_id":OWNER,"name":"accountant"})
        .await
        .unwrap()
        .unwrap();
    team::set_agent_policy(
        &j.state.db,
        &crate::services::audit_service::AuditActor {
            user_id: OWNER.into(),
            ip_address: None,
            user_agent: None,
            api_key_id: None,
            api_key_name: None,
        },
        agent.get_str("_id").unwrap(),
        team::AgentPolicy {
            model: None,
            access_mode_override: Some(Some(mode)),
        },
    )
    .await
    .unwrap();
}

async fn marked_transport(proxy: bool, transport: &str) -> Journey {
    let mut j = setup_transport_journey("api-feishu", proxy, transport).await;
    j.script.marked.store(true, Ordering::SeqCst);
    phase_b_tests::enroll_global(&j.state.db, OWNER).await;
    // Own the production refresh/watch loop for the whole journey, including
    // multi-case tests that outlast the snapshot TTL. Dropping the handle aborts
    // Cache.run and its owned change-stream JoinSet with the isolated fixture.
    let snapshot = j.state.execution_enrollment.clone();
    snapshot.refresh(&j.state.db).await.unwrap();
    let db = j.state.db.clone();
    j._enrollment_snapshot_worker = Some(tokio_util::task::AbortOnDropHandle::new(tokio::spawn(
        async move { snapshot.run(db).await },
    )));
    j._readiness_heartbeat = Some(tokio_util::task::AbortOnDropHandle::new(
        crate::services::security_readiness_service::controlled_ready_test_replica(&j.state.db)
            .await,
    ));
    assert_eq!(
        j.state
            .db
            .collection::<Document>("service_approval_configs")
            .count_documents(doc! {"user_id":OWNER})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        crate::services::approval_service::user_approval_mode(&j.state.db, OWNER)
            .await
            .unwrap(),
        crate::services::approval_policy::GlobalApprovalMode::WritesOnly
    );
    j
}

async fn marked_owner(j: &Journey, text: &str, id: &str) -> Response {
    assert!(
        crate::services::execution_permission_enrollment::snapshot::channel_candidate(
            &j.state.db,
            OWNER
        ),
        "the marked fixture must present a fresh real enrollment hint"
    );
    if j.channel.platform == "discord" {
        let provider_id = u64::from_str_radix(&sha256_hex(id.as_bytes())[..16], 16)
            .unwrap()
            .to_string();
        native_owner(j, text, &provider_id).await
    } else {
        owner(j, text, id).await
    }
}

async fn marked_assign(j: &Journey, text: &str, id: &str) -> tokio::task::JoinHandle<String> {
    let card = owner_text(&body_text(marked_owner(j, text, &format!("{id}-ask")).await).await);
    if !regex::Regex::new(r"yes ([0-9]{4})")
        .unwrap()
        .is_match(&card)
    {
        panic!(
            "a fresh assignment needs its own owner-facing code: {}",
            review_diagnostics(j).await
        );
    }
    let sent = delegation_review(&card).expect("the actual owner-facing delegation card");
    let card_id = sent["acknowledgement_id"].as_str().unwrap().to_owned();
    let conversation = sent["conversation_id"].as_str().unwrap().to_owned();
    let source = j
        .state
        .db
        .collection::<Document>("assistant_acknowledgements")
        .find_one(doc! {"_id":&card_id,"user_id":OWNER,"conversation_id":&conversation})
        .projection(doc! {"_id":1,"status":1,"requested_turn_id":1,"execution_task.task.root_id":1})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(source.get_str("status").unwrap(), "pending");
    let original_root = source
        .get_document("execution_task")
        .and_then(|task| task.get_document("task"))
        .and_then(|task| task.get_str("root_id"))
        .unwrap_or_else(|_| panic!("marked card {card_id} must retain its admitted channel task"))
        .to_owned();
    let code = delegation_code(&card);
    let response = marked_owner(j, &format!("yes {code}"), &format!("{id}-assign")).await;
    let state = j.state.clone();
    let observed = j.observed.clone();
    tokio::spawn(async move {
        let text = body_text(response).await;
        let used = state
            .db
            .collection::<Document>("assistant_acknowledgements")
            .find_one(doc! {"_id":&card_id,"user_id":OWNER,"conversation_id":&conversation})
            .projection(
                doc! {"_id":1,"status":1,"requested_turn_id":1,"execution_task.task.root_id":1},
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            used.get_str("status").unwrap(),
            "used",
            "the reply must consume the exact sent delegation card"
        );
        assert_eq!(
            used.get("requested_turn_id"),
            source.get("requested_turn_id")
        );
        let mut observations = observed.lock().await;
        let retry = observations
            .iter()
            .find(|event| {
                event["stage"] == "delegation_retry"
                    && event["acknowledgement_id"] == card_id
                    && event["conversation_id"] == conversation
            })
            .expect("the product input must name the exact reviewed card");
        let reply_turn = retry["turn_id"].clone();
        let reply_root = retry["task_root"].clone();
        observations.push(json!({"stage":"delegation_card_used","acknowledgement_id":card_id,
            "conversation_id":conversation,"requested_turn_id":source.get_str("requested_turn_id").unwrap(),
            "original_root":original_root,
            "reply_turn":reply_turn,"reply_root":reply_root}));
        text
    })
}

#[tokio::test]
async fn supervisor_write_marked_fresh_request_uses_its_card_despite_an_older_allowed_card() {
    let j = Box::pin(marked_journey(false)).await;
    let request = "Ask accountant for today's pending ledger rows";
    let old = owner_text(&body_text(marked_owner(&j, request, "ws7-stale-card-first").await).await);
    let old = delegation_review(&old).unwrap();
    let old_id = old["acknowledgement_id"].as_str().unwrap();
    let conversation = old["conversation_id"].as_str().unwrap();
    // An actual owner decision in the ordinary card service leaves this older
    // action allowed. A later new request is not a retry of that decision.
    let allowed = crate::services::assistant_acknowledgement_service::decide(
        &j.state.db,
        OWNER,
        conversation,
        old_id,
        true,
    )
    .await
    .unwrap();
    assert_eq!(allowed.status, "allowed");
    let fresh =
        owner_text(&body_text(marked_owner(&j, request, "ws7-stale-card-fresh").await).await);
    let fresh =
        delegation_review(&fresh).expect("a fresh owner request must get its own pending card");
    let fresh_id = fresh["acknowledgement_id"].as_str().unwrap();
    assert_ne!(fresh_id, old_id);
    assert_eq!(fresh["conversation_id"], conversation);
    let cards = j
        .state
        .db
        .collection::<crate::models::assistant_acknowledgement::AssistantAcknowledgement>(
            "assistant_acknowledgements",
        );
    let pending = cards
        .find_one(doc! {"_id":fresh_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pending.status, "pending");
    assert_eq!(
        cards
            .find_one(doc! {"_id":old_id})
            .await
            .unwrap()
            .unwrap()
            .status,
        "allowed"
    );
    assert!(
        !j.observed
            .lock()
            .await
            .iter()
            .any(|e| e["stage"] == "delegation_retry")
    );
    assert!(j.ledger.lock().unwrap().reads.is_empty());
    assert_no_write(&j);
    let phrase = fresh["confirm_phrase"].as_str().unwrap();
    let response = marked_owner(&j, phrase, "ws7-stale-card-fresh-yes").await;
    let report = owner_text(&body_text(response).await);
    assert_row_report(&report, &j, "Pending", 1);
    assert_eq!(
        cards
            .find_one(doc! {"_id":fresh_id})
            .await
            .unwrap()
            .unwrap()
            .status,
        "used"
    );
    assert_eq!(
        cards
            .find_one(doc! {"_id":old_id})
            .await
            .unwrap()
            .unwrap()
            .status,
        "allowed"
    );
    let evidence = j.observed.lock().await;
    let retry = evidence
        .iter()
        .find(|e| e["stage"] == "delegation_retry")
        .unwrap();
    assert_eq!(retry["acknowledgement_id"], fresh_id);
    assert_ne!(
        retry["turn_id"],
        pending.requested_turn_id.as_deref().unwrap()
    );
    assert_ne!(
        retry["task_root"],
        pending.execution_task.as_ref().unwrap().task.root_id
    );
    drop(evidence);
    assert_no_write(&j);
    remove_adapter(&j);
}

fn assert_no_write(j: &Journey) {
    let ledger = j.ledger.lock().unwrap();
    assert!(ledger.writes.is_empty());
    assert_eq!(ledger.target, "Pending");
    assert_eq!(ledger.control, "Untouched");
}

async fn load(j: &Journey, id: &str) -> ApprovalRequest {
    j.state
        .db
        .collection::<ApprovalRequest>("approval_requests")
        .find_one(doc! {"_id":id})
        .await
        .unwrap()
        .unwrap()
}

async fn wait_proposal(j: &Journey) -> ApprovalRequest {
    wait_proposal_after(j, None).await
}

async fn wait_proposal_after(j: &Journey, previous: Option<&str>) -> ApprovalRequest {
    let waited = tokio::time::timeout(TEST_WAIT_TIMEOUT, async {
        loop {
            let mut filter = doc! {"user_id":OWNER,"execution_proposal.version":5,
            "resource":{"$regex":format!("/{}$",j.script.selected)}};
            if let Some(previous) = previous {
                filter.insert("_id", doc! {"$ne":previous});
            }
            if let Some(row) = j
                .state
                .db
                .collection::<ApprovalRequest>("approval_requests")
                .find_one(filter)
                .await
                .unwrap()
            {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    match waited {
        Ok(row) => row,
        Err(_) => panic!("marked proposal missing: {}", review_diagnostics(j).await),
    }
}

async fn wait_terminal(j: &Journey, id: &str) -> ApprovalRequest {
    tokio::time::timeout(TEST_WAIT_TIMEOUT, async {
        loop {
            let row = load(j, id).await;
            if matches!(
                proposals::proposal(&row).unwrap().state.as_str(),
                "completed" | "not_sent" | "unknown" | "cancelled"
            ) {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the normal retained worker must settle its exact occurrence")
}

fn choice(row: &ApprovalRequest, name: &str, key: &str) -> proposals::Decision {
    let p = proposals::proposal(row).unwrap();
    let selected = p.choices.iter().find(|c| c.id == name).unwrap();
    proposals::Decision {
        approved: true,
        expected_revision: p.revision,
        choice_id: Some(selected.id.clone()),
        choice_digest: Some(selected.digest.clone()),
        idempotency_key: key.into(),
    }
}

async fn web_allow(j: &Journey, row: &ApprovalRequest, name: &str, key: &str) {
    let Json(response) = crate::handlers::approvals::decide_execution_request(
        State(j.state.clone()),
        crate::test_utils::test_auth_user(OWNER),
        Path(row.id.clone()),
        Json(choice(row, name, key)),
    )
    .await
    .unwrap();
    assert_eq!(response.id, row.id);
    assert_eq!(response.status, "approved");
    assert_eq!(response.decision_channel.as_deref(), Some("web"));
    assert!(
        response
            .execution_proposal
            .as_ref()
            .is_some_and(
                |p| p.version == row.execution_proposal.as_ref().unwrap().version && p.supported
            )
    );
}

async fn reject_ordinary_web(j: &Journey, review: &ApprovalRequest) {
    assert!(
        crate::handlers::approvals::decide_request(
            State(j.state.clone()),
            crate::test_utils::test_auth_user(OWNER),
            Path(review.id.clone()),
            crate::telemetry::TelemetryContext::default(),
            HeaderMap::new(),
            Json(crate::handlers::approvals::DecideRequest {
                approved: true,
                duration_sec: None
            }),
        )
        .await
        .is_err()
    );
    assert_ne!(load(j, &review.id).await.status, "approved");
    assert_no_write(j);
}

struct DeliveryCursor {
    requests: usize,
    observations: usize,
}
async fn cursor(j: &Journey) -> DeliveryCursor {
    DeliveryCursor {
        requests: j.chat.received_requests().await.unwrap().len(),
        observations: j.observed.lock().await.len(),
    }
}

async fn confirmed_dm_report(
    j: &Journey,
    cursor: &DeliveryCursor,
    turn: &str,
    message: &Value,
    task: &crate::models::execution_permission::TaskAdmission,
    progress: &mut Value,
) -> Option<String> {
    use crate::models::{
        channel_reply_delivery::{ChannelReplyDelivery, PartStatus},
        execution_permission_channel::Delivery,
    };
    use crate::services::{channel_platform::OutboundReply, channel_reply_plan as plan};

    let source = task.channel_source.as_ref().unwrap();
    let delivery = j
        .state
        .db
        .collection::<Delivery>("execution_permission_deliveries")
        .find_one(doc! {
            "user_id":OWNER,"conversation_id":&source.conversation_id,
            "turn_id":turn,"message_id":message["id"].as_str().unwrap(),
            "task.task.root_id":&task.task.root_id,"task.epoch":task.epoch,
            "task.channel_source.event_id":&source.event_id
        })
        .await
        .unwrap()?;
    *progress = json!({"owner_turn":turn,"delivery":delivery.id,"state":delivery.state,
        "parts":delivery.preparation.as_ref().map(|p| (p.next,p.total,p.receipts.len()))});
    if delivery.state != "confirmed" {
        return None;
    }
    assert_eq!(j.channel.platform, "telegram");
    assert!(j.channel.gateway_source.is_none());
    assert_eq!(message["status"], "completed");
    assert!(message["attachments"].as_array().unwrap().is_empty());
    let parts = plan::ordinary(
        &OutboundReply {
            text: Some(message["text"].as_str().unwrap().to_owned()),
            attachments: vec![],
            reply_to_platform_message_id: None,
            metadata: plan::assistant_metadata("telegram"),
        },
        "telegram",
        "123",
    )
    .unwrap()
    .unwrap();
    assert!(!parts.is_empty());
    let prepared = delivery.preparation.as_ref().unwrap();
    assert_eq!(prepared.fingerprint, plan::fingerprint(&parts));
    assert_eq!(prepared.total as usize, parts.len());
    assert_eq!(prepared.next, prepared.total);
    assert_eq!(prepared.receipts.len(), parts.len());

    // Bind every confirmed transport receipt to the original source. Provider
    // message IDs alone are insufficient: the mock deliberately reuses ID 91.
    let event = j
        .state
        .db
        .collection::<Document>("nyxbot_events")
        .find_one(doc! {"_id":&source.event_id,"user_id":OWNER,"channel_id":&j.channel.id})
        .projection(doc! {"relay_message_id":1})
        .await
        .unwrap()
        .unwrap();
    let anchor = event.get_str("relay_message_id").unwrap();
    let original = j
        .state
        .db
        .collection::<Document>("channel_messages")
        .find_one(
            doc! {"_id":anchor,"user_id":OWNER,"channel_bot_id":&j.channel.channel_bot_id,
            "conversation_id":&j.channel.route_id,"direction":"inbound","platform":"telegram",
            "platform_conversation_id":"123","sender_platform_id":"7","original_message":true,
            "thread_id":null},
        )
        .projection(doc! {"platform_message_id":1})
        .await
        .unwrap()
        .expect("the result must use the exact verified owner's original DM source");
    let reply_to = original
        .get_str("platform_message_id")
        .unwrap()
        .parse::<i64>()
        .expect("a marked Telegram source must have a valid numeric provider message ID");
    assert!(reply_to > 0 && reply_to <= i64::from(i32::MAX));
    assert_eq!(
        Some(reply_to),
        j.telegram_provider_ids
            .lock()
            .unwrap()
            .get(anchor)
            .map(|id| i64::from(*id)),
        "the wire reply must name the provider message for this exact local source"
    );
    for receipt in &prepared.receipts {
        let outbound = receipt.outbound_message_id.as_deref().unwrap();
        assert_eq!(receipt.platform_message_ids.len(), 1);
        let count = j
            .state
            .db
            .collection::<Document>("channel_messages")
            .count_documents(doc! {
                "_id":outbound,"user_id":OWNER,"channel_bot_id":&j.channel.channel_bot_id,
                "conversation_id":&j.channel.route_id,"direction":"outbound","platform":"telegram",
                "platform_conversation_id":"123","reply_to_message_id":anchor,
                "platform_message_id":&receipt.platform_message_ids[0]
            })
            .await
            .unwrap();
        assert_eq!(count, 1, "each result part must retain its original source");
        let transport = j
            .state
            .db
            .collection::<ChannelReplyDelivery>("channel_reply_deliveries")
            .find_one(
                doc! {"user_id":OWNER,"channel_bot_id":&j.channel.channel_bot_id,
                "inbound_message_id":anchor,"parts.outbound_message_id":outbound},
            )
            .await
            .unwrap()
            .unwrap();
        assert!(transport.complete);
        assert_eq!(transport.expected_parts, 1);
        assert_eq!(transport.parts.len(), 1);
        assert!(transport.parts[0].status == PartStatus::Accepted);
        assert_eq!(
            transport.parts[0].platform_message_ids,
            receipt.platform_message_ids
        );
        assert!(transport.parts[0].formatting_fallback.is_none());
    }

    // Telegram receives the complete rendered plan, including entities and the
    // exact numeric source reply anchor. Compare whole bodies for every part;
    // marker-only matching could hide a missing denial or rejection notice.
    let expected: Vec<Value> = parts
        .iter()
        .map(|part| {
            let mut body = json!({"chat_id":"123","text":part.text.as_deref().unwrap()});
            if let Some(entities) = part.metadata.as_ref().and_then(|m| m.get("entities")) {
                body["entities"] = entities.clone();
            } else {
                body["parse_mode"] = json!("Markdown");
            }
            body["reply_to_message_id"] = json!(reply_to);
            body
        })
        .collect();
    let received: Vec<Value> = j
        .chat
        .received_requests()
        .await
        .unwrap()
        .iter()
        .skip(cursor.requests)
        .filter(|request| request.url.path().ends_with("/sendMessage"))
        .map(|request| serde_json::from_slice(&request.body).unwrap())
        .collect();
    progress["later_sends"] = json!(received.len());
    let occurrences: Vec<_> = received
        .windows(expected.len())
        .filter(|window| *window == expected.as_slice())
        .collect();
    progress["matching_occurrences"] = json!(occurrences.len());
    let bodies = occurrences.first()?;
    assert_eq!(
        occurrences.len(),
        1,
        "the final result occurrence must be sent exactly once"
    );
    assert_eq!(
        received
            .iter()
            .filter(|body| expected.contains(body))
            .count(),
        expected.len(),
        "no final result part may be duplicated"
    );
    Some(
        bodies
            .iter()
            .map(|body| body["text"].as_str().unwrap())
            .collect::<Vec<_>>()
            .join(""),
    )
}

async fn later_dm_report(
    j: &Journey,
    cursor: &DeliveryCursor,
    review: &ApprovalRequest,
    marker: &str,
) -> String {
    let binding = review.supervisor_write.as_ref().unwrap();
    let task = &binding.marked.as_ref().unwrap().task;
    assert_eq!(binding.source.channel.channel_id, j.channel.id);
    let mut progress = json!({"phase":"matching_owner_event"});
    let result = tokio::time::timeout(TEST_WAIT_TIMEOUT, async {
        loop {
            let owner_turn = j
                .observed
                .lock()
                .await
                .iter()
                .skip(cursor.observations)
                .find(|event| {
                    event["stage"] == "supervisor_event"
                        && event["conversation_id"] == binding.source.channel.conversation_id
                        && event["sources"].as_array().unwrap().iter().any(|source| {
                            source["id"] == binding.specialist_turn
                                && source["agent_id"] == binding.specialist_agent
                                && source["task_root"] == task.task.root_id
                                && source["task_epoch"] == task.epoch
                        })
                })
                .and_then(|event| event["turn_id"].as_str().map(str::to_owned));
            if let Some(turn) = owner_turn {
                let history = owner_history(j, &binding.source.channel.conversation_id).await;
                progress = json!({"owner_turn":turn,"phase":"matching_saved_result"});
                if let Some(message) = history["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|m| m["role"] == "assistant" && m["turn_id"] == turn)
                    .filter(|m| m["text"].as_str().is_some_and(|text| text.contains(marker)))
                {
                    j.settlements.lock().await.wait(&turn).await;
                    if let Some(report) =
                        confirmed_dm_report(j, cursor, &turn, message, task, &mut progress).await
                    {
                        return report;
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    match result {
        Ok(report) => report,
        Err(_) => panic!(
            "a later complete rendered send must match specialist turn {}, agent {}, task {} and owner {}: progress={progress}; {}",
            binding.specialist_turn,
            binding.specialist_agent,
            task.task.root_id,
            binding.source.channel.conversation_id,
            review_diagnostics(j).await
        ),
    }
}

async fn reject_other_routes(j: &Journey, review: &ApprovalRequest, code: &str) {
    let mut wrong = event(&format!("yes write-{code}"), "8", "ws7-marked-wrong-sender");
    wrong["event_context"]["activity"]["conversation"]["id"] = json!("123");
    let _ = body_text(respond(&j.state, &j.key, &wrong, "ws7-marked-wrong-sender").await).await;
    assert_eq!(load(j, &review.id).await.status, "pending");
    assert_no_write(j);
    let other = "conv_22222222222222222222222222222222";
    assert_eq!(
        put_conversation(
            State(j.state.clone()),
            Path(("bnd_ws7".into(), other.into())),
            bearer(&j.key)
        )
        .await
        .status(),
        StatusCode::OK
    );
    let mut wrong = event(&format!("yes write-{code}"), "7", "ws7-marked-wrong-chat");
    wrong["conversation"] = json!(other);
    wrong["event_context"]["conversation_id"] = json!(other);
    wrong["event_context"]["activity"]["conversation"]["id"] = json!("456");
    let _ = body_text(respond(&j.state, &j.key, &wrong, "ws7-marked-wrong-chat").await).await;
    let current = load(j, &review.id).await;
    assert_eq!(current.status, "pending");
    assert!(
        current
            .supervisor_write
            .as_ref()
            .unwrap()
            .dm_decision_receipt
            .is_none()
    );
    assert_eq!(
        current
            .supervisor_write
            .as_ref()
            .unwrap()
            .source
            .channel
            .event_id,
        review
            .supervisor_write
            .as_ref()
            .unwrap()
            .source
            .channel
            .event_id
    );
    assert_no_write(j);
}

async fn initial_gap(j: &Journey) -> ApprovalRequest {
    initial_gap_stage(j, 1).await
}

#[derive(Default)]
struct LookupTrace {
    provider: std::sync::Mutex<Vec<Value>>,
    telegram: std::sync::Mutex<Vec<(Value, String)>>,
    next_message: AtomicUsize,
}

#[derive(Debug, PartialEq)]
struct LookupReplaySnapshot {
    deliveries: Vec<Document>,
    saved_results: Vec<Document>,
    relay_deliveries: Vec<Document>,
    outbound_messages: Vec<Document>,
    telegram_wire: Vec<Value>,
    telegram_receipts: Vec<(Value, String)>,
    next_message: usize,
}

async fn lookup_replay_rows(j: &Journey, collection: &str, filter: Document) -> Vec<Document> {
    j.state
        .db
        .collection::<Document>(collection)
        .find(filter)
        .sort(doc! {"_id":1})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap()
}

async fn lookup_replay_snapshot(j: &Journey, trace: &LookupTrace) -> LookupReplaySnapshot {
    // This database belongs to this journey. Do not filter by the old final's
    // marker, source, status or IDs: a new or misrouted occurrence must appear.
    let deliveries = lookup_replay_rows(j, "execution_permission_deliveries", doc! {}).await;
    assert!(!deliveries.is_empty());
    let message_ids: Vec<_> = deliveries
        .iter()
        .map(|delivery| delivery.get_str("message_id").unwrap().to_owned())
        .collect();
    let saved_results =
        lookup_replay_rows(j, "assistant_messages", doc! {"_id":{"$in":message_ids}}).await;
    let relay_deliveries = lookup_replay_rows(j, "channel_reply_deliveries", doc! {}).await;
    let outbound_messages =
        lookup_replay_rows(j, "channel_messages", doc! {"direction":"outbound"}).await;
    let telegram_wire = j
        .chat
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|request| request.url.path().ends_with("/sendMessage"))
        .map(|request| {
            json!({"method":request.method.as_str(),"path":request.url.path(),
                "query":request.url.query(),"body":request.body_json::<Value>().unwrap()})
        })
        .collect();
    let telegram_receipts = trace.telegram.lock().unwrap().clone();
    let next_message = trace.next_message.load(Ordering::SeqCst);
    assert_eq!(next_message, telegram_receipts.len());
    let returned_ids: std::collections::HashSet<_> =
        telegram_receipts.iter().map(|(_, id)| id).collect();
    assert_eq!(returned_ids.len(), telegram_receipts.len());
    LookupReplaySnapshot {
        deliveries,
        saved_results,
        relay_deliveries,
        outbound_messages,
        telegram_wire,
        telegram_receipts,
        next_message,
    }
}

async fn lookup_replay_turns(
    j: &Journey,
    conversations: &[String],
) -> std::collections::BTreeSet<(String, String)> {
    let mut turns: std::collections::BTreeSet<_> = lookup_replay_rows(
        j,
        "assistant_messages",
        doc! {"user_id":OWNER,"conversation_id":{"$in":conversations.to_vec()},"role":"assistant"},
    )
    .await
    .iter()
    .map(|message| {
        (
            message.get_str("conversation_id").unwrap().to_owned(),
            message.get_str("turn_id").unwrap().to_owned(),
        )
    })
    .collect();
    // Include admitted turns before they have a durable assistant message.
    for conversation in lookup_replay_rows(
        j,
        "assistant_conversations",
        doc! {"user_id":OWNER,"_id":{"$in":conversations.to_vec()}},
    )
    .await
    {
        if let Ok(active) = conversation.get_document("active_turn") {
            turns.insert((
                conversation.get_str("_id").unwrap().to_owned(),
                active.get_str("turn_id").unwrap().to_owned(),
            ));
        }
    }
    turns
}

async fn settle_lookup_replay_work(j: &Journey, specialist: &str, owner: &str) {
    let conversations = vec![specialist.to_owned(), owner.to_owned()];
    tokio::time::timeout(TEST_WAIT_TIMEOUT, async {
        loop {
            // Capture both conversations together. A turn can finish, enqueue
            // the other thread and clear active_turn while its hook still runs.
            let joined = lookup_replay_turns(j, &conversations).await;
            for (_, turn) in &joined {
                j.settlements.lock().await.wait(turn).await;
            }
            let mut busy = false;
            for conversation in &conversations {
                let row = engine::get(&j.state.db, OWNER, conversation).await.unwrap();
                if row.active_turn.is_some() || !row.pending_events.is_empty() {
                    busy = true;
                    crate::handlers::assistant_team::wake(&j.state, OWNER, conversation).await;
                }
            }
            if !busy && lookup_replay_turns(j, &conversations).await == joined {
                let deliveries =
                    lookup_replay_rows(j, "execution_permission_deliveries", doc! {}).await;
                for delivery in deliveries {
                    crate::handlers::nyxbot::execution_delivery::for_turn(
                        &j.state,
                        delivery.get_str("turn_id").unwrap(),
                    )
                    .await;
                }
                // for_turn processes Pending and logs errors; its return alone
                // is no completion proof. Recheck the complete hook set, both
                // queues and actual durable delivery outcomes after draining.
                for conversation in &conversations {
                    let row = engine::get(&j.state.db, OWNER, conversation).await.unwrap();
                    busy |= row.active_turn.is_some() || !row.pending_events.is_empty();
                }
                if !busy && lookup_replay_turns(j, &conversations).await == joined {
                    let deliveries =
                        lookup_replay_rows(j, "execution_permission_deliveries", doc! {}).await;
                    assert!(!deliveries.is_empty());
                    for delivery in deliveries {
                        let delivery: crate::models::execution_permission_channel::Delivery =
                            bson::from_document(delivery).unwrap();
                        assert_eq!(
                            delivery.state, "confirmed",
                            "every result delivery must have a successful durable outcome"
                        );
                        let plan = delivery.preparation.as_ref().unwrap();
                        assert!(plan.total > 0);
                        assert_eq!(plan.next, plan.total);
                        assert_eq!(plan.receipts.len(), usize::try_from(plan.total).unwrap());
                    }
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("a stable set of replay turns, queues and successful deliveries must finish");
}

fn lookup_response_frames(stream: &str) -> Vec<Value> {
    stream
        .lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect()
}

fn lookup_completed_response(stream: &str) -> Value {
    let completed: Vec<Value> = lookup_response_frames(stream)
        .into_iter()
        .filter(|frame| frame["type"] == "response.completed")
        .collect();
    assert_eq!(completed.len(), 1);
    completed[0]["response"].clone()
}

async fn trace_lookup_journey(j: &Journey) -> Arc<LookupTrace> {
    let trace = Arc::new(LookupTrace::default());
    let provider = trace.clone();
    let ledger = j.ledger.clone();
    let selected = j.script.selected.clone();
    Mock::given(method("PUT"))
        .and(path_regex(
            ".*/bitable/v1/apps/bascnLedger/tables/tblLedger/records/[^/]+$",
        ))
        .respond_with(move |request: &wiremock::Request| {
            let record = request.url.path().rsplit('/').next().unwrap();
            let body: Value = request.body_json().unwrap();
            assert_eq!(record, selected);
            assert_eq!(body, json!({"fields":{"Status":"Approved"}}));
            let mut ledger = ledger.lock().unwrap();
            ledger.writes.push((record.into(), body.clone()));
            ledger.target = "Approved".into();
            let result = json!({"code":0,"data":{"record":{"record_id":record}},
                "receipt_id":Uuid::new_v4().to_string()});
            provider.provider.lock().unwrap().push(json!({
                "method":"PUT","path":request.url.path(),"body":body,"result":result,
                "request_id":request.headers.get("x-request-id").and_then(|value| value.to_str().ok()),
                "traceparent":request.headers.get("traceparent").and_then(|value| value.to_str().ok())
            }));
            ResponseTemplate::new(200).set_body_json(result)
        })
        .with_priority(1)
        .mount(&j._ledger_server)
        .await;
    let provider = trace.clone();
    let ledger = j.ledger.clone();
    let script = j.script.clone();
    Mock::given(method("POST"))
        .and(path_regex(
            ".*/bitable/v1/apps/bascnLedger/tables/tblLedger/records/search$",
        ))
        .respond_with(move |request: &wiremock::Request| {
            let mut ledger = ledger.lock().unwrap();
            let target = ledger.target.clone();
            ledger.reads.push(target);
            let receipt_id = Uuid::new_v4().to_string();
            let result = json!({"code":0,"receipt_id":receipt_id,
                "data":{"items":[
                    {"record_id":script.control,"fields":{"Status":ledger.control,
                        "Observation":format!("provider-search-{}:{}",ledger.reads.len(),script.control)}},
                    {"record_id":script.selected,"fields":{"Status":ledger.target,
                        "Observation":format!("provider-search-{}:{}. Provider read {}",ledger.reads.len(),script.selected,receipt_id)}}
                ],"has_more":false}});
            provider.provider.lock().unwrap().push(json!({
                "method":"POST","path":request.url.path(),
                "body":request.body_json::<Value>().unwrap(),"result":result,
                "request_id":request.headers.get("x-request-id").and_then(|value| value.to_str().ok()),
                "traceparent":request.headers.get("traceparent").and_then(|value| value.to_str().ok())
            }));
            ResponseTemplate::new(200).set_body_json(result)
        })
        .with_priority(1)
        .mount(&j._ledger_server)
        .await;
    let telegram = trace.clone();
    Mock::given(path_regex(".*/sendMessage$"))
        .respond_with(move |request: &wiremock::Request| {
            let id = 10_000 + telegram.next_message.fetch_add(1, Ordering::SeqCst);
            telegram
                .telegram
                .lock()
                .unwrap()
                .push((request.body_json().unwrap(), id.to_string()));
            ResponseTemplate::new(200).set_body_json(json!({"ok":true,"result":{"message_id":id}}))
        })
        .with_priority(1)
        .mount(&j.chat)
        .await;
    trace
}

#[tokio::test]
async fn supervisor_write_marked_fresh_readback_skips_owner_lookup_and_revalidates_source() {
    use crate::services::execution_permission_dispatch::proposals::owner_lookup_test::Fault;
    for proxy in [false, true] {
        for source in ["live", "revoked", "guest", "readiness"] {
            let j = Box::pin(marked_journey(proxy)).await;
            j.script.repeat_after_resume.store(true, Ordering::SeqCst);
            let proposal = initial_gap(&j).await;
            let trace = trace_lookup_journey(&j).await;
            let effect = proposals::owner_lookup_test::prepared_witness(&j.state, &proposal).await;
            web_allow(&j, &proposal, "operation", &Uuid::new_v4().to_string()).await;
            let (review, code) = wait_review(&j).await;
            let binding = review.supervisor_write.as_ref().unwrap();
            let channel = binding.source.channel.channel_id.clone();
            let specialist = binding.specialist_conversation.clone();
            let specialist_turn = binding.specialist_turn.clone();
            let after_receipt = if source == "live" {
                None
            } else {
                let hook: proposals::ModelApprovalHook = Arc::new(move |db, request| {
                    let channel = channel.clone();
                    let specialist = specialist.clone();
                    let specialist_turn = specialist_turn.clone();
                    Box::pin(async move {
                        let stored = db
                            .collection::<ApprovalRequest>("approval_requests")
                            .find_one(doc! {"_id":&request.id})
                            .await
                            .unwrap()
                            .unwrap();
                        let p = proposals::proposal(&stored).unwrap();
                        assert_eq!(p.state, "completed");
                        assert_eq!(stored.activity_outcome.as_deref(), Some("completed"));
                        assert!(p.result.is_some());
                        assert_eq!(p.resume_turn_id.as_deref(), Some(specialist_turn.as_str()));
                        let result = if source == "readiness" {
                            db.collection::<Document>("security_replicas").update_many(
                                doc! {}, doc! {"$pull":{"capabilities":crate::services::supervisor_write::READINESS}},
                            ).await.unwrap()
                        } else if source == "guest" {
                            db.collection::<Document>("assistant_conversations")
                                .update_one(
                                    doc! {"_id":&specialist,"guest_turn":false,
                                    "active_turn.turn_id":&specialist_turn},
                                    doc! {"$set":{"guest_turn":true}},
                                )
                                .await
                                .unwrap()
                        } else {
                            db.collection::<Document>("nyxbot_channels")
                                .update_one(
                                    doc! {"_id":&channel,"owner_sender_ids":"7"},
                                    doc! {"$set":{"owner_sender_ids":[]}},
                                )
                                .await
                                .unwrap()
                        };
                        assert_eq!(result.modified_count, 1);
                    })
                });
                Some(hook)
            };
            let fault = Fault::arm(&j.state.db, after_receipt);
            assert_no_write(&j);
            assert!(trace.provider.lock().unwrap().is_empty());
            let delivery = cursor(&j).await;
            let decision =
                body_text(owner(&j, &format!("yes write-{code}"), "ws7-lookup-yes").await).await;
            assert!(decision.contains("Write approval saved"));
            let completed = wait_terminal(&j, &proposal.id).await;
            assert_eq!(completed.activity_outcome.as_deref(), Some("completed"));
            assert_eq!(proposals::proposal(&completed).unwrap().state, "completed");
            tokio::time::timeout(TEST_WAIT_TIMEOUT, async {
                while fault.receipts() != 1 {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap();
            if source == "live" {
                let marker = format!("provider-search-3:{}", j.script.selected);
                let report = later_dm_report(&j, &delivery, &review, &marker).await;
                assert_row_report(&report, &j, "Approved", 3);
                wait_idle(&j, &binding.specialist_conversation).await;
                let provider = trace.provider.lock().unwrap().clone();
                assert_eq!(provider.len(), 2);
                assert_eq!(provider[0]["method"], "PUT");
                assert_eq!(provider[1]["method"], "POST");
                assert_eq!(provider[0]["body"], json!({"fields":{"Status":"Approved"}}));
                assert!(
                    provider[0]["path"]
                        .as_str()
                        .unwrap()
                        .ends_with(&j.script.selected)
                );
                let write_id = provider[0]["result"]["receipt_id"].as_str().unwrap();
                let read_id = provider[1]["result"]["receipt_id"].as_str().unwrap();
                assert_ne!(write_id, read_id);
                assert!(report.contains(read_id));
                assert!(!report.contains(write_id));
                if let Some(expected) = effect.generated_correlation.as_deref() {
                    assert_eq!(effect.retained_correlation.as_deref(), Some(expected));
                    assert!(Uuid::parse_str(expected).is_ok());
                    assert_ne!(
                        provider[0]["request_id"], expected,
                        "turn egress replaces the retained ingress correlation after semantic validation"
                    );
                } else {
                    assert!(!proxy, "only MCP omits the original HTTP correlation");
                }
                for request in &provider {
                    let request_id =
                        Uuid::parse_str(request["request_id"].as_str().unwrap()).unwrap();
                    assert_eq!(request_id.get_version_num(), 4);
                    if let Some(parent) = request["traceparent"].as_str() {
                        let parts: Vec<_> = parent.split('-').collect();
                        assert_eq!(parts.len(), 4);
                        assert_eq!(parts[0], "00");
                        assert_eq!(
                            parts[1],
                            Uuid::parse_str(&binding.specialist_turn)
                                .unwrap()
                                .simple()
                                .to_string()
                        );
                        assert_eq!(parts[2].len(), 16);
                        assert_ne!(u64::from_str_radix(parts[2], 16).unwrap(), 0);
                        assert_eq!(parts[3], "01");
                    }
                }
                assert_ne!(provider[0]["request_id"], provider[1]["request_id"]);
                assert!(Uuid::parse_str(write_id).is_ok());
                assert!(Uuid::parse_str(read_id).is_ok());
                assert_eq!(effect.method, "PUT");
                assert!(
                    provider[0]["path"]
                        .as_str()
                        .unwrap()
                        .ends_with(effect.path.trim_start_matches('/'))
                );
                assert_eq!(effect.body, provider[0]["body"]);
                let p = proposals::proposal(&completed).unwrap();
                assert_eq!(
                    p.effect_id,
                    proposals::proposal(&proposal).unwrap().effect_id
                );
                assert_eq!(
                    p.prepared_digest,
                    proposals::proposal(&proposal).unwrap().prepared_digest
                );
                assert!(p.claim_id.is_some());
                assert!(p.grant_id.is_some());
                assert_eq!(
                    p.resume_turn_id.as_deref(),
                    Some(binding.specialist_turn.as_str())
                );
                let receipt = proposals::result_for_human(&j.state, &completed)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    receipt,
                    "Operation finished (HTTP 200). A provider receipt was received; an independent read is required before reporting the final row state."
                );
                let observations = j.observed.lock().await.clone();
                let readback = observations
                    .iter()
                    .find(|event| event["stage"] == "retained_readback")
                    .unwrap();
                assert_eq!(
                    tool_value(&readback["result"]).unwrap(),
                    provider[1]["result"]
                );
                assert_eq!(readback["turn_id"], binding.specialist_turn);
                assert_eq!(readback["requested"]["record"], j.script.selected);
                assert_ne!(readback["requested"]["record"], j.script.control);
                let owner_turn = observations
                    .iter()
                    .find(|event| {
                        event["stage"] == "supervisor_event"
                            && event["sources"]
                                .as_array()
                                .unwrap()
                                .iter()
                                .any(|s| s["id"] == binding.specialist_turn)
                    })
                    .unwrap();
                let saved = j.state.db.collection::<crate::models::execution_permission_channel::Delivery>("execution_permission_deliveries")
                    .find_one(doc! {"user_id":OWNER,"conversation_id":&binding.source.channel.conversation_id,
                        "turn_id":owner_turn["turn_id"].as_str().unwrap(),"state":"confirmed",
                        "task.task.root_id":&binding.marked.as_ref().unwrap().task.task.root_id,
                        "task.channel_source.event_id":&binding.marked.as_ref().unwrap().task.channel_source.as_ref().unwrap().event_id
                    }).await.unwrap().unwrap();
                let telegram = trace.telegram.lock().unwrap().clone();
                for part in &saved.preparation.as_ref().unwrap().receipts {
                    let matches: Vec<_> = telegram
                        .iter()
                        .filter(|(_, id)| part.platform_message_ids == [id.clone()])
                        .collect();
                    assert_eq!(matches.len(), 1);
                    assert_eq!(matches[0].0["chat_id"], "123");
                    assert!(matches[0].0["reply_to_message_id"].as_i64().unwrap() > 0);
                    assert!(report.contains(matches[0].0["text"].as_str().unwrap()));
                }
                settle_lookup_replay_work(
                    &j,
                    &binding.specialist_conversation,
                    &binding.source.channel.conversation_id,
                )
                .await;
                let original = lookup_completed_response(&decision);
                let response_id = original["id"].as_str().unwrap().to_owned();
                let item_id = original["output"][0]["id"].as_str().unwrap();
                assert!(Uuid::parse_str(item_id.strip_prefix("msg_").unwrap()).is_ok());
                let original_text = "Write approval saved for the original waiting request. The specialist must read the record before confirming its final value.";
                let original_item = json!({"id":item_id,"type":"message","role":"assistant",
                    "content":[{"type":"output_text","text":original_text}]});
                // This fixture sends legacy metadata containing cmaeg.event
                // only, so accepts_prefix refuses stored-reply negotiation.
                assert_eq!(owner_text(&decision), original_text);
                assert_eq!(
                    lookup_response_frames(&decision),
                    vec![
                        json!({"type":"response.created","response":{"id":response_id,"status":"in_progress"}}),
                        json!({"type":"response.output_item.done","output_index":0,"item":original_item}),
                        json!({"type":"response.completed","response":{"id":response_id,"status":"completed","output":[original_item]}}),
                    ]
                );
                let bound_channel = crate::services::nyxbot_channel_setup_service::load_channel(
                    &j.state,
                    OWNER,
                    &j.channel.id,
                )
                .await
                .unwrap();
                assert_eq!(bound_channel.binding_id.as_deref(), Some("bnd_ws7"));
                let replay_source = doc! {"user_id":OWNER,"channel_id":&bound_channel.id,
                "event_id":"ws7-lookup-yes","relay_message_id":"ws7-lookup-yes",
                "response_read.commands.response_id":&response_id};
                let source_before =
                    lookup_replay_rows(&j, "nyxbot_events", replay_source.clone()).await;
                assert_eq!(source_before.len(), 1);
                assert_eq!(source_before[0].get_str("status").unwrap(), "refused");
                assert!(
                    source_before[0]
                        .get("turn_id")
                        .is_none_or(|id| id == &bson::Bson::Null)
                );
                assert!(!source_before[0].contains_key("response_reply"));
                let mapping: crate::models::nyxbot_response_read::ResponseRead =
                    bson::from_document(
                        source_before[0]
                            .get_document("response_read")
                            .unwrap()
                            .clone(),
                    )
                    .unwrap();
                assert_eq!(mapping.binding_id, bound_channel.binding_id);
                assert_eq!(mapping.commands.len(), 1);
                assert_eq!(mapping.commands[0].response_id, response_id);
                let identity = sha256_hex(format!("{}:bnd_ws7:{PARTITION}", bound_channel.id));
                let conversation = format!("nyxbot_{}", &identity[..32]);
                assert_eq!(mapping.conversation_id, conversation);
                let expected_replay: Vec<Value> = [
                    (0, "created", "queued"),
                    (1, "in_progress", "in_progress"),
                    (2, "completed", "completed"),
                ].into_iter().map(|(sequence, kind, status)| json!({
                    "type":format!("response.{kind}"),"sequence_number":sequence,
                    "response":{"id":response_id,"object":"response","status":status,"output":[],
                        "conversation":{"id":conversation},"metadata":{"cmaeg.event":"ws7-lookup-yes"}}
                })).collect();
                let ack = crate::handlers::nyxbot::response_read::load(
                    &j.state,
                    &bound_channel,
                    &response_id,
                )
                .await
                .unwrap()
                .unwrap();
                assert!(ack.admitted && ack.terminal);
                assert!(ack.reply.is_none());
                assert_eq!(ack.payload.frames, expected_replay);
                assert_eq!(ack.payload.snapshot, expected_replay[2]["response"]);
                // Legacy no-turn replay reconstructs empty output. The original
                // acknowledgement above is not stored/re-emitted as a reply,
                // and no Telegram send is exempted as an acknowledgement.
                let before_replay = lookup_replay_snapshot(&j, &trace).await;
                let replay =
                    body_text(owner(&j, &format!("yes write-{code}"), "ws7-lookup-yes").await)
                        .await;
                assert_eq!(lookup_response_frames(&replay), expected_replay);
                crate::handlers::assistant_team::wake(
                    &j.state,
                    OWNER,
                    &binding.specialist_conversation,
                )
                .await;
                settle_lookup_replay_work(
                    &j,
                    &binding.specialist_conversation,
                    &binding.source.channel.conversation_id,
                )
                .await;
                assert_eq!(
                    later_dm_report(&j, &delivery, &review, &marker).await,
                    report
                );
                assert_eq!(
                    lookup_replay_rows(&j, "nyxbot_events", replay_source).await,
                    source_before
                );
                assert_eq!(lookup_replay_snapshot(&j, &trace).await, before_replay);
                assert_eq!(*trace.provider.lock().unwrap(), provider);
            } else {
                wait_idle(&j, &binding.specialist_conversation).await;
                assert_eq!(trace.provider.lock().unwrap().len(), 1);
                assert!(
                    !j.observed
                        .lock()
                        .await
                        .iter()
                        .any(|event| event["stage"] == "retained_readback")
                );
                let history = owner_history(&j, &binding.specialist_conversation).await;
                assert!(history["messages"].as_array().unwrap().iter().any(
                    |message| message["role"] == "assistant"
                        && message["turn_id"] == binding.specialist_turn
                        && message["error_code"]
                            == if source == "readiness" {
                                "assistant_unavailable"
                            } else {
                                "cancelled"
                            }
                ));
            }
            assert_eq!(
                fault.lookups(),
                0,
                "{source}: assigned v5 never queries owner receipts"
            );
            let completed = load(&j, &proposal.id).await;
            assert!(
                proposals::proposal(&completed)
                    .unwrap()
                    .owner_continuation
                    .is_none()
            );
            let ledger = j.ledger.lock().unwrap();
            assert_eq!(ledger.writes.len(), 1);
            assert_eq!(ledger.control, "Untouched");
            assert_eq!(
                ledger.reads,
                if source == "live" {
                    vec!["Pending", "Pending", "Approved"]
                } else {
                    vec!["Pending", "Pending"]
                }
            );
            drop(ledger);
            remove_adapter(&j);
        }
    }
}

async fn initial_gap_stage(j: &Journey, stage: usize) -> ApprovalRequest {
    let listing = marked_assign(
        j,
        "Ask accountant for today's pending ledger rows",
        "ws7-marked-list",
    )
    .await;
    let list = owner_text(
        &tokio::time::timeout(TEST_WAIT_TIMEOUT, listing)
            .await
            .unwrap()
            .unwrap(),
    );
    assert_row_report(&list, j, "Pending", 1);
    assert!(list.contains(&format!("record {}: Status = Untouched", j.script.control)));
    assert_no_write(j);
    j.stage.store(stage, Ordering::SeqCst);
    let result = marked_assign(j, &j.script.selection(), "ws7-marked-write").await;
    let initial = owner_text(
        &tokio::time::timeout(TEST_WAIT_TIMEOUT, result)
            .await
            .unwrap()
            .unwrap(),
    );
    assert!(
        initial.contains(NO_CONFIRMATION),
        "a pending write cannot confirm a final value"
    );
    let row = wait_proposal(j).await;
    let p = proposals::proposal(&row).unwrap();
    assert_eq!(row.status, "pending");
    assert!(p.task.channel_source.is_some());
    assert!(p.report_to.is_some());
    assert!(matches!(
        &p.contract.subject.principal,
        crate::models::execution_permission::Principal::Agent(_)
    ));
    assert_no_write(j);
    assert_eq!(
        j.state
            .db
            .collection::<Document>("approval_requests")
            .count_documents(doc! {"supervisor_write":{"$ne":null}})
            .await
            .unwrap(),
        0,
        "the web-only gap cannot be answered with a DM decision"
    );
    let _ = body_text(marked_owner(j, "yes write-000000000000", "ws7-marked-not-web").await).await;
    assert_eq!(load(j, &row.id).await.status, "pending");
    row
}

fn remove_adapter(j: &Journey) {
    crate::handlers::channel_relay::TEST_REPLY_ADAPTERS
        .lock()
        .unwrap()
        .remove(&j.channel.channel_bot_id);
}

#[tokio::test]
async fn supervisor_write_public_destination_keeps_owner_history_and_refuses_web_decisions() {
    use crate::handlers::approvals::{self, ApprovalRequestsQuery};
    for marked in [false, true] {
        let j = if marked {
            Box::pin(marked_journey(false)).await
        } else {
            Box::pin(setup_journey("api-feishu", false)).await
        };
        let auth = || crate::test_utils::test_auth_user(OWNER);
        let query = || {
            axum::extract::Query(ApprovalRequestsQuery {
                status: None,
                page: Some(1),
                per_page: Some(50),
                org_id: None,
                include_admin_orgs: None,
            })
        };
        let mut connected = None;
        if marked {
            let proposal = initial_gap(&j).await;
            let Json(public) = approvals::get_request_by_id(
                State(j.state.clone()),
                auth(),
                Path(proposal.id.clone()),
            )
            .await
            .unwrap();
            let public = serde_json::to_value(public).unwrap();
            assert!(public.get("decision_destination").is_none());
            assert_eq!(public["status"], "pending");
            assert_eq!(
                public["execution_proposal"]["review_path"],
                crate::services::assistant_links::AssistantPage::ReviewCard {
                    conversation: &proposals::proposal(&proposal).unwrap().conversation_id,
                    card: &proposal.id,
                }
                .path()
            );
            web_allow(&j, &proposal, "operation", &Uuid::new_v4().to_string()).await;
        } else {
            connected = Some(start(&j, 1).await);
        }
        let (review, code) = wait_review(&j).await;
        let binding = review.supervisor_write.as_ref().unwrap();
        assert_eq!(binding.version, if marked { 2 } else { 1 });
        let Json(public) =
            approvals::get_request_by_id(State(j.state.clone()), auth(), Path(review.id.clone()))
                .await
                .unwrap();
        let public = serde_json::to_value(public).unwrap();
        assert_eq!(public["decision_destination"], "originating_owner_chat");
        assert_eq!(public["status"], "pending");
        assert!(public.get("execution_proposal").is_none());
        assert!(public.get("supervisor_write").is_none());
        for private in [
            &binding.code_digest,
            &binding.body_digest,
            &binding.url_digest,
            &binding.authority,
            &binding.source.channel.event_id,
        ] {
            assert!(!public.to_string().contains(private));
        }
        let Json(list) = approvals::list_requests(State(j.state.clone()), auth(), query())
            .await
            .unwrap();
        let listed = list
            .requests
            .into_iter()
            .find(|r| r.id == review.id)
            .expect("owner history retains its bound request");
        assert_eq!(serde_json::to_value(listed).unwrap(), public);

        let thread =
            engine::approval_history(&j.state.db, OWNER, &binding.specialist_key, &[&review.id])
                .await
                .unwrap();
        let card = thread
            .into_iter()
            .find(|r| r.id == review.id)
            .expect("the linked specialist activity retains its request");
        let card = serde_json::to_value(
            crate::handlers::assistant_nyxagent::ChatApprovalResponse::from(card),
        )
        .unwrap();
        assert_eq!(card["decision_destination"], "originating_owner_chat");
        assert_eq!(card["review_path"], "/assistant/approvals");
        assert!(card.get("supervisor_write").is_none());

        let other = "99999999-9999-4999-8999-999999999999";
        let denied = approvals::get_request_by_id(
            State(j.state.clone()),
            crate::test_utils::test_auth_user(other),
            Path(review.id.clone()),
        )
        .await
        .unwrap_err();
        assert!(denied.is_forbidden());
        assert_eq!(denied.into_response().status(), StatusCode::FORBIDDEN);
        let Json(other_list) = approvals::list_requests(
            State(j.state.clone()),
            crate::test_utils::test_auth_user(other),
            query(),
        )
        .await
        .unwrap();
        assert!(!other_list.requests.iter().any(|r| r.id == review.id));
        for approved in [false, true] {
            let denied = approvals::decide_request(
                State(j.state.clone()),
                auth(),
                Path(review.id.clone()),
                crate::telemetry::TelemetryContext::default(),
                HeaderMap::new(),
                Json(approvals::DecideRequest {
                    approved,
                    duration_sec: None,
                }),
            )
            .await
            .unwrap_err();
            assert!(denied.is_forbidden());
            assert_eq!(denied.into_response().status(), StatusCode::FORBIDDEN);
            assert_eq!(load(&j, &review.id).await.status, "pending");
            assert_no_write(&j);
        }
        let mut ordinary = review.clone();
        ordinary.id = Uuid::new_v4().to_string();
        ordinary.idempotency_key = Uuid::new_v4().to_string();
        ordinary.supervisor_write = None;
        j.state
            .db
            .collection::<ApprovalRequest>("approval_requests")
            .insert_one(&ordinary)
            .await
            .unwrap();
        let Json(control) =
            approvals::get_request_by_id(State(j.state.clone()), auth(), Path(ordinary.id.clone()))
                .await
                .unwrap();
        assert!(
            serde_json::to_value(control)
                .unwrap()
                .get("decision_destination")
                .is_none()
        );
        // The distinct ordinary row is only a public projection control. Remove
        // it before releasing the real waiter so chat_approvals cannot include
        // unrelated pending activity in the owner model or acknowledgement.
        let requests = j
            .state
            .db
            .collection::<ApprovalRequest>("approval_requests");
        let removed = requests
            .delete_one(doc! {"_id":&ordinary.id,"user_id":OWNER,"supervisor_write":null})
            .await
            .unwrap();
        assert_eq!(removed.deleted_count, 1);
        assert!(
            requests
                .find_one(doc! {"_id":&ordinary.id})
                .await
                .unwrap()
                .is_none()
        );

        let delivery = cursor(&j).await;
        let decision =
            body_text(owner(&j, &format!("no write-{code}"), "ws7-public-boundary-deny").await)
                .await;
        assert!(decision.contains("Write rejected. This decision authorizes no write."));
        let rejected = load(&j, &review.id).await;
        assert_eq!(rejected.status, "rejected");
        assert_eq!(
            rejected.decision_channel.as_deref(),
            Some("supervisor_owner_dm")
        );
        assert!(rejected.decided_at.is_some());
        assert!(!rejected.supervisor_write.as_ref().unwrap().dispatching);
        if let Some(connected) = connected {
            let report = tokio::time::timeout(TEST_WAIT_TIMEOUT, connected)
                .await
                .unwrap()
                .unwrap();
            // The unmarked connected model independently reads after refusal.
            // That valid Pending observation is distinct from the marked
            // retained receipt's intentionally unconfirmed outcome below.
            let text = owner_text(&report);
            assert_row_report(&text, &j, "Pending", 2);
            assert_row_report(&text, &j, "Pending", 3);
            assert!(!text.contains("Status = Approved"));
            let observations = j.observed.lock().await;
            let readbacks: Vec<_> = observations
                .iter()
                .filter(|event| event["stage"] == "independent_readback")
                .collect();
            assert_eq!(readbacks.len(), 1);
            let observed = row_observation(&readbacks[0]["result"], &j.script.selected)
                .expect("the actual selected provider row from the independent read");
            assert_row_report(&observed, &j, "Pending", 3);
            assert!(text.contains(&observed));
            drop(observations);
            assert_eq!(
                j.ledger.lock().unwrap().reads,
                ["Pending", "Pending", "Pending"]
            );
            let provider = j._ledger_server.received_requests().await.unwrap();
            assert_eq!(
                provider
                    .iter()
                    .filter(|request| request.method.as_str() == "PUT")
                    .count(),
                0
            );
            assert_eq!(
                provider
                    .iter()
                    .filter(|request| request.method.as_str() == "POST"
                        && request.url.path().ends_with("/records/search"))
                    .count(),
                3
            );
        } else {
            later_dm_report(&j, &delivery, &review, NO_CONFIRMATION).await;
        }
        assert_no_write(&j);
        remove_adapter(&j);
    }
}

#[tokio::test]
async fn supervisor_write_marked_rejection_survives_readback_recovery_and_later_success() {
    for (proxy, already_matches, changed_later_inputs) in
        [(false, false, false), (true, true, true)]
    {
        let j = Box::pin(marked_journey(proxy)).await;
        let proposal = initial_gap(&j).await;
        j.script.reject_write.store(true, Ordering::SeqCst);
        j.script.hold_readback.store(true, Ordering::SeqCst);
        if already_matches {
            j.ledger.lock().unwrap().target = "Approved".into();
        }
        web_allow(&j, &proposal, "persistent", &Uuid::new_v4().to_string()).await;
        let (review, code) = wait_review(&j).await;
        let delivery = cursor(&j).await;
        let _ = body_text(owner(&j, &format!("yes write-{code}"), "ws7-provider-reject-yes").await)
            .await;
        let completed = wait_terminal(&j, &proposal.id).await;
        assert_eq!(completed.activity_outcome.as_deref(), Some("failed"));
        let p = proposals::proposal(&completed).unwrap();
        assert_eq!(p.state, "completed");
        assert_eq!(p.failure_code.as_deref(), Some("provider_http_rejected"));
        tokio::time::timeout(TEST_WAIT_TIMEOUT, async {
            while !j
                .observed
                .lock()
                .await
                .iter()
                .any(|e| e["stage"] == "readback_started")
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        let row = engine::get(&j.state.db, OWNER, &p.conversation_id)
            .await
            .unwrap();
        let egress = crate::handlers::assistant_nyxagent::http_egress(
            j.state.clone(),
            crate::test_utils::test_auth_user(OWNER),
        );
        let credential =
            crate::services::assistant_agent_credential_service::load_for_conversation(
                &j.state.db,
                &j.state.encryption_keys,
                &row.user_id,
                &row.id,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(credential.api_key_id, row.credential_api_key_id);
        for prior_code in [true, false] {
            if !prior_code {
                // A previously stored failed receipt may predate the explicit
                // rejection code; its exact request still records failed activity.
                j.state
                    .db
                    .collection::<Document>("approval_requests")
                    .update_one(
                        doc! {"_id":&proposal.id},
                        doc! {"$set":{"execution_proposal.v4.failure_code":null}},
                    )
                    .await
                    .unwrap();
            }
            let recovered = proposals::resume_turn(&j.state, egress.as_ref(), &row, &credential)
                .await
                .unwrap()
                .unwrap();
            let proposals::ResumeOutcome::Receipt(text) = recovered else {
                panic!("a terminal rejection never launches another continuation");
            };
            assert!(text.contains("provider rejected"));
            assert!(text.contains("unconfirmed"));
            assert!(p.owner_continuation.is_none());
            assert_eq!(j.ledger.lock().unwrap().writes.len(), 1);
        }
        j.script.release.add_permits(1);
        let final_report = later_dm_report(&j, &delivery, &review, "provider rejected").await;
        let observed = if already_matches {
            "Approved"
        } else {
            "Pending"
        };
        assert_row_report(&final_report, &j, observed, 3);
        assert_eq!(
            final_report
                .matches("The provider rejected this write;")
                .count(),
            1
        );
        assert!(
            final_report.contains("not confirmed as successful")
                && final_report.contains("observed state only")
        );
        {
            let ledger = j.ledger.lock().unwrap();
            assert_eq!(
                ledger.rejected.as_slice(),
                std::slice::from_ref(&j.script.selected)
            );
            assert_eq!(ledger.target, observed);
            assert_eq!(ledger.control, "Untouched");
            assert_eq!(
                ledger.writes,
                [(
                    j.script.selected.clone(),
                    json!({"fields":{"Status":"Approved"}})
                )]
            );
        }
        let binding = review.supervisor_write.as_ref().unwrap();
        wait_idle(&j, &binding.specialist_conversation).await;
        wait_idle(&j, &binding.source.channel.conversation_id).await;
        // A later occurrence must keep its own outcome. Cover both the same
        // reviewed inputs and a different effect that needs its own web review.
        j.script.reject_write.store(false, Ordering::SeqCst);
        j.script
            .hold_readback
            .store(changed_later_inputs, Ordering::SeqCst);
        let task = if changed_later_inputs {
            j.stage.store(4, Ordering::SeqCst);
            format!("{}. Also set Amount to 12", j.script.selection())
        } else {
            j.script.selection()
        };
        let result = marked_assign(&j, &task, "ws7-after-rejection").await;
        let report = if changed_later_inputs {
            let initial = owner_text(
                &tokio::time::timeout(TEST_WAIT_TIMEOUT, result)
                    .await
                    .unwrap()
                    .unwrap(),
            );
            assert!(initial.contains(NO_CONFIRMATION));
            let next_proposal = wait_proposal_after(&j, Some(&proposal.id)).await;
            let later = proposals::proposal(&next_proposal).unwrap();
            assert_ne!(later.task.task, p.task.task);
            assert_ne!(later.effect_id, p.effect_id);
            assert_ne!(later.prepared_digest, p.prepared_digest);
            assert_eq!(next_proposal.status, "pending");
            assert_eq!(
                j.state
                    .db
                    .collection::<Document>("approval_requests")
                    .count_documents(doc! {"execution_proposal.version":5})
                    .await
                    .unwrap(),
                2
            );
            assert_eq!(j.ledger.lock().unwrap().writes.len(), 1);
            web_allow(&j, &next_proposal, "operation", &Uuid::new_v4().to_string()).await;
            let (next, code) = wait_review(&j).await;
            assert_ne!(next.id, review.id);
            let next_delivery = cursor(&j).await;
            let _ =
                body_text(owner(&j, &format!("yes write-{code}"), "ws7-after-rejection-yes").await)
                    .await;
            let success = wait_terminal(&j, &next_proposal.id).await;
            assert_eq!(success.activity_outcome.as_deref(), Some("completed"));
            assert!(
                proposals::proposal(&success)
                    .unwrap()
                    .failure_code
                    .is_none()
            );
            tokio::time::timeout(TEST_WAIT_TIMEOUT, async {
                while !j
                    .observed
                    .lock()
                    .await
                    .iter()
                    .skip(next_delivery.observations)
                    .any(|e| e["stage"] == "readback_started")
                {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap();
            let current = engine::get(&j.state.db, OWNER, &later.conversation_id)
                .await
                .unwrap();
            let credential =
                crate::services::assistant_agent_credential_service::load_for_conversation(
                    &j.state.db,
                    &j.state.encryption_keys,
                    &current.user_id,
                    &current.id,
                )
                .await
                .unwrap()
                .unwrap();
            let recovered =
                proposals::resume_turn(&j.state, egress.as_ref(), &current, &credential)
                    .await
                    .unwrap()
                    .unwrap();
            let proposals::ResumeOutcome::Receipt(text) = recovered else {
                panic!("a later successful receipt cannot restart readback");
            };
            assert!(!text.contains("provider rejected"));
            assert!(text.contains("unconfirmed"));
            assert_eq!(
                load(&j, &proposal.id).await.activity_outcome.as_deref(),
                Some("failed")
            );
            j.script.release.add_permits(1);
            later_dm_report(&j, &next_delivery, &next, "provider-search-5:").await
        } else {
            let (next, code) = wait_review(&j).await;
            assert_ne!(next.id, review.id);
            let _ =
                body_text(owner(&j, &format!("yes write-{code}"), "ws7-after-rejection-yes").await)
                    .await;
            owner_text(
                &tokio::time::timeout(TEST_WAIT_TIMEOUT, result)
                    .await
                    .unwrap()
                    .unwrap(),
            )
        };
        assert_row_report(&report, &j, "Approved", 5);
        assert!(
            !report.contains("provider rejected")
                && !report.contains("not confirmed as successful")
        );
        {
            let ledger = j.ledger.lock().unwrap();
            assert_eq!(ledger.writes.len(), 2);
            assert_eq!(ledger.rejected.len(), 1);
            assert_eq!(ledger.reads.len(), 5);
            assert_eq!(
                ledger.writes[1].1,
                if changed_later_inputs {
                    json!({"fields":{"Amount":12,"Status":"Approved"}})
                } else {
                    json!({"fields":{"Status":"Approved"}})
                }
            );
            assert_eq!(ledger.target, "Approved");
            assert_eq!(ledger.control, "Untouched");
        }
        let actual = j._ledger_server.received_requests().await.unwrap();
        assert_eq!(
            actual
                .iter()
                .filter(|request| request.method.as_str() == "PUT")
                .count(),
            2
        );
        assert_eq!(
            actual
                .iter()
                .filter(|request| request.url.path().ends_with("/records/search"))
                .count(),
            5
        );
        remove_adapter(&j);
    }
}

#[tokio::test]
async fn program_unconfirmed_write_direct_and_approved_keep_the_claim() {
    use crate::services::{
        feature_flag_service as flags, mcp_programs, security_readiness_service as readiness,
    };
    for enrolled in [false, true] {
        let j = if enrolled {
            Box::pin(marked_journey(false)).await
        } else {
            Box::pin(setup_journey("api-feishu", false)).await
        };
        mcp_programs::ensure_indexes(&j.state.db).await.unwrap();
        readiness::ready_programs_test_replica(&j.state.db).await;
        flags::set_platform_override(
            &j.state.db,
            flags::MCP_PROGRAMS_FLAG_KEY,
            &flags::FlagTarget::User(OWNER.to_owned()),
            true,
            OWNER,
        )
        .await
        .unwrap();
        let (proposal, connected) = if enrolled {
            let proposal = Box::pin(initial_gap_stage(&j, PROGRAM_WRITE)).await;
            web_allow(&j, &proposal, "operation", &Uuid::new_v4().to_string()).await;
            (Some(proposal), None)
        } else {
            (None, Some(Box::pin(start(&j, PROGRAM_WRITE)).await))
        };
        let (_, code) = wait_review(&j).await;
        assert_no_write(&j);
        let _ = body_text(owner(&j, &format!("yes write-{code}"), "program-write-yes").await).await;
        if let Some(handle) = connected {
            tokio::time::timeout(TEST_WAIT_TIMEOUT, handle)
                .await
                .unwrap()
                .unwrap();
        }
        if let Some(proposal) = proposal {
            let terminal = wait_terminal(&j, &proposal.id).await;
            assert_eq!(terminal.activity_outcome.as_deref(), Some("failed"));
            assert_eq!(
                proposals::proposal(&terminal)
                    .unwrap()
                    .failure_code
                    .as_deref(),
                Some("provider_application_rejected")
            );
            assert!(
                terminal
                    .execution_proposal
                    .unwrap()
                    .program_result
                    .is_none()
            );
        }
        let result = tokio::time::timeout(TEST_WAIT_TIMEOUT, async {
            loop {
                if let Some(call) = j
                    .observed
                    .lock()
                    .await
                    .iter()
                    .rev()
                    .find(|v| v["stage"] == "program")
                {
                    let value = &call["result"]["result"]["content"][0]["text"];
                    let out: Value =
                        serde_json::from_str(value.as_str().expect("program result")).unwrap();
                    if out["status"] != "waiting" {
                        break out;
                    }
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("the program must receive its terminal disposition");
        assert_eq!(result["error"], "outcome_unknown", "{result}");
        assert_eq!(j.ledger.lock().unwrap().writes.len(), 1);
        let run = j
            .state
            .db
            .collection::<Document>(crate::models::mcp_program_run::RUNS)
            .find_one(doc! {"state":"unknown","operation_digest":{"$ne":null}})
            .await
            .unwrap();
        assert!(run.is_some());
        remove_adapter(&j);
    }
}

#[tokio::test]
async fn supervisor_write_marked_application_error_200_keeps_failure_and_unconfirmed_readback() {
    for (proxy, fault, already_matches) in [
        (false, 1, false),
        (true, 1, true),
        (true, 2, false),
        (false, 3, false),
        (false, 4, false),
    ] {
        let j = Box::pin(marked_journey(proxy)).await;
        let proposal = initial_gap(&j).await;
        j.script.application_error.store(fault, Ordering::SeqCst);
        j.script.hold_readback.store(true, Ordering::SeqCst);
        web_allow(&j, &proposal, "operation", &Uuid::new_v4().to_string()).await;
        let (review, code) = wait_review(&j).await;
        assert_no_write(&j);
        // The matching-state negative is installed only after the no-effect proof.
        // It cannot serve as evidence that this attempted update succeeded.
        if already_matches {
            j.ledger.lock().unwrap().target = "Approved".into();
        }
        let delivery = cursor(&j).await;
        let _ = body_text(
            owner(
                &j,
                &format!("yes write-{code}"),
                "ws7-application-error-yes",
            )
            .await,
        )
        .await;
        let terminal = wait_terminal(&j, &proposal.id).await;
        let p = proposals::proposal(&terminal).unwrap();
        assert!(p.owner_continuation.is_none());
        assert_eq!(p.state, if fault == 1 { "completed" } else { "unknown" });
        assert_eq!(
            terminal.activity_outcome.as_deref(),
            if fault == 1 {
                Some("failed")
            } else if fault == 3 {
                Some("pending")
            } else {
                None
            }
        );
        assert_eq!(
            p.failure_code.as_deref(),
            Some(if fault == 1 {
                "provider_application_rejected"
            } else if fault == 3 {
                "provider_completion_pending"
            } else {
                "provider_application_unconfirmed"
            })
        );
        tokio::time::timeout(TEST_WAIT_TIMEOUT, async {
            while !j
                .observed
                .lock()
                .await
                .iter()
                .any(|event| event["stage"] == "readback_started")
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        let row = engine::get(&j.state.db, OWNER, &p.conversation_id)
            .await
            .unwrap();
        let credential =
            crate::services::assistant_agent_credential_service::load_for_conversation(
                &j.state.db,
                &j.state.encryption_keys,
                OWNER,
                &row.id,
            )
            .await
            .unwrap()
            .unwrap();
        let egress = crate::handlers::assistant_nyxagent::http_egress(
            j.state.clone(),
            crate::test_utils::test_auth_user(OWNER),
        );
        for _ in 0..2 {
            let outcome = proposals::resume_turn(&j.state, egress.as_ref(), &row, &credential)
                .await
                .unwrap()
                .unwrap();
            let proposals::ResumeOutcome::Receipt(text) = outcome else {
                panic!("a terminal application failure cannot restart readback");
            };
            assert!(text.contains("unconfirmed"));
            assert_eq!(text.contains("provider rejected"), fault == 1);
            assert_eq!(j.ledger.lock().unwrap().writes.len(), 1);
        }
        j.script.release.add_permits(1);
        let report = later_dm_report(
            &j,
            &delivery,
            &review,
            if fault == 1 {
                "provider rejected"
            } else {
                "write outcome is unknown"
            },
        )
        .await;
        assert_row_report(
            &report,
            &j,
            if already_matches {
                "Approved"
            } else {
                "Pending"
            },
            3,
        );
        if fault == 1 {
            assert!(
                report.contains("not confirmed as successful")
                    && report.contains("observed state only")
            );
        } else {
            assert!(report.contains("does not establish cause"));
        }
        {
            let ledger = j.ledger.lock().unwrap();
            assert_eq!(
                ledger.writes,
                [(
                    j.script.selected.clone(),
                    json!({"fields":{"Status":"Approved"}})
                )]
            );
            assert_eq!(
                ledger.target,
                if already_matches {
                    "Approved"
                } else {
                    "Pending"
                }
            );
            assert_eq!(ledger.control, "Untouched");
        }
        let wire = j._ledger_server.received_requests().await.unwrap();
        assert_eq!(
            wire.iter().filter(|r| r.method.as_str() == "PUT").count(),
            1
        );
        assert_eq!(
            wire.iter().filter(|r| r.method.as_str() == "POST").count(),
            3
        );
        remove_adapter(&j);
    }
}

#[tokio::test]
async fn supervisor_write_marked_wrong_event_kind_or_assignment_cannot_resume_or_read() {
    for fault in ["kind", "assignment", "invocation"] {
        let j = Box::pin(marked_journey(false)).await;
        let proposal = initial_gap(&j).await;
        let p = proposals::proposal(&proposal).unwrap();
        proposals::decide(
            &j.state,
            OWNER,
            &proposal.id,
            &choice(&proposal, "operation", &Uuid::new_v4().to_string()),
        )
        .await
        .unwrap();
        // The real web decision creates the durable source. Change one
        // negative fixture property, then consume it via the normal wake path.
        let field = match fault {
            "kind" => "pending_events.$[decision].kind",
            "assignment" => "pending_events.$[decision].report_to",
            _ => "pending_events.$[decision].invocation_id",
        };
        let mut set = doc! {};
        set.insert(
            field,
            if fault == "kind" {
                "message"
            } else {
                "unrelated-source"
            },
        );
        j.state
            .db
            .collection::<Document>("assistant_conversations")
            .update_one(doc! {"_id":&p.conversation_id}, doc! {"$set":set})
            .array_filters(vec![
                doc! {"decision.id":format!("execution-decision:{}",proposal.id)},
            ])
            .await
            .unwrap();
        crate::handlers::assistant_team::wake(&j.state, OWNER, &p.conversation_id).await;
        wait_idle(&j, &p.conversation_id).await;
        let stored = load(&j, &proposal.id).await;
        assert_eq!(
            proposals::proposal(&stored).unwrap().state,
            "queued",
            "{fault}"
        );
        assert_no_write(&j);
        assert_eq!(
            j.state
                .db
                .collection::<Document>("approval_requests")
                .count_documents(doc! {"supervisor_write":{"$ne":null}})
                .await
                .unwrap(),
            0
        );
        assert!(
            !j.observed
                .lock()
                .await
                .iter()
                .any(|e| e["stage"] == "retained_readback")
        );
        remove_adapter(&j);
    }
}

async fn wait_bound(j: &Journey) -> ApprovalRequest {
    tokio::time::timeout(TEST_WAIT_TIMEOUT, async {
        loop {
            if let Some(row) = j
                .state
                .db
                .collection::<ApprovalRequest>("approval_requests")
                .find_one(doc! {"user_id":OWNER,"supervisor_write.version":2})
                .await
                .unwrap()
            {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the marked independent requirement must remain visible")
}

#[tokio::test]
async fn supervisor_write_marked_retained_http_and_mcp_need_web_and_dm_then_specialist_readback() {
    for (proxy, failed_read) in [(false, false), (true, false), (false, true)] {
        let j = Box::pin(marked_journey(proxy)).await;
        j.script.repeat_after_resume.store(true, Ordering::SeqCst);
        j.script.readback_fault.store(failed_read, Ordering::SeqCst);
        let proposal = initial_gap(&j).await;
        let key = Uuid::new_v4().to_string();
        web_allow(&j, &proposal, "operation", &key).await;
        let (review, code) = wait_review(&j).await;
        let binding = review.supervisor_write.as_ref().unwrap();
        assert_eq!(binding.version, 2);
        let task = &proposals::proposal(&proposal).unwrap().task;
        assert!(
            !task
                .channel_source
                .as_ref()
                .unwrap()
                .audience_label
                .is_empty()
        );
        assert!(binding.source.channel.audience_label.is_empty());
        let mut display_only = task.clone();
        display_only
            .channel_source
            .as_mut()
            .unwrap()
            .audience_label
            .clear();
        assert!(crate::services::supervisor_write::same_task(
            task,
            &display_only
        ));
        display_only
            .channel_source
            .as_mut()
            .unwrap()
            .event_id
            .push_str("-different");
        assert!(!crate::services::supervisor_write::same_task(
            task,
            &display_only
        ));
        let root_source = task.channel_source.as_ref().unwrap();
        assert_eq!(
            root_source.actor_user_id,
            binding.source.channel.actor_user_id
        );
        assert_eq!(
            root_source.conversation_id,
            binding.source.channel.conversation_id
        );
        assert_eq!(
            binding.marked.as_ref().unwrap().operation_id,
            proposals::proposal(&proposal).unwrap().effect_id
        );
        assert_ne!(
            binding.specialist_turn,
            proposals::proposal(&proposal).unwrap().source_turn_id
        );
        assert_eq!(
            binding.marked.as_ref().unwrap().origin_turn,
            proposals::proposal(&proposal).unwrap().source_turn_id
        );
        assert_no_write(&j);
        reject_ordinary_web(&j, &review).await;
        reject_other_routes(&j, &review, &code).await;
        let delivery = cursor(&j).await;
        // Dispatch advances its own fence on this row; approval settings must not change.
        let settings = |mut row: Option<Document>| {
            if let Some(row) = row.as_mut() {
                row.remove("execution_dispatch_fence");
            }
            row
        };
        let settings_before = settings(
            j.state
                .db
                .collection::<Document>("notification_channels")
                .find_one(doc! {"user_id":OWNER})
                .await
                .unwrap(),
        );
        let dm = body_text(owner(&j, &format!("yes write-{code}"), "ws7-marked-dm").await).await;
        assert!(dm.contains("Write approval saved"));
        assert_eq!(
            settings(
                j.state
                    .db
                    .collection::<Document>("notification_channels")
                    .find_one(doc! {"user_id":OWNER})
                    .await
                    .unwrap()
            ),
            settings_before,
            "the exact marked review must not write approval settings after capture"
        );
        let terminal = wait_terminal(&j, &proposal.id).await;
        assert_eq!(
            proposals::proposal(&terminal).unwrap().state,
            "completed",
            "{}",
            review_diagnostics(&j).await
        );
        let marker = if failed_read {
            NO_CONFIRMATION.to_owned()
        } else {
            format!("provider-search-3:{}", j.script.selected)
        };
        let final_text = later_dm_report(&j, &delivery, &review, &marker).await;
        if failed_read {
            assert_eq!(final_text, NO_CONFIRMATION);
        } else {
            assert_row_report(&final_text, &j, "Approved", 3);
        }
        let observed = j.observed.lock().await;
        assert!(observed.iter().any(|e| e["stage"] == "retained_readback"));
        let readback = observed
            .iter()
            .find(|e| e["stage"] == "retained_readback")
            .unwrap();
        assert_eq!(
            readback["requested"],
            json!({"base":"bascnLedger","table":"tblLedger","record":j.script.selected})
        );
        assert_ne!(readback["requested"]["record"], j.script.control);
        assert!(observed.iter().any(|e| e["stage"] == "repeat_after_resume"));
        assert!(observed.iter().any(|e| {
            e["stage"] == "supervisor_event"
                && e["sources"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|source| source["agent_id"].as_str().is_some())
        }));
        drop(observed);
        {
            let ledger = j.ledger.lock().unwrap();
            assert_eq!(
                ledger.writes,
                [(
                    j.script.selected.clone(),
                    json!({"fields":{"Status":"Approved"}})
                )]
            );
            assert_eq!(ledger.reads, ["Pending", "Pending", "Approved"]);
            assert_eq!(ledger.control, "Untouched");
        }
        // Both the channel event and typed web event are replayed through their
        // normal entry points. Neither can submit this occurrence again.
        let _ = body_text(owner(&j, &format!("yes write-{code}"), "ws7-marked-dm").await).await;
        web_allow(&j, &proposal, "operation", &key).await;
        crate::handlers::assistant_team::wake(&j.state, OWNER, &binding.specialist_conversation)
            .await;
        wait_idle(&j, &binding.specialist_conversation).await;
        let parent = &binding.source.channel.conversation_id;
        wait_idle(&j, parent).await;
        let replayed_final = later_dm_report(&j, &delivery, &review, &marker).await;
        assert_eq!(replayed_final, final_text);
        let ledger = j.ledger.lock().unwrap();
        assert_eq!(ledger.writes.len(), 1);
        assert_eq!(ledger.control, "Untouched");
        drop(ledger);
        remove_adapter(&j);
    }
}

#[tokio::test]
async fn supervisor_write_marked_persistent_coverage_keeps_a_fresh_exact_dm_floor() {
    for proxy in [false, true] {
        let j = Box::pin(marked_journey(proxy)).await;
        let proposal = initial_gap(&j).await;
        web_allow(&j, &proposal, "persistent", &Uuid::new_v4().to_string()).await;
        let (review, code) = wait_review(&j).await;
        let delivery = cursor(&j).await;
        assert_no_write(&j);
        let _ =
            body_text(owner(&j, &format!("no write-{code}"), "ws7-marked-deny-first").await).await;
        assert_eq!(
            proposals::proposal(&wait_terminal(&j, &proposal.id).await)
                .unwrap()
                .state,
            "not_sent"
        );
        assert_no_write(&j);
        later_dm_report(&j, &delivery, &review, NO_CONFIRMATION).await;
        let binding = review.supervisor_write.as_ref().unwrap();
        wait_idle(&j, &binding.specialist_conversation).await;
        wait_idle(&j, &binding.source.channel.conversation_id).await;
        let result = marked_assign(&j, &j.script.selection(), "ws7-marked-covered").await;
        let (next, code) = wait_review(&j).await;
        assert_ne!(review.id, next.id);
        assert_eq!(
            j.state
                .db
                .collection::<Document>("approval_requests")
                .count_documents(doc! {"execution_proposal":{"$ne":null}})
                .await
                .unwrap(),
            1,
            "the actual saved persistent permission covers this new assignment"
        );
        assert_no_write(&j);
        reject_ordinary_web(&j, &next).await;
        let _ = body_text(owner(&j, &format!("yes write-{code}"), "ws7-marked-covered-yes").await)
            .await;
        let report = owner_text(
            &tokio::time::timeout(TEST_WAIT_TIMEOUT, result)
                .await
                .unwrap()
                .unwrap(),
        );
        assert_row_report(&report, &j, "Pending", 3);
        assert_row_report(&report, &j, "Approved", 4);
        let ledger = j.ledger.lock().unwrap();
        assert_eq!(
            ledger.writes,
            [(
                j.script.selected.clone(),
                json!({"fields":{"Status":"Approved"}})
            )]
        );
        assert_eq!(ledger.control, "Untouched");
        drop(ledger);
        remove_adapter(&j);
    }
}

#[tokio::test]
async fn supervisor_write_marked_http_and_mcp_grant_resume_and_covered_calls_keep_exact_dm_floor() {
    use crate::models::service_approval_config::{ApprovalEffect, ApprovalMode, ApprovalRule};
    for proxy in [false, true] {
        let j = Box::pin(marked_journey(proxy)).await;
        let connection = j
            .state
            .db
            .collection::<Document>("user_services")
            .find_one(doc! {"user_id":OWNER,"slug":"ledger"})
            .await
            .unwrap()
            .unwrap();
        let catalog = connection.get_str("catalog_service_id").unwrap();
        crate::services::approval_service::set_service_approval_config(
            &j.state.db,
            OWNER,
            catalog,
            "Ledger",
            Some(true),
            Some(&ApprovalMode::Grant),
            Some(&[ApprovalRule {
                api_key_ids: vec![],
                mandatory_review: false,
                methods: vec!["PUT".into()],
                resource_pattern: "*".into(),
                verbs: vec![],
                effect: ApprovalEffect::RequireApproval,
                mode: ApprovalMode::Grant,
            }]),
            Some(&ApprovalEffect::AutoAllow),
        )
        .await
        .unwrap();
        let agent = j
            .state
            .db
            .collection::<Document>("assistant_agents")
            .find_one(doc! {"user_id":OWNER,"name":"accountant"})
            .await
            .unwrap()
            .unwrap();
        team::set_agent_policy(
            &j.state.db,
            &crate::services::audit_service::AuditActor {
                user_id: OWNER.into(),
                ip_address: None,
                user_agent: None,
                api_key_id: None,
                api_key_name: None,
            },
            agent.get_str("_id").unwrap(),
            team::AgentPolicy {
                model: None,
                access_mode_override: Some(Some(
                    crate::models::assistant_settings::AccessMode::Autopilot,
                )),
            },
        )
        .await
        .unwrap();
        let proposal = initial_gap(&j).await;
        let p = proposals::proposal(&proposal).unwrap();
        // This is genuine marked ingress, not a prepared Resume seeded by the
        // test. The encrypted retained payload must carry the actual assignment.
        let context = crate::crypto::record_field::RecordContext::new(
            "approval_requests",
            &proposal.id,
            OWNER,
            &["execution_proposal", "v4", "payload"],
        )
        .unwrap();
        assert_eq!(p.payload_context_version, Some(3));
        let payload = j
            .state
            .encryption_keys
            .decrypt_record(&p.payload.as_ref().unwrap().bytes, &context)
            .await
            .unwrap();
        let effect: crate::models::execution_proposal::PreparedEffect =
            serde_json::from_slice(&payload).unwrap();
        let origin = effect
            .supervisor
            .as_ref()
            .expect("Grant-mode v5 must retain its assigning source");
        assert_eq!(origin.marked.operation_id, p.effect_id);
        assert_eq!(origin.marked.origin_turn, p.source_turn_id);
        assert!(crate::services::supervisor_write::same_task(
            &origin.marked.task,
            &p.task
        ));
        web_allow(&j, &proposal, "persistent", &Uuid::new_v4().to_string()).await;
        let (review, code) = wait_review(&j).await;
        assert_eq!(review.approval_mode, ApprovalMode::PerRequest);
        assert_eq!(review.supervisor_write.as_ref().unwrap().version, 2);
        assert_no_write(&j);
        reject_ordinary_web(&j, &review).await;
        reject_other_routes(&j, &review, &code).await;
        let delivery = cursor(&j).await;
        let decision =
            body_text(owner(&j, &format!("no write-{code}"), "ws7-grant-first-deny").await).await;
        assert!(decision.contains("Write rejected"));
        assert_eq!(
            proposals::proposal(&wait_terminal(&j, &proposal.id).await)
                .unwrap()
                .state,
            "not_sent"
        );
        later_dm_report(&j, &delivery, &review, NO_CONFIRMATION).await;
        let binding = review.supervisor_write.as_ref().unwrap();
        wait_idle(&j, &binding.specialist_conversation).await;
        wait_idle(&j, &binding.source.channel.conversation_id).await;
        // The next real HTTP/MCP ingress is fully covered. Even Full access and
        // Grant mode cannot turn its independent DM floor into ordinary execution.
        let result = marked_assign(&j, &j.script.selection(), "ws7-grant-covered").await;
        let (next, code) = wait_review(&j).await;
        assert_ne!(next.id, review.id);
        assert_no_write(&j);
        assert_eq!(
            j.state
                .db
                .collection::<Document>("approval_requests")
                .count_documents(doc! {"execution_proposal":{"$ne":null}})
                .await
                .unwrap(),
            1,
            "this actual later call must use its saved execution coverage"
        );
        reject_ordinary_web(&j, &next).await;
        let _ =
            body_text(owner(&j, &format!("yes write-{code}"), "ws7-grant-covered-yes").await).await;
        let report = owner_text(
            &tokio::time::timeout(TEST_WAIT_TIMEOUT, result)
                .await
                .unwrap()
                .unwrap(),
        );
        assert_row_report(&report, &j, "Approved", 4);
        assert_eq!(j.ledger.lock().unwrap().writes.len(), 1);
        assert_eq!(j.ledger.lock().unwrap().control, "Untouched");
        assert_eq!(
            j.state
                .db
                .collection::<Document>("approval_grants")
                .count_documents(doc! {"user_id":OWNER,"execution":null})
                .await
                .unwrap(),
            0,
            "a DM decision never creates an ordinary Grant"
        );
        assert_eq!(
            j.state
                .db
                .collection::<Document>("approval_requests")
                .count_documents(
                    doc! {"user_id":OWNER,"supervisor_write":null,"execution_proposal":null}
                )
                .await
                .unwrap(),
            0,
            "no ordinary web approval may replace either DM decision"
        );
        remove_adapter(&j);
    }
}

mod supervisor_write_marked_autoallow {
    use super::*;
    use crate::models::service_approval_config::{ApprovalEffect, ApprovalMode, ApprovalRule};

    enum Transport {
        Mcp,
        Http,
    }

    macro_rules! case {
        ($name:ident, $transport:ident, $control:literal) => {
            #[tokio::test]
            async fn $name() {
                Box::pin(Transport::$transport.check($control)).await;
            }
        };
    }

    case!(mcp_gap, Mcp, "gap");
    case!(http_gap, Http, "gap");
    case!(mcp_policy_race, Mcp, "policy_race");
    case!(http_policy_race, Http, "policy_race");
    case!(mcp_ordinary, Mcp, "ordinary");
    case!(http_ordinary, Http, "ordinary");
    case!(mcp_ordinary_empty, Mcp, "ordinary_empty");
    case!(mcp_node_required, Mcp, "node_required");
    case!(http_node_required, Http, "node_required");
    case!(mcp_node_optional, Mcp, "node_optional");
    case!(http_node_optional, Http, "node_optional");

    impl Transport {
        async fn check(self, control: &str) {
            let proxy = matches!(self, Self::Http);
            let j = Box::pin(marked_journey(proxy)).await;
            let cohort = format!("{}:{control}", if proxy { "http" } else { "mcp" });
            eprintln!(
                "WS7_SUPERVISOR_COHORT {cohort} database={}",
                j.state.db.name()
            );
            let connection = j
                .state
                .db
                .collection::<Document>("user_services")
                .find_one(doc! {"user_id":OWNER,"slug":"ledger"})
                .await
                .unwrap()
                .unwrap();
            if control == "ordinary_empty" {
                let updated = j
                    .state
                    .db
                    .collection::<Document>("user_services")
                    .update_one(
                        doc! {"_id":connection.get_str("_id").unwrap(),"user_id":OWNER},
                        doc! {"$set":{"node_id":""}},
                    )
                    .await
                    .unwrap();
                assert_eq!(updated.modified_count, 1);
            }
            let rules = if control == "node_required" {
                vec![ApprovalRule {
                    api_key_ids: vec![],
                    mandatory_review: false,
                    methods: vec!["PUT".into()],
                    resource_pattern: "*".into(),
                    verbs: vec![],
                    effect: ApprovalEffect::RequireApproval,
                    mode: ApprovalMode::PerRequest,
                }]
            } else {
                Vec::new()
            };
            crate::services::approval_service::set_service_approval_config(
                &j.state.db,
                OWNER,
                connection.get_str("catalog_service_id").unwrap(),
                "Ledger",
                Some(control == "node_required"),
                Some(&ApprovalMode::PerRequest),
                Some(&rules),
                Some(&ApprovalEffect::AutoAllow),
            )
            .await
            .unwrap();
            if control.starts_with("ordinary") || control.starts_with("node_") {
                full_access(&j).await;
            } else if control == "gap" {
                // Auto allows a routine Change. Ask every time establishes the
                // independent access-mode gap this refusal cohort exercises.
                agent_mode(
                    &j,
                    crate::models::assistant_settings::AccessMode::AskEveryTime,
                )
                .await;
            }
            let live = j
                .state
                .db
                .collection::<Document>("assistant_agents")
                .find_one(doc! {"user_id":OWNER,"name":"accountant"})
                .projection(doc! {"access_mode_override":1,"grants.service_ids":1})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                live.get_str("access_mode_override").unwrap(),
                if control == "gap" {
                    "ask_every_time"
                } else if control == "policy_race" {
                    "nyxmode"
                } else {
                    "autopilot"
                },
                "{cohort}: live specialist mode"
            );
            assert!(
                live.get_document("grants")
                    .unwrap()
                    .get_array("service_ids")
                    .unwrap()
                    .iter()
                    .any(|id| id.as_str() == connection.get_str("_id").ok()),
                "{cohort}: the actual ledger connection must be granted"
            );
            let listing = marked_assign(
                &j,
                "Ask accountant for today's pending ledger rows",
                "ws7-autoallow-list",
            )
            .await;
            let list = owner_text(
                &tokio::time::timeout(TEST_WAIT_TIMEOUT, listing)
                    .await
                    .unwrap()
                    .unwrap(),
            );
            assert_row_report(&list, &j, "Pending", 1);
            j.stage.store(1, Ordering::SeqCst);
            if control == "policy_race" {
                *j.script.review_fault.lock().unwrap() = Some(ReviewFault::PolicyRace);
            } else if control.starts_with("node_") {
                *j.script.review_fault.lock().unwrap() = Some(ReviewFault::NodeRoute);
            }
            let result = marked_assign(&j, &j.script.selection(), "ws7-autoallow-write").await;
            let report = owner_text(
                &tokio::time::timeout(TEST_WAIT_TIMEOUT, result)
                    .await
                    .unwrap()
                    .unwrap(),
            );
            let positive = control.starts_with("ordinary");
            let writes = j.ledger.lock().unwrap().writes.len();
            let provider_puts = j
                ._ledger_server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter(|request| request.method.as_str() == "PUT")
                .count();
            assert_eq!(
                writes,
                usize::from(positive),
                "{cohort}: provider write count before owner-text assertions"
            );
            assert_eq!(provider_puts, writes, "{cohort}: actual provider PUT count");
            assert_eq!(
                j.state
                    .db
                    .collection::<Document>("approval_grants")
                    .count_documents(doc! {})
                    .await
                    .unwrap(),
                0,
                "{cohort}: this cohort has no saved execution permit or grant"
            );
            if control == "policy_race" {
                assert_eq!(
                    j.observed
                        .lock()
                        .await
                        .iter()
                        .filter(|event| event["stage"] == "policy_race_hook")
                        .count(),
                    1,
                    "{cohort}: the actual policy hook must tighten the live baseline once"
                );
                assert_eq!(j.state.db.collection::<Document>("service_approval_configs")
                    .count_documents(doc! {"user_id":OWNER,"default_effect":"require_approval","approval_required":true})
                    .await.unwrap(), 1, "{cohort}: live tightened policy");
            }
            assert_eq!(
                j.state
                    .db
                    .collection::<Document>("approval_requests")
                    .count_documents(doc! {})
                    .await
                    .unwrap(),
                0,
                "{control}: no unbound v4 or ordinary approval may be authored"
            );
            if control.starts_with("ordinary") {
                assert_row_report(&report, &j, "Pending", 2);
                assert_row_report(&report, &j, "Approved", 3);
                assert_eq!(
                    j.ledger.lock().unwrap().writes,
                    [(
                        j.script.selected.clone(),
                        json!({"fields":{"Status":"Approved"}})
                    )]
                );
                assert_eq!(j.ledger.lock().unwrap().control, "Untouched");
                if control == "ordinary_empty" {
                    assert_eq!(j.state.db.collection::<Document>("user_services")
                        .count_documents(doc! {"_id":connection.get_str("_id").unwrap(),"user_id":OWNER,"node_id":""})
                        .await.unwrap(), 1,
                        "the actual MCP positive must retain its legacy empty-string direct route");
                    assert!(
                        !j.observed
                            .lock()
                            .await
                            .iter()
                            .any(|event| event["stage"] == "assigned_node_refused")
                    );
                }
            } else {
                assert_eq!(report, NO_CONFIRMATION, "{cohort}: refusal owner report");
                assert_no_write(&j);
                assert_eq!(
                    j._ledger_server
                        .received_requests()
                        .await
                        .unwrap()
                        .iter()
                        .filter(|request| request.method.as_str() == "PUT")
                        .count(),
                    0
                );
                let observed = j.observed.lock().await;
                let write = &observed
                    .iter()
                    .find(|event| event["stage"] == "write")
                    .unwrap()["result"];
                assert!(if proxy {
                    write["status"] == 403
                } else {
                    tool_value(write).is_none()
                });
                if control == "gap" {
                    assert!(
                        write.to_string().contains(
                            "cannot retain the required source under its current approval policy"
                        ),
                        "{cohort}: the genuine independent floor must reach the unsupported retained-source refusal"
                    );
                }
                if control.starts_with("node_") {
                    assert!(
                        write
                            .to_string()
                            .contains("exact ledger-write review is unavailable"),
                        "the genuine assignment must refuse its unsupported node route: {write}"
                    );
                    assert!(
                        observed
                            .iter()
                            .any(|event| event["stage"] == "assigned_node_refused"
                                && event["node_frames"] == 0)
                    );
                    assert_eq!(j.ledger.lock().unwrap().reads.len(), 2);
                    assert_eq!(
                        j.state
                            .db
                            .collection::<Document>("approval_grants")
                            .count_documents(doc! {})
                            .await
                            .unwrap(),
                        0
                    );
                }
            }
            remove_adapter(&j);
        }
    }
}

#[tokio::test]
async fn supervisor_write_marked_http_early_legacy_transport_refuses_before_any_authoring_or_send()
{
    use crate::models::service_approval_config::{ApprovalEffect, ApprovalMode};
    for (policy, unsafe_body) in [
        ("required", false),
        ("required", true),
        ("optional", false),
        ("optional_tightens", false),
    ] {
        let j = Box::pin(marked_journey(true)).await;
        let optional = policy.starts_with("optional");
        if optional {
            full_access(&j).await;
            let connection = j
                .state
                .db
                .collection::<Document>("user_services")
                .find_one(doc! {"user_id":OWNER,"slug":"ledger"})
                .await
                .unwrap()
                .unwrap();
            crate::services::approval_service::set_service_approval_config(
                &j.state.db,
                OWNER,
                connection.get_str("catalog_service_id").unwrap(),
                "Ledger",
                Some(false),
                Some(&ApprovalMode::PerRequest),
                Some(&[]),
                Some(&ApprovalEffect::AutoAllow),
            )
            .await
            .unwrap();
        }
        let listing = marked_assign(
            &j,
            "Ask accountant for today's pending ledger rows",
            "ws7-early-legacy-list",
        )
        .await;
        let list = owner_text(
            &tokio::time::timeout(TEST_WAIT_TIMEOUT, listing)
                .await
                .unwrap()
                .unwrap(),
        );
        assert_row_report(&list, &j, "Pending", 1);
        j.stage.store(1, Ordering::SeqCst);
        *j.script.review_fault.lock().unwrap() = Some(if policy == "optional_tightens" {
            ReviewFault::LegacyTransportPolicyRace
        } else if unsafe_body {
            ReviewFault::LegacyTransportUnsafeBody
        } else {
            ReviewFault::LegacyTransport
        });
        // This selects only the existing early-legacy classifier in corrected
        // admission, while the actual marked HTTP request remains ordinary.
        let result = marked_assign(&j, &j.script.selection(), "ws7-early-legacy-write").await;
        let report = owner_text(
            &tokio::time::timeout(TEST_WAIT_TIMEOUT, result)
                .await
                .unwrap_or_else(|_| panic!("early legacy refusal stalled: unsafe={unsafe_body}"))
                .unwrap(),
        );
        assert_eq!(report, NO_CONFIRMATION);
        let observed = j.observed.lock().await;
        let classification = observed
            .iter()
            .find(|event| event["stage"] == "legacy_transport")
            .expect("actual HTTP admission classifier observation");
        assert_eq!(
            classification["captured_at_legacy"],
            if unsafe_body {
                0
            } else if optional {
                3
            } else {
                2
            },
            "a classified required or optional policy cannot escape through legacy; an unsupported body refuses before reaching that return"
        );
        if policy == "optional_tightens" {
            assert_eq!(j.state.db.collection::<Document>("service_approval_configs")
                .count_documents(doc! {"user_id":OWNER,"default_effect":"require_approval","approval_required":true})
                .await.unwrap(), 1,
                "the fixture must tighten the live policy after classification, immediately before fallback");
        }
        let write = &observed
            .iter()
            .find(|event| event["stage"] == "write")
            .expect("actual connected HTTP response")["result"];
        assert_eq!(write["status"], 403);
        assert!(write["body"].as_str().unwrap().contains(if unsafe_body {
            "exact ledger-write review is unavailable"
        } else {
            "Execution permission is no longer valid for this operation"
        }));
        drop(observed);
        for collection in ["approval_requests", "approval_grants"] {
            assert_eq!(
                j.state
                    .db
                    .collection::<Document>(collection)
                    .count_documents(doc! {})
                    .await
                    .unwrap(),
                0,
                "early refusal must create no ordinary approval, proposal or grant"
            );
        }
        assert_no_write(&j);
        assert_eq!(j.ledger.lock().unwrap().reads.len(), 2);
        assert_eq!(
            j._ledger_server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter(|request| request.method.as_str() == "PUT")
                .count(),
            0,
            "the provider must see no attempted write"
        );
        remove_adapter(&j);
    }
}

#[tokio::test]
async fn supervisor_write_marked_unrenderable_effects_refuse_before_coverage_or_web_fallback() {
    for proxy in [false, true] {
        let j = Box::pin(marked_journey(proxy)).await;
        let proposal = initial_gap(&j).await;
        web_allow(&j, &proposal, "persistent", &Uuid::new_v4().to_string()).await;
        let (review, code) = wait_review(&j).await;
        let delivery = cursor(&j).await;
        let _ =
            body_text(owner(&j, &format!("no write-{code}"), "ws7-unsafe-first-deny").await).await;
        wait_terminal(&j, &proposal.id).await;
        later_dm_report(&j, &delivery, &review, NO_CONFIRMATION).await;
        let binding = review.supervisor_write.as_ref().unwrap();
        wait_idle(&j, &binding.specialist_conversation).await;
        wait_idle(&j, &binding.source.channel.conversation_id).await;
        let before = j
            .state
            .db
            .collection::<Document>("approval_requests")
            .count_documents(doc! {})
            .await
            .unwrap();
        let faults: &[ReviewFault] = if proxy {
            &[
                ReviewFault::CallerCondition,
                ReviewFault::DuplicateMedia,
                ReviewFault::DefaultMedia,
                ReviewFault::GeneratedCorrelationOverride,
                ReviewFault::CallerCorrelation,
                ReviewFault::CustomCallerOverride,
                ReviewFault::UnsafeValue,
                ReviewFault::WrappedBody,
                ReviewFault::DuplicateField,
            ]
        } else {
            &[ReviewFault::DefaultMedia, ReviewFault::UnsafeValue]
        };
        for (index, fault) in faults.iter().enumerate() {
            use crate::models::default_request_header::DefaultRequestHeader;
            let defaults = match fault {
                ReviewFault::DefaultMedia => vec![("Content-Type", "text/plain", false)],
                ReviewFault::GeneratedCorrelationOverride => {
                    vec![("X-Request-Id", "configured-override", false)]
                }
                ReviewFault::CustomCallerOverride => vec![("X-Ledger-Mode", "configured", true)],
                _ => Vec::new(),
            };
            let stored = crate::services::default_header_service::encode(
                Some(&j.state.encryption_keys),
                "user_services",
                &binding.connection,
                OWNER,
                defaults
                    .into_iter()
                    .map(|(name, value, overridable)| DefaultRequestHeader {
                        name: name.into(),
                        value: value.to_owned().into(),
                        overridable,
                        sensitive: false,
                    })
                    .collect(),
            )
            .await
            .unwrap();
            j.state
                .db
                .collection::<Document>("user_services")
                .update_one(
                    doc! {"_id":&binding.connection,"user_id":OWNER},
                    doc! {"$set":{"default_request_headers":bson::to_bson(&stored).unwrap()}},
                )
                .await
                .unwrap();
            *j.script.review_fault.lock().unwrap() = Some(*fault);
            let observed_before = j.observed.lock().await.len();
            let result =
                marked_assign(&j, &j.script.selection(), &format!("ws7-unsafe-{index}")).await;
            let report = owner_text(
                &tokio::time::timeout(TEST_WAIT_TIMEOUT, result)
                    .await
                    .unwrap_or_else(|_| panic!("unsafe {fault:?} stalled instead of refusing"))
                    .unwrap(),
            );
            assert_eq!(report, NO_CONFIRMATION, "{fault:?}");
            let observations = j.observed.lock().await;
            let result = &observations
                .iter()
                .skip(observed_before)
                .find(|event| event["stage"] == "write")
                .expect("actual connected caller result")["result"];
            assert!(
                result
                    .to_string()
                    .contains("exact ledger-write review is unavailable"),
                "{fault:?}: {result}"
            );
            if proxy {
                assert_eq!(result["status"], 403, "{fault:?}");
            } else {
                assert!(tool_value(result).is_none(), "{fault:?}");
            }
            drop(observations);
            assert_no_write(&j);
            assert_eq!(
                j.state
                    .db
                    .collection::<Document>("approval_requests")
                    .count_documents(doc! {})
                    .await
                    .unwrap(),
                before,
                "{fault:?} cannot downgrade to a proposal or ordinary approval"
            );
            wait_idle(&j, &binding.specialist_conversation).await;
            wait_idle(&j, &binding.source.channel.conversation_id).await;
        }
        remove_adapter(&j);
    }
}

#[tokio::test]
async fn supervisor_write_marked_delivery_refusal_and_uncertainty_never_fall_back_or_resume_twice()
{
    for uncertain in [false, true] {
        let j = Box::pin(marked_transport(false, "native")).await;
        let proposal = initial_gap(&j).await;
        if uncertain {
            Mock::given(method("POST"))
                .and(wiremock::matchers::path(
                    "/events/opaque-native-ref/side-messages",
                ))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(json!({"delivery":{"outcome":"unknown"}})),
                )
                .with_priority(1)
                .mount(&j.chat)
                .await;
        } else {
            Mock::given(method("GET"))
                .and(wiremock::matchers::path(
                    "/events/opaque-native-ref/side-messages",
                ))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"available":false})))
                .with_priority(1)
                .mount(&j.chat)
                .await;
        }
        let key = Uuid::new_v4().to_string();
        web_allow(&j, &proposal, "operation", &key).await;
        let bound = wait_bound(&j).await;
        let before = bound.supervisor_write.as_ref().unwrap();
        assert!(!before.review_confirmed);
        assert!(
            crate::services::approval_service::fallback_supervisor_review(&j.state, &bound)
                .await
                .is_err()
        );
        reject_ordinary_web(&j, &bound).await;
        assert_eq!(
            proposals::proposal(&wait_terminal(&j, &proposal.id).await)
                .unwrap()
                .state,
            "not_sent"
        );
        let stored = load(&j, &bound.id).await;
        let after = stored.supervisor_write.as_ref().unwrap();
        assert_eq!(after.version, 2);
        assert_eq!(after.code_digest, before.code_digest);
        assert_eq!(
            after.source.channel.event_id,
            before.source.channel.event_id
        );
        assert!(after.dm_decision_receipt.is_none());
        assert_no_write(&j);
        wait_idle(&j, &proposals::proposal(&proposal).unwrap().conversation_id).await;
        web_allow(&j, &proposal, "operation", &key).await;
        wait_idle(&j, &proposals::proposal(&proposal).unwrap().conversation_id).await;
        assert_no_write(&j);
        assert_eq!(
            j.state
                .db
                .collection::<Document>("approval_requests")
                .count_documents(doc! {"supervisor_write.version":2})
                .await
                .unwrap(),
            1
        );
        remove_adapter(&j);
    }
}

#[tokio::test]
async fn supervisor_write_marked_expiry_revocation_and_legacy_status_do_not_release_the_write() {
    for control in ["expired", "revoked_permission", "legacy_status"] {
        let j = Box::pin(marked_journey(false)).await;
        let proposal = initial_gap(&j).await;
        web_allow(&j, &proposal, "operation", &Uuid::new_v4().to_string()).await;
        let (review, code) = wait_review(&j).await;
        assert_no_write(&j);
        if control == "expired" {
            j.state.db.collection::<Document>("approval_requests").update_one(doc! {"_id":&review.id},
                doc! {"$set":{"expires_at":bson::DateTime::from_chrono(Utc::now()-ChronoDuration::seconds(1))}}).await.unwrap();
        } else if control == "legacy_status" {
            j.state
                .db
                .collection::<Document>("approval_requests")
                .update_one(
                    doc! {"_id":&review.id},
                    doc! {"$set":{"status":"approved","decision_channel":"web"}},
                )
                .await
                .unwrap();
        } else {
            let approved = load(&j, &proposal.id).await;
            j.state.db.collection::<Document>("approval_grants").update_one(
                doc! {"_id":proposals::proposal(&approved).unwrap().grant_id.as_deref().unwrap()},
                doc! {"$set":{"revoked":true}}).await.unwrap();
            let _ =
                body_text(owner(&j, &format!("yes write-{code}"), "ws7-marked-revoked-yes").await)
                    .await;
        }
        assert_ne!(
            proposals::proposal(&wait_terminal(&j, &proposal.id).await)
                .unwrap()
                .state,
            "completed"
        );
        assert_no_write(&j);
        remove_adapter(&j);
    }
}

#[tokio::test]
async fn supervisor_write_marked_older_retained_payload_without_assignment_proof_refuses() {
    let j = Box::pin(marked_journey(true)).await;
    let proposal = initial_gap(&j).await;
    let p = proposals::proposal(&proposal).unwrap();
    // Synthesize the actual old encrypted v4 payload shape, retaining its
    // authenticated field context, occurrence and original web-only decision.
    let context = crate::crypto::record_field::RecordContext::new(
        "approval_requests",
        &proposal.id,
        OWNER,
        &["execution_proposal", "v4", "payload"],
    )
    .unwrap();
    assert_eq!(p.payload_context_version, Some(3));
    let raw = j
        .state
        .encryption_keys
        .decrypt_record(&p.payload.as_ref().unwrap().bytes, &context)
        .await
        .unwrap();
    let mut effect: Value = serde_json::from_slice(&raw).unwrap();
    assert!(
        effect
            .as_object_mut()
            .unwrap()
            .remove("supervisor")
            .is_some()
    );
    let legacy = j
        .state
        .encryption_keys
        .encrypt_record(&serde_json::to_vec(&effect).unwrap(), &context)
        .await
        .unwrap();
    j.state.db.collection::<Document>("approval_requests").update_one(doc! {"_id":&proposal.id,"status":"pending"},
        doc! {"$set":{"execution_proposal.version":4,"execution_proposal.v4.payload":bson::Binary {
            subtype:bson::spec::BinarySubtype::Generic,bytes:legacy
        }}}).await.unwrap();
    let older = load(&j, &proposal.id).await;
    web_allow(&j, &older, "operation", &Uuid::new_v4().to_string()).await;
    assert_eq!(
        proposals::proposal(&wait_terminal(&j, &proposal.id).await)
            .unwrap()
            .state,
        "not_sent"
    );
    assert_no_write(&j);
    assert_eq!(
        j.state
            .db
            .collection::<Document>("approval_requests")
            .count_documents(doc! {"supervisor_write":{"$ne":null}})
            .await
            .unwrap(),
        0
    );
    remove_adapter(&j);
}

#[tokio::test]
async fn supervisor_write_marked_terminal_recovery_is_unverifiable_and_never_repeats() {
    for (proxy, failed_http) in [(false, false), (true, true)] {
        let j = Box::pin(marked_journey(proxy)).await;
        if failed_http {
            j.script.reject_write.store(true, Ordering::SeqCst);
        }
        j.script.hold_readback.store(true, Ordering::SeqCst);
        j.script.readback_fault.store(true, Ordering::SeqCst);
        let proposal = initial_gap(&j).await;
        web_allow(&j, &proposal, "operation", &Uuid::new_v4().to_string()).await;
        let (review, code) = wait_review(&j).await;
        let _ = body_text(owner(&j, &format!("yes write-{code}"), "ws7-recovery-yes").await).await;
        let completed = wait_terminal(&j, &proposal.id).await;
        assert_eq!(
            completed.activity_outcome.as_deref(),
            Some(if failed_http { "failed" } else { "completed" })
        );
        let p = proposals::proposal(&completed).unwrap();
        assert!(
            p.payload.is_none(),
            "terminal recovery must work after payload purge"
        );
        tokio::time::timeout(TEST_WAIT_TIMEOUT, async {
            while !j
                .observed
                .lock()
                .await
                .iter()
                .any(|e| e["stage"] == "readback_started")
            {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        let row = engine::get(&j.state.db, OWNER, &p.conversation_id)
            .await
            .unwrap();
        let egress = crate::handlers::assistant_nyxagent::http_egress(
            j.state.clone(),
            crate::test_utils::test_auth_user(OWNER),
        );
        let credential =
            crate::services::assistant_agent_credential_service::load_for_conversation(
                &j.state.db,
                &j.state.encryption_keys,
                &row.user_id,
                &row.id,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(credential.api_key_id, row.credential_api_key_id);
        let recovered = proposals::resume_turn(&j.state, egress.as_ref(), &row, &credential)
            .await
            .unwrap()
            .unwrap();
        let proposals::ResumeOutcome::Receipt(text) = recovered else {
            panic!("terminal recovery must not launch either continuation");
        };
        assert!(text.contains("unconfirmed"));
        assert_eq!(text.contains("provider rejected"), failed_http);
        if failed_http {
            assert!(!text.contains("provider receipt"));
        }
        assert_eq!(
            j._ledger_server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter(|request| request.method.as_str() == "PUT")
                .count(),
            1
        );
        assert!(p.owner_continuation.is_none());
        assert_eq!(j.ledger.lock().unwrap().writes.len(), 1);
        // A process lost after dispatch is recovered from its actual typed source,
        // without the purged body and without a second provider attempt.
        j.state
            .db
            .collection::<Document>("approval_requests")
            .update_one(
                doc! {"_id":&proposal.id},
                doc! {"$set":{
                    "execution_proposal.v4.state":"dispatched",
                    "execution_proposal.v4.claimed_at":bson::DateTime::from_chrono(
                        Utc::now()-ChronoDuration::minutes(3)
                    )
                }},
            )
            .await
            .unwrap();
        for _ in 0..2 {
            let recovered = proposals::resume_turn(&j.state, egress.as_ref(), &row, &credential)
                .await
                .unwrap()
                .unwrap();
            let proposals::ResumeOutcome::Receipt(text) = recovered else {
                panic!("uncertain recovery must remain receipt-only");
            };
            assert!(text.contains("unknown") && text.contains("cannot prove"));
            assert_eq!(j.ledger.lock().unwrap().writes.len(), 1);
        }
        let delivery = cursor(&j).await;
        j.script.release.add_permits(1);
        let report = later_dm_report(&j, &delivery, &review, NO_CONFIRMATION).await;
        assert_eq!(report, NO_CONFIRMATION);
        wait_idle(&j, &p.conversation_id).await;
        let source = p.task.channel_source.as_ref().unwrap();
        j.state
            .db
            .collection::<Document>("nyxbot_channels")
            .update_one(
                doc! {"_id":&source.channel_id},
                doc! {"$set":{"owner_sender_ids":[]}},
            )
            .await
            .unwrap();
        assert!(
            proposals::resume_turn(&j.state, egress.as_ref(), &row, &credential)
                .await
                .is_err()
        );
        {
            let ledger = j.ledger.lock().unwrap();
            assert_eq!(ledger.writes.len(), 1);
            assert_eq!(ledger.control, "Untouched");
            assert_eq!(
                ledger.target,
                if failed_http { "Pending" } else { "Approved" }
            );
        }
        assert_eq!(
            j._ledger_server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter(|request| request.method.as_str() == "PUT")
                .count(),
            1
        );
        remove_adapter(&j);
    }
}

#[tokio::test]
async fn supervisor_write_marked_coalesced_decisions_preserve_notices_and_do_not_choose_a_read_target()
 {
    for (failed, application) in [(false, false), (true, false), (true, true)] {
        let j = Box::pin(marked_journey(false)).await;
        let approved = initial_gap_stage(&j, 2).await;
        j.script
            .reject_write
            .store(failed && !application, Ordering::SeqCst);
        j.script
            .application_error
            .store(usize::from(application), Ordering::SeqCst);
        let denied = j
        .state
        .db
        .collection::<ApprovalRequest>("approval_requests")
        .find_one(doc! {
            "execution_proposal.version":5,"resource":{"$regex":format!("/{}$",j.script.control)}
        })
        .await
        .unwrap()
        .unwrap();
        // Commit both real web decisions before the ordinary wake so the engine
        // consumes one turn with mixed outcomes, as in the coalescing contract.
        proposals::decide(
            &j.state,
            OWNER,
            &approved.id,
            &choice(&approved, "operation", &Uuid::new_v4().to_string()),
        )
        .await
        .unwrap();
        let mut rejection = choice(&denied, "operation", &Uuid::new_v4().to_string());
        rejection.approved = false;
        proposals::decide(&j.state, OWNER, &denied.id, &rejection)
            .await
            .unwrap();
        let conversation = proposals::proposal(&approved)
            .unwrap()
            .conversation_id
            .clone();
        crate::handlers::assistant_team::wake(&j.state, OWNER, &conversation).await;
        let (review, code) = wait_review(&j).await;
        assert_no_write(&j);
        assert!(
            review
                .resource
                .as_ref()
                .unwrap()
                .ends_with(&j.script.selected)
        );
        let delivery = cursor(&j).await;
        let _ = body_text(owner(&j, &format!("yes write-{code}"), "ws7-coalesced-dm").await).await;
        let report = later_dm_report(&j, &delivery, &review, &approved.id).await;
        assert!(
            report.contains(&denied.id)
                && report.contains("denied")
                && report.contains("unconfirmed")
        );
        assert_eq!(report.contains("provider rejected"), failed);
        let terminal = load(&j, &approved.id).await;
        assert_eq!(
            terminal.activity_outcome.as_deref(),
            Some(if failed { "failed" } else { "completed" })
        );
        assert_eq!(
            proposals::proposal(&terminal)
                .unwrap()
                .failure_code
                .as_deref(),
            if application {
                Some("provider_application_rejected")
            } else if failed {
                Some("provider_http_rejected")
            } else {
                None
            }
        );
        assert!(
            !j.observed
                .lock()
                .await
                .iter()
                .any(|event| event["stage"] == "retained_readback")
        );
        let ledger = j.ledger.lock().unwrap();
        assert_eq!(ledger.writes.len(), 1);
        assert_eq!(ledger.writes[0].0, j.script.selected);
        assert_eq!(ledger.target, if failed { "Pending" } else { "Approved" });
        assert_eq!(ledger.control, "Untouched");
        drop(ledger);
        remove_adapter(&j);
    }
}

#[tokio::test]
async fn supervisor_write_marked_key_specific_ask_keeps_exact_dm_floor_in_full_access() {
    use crate::models::service_approval_config::{ApprovalEffect, ApprovalMode, ApprovalRule};
    for proxy in [false, true] {
        let j = Box::pin(marked_journey(proxy)).await;
        full_access(&j).await;
        let listing = marked_assign(
            &j,
            "Ask accountant for today's pending ledger rows",
            "ws14-key-list",
        )
        .await;
        let list = owner_text(
            &tokio::time::timeout(TEST_WAIT_TIMEOUT, listing)
                .await
                .unwrap()
                .unwrap(),
        );
        assert_row_report(&list, &j, "Pending", 1);
        let agent = j
            .state
            .db
            .collection::<Document>("assistant_agents")
            .find_one(doc! {"user_id":OWNER,"name":"accountant"})
            .await
            .unwrap()
            .unwrap();
        let child = j
            .state
            .db
            .collection::<Document>("assistant_conversations")
            .find_one(doc! {"user_id":OWNER,"agent_id":agent.get_str("_id").unwrap()})
            .await
            .unwrap()
            .unwrap();
        let key = child.get_str("credential_api_key_id").unwrap();
        let connection = j
            .state
            .db
            .collection::<Document>("user_services")
            .find_one(doc! {"user_id":OWNER,"slug":"ledger"})
            .await
            .unwrap()
            .unwrap();
        crate::services::approval_service::set_service_approval_config(
            &j.state.db,
            OWNER,
            connection.get_str("catalog_service_id").unwrap(),
            "Ledger",
            Some(true),
            Some(&ApprovalMode::PerRequest),
            Some(&[ApprovalRule {
                api_key_ids: vec![key.to_owned()],
                mandatory_review: false,
                methods: vec!["PUT".into()],
                resource_pattern: "*".into(),
                verbs: vec![],
                effect: ApprovalEffect::RequireApproval,
                mode: ApprovalMode::PerRequest,
            }]),
            Some(&ApprovalEffect::AutoAllow),
        )
        .await
        .unwrap();
        j.stage.store(1, Ordering::SeqCst);
        let result = marked_assign(&j, &j.script.selection(), "ws14-key-write").await;
        let (review, code) = wait_review(&j).await;
        assert!(review.fresh_decision);
        assert_eq!(review.caller_api_key_id.as_deref(), Some(key));
        assert_eq!(review.supervisor_write.as_ref().unwrap().version, 2);
        assert!(matches!(
            crate::services::approval_service::decision_destination(&review),
            Some(crate::services::approval_service::DecisionDestination::OriginatingOwnerChat)
        ));
        assert_no_write(&j);
        reject_ordinary_web(&j, &review).await;
        let response = body_text(
            owner(
                &j,
                &format!("{} write-{code}", if proxy { "yes" } else { "no" }),
                "ws14-key-decision",
            )
            .await,
        )
        .await;
        assert!(response.contains(if proxy {
            "Write approval saved"
        } else {
            "Write rejected"
        }));
        let report = owner_text(
            &tokio::time::timeout(TEST_WAIT_TIMEOUT, result)
                .await
                .unwrap()
                .unwrap(),
        );
        if proxy {
            assert_row_report(&report, &j, "Approved", 3);
            assert_eq!(j.ledger.lock().unwrap().writes.len(), 1);
            assert_eq!(j.ledger.lock().unwrap().control, "Untouched");
        } else {
            assert_no_write(&j);
        }
        assert_eq!(
            j.state
                .db
                .collection::<Document>("approval_grants")
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            j.state
                .db
                .collection::<Document>("approval_requests")
                .count_documents(doc! {"execution_proposal":{"$ne":null}})
                .await
                .unwrap(),
            0
        );
        remove_adapter(&j);
    }
}

#[tokio::test]
async fn supervisor_write_marked_v5_readiness_fences_admission_and_decisions() {
    async fn support(j: &Journey, enabled: bool) {
        let capability = crate::services::supervisor_write::READINESS;
        let update = if enabled {
            doc! {"$addToSet":{"capabilities":capability}}
        } else {
            doc! {"$pull":{"capabilities":capability}}
        };
        assert!(
            j.state
                .db
                .collection::<Document>("security_replicas")
                .update_many(doc! {}, update)
                .await
                .unwrap()
                .matched_count
                > 0
        );
    }
    for proxy in [false, true] {
        for boundary in ["admission", "decisions"] {
            let j = Box::pin(marked_journey(proxy)).await;
            if boundary == "admission" {
                let listing = marked_assign(
                    &j,
                    "Ask accountant for today's pending ledger rows",
                    "ws14-ready-list",
                )
                .await;
                let report = owner_text(
                    &tokio::time::timeout(TEST_WAIT_TIMEOUT, listing)
                        .await
                        .unwrap()
                        .unwrap(),
                );
                assert_row_report(&report, &j, "Pending", 1);
                support(&j, false).await;
                j.stage.store(1, Ordering::SeqCst);
                let result = marked_assign(&j, &j.script.selection(), "ws14-ready-write").await;
                let report = owner_text(
                    &tokio::time::timeout(TEST_WAIT_TIMEOUT, result)
                        .await
                        .unwrap()
                        .unwrap(),
                );
                assert_eq!(report, NO_CONFIRMATION);
                assert_no_write(&j);
                assert_eq!(
                    j.state
                        .db
                        .collection::<Document>("approval_requests")
                        .count_documents(doc! {})
                        .await
                        .unwrap(),
                    0
                );
            } else {
                let proposal = initial_gap(&j).await;
                assert_eq!(proposal.execution_proposal.as_ref().unwrap().version, 5);
                support(&j, false).await;
                let denied = crate::handlers::approvals::decide_execution_request(
                    State(j.state.clone()),
                    crate::test_utils::test_auth_user(OWNER),
                    Path(proposal.id.clone()),
                    Json(choice(&proposal, "operation", &Uuid::new_v4().to_string())),
                )
                .await;
                assert!(matches!(
                    denied,
                    Err(crate::errors::AppError::SecurityReadinessUnavailable)
                ));
                assert_eq!(load(&j, &proposal.id).await.status, "pending");
                assert_eq!(
                    j.state
                        .db
                        .collection::<Document>("approval_grants")
                        .count_documents(doc! {})
                        .await
                        .unwrap(),
                    0
                );
                support(&j, true).await;
                web_allow(&j, &proposal, "operation", &Uuid::new_v4().to_string()).await;
                let (review, code) = wait_review(&j).await;
                support(&j, false).await;
                let refused =
                    body_text(owner(&j, &format!("yes write-{code}"), "ws14-ready-refused").await)
                        .await;
                assert!(!refused.contains("Write approval saved"));
                let unchanged = load(&j, &review.id).await;
                assert_eq!(unchanged.status, "pending");
                assert!(
                    unchanged
                        .supervisor_write
                        .as_ref()
                        .unwrap()
                        .dm_decision_receipt
                        .is_none()
                );
                assert!(!unchanged.supervisor_write.as_ref().unwrap().dispatching);
                assert_no_write(&j);
                support(&j, true).await;
                let delivery = cursor(&j).await;
                let allowed =
                    body_text(owner(&j, &format!("yes write-{code}"), "ws14-ready-allowed").await)
                        .await;
                assert!(allowed.contains("Write approval saved"));
                let report = later_dm_report(&j, &delivery, &review, "provider-search-3:").await;
                assert_row_report(&report, &j, "Approved", 3);
                assert_eq!(j.ledger.lock().unwrap().writes.len(), 1);
                assert_eq!(j.ledger.lock().unwrap().control, "Untouched");
            }
            remove_adapter(&j);
        }
    }
}

#[path = "nyxbot_supervisor_live_browser_tests.rs"]
mod live_browser_tests;
