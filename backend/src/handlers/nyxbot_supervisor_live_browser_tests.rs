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
