use super::*;
use crate::{
    models::{assistant_acknowledgement, guild_run, guild_share},
    services::security_readiness_service,
};
use decisions::{ITEM, work};

const LEAD: &str = "agt_00000000000000000000000001";
const DEPARTMENT: &str = "dep_00000000000000000000000001";
const WIDE: &str = "ask_00000000000000000000000002";
const PERMISSION: &str = "wrk_00000000000000000000000002";

#[tokio::test]
async fn directory_page_and_private_chat_agree_on_old_and_passed_requests() {
    let (mut f, person) = fixture().await;
    let server = directory_fixture(&mut f).await;
    let db = &f.state.db;
    security_readiness_service::ready_test_replica(db).await;
    let owner = &f.owner;
    let runtime = &f.state.guild.as_ref().unwrap().runtime_id;
    let card = Uuid::new_v4().to_string();
    let thread = Uuid::new_v4().to_string();
    db.collection::<Document>(guild_run::COLLECTION_NAME).insert_one(doc!{
        "_id":"run","workspace_id":WS,"item":PERMISSION,"runtime_id":runtime,"user_id":owner,
        "agent_id":"writer","remote_id":LEAD,"generation":1_i64,"turn_id":"turn","conversation_id":&thread,
        "phase":"waiting","reason":"authorization","card":&card
    }).await.unwrap();
    db.collection::<Document>(guild_share::COLLECTION_NAME).insert_one(doc!{
        "agent_id":"writer","workspace_id":WS,"runtime_id":runtime,"user_id":owner,"remote_id":LEAD,
        "desired":true,"status":"active","generation":1_i64,"observed_generation":1_i64,"member_id":MEMBER
    }).await.unwrap();
    let requests = db.collection::<Document>(assistant_acknowledgement::COLLECTION_NAME);
    requests.insert_one(doc!{
        "_id":&card,"decider":"user","status":"pending","user_id":owner,"requester_agent_id":"writer",
        "creation_turn_id":"turn","conversation_id":&thread,"continuation_receipt_id":"run",
        "service_name":"GitHub","summary":"private summary","created_at":bson::DateTime::from_millis(1000),
        "expires_at":bson::DateTime::from_chrono(Utc::now()+chrono::Duration::hours(1))
    }).await.unwrap();

    let subject = owner.clone();
    let identity = Arc::new(Mutex::new(Some(subject.clone())));
    let current = identity.clone();
    Mock::given(any()).respond_with(move |r:&wiremock::Request|{
        let ok = |body| ResponseTemplate::new(200).set_body_json(body);
        let path = r.url.path();
        let q = r.url.query_pairs().collect::<std::collections::HashMap<_,_>>();
        if path == "/v1/people/workspaces" {
            let place = |id, entered| json!({"id":id,"role":"member","state":"active","name":"Studio",
                "entered":entered,"owner":{"type":"person","id":subject},"needs_you":99});
            return ok(json!({"workspaces":[place(WS,true),place("wsp_00000000000000000000000002",false)],"can_create_for":[]}));
        }
        assert!(!r.headers.contains_key("acting-as"));
        if path == "/v1/me/inbox" {
            let notice = |id,state| json!({"id":"inb_00000000000000000000000001","workspace_id":WS,
                "ask_id":id,"reason":"ask","state":state,"created_at":Utc::now()});
            return if q.contains_key("cursor") {
                ok(json!({"items":[notice(WIDE,"unread"),notice(ASK,"read")]}))
            } else {
                ok(json!({"items":[notice(ASK,"read"),notice("ask_00000000000000000000000003","archived")],"next_cursor":"older"}))
            };
        }
        if path == "/v1/me" {
            let session = current.lock().unwrap().clone();
            return ok(json!({"subject":session.as_ref().unwrap_or(&subject),
                "person_present":session.is_some(),"memberships":[{
                "workspace_id":WS,"workspace_name":"Studio","role":"member","member_id":MEMBER}]}));
        }
        if path.ends_with(WS) {
            return ok(json!({"id":WS,"revision":1,"name":"Studio","owner":{"type":"person","id":subject},"state":"active",
                "key_prefix":"APP","escalation_contact":MEMBER,"spend_unit":"credit","limits":{},"created_at":Utc::now(),"updated_at":Utc::now()}));
        }
        if path.ends_with("/asks") {
            if !q.contains_key("to_id") {
                let mut other = ask();
                other["to"]["id"] = json!("mem_00000000000000000000000002");
                other["work_item_id"] = json!(ITEM);
                other["body"]["text"] = json!("Not mine");
                return ok(json!({"items":[other],"next_cursor":"all-asks"}));
            }
            assert_eq!(q["to_id"], MEMBER);
            assert_eq!(q["state"], "open");
            assert!(!q.contains_key("cursor"));
            let mut a = ask();
            if q.contains_key("to_coordinator") {
                a["id"] = json!(WIDE);
                a["created_at"] = json!("2026-01-01T00:00:00Z");
            } else {
                a["work_item_id"] = json!(ITEM);
                a["created_at"] = json!("2026-02-01T00:00:00Z");
                a["body"]["text"] = json!("Which season? ".repeat(20));
                a["escalated_from"] = json!({"type":"agent","id":LEAD});
                a["pass_note"] = json!("private pass note");
            }
            return ok(json!({"items":[a]}));
        }
        if path.ends_with("/team") {
            return ok(json!({"departments":[{"id":DEPARTMENT,"name":"Editorial","leader":LEAD,"revision":1,
                "person":false,"member_count":1,"max_concurrent_runs":1}],
                "agents":[{"id":LEAD,"name":"Ada","revision":1,"runtime_id":"rtm_00000000000000000000000001",
                "runtime_name":"local","external_id":"one","state":"active","enabled":true,"connected":true,
                "department_count":1,"department_ids":[DEPARTMENT],"capabilities":[],"active_runs":0,"max_concurrent_runs":1}],
                "as_of":"0000000000000000001","partial":false}));
        }
        if path.ends_with(PERMISSION) {
            let mut item = work(WS,PERMISSION);
            item["assignee"] = json!({"type":"agent","id":LEAD});
            item["waiting_for"] = json!({"type":"authorization","reason":"Waiting for you"});
            return ok(item);
        }
        if path.ends_with(ITEM) {
            let mut item = work(WS,ITEM);
            item["department_id"] = json!(DEPARTMENT);
            return ok(item);
        }
        ResponseTemplate::new(404)
    }).mount(&server).await;
    let read = |view: &str| {
        Box::pin(operations::read(
            &f.state,
            person,
            serde_json::from_value(json!({"view":view,"workspace":(view=="waits").then_some(WS)}))
                .unwrap(),
        ))
    };
    let directory = read("mine").await.unwrap();
    assert_eq!(directory["workspaces"][0]["needs_you"], 3);
    assert!(directory["workspaces"][1].get("needs_you").is_none());
    let page = read("waits").await.unwrap();
    assert_eq!(page["next_cursor"], "all-asks");
    let needs = &page["needs_you"];
    assert_eq!(needs["member"], MEMBER);
    assert_eq!(needs["partial"], false);
    let rows = needs["items"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows[0]["approval_review"],
        json!({"card":card,"conversation":thread})
    );
    assert_eq!(rows[0]["sentence"], "Permission to use GitHub");
    assert_eq!(rows[1]["ask_id"], WIDE);
    assert_eq!(rows[2]["key"], "APP-10");
    assert!(rows[2]["sentence"].as_str().unwrap().ends_with('…'));
    assert_eq!(rows[2]["department"], "Editorial");
    assert_eq!(rows[2]["passed_by"], "Ada");
    assert_eq!(rows[2]["passed_role"], "lead");
    assert!(!needs.to_string().contains("private"));
    assert!(!needs.to_string().contains("Not mine"));
    *identity.lock().unwrap() = None;
    let (answer, delivery) = Box::pin(prepare(&f.state, &f.chat, &json!({})))
        .await
        .unwrap();
    assert!(delivery.is_none());
    assert_eq!(answer["partial"], false);
    let listed = answer["waiting_for_you"].as_array().unwrap();
    assert_eq!(listed.len(), rows.len());
    for (chat, page) in listed.iter().zip(rows) {
        for field in [
            "sentence",
            "kind",
            "created_at",
            "item",
            "title",
            "department",
            "passed_by",
            "passed_role",
        ] {
            assert_eq!(chat[field], page[field], "{field}");
        }
    }
    assert!(
        listed[0]["review_url"]
            .as_str()
            .unwrap()
            .ends_with(&format!("workspace={WS}&item={PERMISSION}"))
    );
    for hidden in [
        card.as_str(),
        thread.as_str(),
        "private summary",
        "private pass note",
        "Private details",
    ] {
        assert!(!answer.to_string().contains(hidden));
    }
    *identity.lock().unwrap() = Some("another person".into());
    let withheld = read("waits").await.unwrap();
    assert_eq!(withheld["needs_you"], json!({"partial":true,"items":[]}));
    requests
        .update_one(doc! {"_id":card}, doc! {"$set":{"status":"allowed"}})
        .await
        .unwrap();
    assert_eq!(read("mine").await.unwrap()["workspaces"][0]["needs_you"], 2);
    security_readiness_service::stop_test_replica(db).await;
    db.drop().await.unwrap();
}
