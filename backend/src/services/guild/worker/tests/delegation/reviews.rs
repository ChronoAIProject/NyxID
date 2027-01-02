use super::*;

const SINCE: &str = "2027-01-01T10:00:00Z";
const NOT_INDEPENDENT: &str = "This agent cannot do this part independently. It worked on what it would check, or it is named to review this work or the work above it. Nothing was created. Choose another agent.";

fn automatic() -> Value {
    json!({"code":"review_by_itself","detail":"  Automatic  review.  "})
}

fn open(item: &str, reviewer: Value) -> Value {
    json!({"code":"review_open","detail":"Review  in progress.","work_item_id":item,
        "review":{"kind":"ask","open":true,"reviewer":reviewer,"since":SINCE}})
}

#[tokio::test]
async fn named_reviewer_gets_an_automatic_review_note() {
    assignment(async |state, chat, remote, mut args| {
        args["reviewer"] = json!(id("agt"));
        *remote.create_notes.lock().unwrap() = vec![automatic()];
        let (reply, error) = Box::pin(execute_tool(state, chat, TOOL, &args)).await;
        assert!(!error && reply["created"] == true, "{reply}");
        assert_eq!(
            reply["notes"],
            json!([{"code":"review_by_itself",
            "detail":automatic()["detail"],"reviewer":{"id":id("agt"),"name":"agent"}}])
        );
        let instructions = reply["instructions"].as_str().unwrap().to_lowercase();
        assert!(instructions.contains("read") && instructions.contains("notes"));
        assert!(instructions.contains("exists") || instructions.contains("created"));
    })
    .await;
}

#[tokio::test]
async fn checks_shows_the_open_review_without_waiting_for_the_part() {
    assignment(async |state, chat, remote, mut args| {
        let item = sibling(remote, 8, "in_review");
        args["checks"] = json!("t-8");
        let note = open(&item, json!({"type":"agent","id":args["agent_id"]}));
        *remote.create_notes.lock().unwrap() = vec![note.clone()];
        let card = Box::pin(prepare(state, chat, CREATE, &args)).await.unwrap();
        assert!(card.summary.unwrap().contains("checks the result of T-8"));
        let (reply, error) = Box::pin(execute_tool(state, chat, TOOL, &args)).await;
        assert!(!error && reply["created"] == true, "{reply}");
        assert_eq!(
            reply["notes"],
            json!([{"code":"review_open","detail":note["detail"],
            "reviewer":{"id":args["agent_id"],"name":"agent"},"item":item,"since":SINCE}])
        );
        let calls = remote.created.lock().unwrap();
        assert_eq!(calls[0].1["checks_id"], item);
        assert_eq!(calls[0].1["blocked_by"], json!([]));
    })
    .await;
}

#[tokio::test]
async fn a_predecessor_can_give_an_open_review_note_without_checks() {
    assignment(async |state, chat, remote, mut args| {
        let item = sibling(remote, 8, "in_review");
        args["predecessor"] = json!("T-8");
        let note = open(&item, json!({"type":"agent","id":args["agent_id"]}));
        *remote.create_notes.lock().unwrap() = vec![note.clone()];
        let (reply, error) = Box::pin(execute_tool(state, chat, TOOL, &args)).await;
        assert!(!error && reply["created"] == true, "{reply}");
        assert_eq!(
            reply["notes"],
            json!([{"code":"review_open","detail":note["detail"],
            "reviewer":{"id":args["agent_id"],"name":"agent"},"item":item,"since":SINCE}])
        );
        let calls = remote.created.lock().unwrap();
        assert!(calls[0].1.get("checks_id").is_none());
        assert_eq!(calls[0].1["blocked_by"], json!([item]));
    })
    .await;
}

#[tokio::test]
async fn open_reviews_of_different_predecessors_stay_separate() {
    assignment(async |state, chat, remote, mut args| {
        let first = sibling(remote, 8, "in_review");
        let second = sibling(remote, 9, "in_review");
        args["predecessors"] = json!([first, second]);
        let other = format!("agt_{:026}", 3);
        *remote.create_notes.lock().unwrap() = vec![
            open(&second, json!({"type":"agent","id":other})),
            json!({"code":"unknown","detail":"Unrecognized."}),
            open(&first, json!({"type":"agent","id":args["agent_id"]})),
        ];
        let (reply, error) = Box::pin(execute_tool(state, chat, TOOL, &args)).await;
        assert!(!error && reply["created"] == true, "{reply}");
        let notes = reply["notes"].as_array().unwrap();
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0]["item"], second);
        assert_eq!(notes[0]["reviewer"], json!({"id":other}));
        assert_eq!(notes[1]["item"], first);
        assert_eq!(notes[1]["reviewer"]["name"], "agent");
    })
    .await;
}

#[tokio::test]
async fn both_notes_keep_service_order_and_a_person_has_no_agent_name() {
    assignment(async |state, chat, remote, mut args| {
        let item = sibling(remote, 8, "working");
        args["checks"] = json!(item);
        args["predecessor"] = json!("T-8");
        args["reviewer"] = json!(id("agt"));
        let note = open(&item, json!({"type":"member","id":id("mem")}));
        *remote.create_notes.lock().unwrap() = vec![note.clone(), automatic()];
        let (reply, error) = Box::pin(execute_tool(state, chat, TOOL, &args)).await;
        assert!(!error && reply["created"] == true, "{reply}");
        assert_eq!(
            reply["notes"],
            json!([
                {"code":"review_open","detail":note["detail"],"item":item,
                    "reviewer":{"id":id("mem")},"since":SINCE},
                {"code":"review_by_itself","detail":automatic()["detail"],
                    "reviewer":{"id":id("agt"),"name":"agent"}}
            ])
        );
        let calls = remote.created.lock().unwrap();
        assert_eq!(calls[0].1["checks_id"], item);
        assert_eq!(calls[0].1["blocked_by"], json!([item]));
    })
    .await;
}

#[tokio::test]
async fn no_notes_for_ended_other_or_absent_reviews() {
    assignment(async |state, chat, remote, mut args| {
        let ended = json!({"kind":"ask","reviewer":{"type":"agent","id":args["agent_id"]},
            "since":SINCE,"open":false,"verdict":"approve"});
        let other = json!({"kind":"ask","reviewer":party(),"since":SINCE,"open":true});
        for (n, reviews) in [(8, json!([ended])), (9, json!([other])), (10, json!([]))] {
            let item = sibling(remote, n, if n == 9 { "in_review" } else { "completed" });
            let path = format!("/v1/workspaces/{}/work-items/{item}", id("wsp"));
            remote.ask_data.lock().unwrap().get_mut(&path).unwrap()["reviews"] = reviews;
            args["checks"] = json!(item);
            let (reply, error) = Box::pin(execute_tool(state, chat, TOOL, &args)).await;
            assert!(!error && reply["created"] == true, "{reply}");
            assert!(reply.get("notes").is_none(), "{reply}");
            assert_eq!(
                remote.created.lock().unwrap().last().unwrap().1["checks_id"],
                item
            );
        }
        assert_eq!(remote.created.lock().unwrap().len(), 3);
    })
    .await;
}

#[tokio::test]
async fn unknown_and_blank_notes_do_not_change_success() {
    assignment(async |state, chat, remote, mut args| {
        args["reviewer"] = json!(id("agt"));
        *remote.create_notes.lock().unwrap() = vec![
            json!({"code":"other","detail":"Another note."}),
            json!({"code":"review_by_itself","detail":""}),
            json!({"code":"review_by_itself","detail":"  "}),
        ];
        let (reply, error) = Box::pin(execute_tool(state, chat, TOOL, &args)).await;
        assert!(!error && reply["created"] == true, "{reply}");
        assert!(reply.get("notes").is_none(), "{reply}");
    })
    .await;
}

#[tokio::test]
async fn checks_requires_a_direct_part_at_approval_and_at_dispatch() {
    assignment(async |state, chat, remote, mut args| {
        let item = sibling(remote, 8, "working");
        args["checks"] = json!("T-8");
        let prepared = Box::pin(prepare(state, chat, CREATE, &args)).await.unwrap();
        for key in ["T-8", &item] {
            let path = format!("/v1/workspaces/{}/work-items/{key}", id("wsp"));
            remote.ask_data.lock().unwrap().get_mut(&path).unwrap()["parent_id"] =
                json!(format!("wrk_{:026}", 7));
        }
        let (reply, error) = Box::pin(execute_tool(state, chat, TOOL, &args)).await;
        assert!(error && reply["message"] == CHOOSE_PART, "{reply}");
        let (reply, error) = Box::pin(prepared.execute(state, chat, CREATE, &args, false))
            .await
            .unwrap();
        assert!(error && reply["message"] == CHOOSE_PART, "{reply}");
        assert!(remote.created.lock().unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
async fn a_refused_checks_field_is_never_dropped_to_try_again() {
    assignment(async |state, chat, remote, mut args| {
        let item = sibling(remote, 8, "working");
        args["checks"] = json!("T-8");
        remote.create_status.store(400, SeqCst);
        let (reply, error) = Box::pin(execute_tool(state, chat, TOOL, &args)).await;
        assert!(
            error && reply["message"].as_str().unwrap().contains("checks"),
            "{reply}"
        );
        let calls = remote.created.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1["checks_id"], item);
    })
    .await;
}

#[tokio::test]
async fn independence_refusal_reaches_the_caller() {
    assignment(async |state, chat, remote, args| {
        remote.create_status.store(409, SeqCst);
        let (reply, error) = Box::pin(execute_tool(state, chat, TOOL, &args)).await;
        assert!(
            error && reply["error"] == "workspace_create_refused",
            "{reply}"
        );
        assert_eq!(reply["message"], NOT_INDEPENDENT);
        assert_eq!(remote.created.lock().unwrap().len(), 1);
    })
    .await;
}

#[tokio::test]
async fn background_independence_refusal_reaches_the_parent() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, remote, server) = guild::sync::tests::fixture().await;
                let db = &state.db;
                let driver = Driver::default();
                let (parent, _, _) = parents::park(&state, &driver).await;
                remote.create_status.store(409, SeqCst);
                let child = requester::acquire(db, &parent.runtime_id)
                    .await
                    .unwrap()
                    .unwrap();
                Box::pin(requester::drive(&state, db, child, &driver)).await;
                assert!(
                    Box::pin(requester::resume(&state, db, &parent, &driver, None))
                        .await
                        .unwrap()
                );
                let report = driver.reports.lock().unwrap()[1].clone();
                assert!(
                    report.contains("creation_refused") && report.contains(NOT_INDEPENDENT),
                    "{report}"
                );
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn unchecked_create_keeps_the_original_request_bytes() {
    assignment(async |state, chat, remote, args| {
        let (reply, error) = Box::pin(execute_tool(state, chat, TOOL, &args)).await;
        assert!(!error && reply["created"] == true, "{reply}");
        let creator = remote.created.lock().unwrap()[0].1["creator_ref"].clone();
        let original = format!(
            r#"{{"title":"Check draft","goal":"Check the citations","acceptance_criteria":[],"priority":"normal","labels":[],"parent_id":"{}","blocked_by":[],"assignee":{{"type":"agent","id":{}}},"creator_ref":{},"review":{{"type":"none"}},"resources":[],"limits":{{}},"start":true,"extensions":{{}}}}"#,
            id("wrk"), args["agent_id"], creator
        );
        assert_eq!(&remote.create_bodies.lock().unwrap()[0][..], original.as_bytes());
    })
    .await;
}

#[tokio::test]
async fn a_lost_response_replays_the_sealed_checks_id_without_returning_notes() {
    assignment(async |state, chat, remote, mut args| {
        let item = sibling(remote, 8, "working");
        let other = sibling(remote, 9, "working");
        args["checks"] = json!(item);
        args["predecessors"] = json!(["T-9"]);
        *remote.create_notes.lock().unwrap() =
            vec![open(&item, json!({"type":"agent","id":args["agent_id"]}))];
        remote.create_status.store(201, SeqCst);
        let (reply, error) = Box::pin(execute_tool(state, chat, TOOL, &args)).await;
        assert!(
            !error && reply["pending"] == true && reply.get("notes").is_none(),
            "{reply}"
        );
        sibling(remote, 8, "failed");
        retry_part(state, true).await;
        let calls = remote.created.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], calls[1]);
        assert_eq!(calls[0].1["checks_id"], item);
        assert_eq!(calls[0].1["blocked_by"], json!([other]));
        let bodies = remote.create_bodies.lock().unwrap();
        assert_eq!(bodies[0], bodies[1]);
    })
    .await;
}
