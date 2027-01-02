use super::*;
use crate::services::assistant_workspaces;
use std::sync::Mutex;
use wiremock::{Mock, MockServer, Request, ResponseTemplate, matchers::any};

#[derive(Default)]
pub(super) struct Directory {
    pub(super) organization: Option<String>,
    specialist: bool,
    sent: Vec<Value>,
    held_by_limit: bool,
    unknown_priority: bool,
    offline: bool,
    admin: bool,
    wrong_subject: bool,
    cut: bool,
    archived: bool,
    many: bool,
    crowded: bool,
    decision: bool,
    left: bool,
    leave_on_read: bool,
    failed: bool,
    working_error: Option<u16>,
    open_items: Option<Vec<Value>>,
    question_body: Option<Value>,
    repeat_cursor: bool,
    closed_root: bool,
    missing_team: bool,
    departments: Vec<Value>,
    large_roster: bool,
    paged: bool,
    asks_failed: bool,
    calls: usize,
    hold: Option<(
        tokio::sync::oneshot::Sender<()>,
        std::sync::mpsc::Receiver<()>,
    )>,
}

impl Directory {
    fn answer(&mut self, r: &Request, owner: &str) -> ResponseTemplate {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        self.calls += 1;
        let coordinator = if self.specialist { id("agt") } else { other() };
        let question = || {
            json!({"id":id("ask"),"revision":1,"state":"open","work_item_id":id("wrk"),
            "from":{"type":"system"},"to":{"type":"member","id":id("mem")},
            "body":{"kind":"question","text":"Which option?","choices":[]},"created_at":Utc::now()})
        };
        if self.specialist && r.url.path() == "/readyz" {
            return ResponseTemplate::new(200).insert_header("x-guild-version", "1.0.0-draft.10");
        }
        if self.specialist
            && r.url.path() == format!("/v1/workspaces/{}/asks/{}/answer", id("wsp"), id("ask"))
        {
            assert_eq!(r.method, "POST");
            assert!(!r.headers.contains_key("acting-as"));
            let mut reply = question();
            let body = r.body_json::<Value>().unwrap();
            reply["state"] = json!("answered");
            reply["answered_by"] = reply["to"].clone();
            reply["answer"] = body["answer"].clone();
            self.sent.push(body);
            return ResponseTemplate::new(200).set_body_json(reply);
        }
        if r.url.path() == "/v1/people/workspaces" {
            assert_eq!(r.method, "POST");
            assert_eq!(r.body_json::<Value>().unwrap()["subject"], owner);
            let mut places = vec![
                json!({"id":id("wsp"),"name":"Test","role":if self.admin {"admin"}else{"member"},"entered":true,
                "state":if self.archived{"archived"}else{"active"},"owner":{"type":"person","id":owner}}),
            ];
            if self.many {
                places.extend((2..=27).map(|i|json!({"id":format!("wsp_{i:026}"),"name":format!("Place {i}"),"role":"viewer","state":"active","entered":true,"owner":{"type":"person","id":owner}})));
            }
            return ResponseTemplate::new(200)
                .set_body_json(json!({"can_create_for":[],"workspaces":places}));
        }
        assert_eq!(r.method, "GET");
        assert!(!r.headers.contains_key("acting-as"));
        let token = r.headers["authorization"]
            .to_str()
            .unwrap()
            .strip_prefix("Bearer ")
            .unwrap();
        let claims: Value = serde_json::from_slice(
            &URL_SAFE_NO_PAD
                .decode(token.split('.').nth(1).unwrap())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(claims["sub"], owner);
        assert_eq!(claims["delegated"], true);
        assert_eq!(claims["purpose"], "workspace_facts");
        assert_eq!(
            claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap(),
            20
        );
        assert!(claims.get("sid").is_none() && claims.get("name").is_none());
        let ok = |v: Value| ResponseTemplate::new(200).set_body_json(v);
        let ws = id("wsp");
        let now = Utc::now();
        let path = r.url.path();
        if path == "/v1/me" {
            let mut places: Vec<_> = if self.left {
                vec![]
            } else {
                vec![
                    json!({"workspace_id":ws,"workspace_name":"Test","member_id":id("mem"),"role":if self.admin {"admin"}else{"member"}}),
                ]
            };
            if self.many {
                places.extend((2..=27).map(|i|json!({"workspace_id":format!("wsp_{i:026}"),"workspace_name":format!("Place {i}"),"member_id":id("mem"),"role":"viewer"})));
            }
            return ok(
                json!({"subject":if self.wrong_subject{"other"}else{owner},"person_present":false,"memberships":places,"partial":self.cut}),
            );
        }
        assert!(
            !r.url
                .query_pairs()
                .any(|(k, _)| k == "involves_id" || k == "originator_subject")
        );
        let suffix = path.strip_prefix(&format!("/v1/workspaces/{ws}")).unwrap();
        let mut job = work();
        if self.unknown_priority {
            job["priority"] = json!("future_kind");
        }
        if self.held_by_limit {
            job["holds"] = json!(["limit"]);
        }
        job["assignee"] = json!({"type":"agent","id":other()});
        let (workspace_owner, agent_owner) = match &self.organization {
            Some(org) => (
                json!({"type":"organization","id":org}),
                json!({"type":"workspace"}),
            ),
            None => (
                json!({"type":"person","id":owner}),
                json!({"type":"member","id":id("mem")}),
            ),
        };
        let mut agent = json!({"id":other(),"name":"Kai","revision":1,"runtime_id":id("rtm"),"runtime_name":"local","external_id":"private",
            "state":"active","description":"Research","access":"workspace","enabled":true,"connected":true,"owner":agent_owner,
            "department_count":0,"department_ids":[],"capabilities":[],"skills":[],"active_runs":1,"max_concurrent_runs":2,
            "created_at":now,"updated_at":now,"may_start":{"allowed":true,"obstacles":[]}});
        let params = r
            .url
            .query_pairs()
            .collect::<std::collections::HashMap<_, _>>();
        if self.offline {
            job["status"] = json!("queued");
            if params.get("may_start_for").is_some_and(|v| v == "new") {
                agent["may_start"]["obstacles"] = json!(["offline"]);
            }
        }
        job["usage"] = json!({"spend_micros":9000000,"runs_of_unknown_cost":0});
        if matches!(suffix, "/work-items/T-1" | "/work-stats") {
            self.left = self.leave_on_read;
            if let Some((start, wait)) = self.hold.take() {
                start.send(()).unwrap();
                wait.recv_timeout(Duration::from_secs(10)).unwrap();
            }
        }
        match suffix {
            "/work-stats" => {
                if self.failed {
                    return ResponseTemplate::new(503);
                }
                let department = params["by"] == "department";
                if department {
                    assert_eq!(params["from"], "2026-04-01");
                    assert_eq!(params["to"], "2026-04-30");
                    assert!(!params.contains_key("all"));
                }
                let second = params.contains_key("cursor");
                if second {
                    assert_eq!(params["cursor"], "next");
                }
                let mut page = json!({"items":[{"id":if department { id("dep") } else { other() },
                    "name":if second { "x".repeat(100) } else { "Report name".into() },
                    "completed":3,"timed":2,"failed":1,"canceled":0,"rejected":0,"mean_ms":2.5,"median_ms":2.5}]});
                if self.paged && !second {
                    page["next_cursor"] = json!("next");
                }
                if second {
                    page["items"][0]["id"] = json!(if department {
                        format!("dep_{:026}", 2)
                    } else {
                        format!("agt_{:026}", 3)
                    });
                }
                ok(page)
            }
            "/usage" => {
                assert_eq!(params["from"], "2024-02-01");
                assert_eq!(params["to"], "2024-02-29");
                let key = match &*params["by"] {
                    "root" => id("wrk"),
                    "agent" => other(),
                    "workspace" => ws,
                    _ => panic!("unknown cost group"),
                };
                let mut row = json!({"id":key,"name":"Example","runs":1,"input_tokens":2,"output_tokens":3,"runs_of_unknown_cost":1});
                if params["by"] != "agent" {
                    row["spend_micros"] = json!(0);
                }
                ok(json!({"items":[row],"counted_since":"2024-01-01T00:00:00Z"}))
            }
            "/work-items" if params.contains_key("q") => {
                assert_eq!(params["q"], "release + notes");
                assert_eq!(params["order"], "newest");
                assert!(!params.contains_key("status"));
                job["status"] = json!("canceled");
                job["title"] = json!("Release + notes");
                if !params.contains_key("cursor") {
                    return ok(json!({"items":[],"next_cursor":"skip"}));
                }
                assert_eq!(params["cursor"], "skip");
                ok(json!({"items":[job],"next_cursor":"page2"}))
            }
            "/work-items" if params.contains_key("root_id") => {
                assert_eq!(params["root_id"], id("wrk"));
                let mut child = job.clone();
                child["id"] = json!(format!("wrk_{:026}", 2));
                child["parent_id"] = job["id"].clone();
                child["usage"] = json!({"spend_micros":1200000,"runs_of_unknown_cost":1});
                ok(json!({"items":[job,child]}))
            }
            "" => ok(
                json!({"id":ws,"revision":1,"name":"Test","owner":workspace_owner,"coordinator":coordinator,
                    "state":"active","key_prefix":"T","escalation_contact":id("mem"),"spend_unit":"credit","limits":{},"created_at":now,"updated_at":now}),
            ),
            "/period-use" if self.held_by_limit => ok(json!({"used_up":true,"limits":[
                {"reason":"runs_per_period","period_seconds":86400,"limit":30,"used":30,"used_up":true,
                 "resets_at":"2026-12-28T01:00:00Z"},
                {"reason":"spend_per_period","period_seconds":86400,"limit":98765,"used_up":false}
            ]})),
            "/members" => ok(json!({"items":[{"id":id("mem"),"display_name":"Me","active":true}]})),
            "/departments" => ok(json!({"items":self.departments})),
            "/agents" if self.large_roster => {
                let items: Vec<_> = (1..=20)
                    .map(|i| {
                        let mut row = agent.clone();
                        row["id"] = json!(format!("agt_{i:026}"));
                        row["description"] = json!("📝".repeat(200));
                        row
                    })
                    .collect();
                ok(json!({"items":items}))
            }
            "/agents" => ok(json!({"items":[agent]})),
            "/team" if self.missing_team => ResponseTemplate::new(503),
            "/team" => ok(
                json!({"coordinator":coordinator,"agents":[agent],"departments":[],"partial":false,"as_of":"0000000000000000001"}),
            ),
            "/asks"
                if self.crowded
                    && !r
                        .url
                        .query_pairs()
                        .any(|(k, v)| k == "to_id" && v == id("mem")) =>
            {
                ok(json!({"items":[],"next_cursor":"more"}))
            }
            "/asks" if self.decision => ok(
                json!({"items":[{"id":id("ask"),"revision":8,"state":"open","work_item_id":id("wrk"),"from":{"type":"system"},
                "to":{"type":"member","id":id("mem")},"body":{"kind":"decision","reason":"revisions","options":["continue","reassign","cancel","accept"]},"created_at":now}]}),
            ),
            "/asks" if self.crowded => {
                let mut items:Vec<_> = (2..=12).map(|n|json!({"id":format!("ask_{n:026}"),"revision":1,
                    "state":"open","work_item_id":id("wrk"),"from":party(),"to":{"type":"member","id":id("mem")},
                    "body":{"kind":"routing"},"created_at":now})).collect();
                items.push(json!({"id":id("ask"),"revision":1,"state":"open","work_item_id":id("wrk"),
                    "from":party(),"to":{"type":"member","id":id("mem")},"body":{"kind":"question","text":"Which option?","choices":[]},"created_at":now}));
                ok(json!({"items":items}))
            }
            "/asks" if self.specialist && params.contains_key("to_coordinator") => {
                ok(json!({"items":[]}))
            }
            "/asks" if self.specialist => ok(json!({"items":[question()]})),
            path if self.specialist && path == format!("/asks/{}", id("ask")) => ok(question()),
            path if self.specialist && path == format!("/work-items/{}", id("wrk")) => ok(job),
            "/asks" if self.asks_failed => ResponseTemplate::new(503),
            "/asks" if self.question_body.is_some() => {
                let mut ask = question();
                ask["body"] = json!(self.question_body);
                ok(json!({"items":[ask]}))
            }
            "/asks" if self.closed_root => ok(json!({"items":[]})),
            "/asks" => ok(
                json!({"items":[{"id":id("ask"),"revision":1,"state":"open","work_item_id":id("wrk"),"from":party(),
                "to":{"type":"member","id":id("mem")},"body":{"kind":"question","text":"Which option?","choices":[]},"created_at":now}]}),
            ),
            path if self.decision && path == format!("/work-items/{}", id("wrk")) => ok(job),
            "/work-items/T-1" => ok(job),
            "/work-items" if self.crowded && self.decision => ok(json!({"items":[]})),
            "/work-items" => {
                let status = r.url.query_pairs().find(|(k, _)| k == "status").unwrap().1;
                if self.failed {
                    return ResponseTemplate::new(503);
                }
                if self.repeat_cursor {
                    return ok(json!({"items":[],"next_cursor":"same"}));
                }
                if status == "working"
                    && let Some(error) = self.working_error
                {
                    return ResponseTemplate::new(error);
                }
                if let Some(items) = &self.open_items {
                    let rows: Vec<_> = items.iter().filter(|w| w["status"] == *status).collect();
                    return ok(json!({"items":rows}));
                }
                match &*status {
                    "working" if self.paged => {
                        if !params.contains_key("cursor") {
                            return ok(json!({"items":[],"next_cursor":"resume"}));
                        }
                        assert_eq!(params["cursor"], "resume");
                        job["assignee"] = json!({"type":"department","id":id("dep")});
                        ok(json!({"items":[job]}))
                    }
                    "working" if self.closed_root => ok(json!({"items":[]})),
                    "working" => ok(json!({"items":[job]})),
                    "completed" => {
                        job["status"] = json!("completed");
                        job["closed_at"] = json!(now);
                        job["result"] = json!({"summary":"Sent."});
                        ok(json!({"items":[job]}))
                    }
                    _ => ok(json!({"items":[]})),
                }
            }
            _ => panic!("unexpected path"),
        }
    }
}

pub(super) async fn service(c: &mut Case) -> (MockServer, Arc<Mutex<Directory>>) {
    if c.state.workspaces.is_none() {
        reconnect::directory(c).await;
    }
    let server = MockServer::start().await;
    let store = Arc::new(Mutex::new(Directory::default()));
    let remote = store.clone();
    let owner = c.chat.user_id.clone();
    Mock::given(any())
        .respond_with(move |r: &Request| remote.lock().unwrap().answer(r, &owner))
        .mount(&server)
        .await;
    c.state.workspaces = Some(assistant_workspaces::Config::for_test(&server.uri()));
    *c.remote.coordinator.lock().unwrap() = Some(other());
    (server, store)
}

const OPEN: &str = "guild_list_open_work";
const GET: &str = "guild_get_work";

const AGENTS: &str = "guild_list_agents";

fn review_department() -> Value {
    let leader = json!({"type":"agent","id":other()});
    json!({"id":id("dep"),"revision":1,"name":"Review","description":"Review releases",
        "instructions":"Read the diff.","leader":leader,"members":[leader,party()],
        "state":"active","routing":"leader","limits":{},"max_concurrent_runs":1,
        "created_at":Utc::now(),"updated_at":Utc::now()})
}

async fn check_department(c: &Case, args: &Value) {
    let data = c.ok(AGENTS, args).await;
    let row = &data["departments"][0];
    assert_eq!(row["id"], id("dep"));
    assert_eq!(row["name"], "Review");
    assert_eq!(row["leader"], json!({"id":other(),"name":"Kai"}));
    assert_eq!(
        row["members"],
        json!([row["leader"],{"id":id("agt"),"name":"unknown"}])
    );
    assert_eq!(row["description"], "Review releases");
    assert_eq!(row["instructions"], "Read the diff.");
    assert!(data.get("agents").is_none() && !data.to_string().contains("private"));
}

#[tokio::test]
async fn private_owner_reads_active_departments_with_people_and_withheld_rules() {
    scenario_with("Who leads Review?", async |c| {
        let (_server, remote) = service(c).await;
        let mut human = review_department();
        human["id"] = json!(format!("dep_{:026}", 2));
        // An old department that a person led has no leader until someone names one.
        human.as_object_mut().unwrap().remove("leader");
        human["members"] = json!([{"type":"member","id":id("mem")}]);
        human["instructions"] = json!(format!("{}api_key=example{}", "a ".repeat(698), 1234));
        let mut archived = review_department();
        archived["state"] = json!("archived");
        remote.lock().unwrap().departments = vec![archived, review_department(), human];
        let args = json!({"workspace":c.goal().await["workspace"],"view":"departments"});
        check_department(c, &args).await;
        let page = c.ok(AGENTS, &args).await;
        assert_eq!(page["departments"].as_array().unwrap().len(), 2);
        let row = &page["departments"][1];
        assert_eq!(row["leader"], json!({"name":"unknown"}));
        assert_eq!(row["members"], json!([{"name":"a person","label":"Me"}]));
        assert_eq!(row["instructions"], "[withheld]");
        assert!(!page.to_string().contains("mem_"));
    })
    .await;
}

#[tokio::test]
async fn private_department_and_agent_pages_fit_and_reject_each_others_cursors() {
    scenario_with("Read the rules", async |c| {
        let (_server, remote) = service(c).await;
        let rules = "Review \"all\".\n📝".repeat(800);
        let mut dept = review_department();
        dept["instructions"] = json!(rules);
        dept["members"] = json!(
            (1..=150)
                .map(|i| json!({"type":"agent","id":format!("agt_{i:026}")}))
                .collect::<Vec<_>>()
        );
        {
            let mut d = remote.lock().unwrap();
            d.departments = vec![dept];
            d.large_roster = true;
        }
        let ws = c.goal().await["workspace"].clone();
        let mut agents = json!({"workspace":ws,"limit":25});
        let mut departments = json!({"workspace":ws,"view":"departments"});
        let mut seen = std::collections::HashSet::new();
        loop {
            let page = c.ok(AGENTS, &agents).await;
            assert!(json!(page.to_string()).to_string().len() < 10_000);
            assert!(page.get("departments").is_none());
            for row in page["agents"].as_array().unwrap() {
                assert!(seen.insert(row["id"].clone()));
            }
            if page["next_cursor"].is_null() {
                break;
            }
            agents["cursor"] = page["next_cursor"].clone();
        }
        assert_eq!(seen.len(), 20);
        assert!(agents["cursor"].is_string());
        let mut wrong = agents.clone();
        wrong["view"] = json!("departments");
        assert!(c.call(AGENTS, &wrong).await.1);
        let mut text = String::new();
        let mut members = Vec::new();
        for n in 0..30 {
            let page = c.ok(AGENTS, &departments).await;
            assert!(json!(page.to_string()).to_string().len() < 10_000);
            for row in page["departments"].as_array().unwrap() {
                text.push_str(row["instructions"].as_str().unwrap());
                members.extend(
                    row["members"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|v| v["id"].clone()),
                );
            }
            if page["next_cursor"].is_null() {
                break;
            }
            departments["cursor"] = page["next_cursor"].clone();
            if n == 0 {
                agents["cursor"] = departments["cursor"].clone();
                assert!(c.call(AGENTS, &agents).await.1);
                remote.lock().unwrap().departments[0]["revision"] = json!(2);
                let (error, refused) = c.call(AGENTS, &departments).await;
                assert!(refused && error.to_string().contains("without a cursor"));
                remote.lock().unwrap().departments[0]["revision"] = json!(1);
            }
        }
        assert!(departments["cursor"].is_string());
        assert_eq!(text, rules.replace('\n', " "));
        assert_eq!(members.len(), 150);
        assert_eq!(
            members
                .into_iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            150
        );
    })
    .await;
}

#[tokio::test]
async fn open_work_keeps_an_unfamiliar_priority_in_a_private_read() {
    scenario_with("Report", async |c| {
        let (_server, remote) = service(c).await;
        remote.lock().unwrap().unknown_priority = true;
        let query = json!({"workspace":c.goal().await["workspace"]});
        let page = c.ok(OPEN, &query).await;
        assert_eq!(page["items"][0]["key"], "T-1");
        assert!(page["items"][0]["wait"]["position"].is_null());
    })
    .await;
}

#[tokio::test]
async fn open_work_follows_an_empty_page_and_marks_a_missing_department_partial() {
    scenario_with("Report", async |c| {
        let (_server, remote) = service(c).await;
        let mut query = json!({"workspace":c.goal().await["workspace"]});
        remote.lock().unwrap().paged = true;
        let page = c.ok(OPEN, &query).await;
        assert_eq!(page["items"][0]["key"], "T-1");
        assert!(page["items"][0]["assigned_to"]["department"].is_null());
        assert_eq!(page["details_incomplete"], true);
        assert_eq!(page["partial"], true);
        assert!(page["next_cursor"].is_string());
        query["cursor"] = page["next_cursor"].clone();
        let rest = c.ok(OPEN, &query).await;
        assert_eq!(rest["items"], json!([]));
        assert_eq!(rest["waiting_for_you"][0]["question"], "Which option?");
        assert!(rest["next_cursor"].is_null());
    })
    .await;
}

#[tokio::test]
async fn open_work_stops_at_an_empty_page_with_the_same_cursor() {
    scenario_with("Report", async |c| {
        let (server, remote) = service(c).await;
        remote.lock().unwrap().repeat_cursor = true;
        let query = json!({"workspace":c.goal().await["workspace"]});
        let page = c.ok(OPEN, &query).await;
        assert!(page["next_cursor"].is_null());
        assert_eq!(page["partial"], true);
        assert_eq!(page["details_incomplete"], true);
        let requests = server.received_requests().await.unwrap();
        assert_eq!(
            requests
                .iter()
                .filter(|r| r.url.path().ends_with("/work-items"))
                .count(),
            2
        );
    })
    .await;
}

fn scheduled(count: usize) -> Vec<Value> {
    (2..=count + 1)
        .map(|i| {
            let mut row = work();
            row["id"] = json!(format!("wrk_{i:026}"));
            row["key"] = json!(format!("T-{i}"));
            row["status"] = json!("queued");
            row["not_before"] = json!("2099-01-01T00:00:00Z");
            row
        })
        .collect()
}

#[tokio::test]
async fn open_work_rechecks_a_shown_task_that_starts_during_recovery() {
    interrupted_scan_after_move(1, "working").await;
}

#[tokio::test]
async fn open_work_rechecks_an_unseen_task_that_moves_to_waiting_during_recovery() {
    interrupted_scan_after_move(2, "waiting").await;
}

async fn interrupted_scan_after_move(index: usize, status: &str) {
    scenario_with("Report", async |c| {
        let (_server, remote) = service(c).await;
        let mut items = scheduled(2);
        items.push(work());
        remote.lock().unwrap().open_items = Some(items.clone());
        let mut query = json!({"workspace":c.goal().await["workspace"],"limit":1});
        let first = c.ok(OPEN, &query).await;
        assert_eq!(first["items"][0]["key"], items[0]["key"]);
        query["cursor"] = first["next_cursor"].clone();
        remote.lock().unwrap().working_error = Some(503);
        let second = c.ok(OPEN, &query).await;
        assert_eq!(second["items"][0]["key"], items[1]["key"]);
        assert_eq!(second["details_incomplete"], true);
        assert!(second["next_cursor"].is_string());
        query["cursor"] = second["next_cursor"].clone();

        items[index]["status"] = json!(status);
        items[index]["revision"] = json!(3);
        remote.lock().unwrap().open_items = Some(items);
        remote.lock().unwrap().working_error = None;
        let (changed, failed) = c.call(OPEN, &query).await;
        assert!(failed);
        assert_eq!(changed["message"], facts::OPEN_WORK_CHANGED);
    })
    .await;
}

#[tokio::test]
async fn open_work_resumes_across_repeated_failures_and_recoveries() {
    scenario_with("Report", async |c| {
        let (_server, remote) = service(c).await;
        let mut items = scheduled(18);
        items.push(work());
        remote.lock().unwrap().open_items = Some(items.clone());
        let mut query = json!({"workspace":c.goal().await["workspace"],"limit":6});
        let mut keys = Vec::new();
        for error in [Some(503), None, Some(503), None] {
            remote.lock().unwrap().working_error = error;
            let page = c.ok(OPEN, &query).await;
            if error.is_some() {
                assert_eq!(page["details_incomplete"], true);
            }
            keys.extend(
                page["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|row| row["key"].clone()),
            );
            query["cursor"] = page["next_cursor"].clone();
            assert_eq!(query["cursor"].is_string(), keys.len() < items.len());
        }
        assert_eq!(
            keys,
            items
                .iter()
                .map(|row| row["key"].clone())
                .collect::<Vec<_>>()
        );
    })
    .await;
}

#[tokio::test]
async fn open_work_warns_before_answering_a_question_preview() {
    scenario_with("Report", async |c| {
        let (_server, remote) = service(c).await;
        let mut item = work();
        item["title"] = json!("📚".repeat(200));
        let mut items = scheduled(1);
        items.push(item);
        remote.lock().unwrap().open_items = Some(items);
        let query = json!({"workspace":c.goal().await["workspace"],"limit":1});
        for body in [
            json!({"kind":"question","text":"Q".repeat(181),"choices":[]}),
            json!({"kind":"question","text":"Which option?",
                "choices":(0..10).map(|i| format!("{}{i}", "📚".repeat(199))).collect::<Vec<_>>()}),
        ] {
            remote.lock().unwrap().question_body = Some(body);
            let page = c.ok(OPEN, &query).await;
            assert!(json!(page.to_string()).to_string().len() < 10_000);
            let ask = &page["waiting_for_you"][0];
            if ask["choices"].as_array().unwrap().is_empty() {
                assert!(ask["question"].as_str().unwrap().ends_with('…'));
            } else {
                assert_eq!(ask["question"], "Which option?");
                assert_eq!(ask["choices"][0], ask["choices"][9]);
            }
            assert!(ask["answer_url"].as_str().unwrap().contains(&id("ask")));
            assert_eq!(
                ask["warning"],
                "Read the full question at answer_url before answering."
            );
            assert_eq!(page["details_incomplete"], true);
            assert_eq!(page["partial"], true);
        }
    })
    .await;
}

#[tokio::test]
async fn open_work_pages_around_a_long_question_and_keeps_its_choices() {
    scenario_with("Report", async |c| {
        let (_server, remote) = service(c).await;
        let choices: Vec<_> = "一二三四五六七八九十"
            .chars()
            .map(|n| n.to_string().repeat(200))
            .collect();
        remote.lock().unwrap().question_body = Some(json!({
            "kind":"question","text":"Which option?","choices":choices
        }));
        let mut query = json!({"workspace":c.goal().await["workspace"],"limit":10});
        let items = scheduled(10);
        remote.lock().unwrap().open_items = Some(items.clone());
        let mut shown = 0;
        loop {
            let page = c.ok(OPEN, &query).await;
            assert!(json!(page.to_string()).to_string().len() < 10_000);
            assert_eq!(page["waiting_for_you"][0]["choices"], json!(choices));
            assert!(page["waiting_for_you"][0].get("warning").is_none());
            let rows = page["items"].as_array().unwrap();
            assert!(!rows.is_empty());
            for row in rows {
                assert_eq!(row["key"], items[shown]["key"]);
                assert_eq!(row["status"], "queued");
                assert_eq!(row["wait"]["reason"], "scheduled");
                shown += 1;
            }
            if page["next_cursor"].is_null() {
                assert!(query["cursor"].is_string());
                break;
            }
            query["cursor"] = page["next_cursor"].clone();
        }
        assert_eq!(shown, items.len());
        query.as_object_mut().unwrap().remove("cursor");
        remote.lock().unwrap().open_items = Some(vec![]);
        let page = c.ok(OPEN, &query).await;
        assert!(json!(page.to_string()).to_string().len() < 10_000);
        assert_eq!(page["items"], json!([]));
        assert!(page["next_cursor"].is_null());
        assert_eq!(page["waiting_for_you"][0]["choices"], json!(choices));

        let mut item = work();
        item["title"] = json!("📚".repeat(200));
        remote.lock().unwrap().open_items = Some(vec![item]);
        remote.lock().unwrap().question_body = Some(json!({
            "kind":"question","text":"📚".repeat(180),
            "choices":(0..10).map(|i| format!("{i}{}", "📚".repeat(199))).collect::<Vec<_>>()
        }));
        let page = c.ok(OPEN, &query).await;
        assert!(json!(page.to_string()).to_string().len() < 10_000);
        assert_eq!(page["partial"], true);
        assert_eq!(page["details_incomplete"], true);
        assert_eq!(page["items"][0]["wait"]["reason"], "answer");
        let ask = &page["waiting_for_you"][0];
        assert_eq!(ask["ask_id"], id("ask"));
        assert_eq!(ask["item"], id("wrk"));
        assert!(ask["answer_url"].as_str().unwrap().contains(&id("ask")));
        assert_eq!(ask["choices"].as_array().unwrap().len(), 10);
        assert!(ask["choices"][0].as_str().unwrap().chars().count() < 200);
        assert!(ask["question"].as_str().unwrap().chars().count() < 180);
        assert_eq!(
            ask["warning"],
            "Read the full question at answer_url before answering."
        );
    })
    .await;
}

#[tokio::test]
async fn open_work_keeps_waiting_rows_when_a_later_status_fails() {
    scenario_with("Report", async |c| {
        let (server, remote) = service(c).await;
        let mut query = json!({"workspace":c.goal().await["workspace"],"limit":1});
        let mut waiting = work();
        waiting["id"] = json!(format!("wrk_{:026}", 2));
        waiting["key"] = json!("T-2");
        waiting["status"] = json!("waiting");
        waiting["updated_at"] = json!("2020-01-01T00:00:00Z");
        waiting["waiting_for"] = json!({"type":"children"});
        remote.lock().unwrap().open_items = Some(vec![waiting, work()]);
        remote.lock().unwrap().working_error = Some(503);
        let (page, failed) = c.call(OPEN, &query).await;
        let statuses = |requests: &[Request]| {
            requests
                .iter()
                .filter_map(|r| {
                    r.url
                        .query_pairs()
                        .find(|(key, _)| key == "status")
                        .map(|(_, value)| value.into_owned())
                })
                .collect::<Vec<_>>()
        };
        // The transport retries the failed GET once before the scan stops.
        let initial = statuses(&server.received_requests().await.unwrap());
        assert_eq!(
            initial,
            ["waiting", "queued", "in_review", "working", "working"]
        );
        assert!(!failed, "a failed extra read discarded the available rows");
        assert_eq!(page["items"][0]["key"], "T-2");
        assert!(page["items"][0]["wait"]["stuck"].is_null());
        assert_eq!(page["partial"], true);
        assert_eq!(page["details_incomplete"], true);
        assert!(page["next_cursor"].is_string());
        remote.lock().unwrap().working_error = None;
        query["cursor"] = page["next_cursor"].clone();
        let rest = c.ok(OPEN, &query).await;
        assert_eq!(rest["items"][0]["key"], "T-1");
        assert!(rest["next_cursor"].is_null());
        assert_eq!(
            &statuses(&server.received_requests().await.unwrap())[initial.len()..],
            ["waiting", "queued", "in_review", "working", "backlog"]
        );

        remote.lock().unwrap().working_error = Some(403);
        query.as_object_mut().unwrap().remove("cursor");
        assert!(c.call(OPEN, &query).await.1);
    })
    .await;
}

#[tokio::test]
async fn finished_root_does_not_need_a_team_read_to_verify_an_empty_open_list() {
    scenario_with("Report", async |c| {
        let (_server, remote) = service(c).await;
        let args = c.goal().await;
        let selection = args["workspace"].clone();
        c.ok(CREATE, &args).await;
        remote.lock().unwrap().closed_root = true;
        let finished = c
            .ok(OPEN, &json!({"workspace":selection,"finished":true}))
            .await;
        assert_eq!(finished["items"][0]["result"], "Sent.");
        remote.lock().unwrap().missing_team = true;
        let query = json!({"workspace":selection});
        let (result, failed) = c.call(OPEN, &query).await;
        assert!(!failed, "an empty open page must not depend on team labels");
        assert_eq!(result["items"], json!([]));
        assert_eq!(result["waiting_for_you"], json!([]));
        assert_eq!(result["partial"], false);
        let history = c
            .ok(OPEN, &json!({"workspace":selection,"finished":true}))
            .await;
        assert_eq!(history["items"][0]["result"], "Sent.");
        assert!(history["items"][0]["assigned_to"]["name"].is_null());
        assert_eq!(history["details_incomplete"], true);
        remote.lock().unwrap().asks_failed = true;
        assert!(c.call(OPEN, &query).await.1);
        remote.lock().unwrap().asks_failed = false;
        remote.lock().unwrap().failed = true;
        assert!(c.call(OPEN, &query).await.1);
    })
    .await;
}

#[tokio::test]
async fn open_status_puts_a_question_for_the_person_first_even_on_a_crowded_board() {
    scenario_with("Report", async |c| {
        let (_server, remote) = service(c).await;
        remote.lock().unwrap().crowded = true;
        let listed = c.ok(LIST, &json!({})).await;
        let page = c
            .ok(
                OPEN,
                &json!({"workspace":listed["workspaces"][0]["workspace"]}),
            )
            .await;
        let first = &page["waiting_for_you"][0];
        assert_eq!(first["question"], "Which option?");
        assert!(first["answer_url"].as_str().unwrap().ends_with(&format!(
            "?workspace={}&item={}&ask={}",
            id("wsp"),
            id("wrk"),
            id("ask")
        )));
        assert_eq!(page["partial"], true);
    })
    .await;
}

#[tokio::test]
async fn private_owner_reads_other_agents_work_with_or_without_a_share() {
    scenario_with("Report", async |c| {
        let (_server, remote) = service(c).await;
        for shared in [true, false] {
            if !shared {
                c.share(doc! {"$set":{"desired":false}}).await;
            }
            let tools = visible(&c.state.db, &c.chat).await.unwrap();
            assert!(tools.contains(&GET));
            let listed = c.ok(LIST, &json!({})).await;
            let row = &listed["workspaces"][0];
            assert_eq!(row["can_start_goal"], shared);
            assert_eq!(listed["goal_tools"].is_object(), shared);
            assert_eq!(row.get("stopped").is_some(), shared);
            assert_eq!(row.get("goal_recipient").is_some(), shared);
            let selection = &row["workspace"];
            let args = json!({"workspace":selection});
            let page = c.ok(OPEN, &args).await;
            assert_eq!(page["items"][0]["assigned_to"]["name"], "Kai");
            assert_eq!(page["items"][0]["asks"][0]["waiting_for"], "you");
            assert_eq!(page["partial"], false);
            assert_eq!(page["waiting_for_you"][0]["question"], "Which option?");
            let finished = c
                .ok(OPEN, &json!({"workspace":selection,"finished":true}))
                .await;
            assert_eq!(finished["items"][0]["result"], "Sent.");
            let item = c
                .ok(GET, &json!({"workspace":selection,"item":"t-1"}))
                .await;
            assert_eq!(item["items"][0]["goal"], "Untrusted test input");
            assert!(
                c.call(
                    GET,
                    &json!({"workspace":selection,"item":id("wrk"),"comments":true})
                )
                .await
                .1
            );
            assert_eq!(
                c.ok("guild_list_agents", &args).await["agents"][0]["belongs_to"],
                "you"
            );
            if !shared {
                let count = remote.lock().unwrap().calls;
                assert!(
                    c.call(
                        CREATE,
                        &json!({"workspace":selection,"title":"Title","goal":"Do it"})
                    )
                    .await
                    .1
                );
                assert_eq!(remote.lock().unwrap().calls, count);
            }
        }
        assert!(c.remote.work_queries.lock().unwrap().is_empty());
    })
    .await;
}

#[tokio::test]
async fn private_owner_failed_cut_mismatched_and_revoked_reads_are_not_empty_reports() {
    scenario_with("Report", async |c| {
        let (_server, remote) = service(c).await;
        remote.lock().unwrap().cut = true;
        let listed = c.ok(LIST, &json!({})).await;
        assert_eq!(listed["partial"], true);
        let key = &listed["workspaces"][0]["workspace"];
        assert!(listed.get("goal_tools").is_none());
        remote.lock().unwrap().wrong_subject = true;
        assert!(c.call(LIST, &json!({})).await.1);
        remote.lock().unwrap().wrong_subject = false;
        remote.lock().unwrap().failed = true;
        assert!(c.call(OPEN, &json!({"workspace":key})).await.1);
        remote.lock().unwrap().failed = false;
        remote.lock().unwrap().leave_on_read = true;
        let (result, failed) = c.call(GET, &json!({"workspace":key,"item":"T-1"})).await;
        assert!(failed && !result.to_string().contains("Untrusted test input"));
        assert!(remote.lock().unwrap().left);
        assert_eq!(c.ok(LIST, &json!({})).await["workspaces"], json!([]));
    })
    .await;
}

#[tokio::test]
async fn workspace_owner_sees_active_first_and_archived_only_on_request() {
    scenario_with("Report", async |c| {
        let (_server, remote) = service(c).await;
        remote.lock().unwrap().archived = true;
        let list = c.ok(LIST, &json!({})).await;
        assert_eq!(list["workspaces"], json!([]));
        assert_eq!(list["partial"], false);
        assert!(list.get("sharing_issues").is_none());
        assert_eq!(remote.lock().unwrap().calls, 3); // identity before and after, one directory
        remote.lock().unwrap().many = true;
        let page = c.ok(LIST, &json!({"include_archived":true})).await;
        assert_eq!(page["workspaces"][0]["name"], "Place 2");
        let next = c
            .ok(
                LIST,
                &json!({"include_archived":true,"cursor":page["next_cursor"]}),
            )
            .await;
        assert_eq!(next["workspaces"][0]["state"], "active");
        assert_eq!(next["workspaces"][1]["name"], "Test");
        assert_eq!(next["workspaces"][1]["state"], "archived");
        assert_eq!(next["workspaces"][1]["can_start_goal"], false);
    })
    .await;
}

#[tokio::test]
async fn private_owner_lists_memberships_beyond_the_share_limit() {
    scenario_with("Report", async |c| {
        let (_server, remote) = service(c).await;
        remote.lock().unwrap().many = true;
        let first = c.ok(LIST, &json!({})).await;
        assert_eq!(first["workspaces"].as_array().unwrap().len(), 25);
        assert_eq!(first["partial"], true);
        let next = c.ok(LIST, &json!({"cursor":first["next_cursor"]})).await;
        assert_eq!(next["workspaces"][1]["name"], "Place 27");
        assert_eq!(next["workspaces"][1]["can_start_goal"], false);
        assert!(next.get("next_cursor").is_none());
        assert!(c.call(LIST, &json!({"cursor":"a".repeat(64)})).await.1);
    })
    .await;
}

#[tokio::test]
async fn guest_and_event_never_get_private_owner_reads() {
    scenario_with("Report", async |c| {
        let (_server, remote) = service(c).await;
        c.chat.guest = true;
        assert!(c.call(LIST, &json!({})).await.1);
        c.chat.guest = false;
        c.state
            .db
            .collection::<Document>(assistant_conversation::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&c.thread.id},
                doc! {"$set":{"active_turn.origin":"event"}},
            )
            .await
            .unwrap();
        let _ = c.call(LIST, &json!({})).await;
        assert_eq!(remote.lock().unwrap().calls, 0);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn private_owner_channel_replacement_during_item_read_withholds_answer() {
    use crate::models::nyxbot_channel as channel;
    scenario_with("Report",async |c|{
        let (_server,remote)=service(c).await;
        let db=&c.state.db;
        let channels=db.collection::<Document>(channel::COLLECTION_NAME);
        channels.insert_one(doc!{"_id":"bot","user_id":&c.chat.user_id,"status":"active","platform":"private","binding_id":"route"}).await.unwrap();
        db.collection::<Document>(channel::THREADS_COLLECTION_NAME).insert_one(doc!{"_id":"route","user_id":&c.chat.user_id,
            "channel_id":"bot","partition":"one","owner_chat":true,"kind":"private","platform_chat_id":"chat"}).await.unwrap();
        let channel=doc!{"nyxbot_channel_id":"bot","partition":"one","platform":"private","thread":null};
        db.collection::<Document>(assistant_conversation::COLLECTION_NAME).update_one(doc!{"_id":&c.thread.id},
            doc!{"$set":{"active_turn.origin":"channel","active_turn.asked_from":&channel,"reply_channel":&channel}}).await.unwrap();
        c.thread=chat::get(db,&c.chat.user_id,&c.thread.id).await.unwrap();
        c.chat=acks::chat_for_conversation(db,&c.thread).await.unwrap().unwrap();
        let key=c.goal().await["workspace"].clone();
        let args=json!({"workspace":key,"item":"T-1"});
        let (start,started)=tokio::sync::oneshot::channel();
        let (release,wait)=std::sync::mpsc::channel();
        remote.lock().unwrap().hold=Some((start,wait));
        let swap=async{
            tokio::time::timeout(Duration::from_secs(10),started).await.unwrap().unwrap();
            channels.update_one(doc!{"_id":"bot"},doc!{"$set":{"binding_id":"changed"}}).await.unwrap();
            release.send(()).unwrap();
        };
        let ((data,failed),())=tokio::join!(Box::pin(c.call(GET,&args)),swap);
        assert!(failed && !data.to_string().contains("Untrusted test input"));
    }).await
}

#[tokio::test]
async fn private_owner_names_held_work_and_only_offers_settings_to_managers() {
    scenario_with("Report", async |c| {
        let (_server, remote) = service(c).await;
        remote.lock().unwrap().held_by_limit = true;
        for admin in [false, true] {
            remote.lock().unwrap().admin = admin;
            let listed = c.ok(LIST, &json!({})).await;
            let args = json!({"workspace":listed["workspaces"][0]["workspace"]});
            let page = c.ok(OPEN, &args).await;
            let item = &page["items"][0];
            assert_eq!(item["waiting_for_limit"], true);
            let limits = item["limits_reached"].as_array().unwrap();
            assert_eq!(limits.len(), 1);
            assert_eq!(limits[0]["limit"], "runs_per_period");
            assert_eq!(limits[0]["scope"], "workspace");
            assert_eq!(limits[0]["used"], 30);
            assert_eq!(limits[0]["maximum"], 30);
            assert_eq!(limits[0]["room_again"], "2026-12-28T01:00:00Z");
            assert_eq!(limits[0]["workspace_settings"].is_string(), admin);
        }
    })
    .await;
}

#[tokio::test]
async fn owner_search_includes_canceled_and_binds_the_cursor_to_the_query() {
    scenario_with("Report", async |c| {
        let (_server, _) = service(c).await;
        let selection = c.goal().await["workspace"].clone();
        let mut args = json!({"workspace":selection,"q":"release + notes","limit":1});
        let found = c.ok(OPEN, &args).await;
        assert_eq!(found["items"][0]["status"], "canceled");
        assert!(found["searched"].as_str().unwrap().contains("title"));
        args["cursor"] = found["next_cursor"].clone();
        assert!(args["cursor"].is_string());
        args["q"] = json!("another");
        assert!(c.call(OPEN, &args).await.1);
        args["q"] = json!("release + notes");
        args["finished"] = json!(true);
        assert!(c.call(OPEN, &args).await.1);
    })
    .await
}

#[tokio::test]
async fn timing_report_keeps_the_period_and_checks_membership_after_each_page() {
    scenario_with("Report", async |c| {
        let (_server, remote) = service(c).await;
        remote.lock().unwrap().paged = true;
        let mut args = json!({"workspace":c.goal().await["workspace"],"timing":"department",
            "from":"2026-04-01","to":"2026-04-30","limit":1});
        let first = c.ok(OPEN, &args).await;
        let row = &first["items"][0];
        assert_eq!(row["id"], id("dep"));
        assert_eq!(row["name"], "Report name");
        assert_eq!(row["completed"], 3);
        assert_eq!(row["timed"], 2);
        assert_eq!(row["mean_ms"], 2.5);
        assert_eq!(row["median_ms"], 2.5);
        assert_eq!(first["from"], args["from"]);
        assert_eq!(first["to"], args["to"]);
        assert_eq!(first["all"], false);
        assert_eq!(first["partial"], true);
        assert!(first["timing_note"].as_str().unwrap().contains("timed"));
        assert!(!first.to_string().contains(r#""next""#));
        for field in ["from", "to", "all"] {
            args[field] = first[field].clone();
        }
        args["cursor"] = first["next_cursor"].clone();
        let second = c.ok(OPEN, &args).await;
        assert_eq!(second["items"][0]["name"], format!("{}…", "x".repeat(80)));
        assert_eq!(second["partial"], true);
        for (key, value) in [
            ("timing", json!("agent")),
            ("to", json!("2026-04-29")),
            ("finished", json!(true)),
            ("q", json!("search")),
            ("month", json!("2026-04")),
        ] {
            let mut changed = args.clone();
            changed[key] = value;
            assert!(c.call(OPEN, &changed).await.1);
        }
        // The caller may follow a default or an all-time report with the same
        // words, or with every filter that the first page returned.
        for all in [false, true] {
            let mut same = json!({"workspace":args["workspace"],"timing":"agent","limit":1});
            if all {
                same["all"] = json!(true);
            }
            let page = c.ok(OPEN, &same).await;
            assert_eq!(page["all"], all);
            assert_eq!(page.get("from").is_some(), !all);
            assert_eq!(page.get("to").is_some(), !all);
            same["cursor"] = page["next_cursor"].clone();
            let mut copied = same.clone();
            for field in ["from", "to", "all"] {
                if let Some(value) = page.get(field) {
                    copied[field] = value.clone();
                }
            }
            for next in [same, copied] {
                let next = c.ok(OPEN, &next).await;
                assert_eq!(next["items"][0]["id"], format!("agt_{:026}", 3));
                assert_eq!(next.get("from"), page.get("from"));
                assert_eq!(next.get("to"), page.get("to"));
            }
        }
        remote.lock().unwrap().failed = true;
        let unavailable = c.ok(OPEN, &args).await;
        assert_eq!(unavailable["status"], "unavailable");
        assert_eq!(unavailable["partial"], true);
        assert!(unavailable.get("items").is_none());
        remote.lock().unwrap().failed = false;
        remote.lock().unwrap().leave_on_read = true;
        let (data, failed) = c.call(OPEN, &args).await;
        assert!(failed && data.get("items").is_none());
        assert!(remote.lock().unwrap().left);
    })
    .await;
}

#[test]
fn a_timing_report_keeps_its_default_period_across_midnight() {
    use crate::services::guild::requester::goals::facts::timing_query;
    let day = |day: &str| day.parse().unwrap();
    let mut args = json!({"timing":"agent"});
    let first = timing_query(&args, None, day("2026-12-30")).unwrap();
    assert_eq!(json!(first)["from"], "2026-12-24");
    assert_eq!(json!(first)["to"], "2026-12-30");
    let after_midnight = day("2026-12-31");
    let next = timing_query(&args, first.clone(), after_midnight).unwrap();
    assert_eq!(json!(next), json!(first));
    args["from"] = json!("2026-12-24");
    args["to"] = json!("2026-12-30");
    args["all"] = json!(false);
    let next = timing_query(&args, first.clone(), after_midnight).unwrap();
    assert_eq!(json!(next), json!(first));
    args["to"] = json!("2026-12-31");
    assert!(timing_query(&args, first, after_midnight).is_err());
    // An all-time report stays one until its last page.
    let mut args = json!({"timing":"agent","all":true});
    let all_time = timing_query(&args, None, after_midnight).unwrap();
    assert!(timing_query(&args, all_time.clone(), after_midnight).is_ok());
    args["all"] = json!(false);
    assert!(timing_query(&args, all_time, after_midnight).is_err());
}

#[tokio::test]
async fn owner_costs_separate_the_item_from_its_parts_and_keep_unknown_months_private() {
    scenario_with("Report", async |c| {
        let (_server, _) = service(c).await;
        let selection = c.goal().await["workspace"].clone();
        let item = c
            .ok(GET, &json!({"workspace":selection,"item":"t-1"}))
            .await;
        let cost = &item["items"][0]["cost"];
        assert_eq!(cost["item"]["spend_micros"], "9000000");
        assert_eq!(cost["parts"]["spend_micros"], "1200000");
        assert_eq!(cost["parts"]["status"], "incomplete");
        assert_eq!(cost["parts"]["runs_of_unknown_cost"], "1");
        assert!(
            item["cost_note"]
                .as_str()
                .unwrap()
                .contains("Some runs may not be counted")
        );
        for by in ["workspace", "root", "agent"] {
            let page = c
                .ok(
                    OPEN,
                    &json!({"workspace":selection,"month":"2024-02","by":by}),
                )
                .await;
            assert_eq!(page["by"], by);
            assert_eq!(
                page["items"][0]["cost"]["status"],
                if by == "agent" { "hidden" } else { "unknown" }
            );
            let cost = &page["items"][0]["cost"];
            if by == "agent" {
                assert_eq!(*cost, json!({"status":"hidden"}));
                let note = page["cost_note"].as_str().unwrap();
                assert!(note.contains("amount_unreported"));
                assert!(note.contains("Amount not reported yet"));
            } else {
                assert_eq!(cost["spend_micros"], "0");
                assert_eq!(cost["runs_of_unknown_cost"], "1");
                assert!(cost.get("credit_source").is_none());
            }
            assert!(
                page["cost_note"]
                    .as_str()
                    .unwrap()
                    .contains("used no NyxID credits")
            );
        }
    })
    .await
}

#[tokio::test]
async fn queued_work_uses_the_services_offline_obstacle() {
    scenario_with("Report", async |c| {
        let (server, remote) = service(c).await;
        let args = json!({"workspace": c.goal().await["workspace"],"item":"T-1"});
        remote.lock().unwrap().offline = true;
        let item = c.ok(GET, &args).await;
        let requests = server.received_requests().await.unwrap();
        let team = requests
            .iter()
            .find(|r| r.url.path().ends_with("/team"))
            .unwrap();
        assert!(
            team.url
                .query_pairs()
                .any(|(k, v)| k == "may_start_for" && v == "new"),
            "{:?}",
            team.url.query()
        );
        assert_eq!(item["items"][0]["assigned_to"]["offline"], true);
        assert!(
            item["items"][0]["availability"]
                .as_str()
                .unwrap()
                .contains("reassigned")
        );
    })
    .await
}

#[tokio::test]
async fn owner_decision_has_the_same_target_on_and_off_the_work_page() {
    scenario_with("Report", async |c| {
        let (_server, remote) = service(c).await;
        remote.lock().unwrap().decision = true;
        let listed = c.ok(LIST, &json!({})).await;
        let query = json!({"workspace":listed["workspaces"][0]["workspace"]});
        let page = c.ok(OPEN, &query).await;
        let row = &page["waiting_for_you"][0];
        assert_eq!(row["revision"], 8);
        assert_eq!(row["key"], "T-1");
        assert_eq!(row["title"], "Example");
        assert_eq!(
            row["options"],
            json!(["continue", "reassign", "cancel", "accept"])
        );
        assert!(row["answer_url"].as_str().unwrap().ends_with(&format!(
            "?workspace={}&item={}&ask={}",
            id("wsp"),
            id("wrk"),
            id("ask")
        )));
        assert_eq!(&page["items"][0]["asks"][0], row);
        remote.lock().unwrap().crowded = true;
        let other = c.ok(OPEN, &query).await;
        assert_eq!(other["items"], json!([]));
        assert_eq!(&other["waiting_for_you"][0], row);
    })
    .await;
}

mod schedule;
mod specialist;
