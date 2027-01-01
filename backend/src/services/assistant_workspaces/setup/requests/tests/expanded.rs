use super::*;

const AGENT: &str = "agt_00000000000000000000000000";
const TRIGGER: &str = "trg_00000000000000000000000000";

fn workspace() -> Value {
    json!({"operation":"updateWorkspace","workspace_id":WS,"revision":3,
        "body":{"coordinator":AGENT,"coordinator_reads_all":true,
            "limits":{"max_depth":2,"period_seconds":3600}}})
}

fn schedule() -> Value {
    json!({"operation":"createTrigger","workspace_id":WS,"body":{
        "name":"Daily report","source":{"type":"schedule","cron":"0 9 * * *","time_zone":"Asia/Singapore"},
        "template":{"title":"Report","goal":"Summarize the day","assignee":{"type":"agent","id":AGENT}}
    }})
}

fn change() -> Value {
    json!({"operation":"updateTrigger","workspace_id":WS,"trigger_id":TRIGGER,"revision":3,
        "body":{"enabled":true,"source":schedule()["body"]["source"]}})
}

fn agent(c: &Case) -> Value {
    json!({"operation":"createAgent","workspace_id":WS,"body":{"key_id":c.app.api_key_id,
        "agent":{"name":"Reporter","owner":{"type":"person","id":c.person.user}}}})
}

fn department(name: &str) -> Value {
    json!({"operation":"createDepartment","workspace_id":WS,"body":{"name":name,"external_id":name,
        "routing":"open","leader":{"type":"agent","id":AGENT}}})
}

async fn ready() -> Case {
    let c = Case::new().await;
    c.target(
        "/readyz".into(),
        json!({"status":"ready","version":"1.1.0"}),
    )
    .await;
    c
}

#[tokio::test]
async fn original_five_keep_their_stored_entries_review_and_digest() {
    let c = Case::new().await;
    c.names().await;
    c.target(
        format!("/v1/workspaces/{WS}/departments/{DEPT}"),
        json!({"id":DEPT,"name":"Desk","revision":3}),
    )
    .await;
    let list = json!([create(), {"operation":"rotateRuntimeSecret","runtime_id":RT,"body":{}},
        connect(), department("Support"), update()]);
    let id = c.start(list.clone()).await;
    let data = open(&c.state, &stored(&c, &id).await).await.unwrap();
    let bytes = serde_json::to_vec(&data.entries).unwrap();
    assert_eq!(
        guild_client::contract::confirmation::body_digest(&bytes),
        "7cf35d5b82c1e3ea7a996aa055a8bc63ecc35f9e676661f49347cb90797bdac7"
    );
    let mut items = list;
    for item in items.as_array_mut().unwrap() {
        item["status"] = json!("not_sent");
        if item.get("workspace_id").is_some() {
            item["workspace_name"] = json!("Studio");
        }
    }
    items[1]["runtime_name"] = json!("Laptop");
    items[2]["runtime"] = json!({"source":"new","name":"Studio"});
    items[4]["current_revision"] = json!(3);
    items[4]["department_name"] = json!("Desk");
    let view = c.review(&id).await;
    let mut expected = json!({"id":id,"status":"waiting","requester":data.requester,
        "requests":items,"expires_at":view["expires_at"]});
    expected["digest"] = json!(canonical_digest(&expected));
    assert_eq!(view.to_string(), expected.to_string());
}

#[tokio::test]
async fn new_targets_store_submitted_bodies_without_contract_defaults() {
    let c = ready().await;
    let mut list = all(&c);
    list[3]["body"]["agent"]["access"] = json!("workspace");
    list[3]["body"]["agent"]["scopes"] = json!(["work_perform", "work_create"]);
    let id = c.start(list.clone()).await;
    let data = open(&c.state, &stored(&c, &id).await).await.unwrap();
    for (i, entry) in data.entries.iter().enumerate() {
        assert_eq!(entry.body, list[i]["body"].to_string());
    }
}

#[tokio::test]
async fn unknown_client_error_stops_the_list() {
    let c = Case::new().await;
    c.names().await;
    Mock::given(method("POST"))
        .respond_with(refusal(422, "future_code"))
        .mount(&c.server)
        .await;
    let id = c.start(json!([create(), connect()])).await;
    c.approve_pending(&id).await;
    sweep(&c.state).await.unwrap();
    let result = c.result(&id).await;
    assert_eq!(result["status"], "failed");
    assert_eq!(result["results"][0]["error"], "unknown");
    assert_eq!(result["results"][1]["status"], "not_sent");
}

fn all(c: &Case) -> Value {
    json!([workspace(), schedule(), change(), agent(c)])
}
