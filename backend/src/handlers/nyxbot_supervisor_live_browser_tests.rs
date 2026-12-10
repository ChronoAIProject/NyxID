//! Chromium reads the real owner-chat review surface while Telegram alone decides.
use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires the WS14 Mongo/browser gate and Chromium; records real TCP evidence"]
async fn ws14_live_originating_owner_chat_bitable_and_exact_review_chromium() {
    let j = Box::pin(marked_journey(false)).await;
    let live = crate::test_utils::live_browser::LiveBrowser::serve(&j.state, OWNER).await;
    LIVE_HTTP
        .lock()
        .unwrap()
        .insert(j.state.db.name().into(), live.private.clone());
    let proposal = initial_gap(&j).await;
    let decision = choice(&proposal, "operation", &Uuid::new_v4().to_string());
    let response=live.human_post(&format!("/api/v1/approvals/requests/{}/execution-decision",proposal.id),
        &json!({"approved":decision.approved,"expected_revision":decision.expected_revision,
            "choice_id":decision.choice_id,"choice_digest":decision.choice_digest,"idempotency_key":decision.idempotency_key})).await;
    assert_eq!(response["status"], "approved");
    let (review, code) = wait_review(&j).await;
    let binding = review.supervisor_write.as_ref().unwrap();
    assert_eq!(proposal.execution_proposal.as_ref().unwrap().version, 5);
    assert_no_write(&j);
    let view = proposals::view(&proposal).unwrap();
    live.run("owner-chat-review",json!({
        "request":proposal.id,"reviewPath":view.review_path,
        "ownerReviewPath":format!("/assistant?c={}&card={}",binding.specialist_conversation,review.id),
        "specialist":binding.specialist_conversation,
    })).await;
    let delivery = cursor(&j).await;
    let dm =
        body_text(owner(&j, &format!("yes write-{code}"), "ws14-live-dm-decision").await).await;
    assert!(dm.contains("Write approval saved"));
    let terminal = wait_terminal(&j, &proposal.id).await;
    assert_eq!(proposals::proposal(&terminal).unwrap().state, "completed");
    let marker = format!("provider-search-3:{}", j.script.selected);
    let final_text = later_dm_report(&j, &delivery, &review, &marker).await;
    assert_row_report(&final_text, &j, "Approved", 3);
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
    let evidence = std::path::PathBuf::from(std::env::var_os("WS14_EVIDENCE_DIR").unwrap());
    std::fs::write(evidence.join("owner-chat-bitable-provider.json"),json!({
        "writes":ledger.writes,"reads":ledger.reads,"control":ledger.control,"dm_reply":final_text,
        "success":true,"owner_event_transport":"production authenticated /api/v1/nyxbot/responses over TCP",
        "mcp_transport":"production /mcp over TCP",
    }).to_string()).unwrap();
    drop(ledger);
    LIVE_HTTP.lock().unwrap().remove(j.state.db.name());
    remove_adapter(&j);
}

/// A separately prepared, never-delivered v1 occurrence shares the verified
/// assignment source with the waiting call, but owns a fresh code and request ID.
/// Chromium observes production fallback and settlement through the live stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires the WS14 Mongo/browser gate and Chromium; records real TCP evidence"]
async fn ws14_live_proven_unsent_fallback_and_settlement_chromium() {
    use crate::services::{
        approval_service, assistant_acknowledgement_service as acks,
        assistant_activity_decision as decisions, supervisor_write,
    };
    let j = Box::pin(setup_transport_journey("api-feishu-bot", false, "native")).await;
    let live = crate::test_utils::live_browser::LiveBrowser::serve(&j.state, OWNER).await;
    let live_worker = {
        let hub = j.state.assistant_live.clone();
        let db = j.state.db.clone();
        tokio_util::task::AbortOnDropHandle::new(tokio::spawn(async move { hub.run(db).await }))
    };
    let initial = owner_text(
        &body_text(native_owner(&j, "Ask accountant for today's pending ledger rows", "901").await)
            .await,
    );
    let list_code = delegation_code(&initial);
    let _ = body_text(native_owner(&j, &format!("yes {list_code}"), "902").await).await;
    j.stage.store(1, Ordering::SeqCst);
    let assignment =
        owner_text(&body_text(native_owner(&j, &j.script.selection(), "903").await).await);
    let code = delegation_code(&assignment);
    let response = native_owner(&j, &format!("yes {code}"), "904").await;
    let waiting = tokio::spawn(body_text(response));
    let (original, original_code) = wait_review(&j).await;
    let binding = original.supervisor_write.as_ref().unwrap();
    let conversation = crate::services::assistant_nyxagent::get(
        &j.state.db,
        OWNER,
        &binding.specialist_conversation,
    )
    .await
    .unwrap();
    let chat = acks::chat_for_conversation(&j.state.db, &conversation)
        .await
        .unwrap()
        .unwrap();
    let catalog = j
        .state
        .db
        .collection::<DownstreamService>(SERVICES)
        .find_one(doc! {"_id":&original.service_id})
        .await
        .unwrap()
        .unwrap();
    let path = format!(
        "/open-apis/bitable/v1/apps/bascnLedger/tables/tblLedger/records/{}",
        j.script.selected
    );
    let prepared = supervisor_write::prepare(
        &j.state.db,
        Some(&chat),
        Some(&binding.connection),
        OWNER,
        &original.approval_mode,
        supervisor_write::effect(
            "api-feishu-bot",
            "PUT",
            &path,
            None,
            br#"{"fields":{"Status":"Approved"}}"#,
            false,
        ),
        &catalog.base_url,
        &original.service_id,
    )
    .await
    .unwrap()
    .unwrap();
    let mut fallback = original.clone();
    fallback.id = Uuid::new_v4().to_string();
    fallback.idempotency_key = Uuid::new_v4().to_string();
    fallback.supervisor_write = Some(prepared.binding.clone());
    fallback.action_description = Some("Fallback review occurrence".into());
    j.state
        .db
        .collection::<ApprovalRequest>("approval_requests")
        .insert_one(&fallback)
        .await
        .unwrap();
    // The separately prepared occurrence owns a real activity link, just as a
    // normal approval gate does. API-key cards enter thread history through
    // this authenticated linkage, including after the supervisor marker clears.
    decisions::PROXY_ACTIVITY
        .scope(
            decisions::ProxyActivity::new(Uuid::new_v4().to_string()),
            decisions::bind(&j.state.db, &chat, "approval", &fallback.id, false, None),
        )
        .await
        .unwrap();
    let linked = crate::services::assistant_nyxagent::get(&j.state.db, OWNER, &conversation.id)
        .await
        .unwrap();
    assert!(
        linked
            .active_turn
            .as_ref()
            .unwrap()
            .activities
            .iter()
            .any(
                |activity| activity.decision.as_ref().is_some_and(|decision| {
                    decision.kind == "approval" && decision.id == fallback.id
                })
            )
    );
    Mock::given(method("GET"))
        .and(wiremock::matchers::path(
            "/events/opaque-native-ref/side-messages",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"available":false})))
        .with_priority(1)
        .mount(&j.chat)
        .await;
    let evidence = std::path::PathBuf::from(std::env::var_os("WS14_EVIDENCE_DIR").unwrap());
    let mounted = evidence.join("fallback-mounted");
    let armed = evidence.join("fallback-armed");
    let cleared = evidence.join("fallback-cleared");
    let settlement_mounted = evidence.join("settlement-mounted");
    let settlement_armed = evidence.join("settlement-armed");
    let settlement_captured = evidence.join("settlement-captured");
    let db = j.state.db.clone();
    let state = j.state.clone();
    let delayed = live.delay_history.clone();
    let captured = live.history_captured.clone();
    let fallback_id = fallback.id.clone();
    let transition = tokio::spawn(async move {
        tokio::time::timeout(Duration::from_secs(90), async {
            while !mounted.exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            delayed.store(true, Ordering::SeqCst);
            std::fs::write(armed, "armed").unwrap();
            while !captured.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            assert!(
                !crate::handlers::nyxbot::deliver_supervisor_review(&state, &fallback, &prepared)
                    .await
                    .unwrap()
            );
            let changed = approval_service::fallback_supervisor_review(&state, &fallback)
                .await
                .unwrap();
            assert!(changed.supervisor_write.is_none());
            assert_eq!(changed.status, "pending");
            let stored = db
                .collection::<ApprovalRequest>("approval_requests")
                .find_one(doc! {"_id":&fallback.id})
                .await
                .unwrap()
                .unwrap();
            assert!(stored.supervisor_write.is_none());
            std::fs::write(cleared, "cleared").unwrap();
            while !settlement_mounted.exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            captured.store(false, Ordering::SeqCst);
            delayed.store(true, Ordering::SeqCst);
            std::fs::write(settlement_armed, "armed").unwrap();
            while !captured.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            std::fs::write(settlement_captured, "captured").unwrap();
        })
        .await
        .expect("mounted browser drives the real unsent fallback");
    });
    live.run(
        "fallback-settlement",
        json!({"request":fallback_id,"specialist":conversation.id}),
    )
    .await;
    transition.await.unwrap();
    assert_eq!(load(&j, &fallback_id).await.status, "rejected");
    let _ = body_text(native_owner(&j, &format!("no write-{original_code}"), "905").await).await;
    tokio::time::timeout(Duration::from_secs(25), waiting)
        .await
        .unwrap()
        .unwrap();
    assert_no_write(&j);
    std::fs::write(
        evidence.join("fallback-provider.json"),
        json!({"writes":0,"control":"Untouched","real_unsent_probe":true,"success":true})
            .to_string(),
    )
    .unwrap();
    drop(live_worker);
    remove_adapter(&j);
}
