use super::*;
use crate::{
    models::{assistant_agent, assistant_settings::AccessMode},
    services::{
        assistant_acknowledgement_service as acks,
        assistant_workspaces::{operations, tests::WS},
    },
};
use std::sync::{Arc, Mutex};
use wiremock::{Mock, ResponseTemplate, matchers::any};

const ME: &str = "mem_00000000000000000000000001";
const ITEM: &str = "wrk_00000000000000000000000001";
const AGENT: &str = "agt_00000000000000000000000001";
const REVIEW: &str = "agt_00000000000000000000000002";
const TOOL: &str = "nyxid__workspace_action";

struct Service {
    role: &'static str,
    archived: bool,
    revision: u32,
    status: &'static str,
    parent: bool,
    keyed: bool,
    linked: bool,
    writes: Vec<Value>,
}
impl Default for Service {
    fn default() -> Self {
        Self {
            role: "owner",
            archived: false,
            revision: 7,
            status: "failed",
            parent: false,
            keyed: false,
            linked: false,
            writes: vec![],
        }
    }
}

impl Service {
    fn answer(&mut self, req: &wiremock::Request, subject: &str) -> ResponseTemplate {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        if req.url.path() == "/readyz" {
            assert_eq!(req.method, "GET");
            assert!(req.headers.get("authorization").is_none());
            return ResponseTemplate::new(200).set_body_json(json!({"status":"ready"}));
        }
        let token = req.headers["authorization"].to_str().unwrap();
        let claims: Value = serde_json::from_slice(
            &URL_SAFE_NO_PAD
                .decode(token.split('.').nth(1).unwrap())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(claims["sub"], subject);
        let person = claims["sid"].is_string() && claims.get("delegated").is_none();
        if !person {
            assert_eq!(claims["purpose"], "workspace_facts");
            assert_eq!(req.method, "GET");
        }
        let ok = |json: Value| ResponseTemplate::new(200).set_body_json(json);
        if req.url.path() == "/v1/me" {
            return ok(
                json!({"subject":subject,"person_present":person,"memberships":[{
                "member_id":ME,"role":self.role,"workspace_id":WS,"workspace_name":"Studio"}]}),
            );
        }
        if req.url.path() == format!("/v1/runtimes/rtm_{:026}", 1) {
            return ok(
                json!({"id":format!("rtm_{:026}",1),"name":"NyxID personal agents","principal":subject,"owner_subject":subject,"visibility":"private","state":"active","delivery":{"type":"stream"}}),
            );
        }
        let suffix = req
            .url
            .path()
            .strip_prefix(&format!("/v1/workspaces/{WS}"))
            .unwrap();
        if req.method != "GET" {
            assert!(person);
            assert!(req.headers.contains_key("idempotency-key"));
            if req.method == "PATCH" {
                assert_eq!(suffix, "");
                assert_eq!(
                    req.headers["if-match"].to_str().unwrap(),
                    format!("\"{}\"", self.revision)
                );
                let body: Value = req.body_json().unwrap();
                self.archived = !self.archived;
                assert_eq!(
                    body,
                    json!({"state":if self.archived{"archived"}else{"active"}})
                );
                self.writes.push(body);
                self.revision += 1;
                return ResponseTemplate::new(200).set_body_string("truncated");
            }
            assert_eq!(req.method, "POST");
            if suffix == "/work-items" {
                self.writes.push(req.body_json().unwrap());
                return ResponseTemplate::new(201).set_body_json(
                    json!({"id":format!("wrk_{:026}",3),"workspace_id":WS,"key":"ST-3"}),
                );
            }
            assert_eq!(suffix, format!("/work-items/{ITEM}/start"));
            self.writes.push(json!("restart"));
            self.status = "queued";
            return ok(json!({"id":ITEM,"workspace_id":WS,"status":"queued"}));
        }
        if suffix == "/work-items" {
            return ok(json!({"items":[{"workspace_id":WS,"id":ITEM,"root_id":ITEM,"usage":{}}]}));
        }
        if suffix == "/agents" {
            return ok(
                json!({"items":[{"id":AGENT,"revision":1,"runtime_id":format!("rtm_{:026}",1),
                "external_id":"runner","name":"Writer","description":"Check issues","owner":{"type":"member","id":ME},
                "key_ids":if self.keyed {vec!["private-binding"]}else{vec![]},
                "access":"department","state":"active","enabled":true,"skills":[],"capabilities":[],
                "max_concurrent_runs":1,"active_runs":0,"created_at":Utc::now(),"updated_at":Utc::now()}]}),
            );
        }
        if let Some(id) = suffix.strip_prefix("/work-items/") {
            let parent = format!("wrk_{:026}", 2);
            let root = id == parent;
            let mut item = json!({"id":if root{parent.as_str()}else{ITEM},"key":if root{"ST-2"}else{"ST-1"},"workspace_id":WS,"revision":self.revision,
            "due_at":"2023-01-01T00:00:00Z","title":"Example","goal":"完整".repeat(1001),"acceptance_criteria":["Keep the notes"],"status":if root{"completed"}else{self.status},
            "holds":[],"priority":"normal","labels":[],"root_id":if self.parent{parent.as_str()}else{ITEM},"depth":0,"blocked_by":[],
            "assignee":{"type":"agent","id":AGENT},"originator":ME,"created_by":{"type":"member","id":ME},
            "review":{"type":"reviewer","reviewer":{"type":"agent","id":REVIEW}},"resources":[],"limits":{"max_revisions":2},"attempts":1,
            "expected_values":[{"name":"count","type":"number","required":true}],
            "input":{"private":"never duplicate"},"revisions_requested":0,"returns":0,"handoffs":0,"usage":{},"created_at":Utc::now(),"updated_at":Utc::now()});
            if self.linked && !root {
                item["extensions"] =
                    json!({"nyxid.ai/started_from":parent, "example.com/ignored":"unused"});
            }
            if self.parent && !root {
                item["parent_id"] = json!(parent);
            }
            return ok(item);
        }
        assert_eq!(suffix, "");
        ok(
            json!({"id":WS,"name":"Studio","owner":{"type":"person","id":subject},
            "state":if self.archived{"archived"}else{"active"},"key_prefix":"ST","revision":self.revision,"escalation_contact":ME,
            "spend_unit":"credit","created_at":Utc::now(),"updated_at":Utc::now(),"limits":{}}),
        )
    }
}
async fn mock(
    f: &mut crate::services::assistant_authority_tests::Fixture,
    mode: AccessMode,
) -> (wiremock::MockServer, Arc<Mutex<Service>>) {
    let server = tests::directory_fixture(f).await;
    let remote = Arc::new(Mutex::new(Service::default()));
    let service = remote.clone();
    let owner = f.owner.clone();
    Mock::given(any())
        .respond_with(move |r: &wiremock::Request| service.lock().unwrap().answer(r, &owner))
        .mount(&server)
        .await;
    f.state
        .db
        .collection::<Document>(assistant_agent::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&f.chat.agent_id},
            doc! {"$set":{"access_mode_override":bson::to_bson(&mode).unwrap()}},
        )
        .await
        .unwrap();
    (server, remote)
}

#[tokio::test]
async fn workspace_archive_and_restore_require_the_same_owner_revision_and_one_click() {
    for mode in [
        AccessMode::Nyxmode,
        AccessMode::AskEveryTime,
        AccessMode::Autopilot,
    ] {
        let (mut f, person) = tests::fixture().await;
        let (_server, remote) = mock(&mut f, mode).await;
        for op in ["archive", "restore"] {
            let args = json!({"workspace_id":WS,"operation":op});
            remote.lock().unwrap().role = "admin";
            assert_eq!(
                Box::pin(propose(&f.state, &f.chat, "workspace_action", &args)).await,
                Err(Error::Refused)
            );
            remote.lock().unwrap().role = "owner";
            let (prepared, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
                &f.state, &f.chat, TOOL, &args,
            ))
            .await;
            assert!(!error);
            let card = mode == AccessMode::AskEveryTime
                || (op == "archive" && mode == AccessMode::Nyxmode);
            let id = prepared[if card {
                "acknowledgement_id"
            } else {
                "button_id"
            }]
            .as_str()
            .unwrap();
            if card {
                assert!(
                    Box::pin(acks::decide(&f.state.db, &f.owner, &f.row.id, id, true))
                        .await
                        .is_err()
                );
            } else {
                let list = Box::pin(human(&f.state, person, "", Request::List(f.row.id.clone())))
                    .await
                    .unwrap();
                assert_eq!(list["action_button"], id);
            }
            let query =
                serde_json::from_value(json!({"view":"workspace_action","proposal":id})).unwrap();
            let review = Box::pin(operations::read(&f.state, person, query))
                .await
                .unwrap();
            assert_eq!(review["operation"], op);
            let apply = || {
                let action = json!({"kind":"workspace_action", "proposal":id, "expected":op});
                let change =
                    serde_json::from_value(json!({"key":Uuid::new_v4(), "action":action})).unwrap();
                Box::pin(operations::change(&f.state, person, change))
            };
            remote.lock().unwrap().role = "admin";
            assert_eq!(apply().await, Err(Error::Refused));
            remote.lock().unwrap().role = "owner";
            remote.lock().unwrap().revision += 1;
            assert_eq!(apply().await, Err(Error::Changed));
            remote.lock().unwrap().revision -= 1;
            assert_eq!(apply().await.unwrap()["ok"], true);
            assert!(apply().await.is_err());
        }
        assert_eq!(remote.lock().unwrap().writes.len(), 2);
        f.state.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn repeat_restarts_failed_work_but_copies_finished_or_orphaned_work_from_the_source() {
    let (mut f, person) = tests::fixture().await;
    let (_server, remote) = mock(&mut f, AccessMode::Nyxmode).await;
    for (status, parent) in [
        ("failed", false),
        ("failed", true),
        ("canceled", false),
        ("completed", false),
        ("rejected", false),
    ] {
        {
            let mut service = remote.lock().unwrap();
            service.status = status;
            service.parent = parent;
        }
        let args = json!({"workspace_id":WS,"operation":"repeat","item":"ST-1"});
        let result = Box::pin(propose(&f.state, &f.chat, "workspace_action", &args))
            .await
            .unwrap();
        let id = result["button_id"].as_str().unwrap();
        let query =
            serde_json::from_value(json!({"view":"workspace_action","proposal":id})).unwrap();
        let review = Box::pin(operations::read(&f.state, person, query))
            .await
            .unwrap();
        let restart = status == "failed" && !parent;
        assert_eq!(
            review["operation"],
            if restart { "restart" } else { "copy" }
        );
        let apply = |who: Option<&str>| {
            let action = json!({"kind":"workspace_action", "proposal":id, "assignee":who,
                "expected":review["operation"]});
            let change =
                serde_json::from_value(json!({"key":Uuid::new_v4(), "action":action})).unwrap();
            Box::pin(operations::change(&f.state, person, change))
        };
        remote.lock().unwrap().revision += 1;
        assert_eq!(
            apply((!restart).then_some(AGENT)).await,
            Err(Error::Changed)
        );
        remote.lock().unwrap().revision -= 1;
        if !restart {
            assert!(apply(None).await.is_err());
            assert!(apply(Some(REVIEW)).await.is_err());
        }
        apply((!restart).then_some(AGENT)).await.unwrap();
        assert!(apply((!restart).then_some(AGENT)).await.is_err());
        let service = remote.lock().unwrap();
        let body = service.writes.last().unwrap();
        if restart {
            assert_eq!(body, "restart");
            continue;
        }
        assert_eq!(body["goal"], "完整".repeat(1001));
        assert_eq!(body["title"], "Example");
        assert_eq!(body["extensions"]["nyxid.ai/started_from"], ITEM);
        assert!(body.get("due_at").is_none());
        assert_eq!(body["acceptance_criteria"], json!(["Keep the notes"]));
        assert_eq!(body["expected_values"][0]["name"], "count");
        assert_eq!(body["review"]["reviewer"]["id"], REVIEW);
        assert_eq!(body["limits"]["max_revisions"], 2);
        assert!(body.get("input").is_none() && body.get("parent_id").is_none());
    }
    assert_eq!(remote.lock().unwrap().writes.len(), 5);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn computer_edit_returns_quoted_lines_and_preserves_unspecified_settings() {
    let (mut f, _) = tests::fixture().await;
    let (_server, remote) = mock(&mut f, AccessMode::Nyxmode).await;
    Arc::get_mut(f.state.guild.as_mut().unwrap())
        .unwrap()
        .runner_client_id = Some("test-runner".into());
    let name = "Writer \"二\"";
    let args = json!({"workspace_id":WS,"agent_id":AGENT,"name":name});
    let result = Box::pin(propose(&f.state, &f.chat, "workspace_computer", &args))
        .await
        .unwrap();
    let lines = result["lines"].as_str().unwrap();
    let parsed: Value = toml::from_str(lines).unwrap();
    assert_eq!(
        parsed,
        json!({"name":name,"description":"Check issues","offered_by":"department"})
    );
    assert!(result["instructions"].as_str().unwrap().contains("restart"));
    for text in ["Writer\n[[agents]]", "Writer\u{202e}"] {
        let bad = json!({"workspace_id":WS, "agent_id":AGENT, "name":text});
        assert_eq!(
            Box::pin(propose(&f.state, &f.chat, "workspace_computer", &bad)).await,
            Err(Error::Invalid)
        );
    }
    remote.lock().unwrap().keyed = true;
    assert_eq!(
        Box::pin(propose(&f.state, &f.chat, "workspace_computer", &args)).await,
        Err(Error::Refused)
    );
    assert!(remote.lock().unwrap().writes.is_empty());
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn page_copy_checks_revision_recipient_and_new_date_and_resolves_the_source() {
    let (mut f, person) = tests::fixture().await;
    let (_server, remote) = mock(&mut f, AccessMode::Nyxmode).await;
    let copy = |revision: u32, date: &str| {
        let action = json!({"kind":"copy", "item":ITEM, "revision":revision, "assignee":AGENT, "due_at":date});
        let change =
            serde_json::from_value(json!({"workspace":WS, "key":Uuid::new_v4(), "action":action}))
                .unwrap();
        Box::pin(operations::change(&f.state, person, change))
    };
    let future =
        (Utc::now() + chrono::Duration::days(1)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    remote.lock().unwrap().role = "viewer";
    assert_eq!(copy(7, &future).await, Err(Error::Refused));
    remote.lock().unwrap().role = "member";
    assert_eq!(copy(6, &future).await, Err(Error::Changed));
    assert_eq!(copy(7, "2023-01-01T00:00:00Z").await, Err(Error::Invalid));
    remote.lock().unwrap().status = "working";
    assert_eq!(copy(7, &future).await, Err(Error::Changed));
    remote.lock().unwrap().status = "canceled";
    assert_eq!(
        copy(7, &future).await.unwrap()["id"],
        format!("wrk_{:026}", 3)
    );
    {
        let mut service = remote.lock().unwrap();
        assert_eq!(service.writes.len(), 1);
        assert_eq!(service.writes[0]["due_at"], future);
        assert_eq!(service.writes[0]["assignee"]["id"], AGENT);
        service.linked = true;
    }
    let query = serde_json::from_value(json!({"workspace":WS,"view":"item","item":ITEM})).unwrap();
    let view = Box::pin(operations::read(&f.state, person, query))
        .await
        .unwrap();
    assert_eq!(view["started_from"]["key"], "ST-2");
    assert!(view.get("can_mention_agents").is_none());
    assert!(view.get("extensions").is_none());
    f.state.db.drop().await.unwrap();
}
