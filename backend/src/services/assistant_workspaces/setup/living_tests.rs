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
const RUN: &str = "run_00000000000000000000000001";
const AGENT: &str = "agt_00000000000000000000000001";
const REVIEW: &str = "agt_00000000000000000000000002";
const TOOL: &str = "nyxid__workspace_action";

struct Service {
    version: Option<&'static str>,
    role: &'static str,
    archived: bool,
    revision: u32,
    status: &'static str,
    parent: bool,
    keyed: bool,
    removed: bool,
    linked: bool,
    expected_values: Value,
    writes: Vec<Value>,
}
impl Default for Service {
    fn default() -> Self {
        Self {
            version: Some("1.0.0"),
            role: "owner",
            archived: false,
            revision: 7,
            status: "failed",
            parent: false,
            keyed: false,
            removed: false,
            linked: false,
            expected_values: json!([{"name":"count","type":"number","required":true}]),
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
            return ResponseTemplate::new(200)
                .set_body_json(json!({"status":"ready","version":self.version}));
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
            if req.method == "DELETE" {
                assert_eq!(suffix, format!("/runtimes/rtm_{:026}/agents/runner", 1));
                assert_eq!(req.url.query(), Some("as_person=true"));
                self.writes.push(json!("removed"));
                self.removed = true;
                return ResponseTemplate::new(204);
            }
            assert!(req.headers.contains_key("idempotency-key"));
            if suffix == format!("/agents/{AGENT}/restore") {
                assert_eq!(req.headers["if-match"], "\"2\"");
                assert!(self.removed);
                self.removed = false;
                self.writes.push(json!("restored"));
                return ok(json!({"id":AGENT}));
            }
            if req.method == "PATCH" && suffix == format!("/work-items/{ITEM}") {
                assert_eq!(req.headers["if-match"], r#""7""#);
                let body: Value = req.body_json().unwrap();
                self.writes.push(body.clone());
                return ok(json!({"id":ITEM,"goal":body["goal"],"revision":8,
                    "updated_at":"2026-12-27T16:00:00Z","run_id":(self.status == "working").then_some(RUN)}));
            }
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
            assert_eq!(
                req.headers["if-match"].to_str().unwrap(),
                format!("\"{}\"", self.revision)
            );
            self.writes.push(json!("restart"));
            self.status = "queued";
            return ok(json!({"id":ITEM,"workspace_id":WS,"status":"queued"}));
        }
        if suffix == "/work-items" {
            return ok(json!({"items":[{"workspace_id":WS,"id":ITEM,"root_id":ITEM,"usage":{}}]}));
        }
        if suffix == "/agents" || suffix == format!("/agents/{AGENT}") {
            let row = json!({"id":AGENT,"revision":if self.removed {2}else{1},"runtime_id":format!("rtm_{:026}",1),
                "external_id":"runner","name":"Writer","description":"Check issues","owner":{"type":"member","id":ME},
                "key_ids":if self.keyed {vec!["private-binding"]}else{vec![]},
                "access":"department","state":if self.removed {"archived"}else{"active"},"enabled":true,"skills":[],"capabilities":[],
                "removed": self.removed.then(||json!({"at":Utc::now(),"by":ME,"on_restore":"active"})),
                "max_concurrent_runs":1,"active_runs":0,"created_at":Utc::now(),"updated_at":Utc::now()});
            return ok(if suffix == "/agents" {
                json!({"items":[row]})
            } else {
                row
            });
        }
        if suffix == format!("/runs/{RUN}") {
            return ok(json!({"id":RUN,"work_item_id":ITEM,"state":"active",
                "holder":{"type":"agent","id":AGENT},"accepts_guidance":false}));
        }
        if let Some(id) = suffix.strip_prefix("/work-items/") {
            let parent = format!("wrk_{:026}", 2);
            let root = id == parent;
            let mut item = json!({"id":if root{parent.as_str()}else{ITEM},"key":if root{"ST-2"}else{"ST-1"},"workspace_id":WS,"revision":self.revision,
            "due_at":"2023-01-01T00:00:00Z","title":"Example","goal":"完整".repeat(1001),"acceptance_criteria":["Keep the notes"],"status":if root{"completed"}else{self.status},
            "holds":[],"priority":"normal","labels":[],"root_id":if self.parent{parent.as_str()}else{ITEM},"depth":0,"blocked_by":[],
            "assignee":{"type":"agent","id":AGENT},"originator":ME,"created_by":{"type":"member","id":ME},
            "review":{"type":"reviewer","reviewer":{"type":"agent","id":REVIEW}},"resources":[],"limits":{"max_revisions":2},"attempts":1,
            "expected_values":self.expected_values,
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
async fn only_copy_reports_an_unavailable_inherited_reviewer() {
    for (status, field) in [(400, "/review"), (422, "/review/reviewer/id")] {
        let (mut f, person) = tests::fixture().await;
        let (server, _) = mock(&mut f, AccessMode::Nyxmode).await;
        Mock::given(wiremock::matchers::method("POST"))
            .and(wiremock::matchers::path(format!(
                "/v1/workspaces/{WS}/work-items"
            )))
            .respond_with(ResponseTemplate::new(status).set_body_json(json!({
                "code":"invalid_request","errors":[{"field":field,"message":"private"}]
            })))
            .with_priority(1)
            .mount(&server)
            .await;
        let send = |action: Value| {
            let change = serde_json::from_value(json!({
                "workspace":WS, "key":Uuid::new_v4(), "action":action
            }))
            .unwrap();
            Box::pin(operations::change(&f.state, person, change))
        };
        let copy = send(json!({"kind":"copy","item":ITEM,"revision":7,"assignee":AGENT})).await;
        let create = send(json!({"kind":"create","title":"Write","goal":"Draft"})).await;
        assert_eq!(
            (copy, create),
            (
                Err(Error::Reason(
                    reqwest::StatusCode::BAD_REQUEST,
                    "copy_reviewer_unavailable"
                )),
                Err(Error::Invalid)
            )
        );
        f.state.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn page_copy_sends_commit_and_url_expected_values_unchanged() {
    let (mut f, person) = tests::fixture().await;
    let (_server, remote) = mock(&mut f, AccessMode::Nyxmode).await;
    let expected = json!([
        {"name":"revision","type":"commit","required":true,"description":"Full commit ID"},
        {"name":"change","type":"url","required":false,"description":"Link to the change"}
    ]);
    {
        let mut service = remote.lock().unwrap();
        service.status = "completed";
        service.expected_values = expected.clone();
    }
    let change = serde_json::from_value(json!({"workspace":WS,"key":Uuid::new_v4(),
        "action":{"kind":"copy","item":ITEM,"revision":7,"assignee":AGENT}}))
    .unwrap();
    Box::pin(operations::change(&f.state, person, change))
        .await
        .unwrap();
    assert_eq!(
        remote.lock().unwrap().writes[0]["expected_values"],
        expected
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn page_copy_preserves_the_reviewed_goal_and_checks_create_limits() {
    let (mut f, person) = tests::fixture().await;
    let (_server, remote) = mock(&mut f, AccessMode::Nyxmode).await;
    remote.lock().unwrap().status = "completed";
    let copy = |revision: u32, goal: &str| {
        let action =
            json!({"kind":"copy","item":ITEM,"revision":revision,"assignee":AGENT,"goal":goal});
        let change =
            serde_json::from_value(json!({"workspace":WS,"key":Uuid::new_v4(),"action":action}))
                .unwrap();
        Box::pin(operations::change(&f.state, person, change))
    };
    let goal = "About ST-1\n  Keep  this\n\n原文  \n";
    assert_eq!(copy(6, goal).await, Err(Error::Changed));
    assert_eq!(copy(7, " \n ").await, Err(Error::Invalid));
    assert_eq!(copy(7, &"文".repeat(20001)).await, Err(Error::Invalid));
    copy(7, goal).await.unwrap();
    copy(7, &"文".repeat(20000)).await.unwrap();
    {
        let service = remote.lock().unwrap();
        assert_eq!(service.writes.len(), 2);
        assert_eq!(service.writes[0]["goal"], goal);
        assert_eq!(
            service.writes[0]["extensions"]["nyxid.ai/started_from"],
            ITEM
        );
        assert_eq!(service.writes[1]["goal"], "文".repeat(20000));
    }
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn page_copy_checks_revision_recipient_and_new_date_and_resolves_the_source() {
    let (mut f, person) = tests::fixture().await;
    let (_server, remote) = mock(&mut f, AccessMode::Nyxmode).await;
    remote.lock().unwrap().version = None;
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
        assert_eq!(service.writes[0]["goal"], "完整".repeat(1001));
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

#[tokio::test]
async fn an_owner_removes_as_a_person_and_only_admins_restore_the_reviewed_agent() {
    for mode in [
        AccessMode::Nyxmode,
        AccessMode::AskEveryTime,
        AccessMode::Autopilot,
    ] {
        let (mut f, person) = tests::fixture().await;
        let (_server, remote) = mock(&mut f, mode).await;
        remote.lock().unwrap().role = "member";
        for op in ["remove_agent", "restore_agent"] {
            let args = json!({"operation":op,"workspace_id":WS,"agent_id":AGENT});
            if op == "restore_agent" {
                assert_eq!(
                    Box::pin(propose(&f.state, &f.chat, "workspace_action", &args)).await,
                    Err(Error::Refused)
                );
                remote.lock().unwrap().role = "admin";
            }
            let prepared = Box::pin(propose(&f.state, &f.chat, "workspace_action", &args))
                .await
                .unwrap();
            let card = mode == AccessMode::AskEveryTime
                || (mode == AccessMode::Nyxmode && op == "remove_agent");
            let id = prepared[if card {
                "acknowledgement_id"
            } else {
                "button_id"
            }]
            .as_str()
            .unwrap();
            if card {
                use crate::models::assistant_acknowledgement as cards;
                let ack = f
                    .state
                    .db
                    .collection::<cards::AssistantAcknowledgement>(cards::COLLECTION_NAME)
                    .find_one(doc! {"_id":id})
                    .await
                    .unwrap()
                    .unwrap();
                let confirmation = ack.confirmation.unwrap();
                assert_eq!(
                    confirmation.risk,
                    if op == "remove_agent" {
                        "destructive"
                    } else {
                        "change"
                    }
                );
                let display = confirmation.presentation.unwrap();
                assert_eq!(display.lines[0].name, "Writer");
                assert_eq!(display.lines[0].detail, "Studio");
                assert_eq!(
                    ack.summary,
                    crate::services::assistant_card_text::summary(&display)
                );
                assert!(!ack.summary.contains(AGENT));
            }
            let read =
                serde_json::from_value(json!({"view":"workspace_action","proposal":id})).unwrap();
            let preview = Box::pin(operations::read(&f.state, person, read))
                .await
                .unwrap();
            assert_eq!(preview["operation"], op);
            assert_eq!(preview["agent"]["name"], "Writer");
            assert!(!preview.to_string().contains("runner"));
            let submit = |expected: &str| {
                let change = serde_json::from_value(json!({"key":Uuid::new_v4(),"action":{"kind":"workspace_action","proposal":id,"expected":expected}})).unwrap();
                Box::pin(operations::change(&f.state, person, change))
            };
            assert_eq!(submit("archive").await, Err(Error::Invalid));
            assert_eq!(submit(op).await.unwrap()["ok"], true);
            assert!(submit(op).await.is_err());
        }
        assert_eq!(
            remote.lock().unwrap().writes,
            vec![json!("removed"), json!("restored")]
        );
        f.state.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn agent_changes_check_flags_membership_and_revision_before_any_write() {
    let (mut f, person) = tests::fixture().await;
    let (_server, remote) = mock(&mut f, AccessMode::Autopilot).await;
    let change = |op: &str, revision: u64| {
        let action = json!({"kind":op,"agent":AGENT,"revision":revision});
        let request =
            serde_json::from_value(json!({"workspace":WS,"key":Uuid::new_v4(),"action":action}))
                .unwrap();
        Box::pin(operations::change(&f.state, person, request))
    };
    tests::flag(&f, flags::ASSISTANT_GUILD_FLAG_KEY, false).await;
    assert_eq!(change("remove_agent", 1).await, Err(Error::Refused));
    tests::flag(&f, flags::ASSISTANT_GUILD_FLAG_KEY, true).await;
    remote.lock().unwrap().version = Some("1.0.0-draft.10");
    assert_eq!(change("remove_agent", 1).await, Err(Error::Refused));
    remote.lock().unwrap().version = Some("1.0.0");
    assert_eq!(change("remove_agent", 1).await, Err(Error::Refused));
    f.state
        .workspaces
        .as_ref()
        .unwrap()
        .contract
        .lock()
        .await
        .as_mut()
        .unwrap()
        .0 -= std::time::Duration::from_secs(61);
    remote.lock().unwrap().role = "viewer";
    assert_eq!(change("remove_agent", 1).await, Err(Error::Refused));
    remote.lock().unwrap().role = "owner";
    assert_eq!(change("remove_agent", 2).await, Err(Error::Changed));
    change("remove_agent", 1).await.unwrap();
    assert_eq!(change("restore_agent", 1).await, Err(Error::Changed));
    change("restore_agent", 2).await.unwrap();
    assert_eq!(
        remote.lock().unwrap().writes,
        vec![json!("removed"), json!("restored")]
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn a_stale_repeat_returns_current_work_without_creating_an_action() {
    let (mut f, _) = tests::fixture().await;
    let (_server, remote) = mock(&mut f, AccessMode::Autopilot).await;
    let args = json!({"workspace_id":WS,"operation":"repeat","item":"ST-1","revision":6});
    let (answer, failed) = Box::pin(tool(&f.state, &f.chat, "workspace_action", &args))
        .await
        .unwrap();
    assert!(failed);
    assert_eq!(answer["error"], "revision_mismatch");
    assert_eq!(
        answer["current"],
        json!({"id":ITEM,"status":"failed","revision":7,"closed":true})
    );
    assert!(answer.get("button_id").is_none());
    assert!(remote.lock().unwrap().writes.is_empty());
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn edit_work_seals_exact_text_until_one_signed_click_in_each_mode() {
    for mode in [
        AccessMode::Nyxmode,
        AccessMode::Autopilot,
        AccessMode::AskEveryTime,
    ] {
        let (mut f, person) = tests::fixture().await;
        let (_server, remote) = mock(&mut f, mode).await;
        remote.lock().unwrap().status = "queued";
        let fields = json!({"title":"A new title","goal":"界".repeat(20000),"acceptance_criteria":["First\nsecond","Third"]});
        let mut args = json!({"workspace_id":WS,"operation":"edit_work","item":"ST-1","revision":7,"restart":true});
        args.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let (prepared, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
            &f.state, &f.chat, TOOL, &args,
        ))
        .await;
        assert!(!error, "{prepared}");
        let card = mode == AccessMode::AskEveryTime;
        assert!(
            prepared[if card {
                "button_id"
            } else {
                "acknowledgement_id"
            }]
            .is_null()
        );
        let id = prepared[if card {
            "acknowledgement_id"
        } else {
            "button_id"
        }]
        .as_str()
        .unwrap();
        let query =
            serde_json::from_value(json!({"view":"workspace_action","proposal":id})).unwrap();
        let review = Box::pin(operations::read(&f.state, person, query))
            .await
            .unwrap();
        assert_eq!(review["operation"], "edit_work");
        assert_eq!(review["button"], !card);
        assert_eq!(review["edit"]["item"], ITEM);
        assert_eq!(review["edit"]["revision"], 7);
        assert_eq!(review["edit"]["restart"], true);
        for key in ["title", "goal", "acceptance_criteria"] {
            assert_eq!(review["edit"][key], fields[key]);
        }
        let apply = |op: &str| {
            let request=serde_json::from_value(json!({"key":Uuid::new_v4(),"action":{"kind":"workspace_action","proposal":id,"expected":op}})).unwrap();
            Box::pin(operations::change(&f.state, person, request))
        };
        assert!(apply("archive").await.is_err());
        remote.lock().unwrap().revision = 8;
        assert_eq!(apply("edit_work").await, Err(Error::Changed));
        remote.lock().unwrap().revision = 7;
        assert!(remote.lock().unwrap().writes.is_empty());
        assert_eq!(
            apply("edit_work").await.unwrap(),
            json!({"ok":true,"agent":"none"})
        );
        assert!(apply("edit_work").await.is_err());
        assert_eq!(remote.lock().unwrap().writes, vec![fields]);
        f.state.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn edit_work_in_chat_reports_when_the_agent_cannot_hear() {
    let (mut f, person) = tests::fixture().await;
    let (_server, remote) = mock(&mut f, AccessMode::Autopilot).await;
    remote.lock().unwrap().status = "working";
    let args = json!({"workspace_id":WS,"operation":"edit_work","item":"ST-1","revision":7,"goal":"New goal"});
    let (prepared, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
        &f.state, &f.chat, TOOL, &args,
    ))
    .await;
    assert!(!error, "{prepared}");
    let request = serde_json::from_value(json!({"key":Uuid::new_v4(),"action":{
        "kind":"workspace_action","proposal":prepared["button_id"],"expected":"edit_work"
    }}))
    .unwrap();
    let result = Box::pin(operations::change(&f.state, person, request))
        .await
        .unwrap();
    assert_eq!(
        result,
        json!({"ok":true,"agent":"not_told","reason":"cannot_hear"})
    );
    assert_eq!(
        remote.lock().unwrap().writes,
        vec![json!({"goal":"New goal"})]
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn edit_work_proposal_requires_current_open_work_and_explicit_revision() {
    let (mut f, _) = tests::fixture().await;
    let (_server, remote) = mock(&mut f, AccessMode::Nyxmode).await;
    let mut args = json!({"workspace_id":WS,"operation":"edit_work","item":"ST-1","goal":"New goal","revision":7});
    let prepare =
        async |args: Value| Box::pin(propose(&f.state, &f.chat, "workspace_action", &args)).await;
    assert_eq!(prepare(args.clone()).await, Err(Error::Changed));
    remote.lock().unwrap().status = "working";
    args["revision"] = json!(6);
    let stale = prepare(args.clone()).await.unwrap();
    assert_eq!(stale["error"], "revision_mismatch");
    assert_eq!(stale["current"]["revision"], 7);
    args.as_object_mut().unwrap().remove("revision");
    assert_eq!(prepare(args.clone()).await, Err(Error::Invalid));
    args["operation"] = json!("repeat");
    assert_eq!(prepare(args).await, Err(Error::Invalid));
    assert!(remote.lock().unwrap().writes.is_empty());
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn edit_work_proposal_refuses_text_a_person_cannot_see_or_must_not_share() {
    let (mut f, _) = tests::fixture().await;
    let (_server, remote) = mock(&mut f, AccessMode::Nyxmode).await;
    remote.lock().unwrap().status = "queued";
    let secret = format!("Use nyxid_ag_{}", "0123456789abcdef".repeat(4));
    for bad in [
        "Pay \u{202e}0001\u{202c} to the vendor",
        "Send it\u{e0061}\u{e0062}",
        "Send\u{8} it",
        &secret,
    ] {
        for (path, fields) in [
            ("title", json!({"title":bad})),
            ("goal", json!({"goal":bad})),
            (
                "acceptance_criteria[1]",
                json!({"acceptance_criteria":["Fine",bad]}),
            ),
        ] {
            let mut args =
                json!({"workspace_id":WS,"operation":"edit_work","item":"ST-1","revision":7});
            args.as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            let result = Box::pin(propose(&f.state, &f.chat, "workspace_action", &args)).await;
            // A line break or a control character in a title is no valid name.
            assert!(
                matches!(&result, Err(Error::Plan { path: p, .. }) if p == path)
                    || (path == "title" && result == Err(Error::Invalid)),
                "{path}: {result:?}"
            );
        }
    }
    assert!(remote.lock().unwrap().writes.is_empty());
    f.state.db.drop().await.unwrap();
}
