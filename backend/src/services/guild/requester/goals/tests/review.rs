use super::*;
use crate::services::guild::worker::tests::coordinator_chat;

#[tokio::test]
async fn held_parent_verifies_only_the_approved_submission_across_review_pages() {
    registration::TEST_READY
        .scope((), Box::pin(review_details()))
        .await;
}

async fn review_details() {
    let (state, _, remote, server) = fixture().await;
    let (held, chat, workspace) = Box::pin(coordinator_chat(&state)).await;
    let set = |path: &str, value: Value| {
        remote
            .ask_data
            .lock()
            .unwrap()
            .insert(format!("/v1/workspaces/{}/{path}", id("wsp")), value);
    };
    let read = async || {
        let (page, error) = Box::pin(assistant_team::execute_tool(
            &state,
            &chat,
            "nyxid__guild_get_work",
            &json!({"workspace":workspace,"item":"T-8"}),
        ))
        .await;
        assert!(!error, "{page}");
        assert!(!page.to_string().contains("private feedback"));
        page
    };

    let child = format!("wrk_{:026}", 8);
    let runs = format!("work-items/{child}/runs");
    let now = Utc::now().to_rfc3339();
    let mut item = work();
    item["id"] = json!(child);
    item["key"] = json!("T-8");
    item["parent_id"] = json!(held.item);
    item["depth"] = json!(1);
    item["created_by"] = party();
    item["assignee"]["id"] = json!(other());
    item["status"] = json!("completed");
    item["run_id"] = Value::Null;
    item["fence"] = json!(3);
    item["review"] = json!({"type":"reviewer","reviewer":party()});
    item["revisions_requested"] = json!(1);
    item["expected_values"] = json!([{"name":"post","type":"text","required":true},
        {"name":"empty","type":"text"},{"name":"number","type":"number"}]);
    item["result"] = json!({"summary":"Same summary","output":{"values":{
        "post":"  Final 文\n","empty":"  ","number":3,"extra":"undeclared"}}});
    set("work-items/T-8", item.clone());

    let submission = |n: u32| {
        json!({"id":format!("run_{n:026}"),"work_item_id":child,
        "fence":n,"holder":item["assignee"],"state":"submitted","accepts_guidance":false,
        "usage":{},"started_at":now,"ended_at":now,"result":item["result"]})
    };
    let mut draft = submission(2);
    draft["result"]["output"]["values"]["post"] = json!("Draft");
    let latest = submission(3);
    let review = |round: u32, run: &Value, verdict: &str| {
        json!({
        "id":format!("ask_{round:026}"),"work_item_id":child,"revision":2,"state":"answered",
        "to":party(),"from":item["assignee"],"body":{"kind":"review","run_id":run["id"],"round":round},
        "answer":{"kind":"review","verdict":verdict,"feedback":"private feedback"},
        "answered_by":party(),"created_at":now,"answered_at":now})
    };
    let rejected = review(1, &draft, "request_changes");
    let approved = review(2, &latest, "approve");
    set(&runs, json!({"items":[draft],"next_cursor":"later"}));
    set(&format!("{runs}?cursor=later"), json!({"items":[latest]}));
    set("asks?state=open", json!({"items":[]}));
    set("asks", json!({"items":[],"next_cursor":"reviews"}));
    set("asks?cursor=reviews", json!({"items":[approved,rejected]}));
    let page = read().await;
    let row = &page["items"][0];
    assert_eq!(
        row["review_approval"],
        json!({"status":"verified","run_id":latest["id"],
        "round":2,"ask_id":approved["id"],"text_fields":["post"]})
    );
    assert_eq!(row["review"]["last_verdict"], "approve");
    assert_eq!(row["review"]["last_round"], 2);
    assert_eq!(row["values"]["post"], "  Final 文\n");

    let mut accepted = review(3, &latest, "approve");
    accepted["body"] = json!({"kind":"decision","reason":"revisions","options":["accept"]});
    accepted["answer"] = json!({"kind":"decision","choice":"accept"});
    let mut foreign = approved.clone();
    foreign["work_item_id"] = json!(held.item);
    let unverified = json!({"status":"unverified"});
    for answers in [
        json!([]),
        json!([rejected]),
        json!([rejected, accepted]),
        json!([rejected, accepted, approved]),
        json!([approved]),
        json!([rejected, foreign]),
        json!([rejected, review(2, &draft, "approve")]),
        json!([review(1, &latest, "approve")]),
        json!([rejected, approved, review(2, &latest, "request_changes")]),
        json!([rejected, approved, approved]),
    ] {
        set("asks", json!({"items":answers}));
        assert_eq!(
            read().await["items"][0]["review_approval"],
            unverified,
            "{answers}"
        );
    }
    set("asks", json!({"items":[approved,rejected]}));
    for (key, value) in [
        ("parent_id", json!(format!("wrk_{:026}", 7))),
        ("root_id", json!(child)),
        ("originator", json!(format!("mem_{:026}", 2))),
        ("result", draft["result"].clone()),
        ("review", json!({"type":"none"})),
    ] {
        let mut changed = item.clone();
        changed[key] = value;
        set("work-items/T-8", changed);
        assert_eq!(
            read().await["items"][0]["review_approval"],
            unverified,
            "{key}"
        );
    }
    for values in [
        json!([]),
        json!([{"name":"empty","type":"text"}]),
        json!([{"name":"post","type":"number"}]),
    ] {
        let mut changed = item.clone();
        changed["expected_values"] = values;
        set("work-items/T-8", changed);
        assert_eq!(
            read().await["items"][0]["review_approval"],
            json!({"status":"verified","run_id":latest["id"],
            "round":2,"ask_id":approved["id"],"text_fields":[]})
        );
    }
    set("work-items/T-8", item.clone());
    let mut altered = latest.clone();
    altered["result"]["output"]["values"]["post"] = json!("Final 文");
    let mut wrong_item = latest.clone();
    wrong_item["work_item_id"] = json!(held.item);
    let mut unsubmitted = latest.clone();
    unsubmitted["state"] = json!("revoked");
    for history in [
        json!([wrong_item]),
        json!([unsubmitted]),
        json!([draft]),
        json!([altered]),
        json!([latest, submission(4)]),
        json!([latest, latest]),
    ] {
        set(&runs, json!({"items":history}));
        assert_eq!(
            read().await["items"][0]["review_approval"],
            unverified,
            "{history}"
        );
    }
    for path in [&runs[..], "asks"] {
        set(&runs, json!({"items":[latest,draft]}));
        let entries = if path == "asks" {
            json!([approved, rejected])
        } else {
            json!([latest, draft])
        };
        set(path, json!({"items":entries,"next_cursor":"stuck"}));
        let page = read().await;
        assert_eq!(page["items"][0]["review_approval"], unverified);
        assert_eq!(page["details_incomplete"], true);
    }
    server.abort();
    state.db.drop().await.unwrap();
}
