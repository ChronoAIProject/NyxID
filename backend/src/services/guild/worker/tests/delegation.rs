use super::*;
use crate::handlers::assistant_team::execute_tool;
use requester::goals::{CREATE, prepare};

const TOOL: &str = "nyxid__guild_create_work";

async fn assignment(check: impl AsyncFnOnce(&AppState, &acks::ChatAuthority, &Remote, Value)) {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, remote, server) = guild::sync::tests::fixture().await;
                let (_, chat, workspace) = Box::pin(coordinator_chat(&state)).await;
                let args = json!({"workspace":workspace,"agent_id":format!("agt_{:026}",2),
                    "title":"Check draft","goal":"Check the citations"});
                check(&state, &chat, &remote, args).await;
                server.abort();
                state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn copies_only_the_held_input_without_rewriting_or_previewing_it() {
    assignment(async |state, chat, remote, mut args| {
        args["copy_input"] = json!(true);
        let (missing, error) = Box::pin(execute_tool(state, chat, TOOL, &args)).await;
        assert!(error && missing.to_string().contains("no structured input"));
        let mut parent = work();
        parent["input"] = json!({
            "draft":"  \"A\\B\"\r\n引用 💡  ","version":"003","credits":[null,"a&b"],
            "source":{"link":"https://example.org/?a=1&b=%2F","final":false}
        });
        *remote.returned.lock().unwrap() = Some(parent.clone());
        args["input"] = json!({"draft":"different"});
        assert!(Box::pin(execute_tool(state, chat, TOOL, &args)).await.1);
        args.as_object_mut().unwrap().remove("input");
        let card = Box::pin(prepare(state, chat, CREATE, &args))
            .await
            .unwrap()
            .summary
            .unwrap();
        assert!(card.contains("structured input") && !card.contains("引用"));
        let (reply, error) = Box::pin(execute_tool(state, chat, TOOL, &args)).await;
        assert!(!error && reply["created"] == true, "{reply}");
        assert!(!reply.to_string().contains("引用"));
        args["copy_input"] = json!(false);
        let (second, error) = Box::pin(execute_tool(state, chat, TOOL, &args)).await;
        assert!(!error && second["id"] != reply["id"], "{second}");
        let calls = remote.created.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].1["input"], parent["input"]);
        assert!(calls[1].1.get("input").is_none());
    })
    .await;
}

#[tokio::test]
async fn tomorrow_preserves_both_instants_and_warns_about_the_parent_wait() {
    assignment(async |state, chat, remote, mut args| {
        let tomorrow = Utc::now() + chrono::TimeDelta::hours(25);
        let start = tomorrow.with_timezone(&chrono::FixedOffset::east_opt(7200).unwrap());
        let end = tomorrow + chrono::TimeDelta::hours(1);
        args["not_before"] = json!(start.to_rfc3339());
        args["due_at"] = json!(end);
        let (reply, error) = Box::pin(execute_tool(state, chat, TOOL, &args)).await;
        assert!(!error && reply["created"] == true, "{reply}");
        assert!(reply.get("warning").is_none(), "{reply}");
        let sent = remote.created.lock().unwrap()[0].1.clone();
        for (field, time) in [("not_before", tomorrow), ("due_at", end)] {
            assert_eq!(
                serde_json::from_value::<chrono::DateTime<Utc>>(sent[field].clone()).unwrap(),
                time
            );
        }
        let card = Box::pin(prepare(state, chat, CREATE, &args))
            .await
            .unwrap()
            .summary
            .unwrap();
        assert!(card.contains(&tomorrow.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)[..19]));
        assert!(card.contains(&end.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)[..19]));

        args.as_object_mut().unwrap().remove("due_at");
        args["not_before"] = json!(tomorrow + limits::CHILD_WAIT);
        let (late, error) = Box::pin(execute_tool(state, chat, TOOL, &args)).await;
        let wait = format!("{} days", limits::CHILD_WAIT.num_days());
        assert!(
            !error
                && late["warning"]
                    .as_str()
                    .is_some_and(|text| text.contains(&wait)),
            "{late}"
        );
    })
    .await;
}

#[tokio::test]
async fn refuses_reversed_past_and_unzoned_dates_before_creation() {
    assignment(async |state, chat, remote, mut args| {
        let tomorrow = Utc::now() + chrono::TimeDelta::days(1);
        args["not_before"] = json!(tomorrow);
        args["due_at"] = json!(tomorrow - chrono::TimeDelta::hours(1));
        let (reply, error) = Box::pin(execute_tool(state, chat, TOOL, &args)).await;
        assert!(
            error
                && reply.to_string().contains("due_at")
                && reply.to_string().contains("not_before"),
            "{reply}"
        );
        args.as_object_mut().unwrap().remove("due_at");
        for field in ["not_before", "due_at"] {
            for bad in [
                json!(Utc::now() - chrono::TimeDelta::days(1)),
                json!("2099-06-01T09:00:00"),
            ] {
                args[field] = bad;
                let (reply, error) = Box::pin(execute_tool(state, chat, TOOL, &args)).await;
                assert!(error && reply.to_string().contains(field), "{reply}");
            }
            args.as_object_mut().unwrap().remove(field);
        }
        assert!(remote.created.lock().unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
async fn attempts_and_returns_can_only_tighten_the_parent_limits() {
    assignment(async |state, chat, remote, mut args| {
        args["max_attempts"] = json!(4);
        let (reply, error) = Box::pin(execute_tool(state, chat, TOOL, &args)).await;
        assert!(
            error && reply.to_string().contains("max_attempts"),
            "{reply}"
        );
        let mut parent = work();
        parent["limits"] = json!({"max_attempts":2,"max_returns":0});
        *remote.returned.lock().unwrap() = Some(parent);
        for (field, looser) in [("max_attempts", 3), ("max_returns", 1)] {
            args[field] = json!(looser);
            let (reply, error) = Box::pin(execute_tool(state, chat, TOOL, &args)).await;
            assert!(error && reply.to_string().contains(field), "{reply}");
            args.as_object_mut().unwrap().remove(field);
        }
        args["max_attempts"] = json!(1);
        args["max_returns"] = json!(0);
        let summary = Box::pin(prepare(state, chat, CREATE, &args))
            .await
            .unwrap()
            .summary
            .unwrap();
        assert!(
            summary.contains("Attempts: 1") && summary.contains("Returns: 0"),
            "{summary}"
        );
        let (reply, error) = Box::pin(execute_tool(state, chat, TOOL, &args)).await;
        assert!(!error && reply["created"] == true, "{reply}");
        let calls = remote.created.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(
            calls[0].1["limits"],
            json!({"max_attempts":1,"max_returns":0})
        );
    })
    .await;
}

pub(super) fn sibling(remote: &Remote, n: u32, status: &str) -> String {
    let mut item = work();
    let key = format!("T-{n}");
    let child = format!("wrk_{n:026}");
    item["key"] = json!(key);
    item["id"] = json!(child);
    item["parent_id"] = json!(id("wrk"));
    item["depth"] = json!(1);
    item["status"] = json!(status);
    if status == "completed" {
        item["result"] = json!({"summary":"Draft complete"});
    }
    for lookup in [&key, &child] {
        remote.ask_data.lock().unwrap().insert(
            format!("/v1/workspaces/{}/work-items/{lookup}", id("wsp")),
            item.clone(),
        );
    }
    child
}

#[tokio::test]
async fn queues_behind_running_parts_and_keeps_a_completed_dependency() {
    assignment(async |state, chat, remote, mut args| {
        let first = sibling(remote, 8, "working");
        let second = sibling(remote, 9, "working");
        args["predecessors"] = json!(["t-8", second]);
        let review = Box::pin(prepare(state, chat, CREATE, &args)).await.unwrap();
        let summary = review.summary.as_deref().unwrap();
        assert!(
            summary.contains("T-8") && summary.contains("T-9"),
            "{summary}"
        );
        sibling(remote, 8, "completed");
        let (reply, error) = Box::pin(review.execute(state, chat, CREATE, &args, false))
            .await
            .unwrap();
        assert!(!error && reply["status"] == "queued", "{reply}");
        let calls = remote.created.lock().unwrap();
        assert_eq!(calls[0].1["blocked_by"], json!([first, second]));
    })
    .await;
}

#[tokio::test]
async fn a_running_predecessor_that_fails_before_first_send_stops_the_part() {
    assignment(async |state, chat, remote, mut args| {
        sibling(remote, 7, "working");
        sibling(remote, 8, "working");
        args["predecessors"] = json!(["T-7", "T-8"]);
        let review = Box::pin(prepare(state, chat, CREATE, &args)).await.unwrap();
        sibling(remote, 8, "failed");
        let (reply, error) = Box::pin(review.execute(state, chat, CREATE, &args, false))
            .await
            .unwrap();
        assert!(
            error && reply["error"] == "workspace_create_refused",
            "{reply}"
        );
        assert!(remote.created.lock().unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
async fn every_predecessor_must_belong_to_this_assignment() {
    assignment(async |state, chat, remote, mut args| {
        sibling(remote, 8, "working");
        sibling(remote, 9, "working");
        let path = format!("/v1/workspaces/{}/work-items/T-9", id("wsp"));
        remote.ask_data.lock().unwrap().get_mut(&path).unwrap()["parent_id"] =
            json!(format!("wrk_{:026}", 7));
        args["predecessors"] = json!(["T-8", "T-9"]);
        let (reply, error) = Box::pin(execute_tool(state, chat, TOOL, &args)).await;
        assert!(
            error && reply.to_string().contains("this assignment"),
            "{reply}"
        );
        assert!(remote.created.lock().unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
async fn five_distinct_siblings_is_the_limit_and_unsuccessful_parts_are_refused() {
    assignment(async |state, chat, remote, mut args| {
        for n in 5..=9 {
            sibling(remote, n, "working");
        }
        for keys in [
            json!([]),
            json!(["T-5", format!("wrk_{:026}", 5)]),
            json!(["T-4", "T-5", "T-6", "T-7", "T-8", "T-9"]),
        ] {
            args["predecessors"] = keys;
            assert!(Box::pin(execute_tool(state, chat, TOOL, &args)).await.1);
        }
        args["predecessor"] = json!("T-9");
        args["predecessors"] = json!(["T-8"]);
        assert!(Box::pin(execute_tool(state, chat, TOOL, &args)).await.1);
        args.as_object_mut().unwrap().remove("predecessors");
        for status in ["failed", "rejected", "canceled", "unknown"] {
            sibling(remote, 9, status);
            assert!(Box::pin(execute_tool(state, chat, TOOL, &args)).await.1);
        }
        assert!(remote.created.lock().unwrap().is_empty());
        sibling(remote, 9, "working");
        args.as_object_mut().unwrap().remove("predecessor");
        args["predecessors"] = json!(["T-5", "T-6", "T-7", "T-8", "T-9"]);
        let (reply, error) = Box::pin(execute_tool(state, chat, TOOL, &args)).await;
        assert!(!error && reply["created"] == true, "{reply}");
        assert_eq!(
            remote.created.lock().unwrap()[0].1["blocked_by"]
                .as_array()
                .unwrap()
                .len(),
            5
        );
    })
    .await;
}
