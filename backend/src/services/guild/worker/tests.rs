use super::*;
mod delegation;
mod discussion;
pub(in crate::services::guild) mod execution;
mod modes;
pub(in crate::services::guild) mod organization;
mod own_jobs;
mod parents;
mod questions;
mod refresh;
mod results;
mod rounds;
mod saves;
mod scenarios;
mod slots;
mod workspaces;
use crate::services::{
    assistant_acknowledgement_service as acks, assistant_steering as steering, guild,
};
use axum::{
    Json,
    extract::Request,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use guild_client::contract::{
    event::SCHEMA_BASE,
    signing::{ID_HEADER, SIGNATURE_HEADER, TIMESTAMP_HEADER},
};
pub(in crate::services::guild) use rounds::coordinator_chat;
pub(in crate::services::guild) use scenarios::complete_offer;
use scenarios::reoffer;
use serde_json::{Value, json};
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering::SeqCst},
};
use uuid::Uuid;

#[derive(Default)]
pub(in crate::services::guild) struct Remote {
    pub agent: Mutex<String>,
    pub max_concurrent_runs: AtomicUsize,
    pub(in crate::services::guild) goals: Mutex<Vec<Value>>,
    pub departed: std::sync::atomic::AtomicBool,
    pub new_member: std::sync::atomic::AtomicBool,
    pub archived_agent: std::sync::atomic::AtomicBool,
    pub removed_agent: std::sync::atomic::AtomicBool,
    pub organization_lost: std::sync::atomic::AtomicBool,
    pub viewer: std::sync::atomic::AtomicBool,
    pub archived_workspace: std::sync::atomic::AtomicBool,
    pub coordinator: Mutex<Option<String>>,
    pub split_coordinator: std::sync::atomic::AtomicBool,
    pub other_unreadable: std::sync::atomic::AtomicBool,
    pub shared: std::sync::atomic::AtomicBool,
    pub disconnected_target: std::sync::atomic::AtomicBool,
    pub offline_target: std::sync::atomic::AtomicBool,
    pub stopped_target: std::sync::atomic::AtomicBool,
    pub workspace_read_status: AtomicUsize,
    pub failed_workspace_reads: AtomicUsize,
    pub fail_read: Mutex<Option<(String, u16)>>,
    pub create_status: AtomicUsize,
    pub stored: Mutex<std::collections::HashMap<String, Value>>,
    pub team_reads: AtomicUsize,
    pub contact_reads: AtomicUsize,
    pub label_reads: AtomicUsize,
    pub member_reads: AtomicUsize,
    pub owner_display: Mutex<Option<String>>,
    pub workspace_org: Mutex<Option<String>>,
    pub fail_member_tail: std::sync::atomic::AtomicBool,
    pub omit_decision: std::sync::atomic::AtomicBool,
    pub target_reads: AtomicUsize,
    pub guidance_sequence: AtomicUsize,
    pub start_queries: Mutex<Vec<String>>,
    pub returns_values: std::sync::atomic::AtomicBool,
    expected: Mutex<Vec<Value>>,
    invalid_result: std::sync::atomic::AtomicBool,
    pub switch_off_now: std::sync::atomic::AtomicBool,
    pub switch_after_read: std::sync::atomic::AtomicBool,
    pub paused_creator: std::sync::atomic::AtomicBool,
    pub move_ask_on_read: AtomicUsize,
    pub closed_guidance: std::sync::atomic::AtomicBool,
    pub paused_question: std::sync::atomic::AtomicBool,
    early_answer: std::sync::atomic::AtomicBool,
    goal_originator: Mutex<Option<String>>,
    pub paused_target: std::sync::atomic::AtomicBool,
    pub team_throttled: std::sync::atomic::AtomicBool,
    pub open_target: std::sync::atomic::AtomicBool,
    pub reviewers: Mutex<Vec<String>>,
    pub organization_owner: std::sync::atomic::AtomicBool,
    pub organization_target: std::sync::atomic::AtomicBool,
    pub foreign_target: std::sync::atomic::AtomicBool,
    discussion: discussion::Discussion,
    pub work_queries: Mutex<Vec<String>>,
    pub messages: Mutex<Vec<(String, Value)>>,
    pub peers: Mutex<Vec<Value>>,
    pub refused: AtomicUsize,
    pub ask_writes: Mutex<Vec<Value>>,
    pub ask_status: AtomicUsize,
    pub independent_reviews: std::sync::atomic::AtomicBool,
    pub stopped: std::sync::atomic::AtomicBool,
    pub team_unavailable: std::sync::atomic::AtomicBool,
    pub part_data: Mutex<std::collections::HashMap<String, Value>>,
    pub ask_data: Mutex<std::collections::HashMap<String, Value>>,
    pub claimed_at: Mutex<Option<tokio::time::Instant>>,
    pub(in crate::services::guild) created: Mutex<Vec<(String, Value)>>,
    pub(in crate::services::guild) returned: Mutex<Option<Value>>,
    pub(in crate::services::guild) addressed: std::sync::atomic::AtomicBool,
    pub(in crate::services::guild) uncertain: std::sync::atomic::AtomicBool,
    claims: Mutex<Vec<String>>,
    fence: AtomicUsize,
    earlier: Mutex<Vec<Value>>,
    reporter: std::sync::atomic::AtomicBool,
    related: Mutex<Vec<Value>>,
    claim_goal: Mutex<Option<String>>,
    briefing: Mutex<Vec<Value>>,
    briefing_asks: Mutex<Vec<Value>>,
    live: Mutex<Vec<Value>>,
    pub(in crate::services::guild) creator: Mutex<Option<Value>>,
    parent: Mutex<Option<String>>,
    checkpoint: Mutex<Option<Value>>,
    resumes: Mutex<Vec<Value>>,
    resume_keys: Mutex<Vec<String>>,
    resume_status: AtomicUsize,
    ancestor: Mutex<Option<Value>>,
    ancestor_reads: AtomicUsize,
    named_limit: std::sync::atomic::AtomicBool,
    status: AtomicUsize,
    finish_unavailable: std::sync::atomic::AtomicBool,
    wrong_finish_item: std::sync::atomic::AtomicBool,
    open_children: std::sync::atomic::AtomicBool,
    lists: AtomicUsize,
    ended: std::sync::atomic::AtomicBool,
    heartbeat_unavailable: std::sync::atomic::AtomicBool,
    pub(in crate::services::guild) taken: AtomicUsize,
    pub(in crate::services::guild) reads: AtomicUsize,
    beats: AtomicUsize,
    heartbeat_bodies: Mutex<Vec<Value>>,
    finishes: Mutex<Vec<(String, Value)>>,
    finish_paths: Mutex<Vec<String>>,
}
pub(in crate::services::guild) fn id(prefix: &str) -> String {
    format!("{prefix}_{:026}", 1)
}
pub(in crate::services::guild) fn party() -> Value {
    json!({"type":"agent","id":id("agt")})
}
fn run(runtime: &str) -> Value {
    json!({"id":id("run"),"work_item_id":id("wrk"),"fence":1,"holder":party(),"runtime_id":runtime,
        "state":"active","accepts_guidance":true,"usage":{},"started_at":Utc::now().to_rfc3339(),
        "lease_expires_at":(Utc::now()+chrono::TimeDelta::seconds(120)).to_rfc3339()})
}
pub(in crate::services::guild) fn work() -> Value {
    let now = Utc::now().to_rfc3339();
    json!({"id":id("wrk"),"key":"T-1","workspace_id":id("wsp"),"revision":2,
        "title":"Example","goal":"Untrusted test input","acceptance_criteria":[],"status":"working",
        "holds":[],"priority":"normal","labels":[],"root_id":id("wrk"),"depth":0,"blocked_by":[],
        "assignee":party(),"originator":id("mem"),"created_by":{"type":"member","id":id("mem")},
        "review":{"type":"none"},"resources":[],"limits":{},"run_id":id("run"),"fence":1,"attempts":0,
        "revisions_requested":0,"returns":0,"handoffs":0,"usage":{},"created_at":now,"updated_at":now})
}

#[test]
fn workspace_briefing_uses_shared_repository_names_only() {
    let repository = |name: &str| json!({"kind":"git_repository","name":name,"uri":"https://example.org/not-for-handoff"});
    let mut item = work();
    item["resources"] = json!([repository("Example/Atlas"),{"kind":"document","name":"Other","uri":"https://example.org/doc"}]);
    let mut source: Briefing = serde_json::from_value(json!({
        "run":run(&id("rtm")),"work_item":item,"inherited_resources":[repository("Example/Atlas")],
        "agent_resources":[repository("Private/Notes")],"skills":[],"peers":[],"related":[],"asks":[],"comments":[],
        "guidance":[],"earlier_runs":[]
    })).unwrap();
    let stage = |b: &Briefing| serde_json::to_value(input::briefing(b)).unwrap();
    let staged = stage(&source);
    assert_eq!(staged["work"]["repository"], "Example/Atlas");
    source.work_item.resources.clear();
    assert_eq!(stage(&source)["work"]["repository"], "Example/Atlas");
    source.inherited_resources.clear();
    assert!(stage(&source)["work"]["repository"].is_null());
    for names in [
        json!([repository("Example/Atlas"), repository("Example/Charts")]),
        json!([repository("https://example.org/hidden")]),
        json!([repository("api_key=hidden")]),
    ] {
        source.work_item.resources = serde_json::from_value(names).unwrap();
        assert!(stage(&source)["work"]["repository"].is_null());
    }
    let text = staged.to_string();
    for private in ["Private/Notes", "https://", "hidden", "Other"] {
        assert!(!text.contains(private));
    }
}

impl Remote {
    fn wake_with_edit(&self) {
        *self.claim_goal.lock().unwrap() = Some("Compare the new totals".into());
        *self.briefing.lock().unwrap() = vec![json!({
            "id":id("gdn"),"work_item_id":id("wrk"),"from":{"type":"member","id":id("mem")},
            "text":"Include the adjustment","state":"pending","created_at":Utc::now().to_rfc3339()
        })];
    }

    pub(in crate::services::guild) fn owner_member(&self) -> String {
        if self.new_member.load(SeqCst) {
            format!("mem_{:026}", 3)
        } else {
            id("mem")
        }
    }

    fn stopped_response(&self) -> Response {
        self.stopped.store(true, SeqCst);
        (
            StatusCode::CONFLICT,
            Json(json!({
                "type":"about:blank","title":"Stopped","status":409,"detail":"",
                "code":"invalid_state","conflict":{"stopped":true},"request_id":"test"
            })),
        )
            .into_response()
    }

    pub(in crate::services::guild) fn handles(&self, req: &Request) -> bool {
        let path = req.uri().path();
        self.ask_data.lock().unwrap().contains_key(path)
            || (self.discussion.department.load(SeqCst) && path.ends_with(&id("dep")))
            || path.ends_with("/coordinator/asks")
            || path.ends_with("/usage")
            || path.ends_with("/team")
            || path.ends_with("/agents")
            || path.ends_with("/departments")
            || path.ends_with("/work-items")
            || path.contains("/asks/")
            || path.ends_with(&format!("agt_{:026}", 2))
            || path.contains("/work-items/")
            || path.contains("/runs/")
            || path.ends_with(&id("agt"))
    }
    pub(in crate::services::guild) async fn respond(
        &self,
        req: Request,
        runtime: &str,
    ) -> Response {
        let path = req.uri().path().to_string();
        if path.ends_with("/comments") && self.discussion.stall.swap(false, SeqCst) {
            return std::future::pending().await;
        }
        if path.ends_with("/comments")
            || (self.discussion.department.load(SeqCst) && path.ends_with(&id("dep")))
            || (self.discussion.linked.load(SeqCst) && path.ends_with(&discussion::topic()))
        {
            return self.discussion.read(&req);
        }
        if req.method() == reqwest::Method::GET {
            if path
                .rsplit('/')
                .next()
                .is_some_and(|s| s.starts_with("wrk_"))
            {
                self.contact_reads.fetch_add(1, SeqCst);
            }
            if path.ends_with(&format!("agt_{:026}", 2)) {
                self.label_reads.fetch_add(1, SeqCst);
            }
        }
        let goal = self
            .goals
            .lock()
            .unwrap()
            .iter()
            .find(|g| {
                path.split('/')
                    .any(|part| g["id"] == part || g["run_id"] == part)
            })
            .cloned();
        let work = || {
            let mut w = goal.clone().unwrap_or_else(work);
            w["originator"] = json!(
                self.goal_originator
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_else(|| self.owner_member())
            );
            w["created_by"]["id"] = w["originator"].clone();
            if let Some(ws) = path.split('/').find(|s| s.starts_with("wsp_")) {
                w["workspace_id"] = json!(ws);
            }
            w
        };
        if path.ends_with("/usage") {
            assert!(req.uri().query().is_some_and(
                |q| q.contains(&format!("id={}", id("agt"))) && q.contains("by=agent")
            ));
            if !req.uri().query().is_some_and(|q| q.contains("cursor=cost")) {
                return Json(json!({"items":[],"next_cursor":"cost","counted_since":Utc::now().to_rfc3339()})).into_response();
            }
            return Json(json!({"items":[{"id":id("agt"),"name":"atlas","runs":3,"runs_of_unknown_cost":1,
              "input_tokens":2,"output_tokens":3,"spend_micros":77}],"counted_since":Utc::now().to_rfc3339()})).into_response();
        }
        let eligibility = req
            .uri()
            .query()
            .is_some_and(|q| q.contains("may_start_for="));
        if (path.ends_with("/team") || path.ends_with("/agents"))
            && self.organization_owner.load(SeqCst)
            && req
                .uri()
                .query()
                .is_some_and(|q| q.contains("may_start_for=new"))
        {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"code":"invalid_argument",
                "message":"originator_subject is required"})),
            )
                .into_response();
        }
        let target_query = path.contains("/agents/") && eligibility;
        if path.ends_with("/agents") && !eligibility {
            // Work status joins a single directory page without asking for assignment rights.
            let query = url::form_urlencoded::parse(req.uri().query().unwrap().as_bytes())
                .collect::<std::collections::HashMap<_, _>>();
            assert_eq!(query["limit"], "200");
            assert!(!query.contains_key("cursor") && !query.contains_key("originator_subject"));
            self.team_reads.fetch_add(1, SeqCst);
        } else if path.ends_with("/agents") || target_query {
            let query = req.uri().query().unwrap();
            assert!(!query.contains("originator_subject"));
            let work = url::form_urlencoded::parse(query.as_bytes())
                .find(|(k, _)| k == "may_start_for")
                .unwrap()
                .1
                .into_owned();
            self.start_queries.lock().unwrap().push(work);
            if target_query {
                assert!(!query.contains("cursor") && !query.contains("limit"));
                self.target_reads.fetch_add(1, SeqCst);
            } else {
                self.team_reads.fetch_add(1, SeqCst);
            }
            if self.team_unavailable.swap(false, SeqCst) {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            if self.team_throttled.swap(false, SeqCst) {
                return (StatusCode::SERVICE_UNAVAILABLE, [("retry-after", "35")]).into_response();
            }
        }
        if (!path.ends_with("/agents") || req.headers()["acting-as"] == runtime)
            && let Some(value) = self.part_data.lock().unwrap().get(&path)
        {
            assert_eq!(req.headers()["acting-as"], runtime);
            return Json(value.clone()).into_response();
        }
        if (path.ends_with("/runs") || path.ends_with("/asks"))
            && let Some(query) = req.uri().query()
        {
            let pages = self.ask_data.lock().unwrap();
            if query.contains("state=open")
                && let Some(page) = pages.get(&format!("{path}?state=open"))
            {
                return Json(page.clone()).into_response();
            }
            if let Some((_, cursor)) =
                url::form_urlencoded::parse(query.as_bytes()).find(|(key, _)| key == "cursor")
                && let Some(page) = pages.get(&format!("{path}?cursor={cursor}"))
            {
                assert_eq!(req.headers()["acting-as"], id("agt"));
                assert_eq!(req.headers()["acting-run"], id("run"));
                return Json(page.clone()).into_response();
            }
        }
        if let Some(value) = self.ask_data.lock().unwrap().get(&path) {
            assert_eq!(req.headers()["acting-as"], id("agt"));
            if path.contains("/asks/")
                && self
                    .move_ask_on_read
                    .try_update(SeqCst, SeqCst, |n| n.checked_sub(1))
                    == Ok(1)
            {
                let mut moved = value.clone();
                moved["revision"] = json!(2);
                moved["to"] = json!({"type":"member","id":self.owner_member()});
                return Json(moved).into_response();
            }
            if path.ends_with("/work-items") {
                let query = req.uri().query().unwrap_or_default();
                self.work_queries.lock().unwrap().push(query.into());
            }
            return Json(value.clone()).into_response();
        }
        if path.ends_with("/agents") || target_query {
            assert_eq!(req.headers()["acting-as"], id("agt"));
            let now = Utc::now().to_rfc3339();
            let mut agents:Vec<_>=(1..=2).map(|i|{
                let foreign=i==2 && self.foreign_target.load(SeqCst);
                let open=if i==2 {self.open_target.load(SeqCst)}else{self.shared.load(SeqCst)};
                let owner = if i==2 && self.organization_target.load(SeqCst){json!({"type":"workspace"})}
                    else{json!({"type":"member","id":if foreign{format!("mem_{:026}",2)}else{self.owner_member()}})};
                let archived = i==2 && self.stopped_target.load(SeqCst);
                let paused = i==2 && self.paused_target.load(SeqCst);
                let disconnected = i==2 && self.disconnected_target.load(SeqCst);
                let offline = i==2 && self.offline_target.load(SeqCst);
                let obstacles=if archived{vec!["archived"]}else if foreign && !open {vec!["giver"]}
                    else if paused {vec!["paused"]}else if disconnected {vec!["disconnected"]}else if offline {vec!["offline"]}else{vec![]};
                json!({"id":format!("agt_{i:026}"),"revision":1,"runtime_id":runtime,"external_id":"private",
                    "owner":owner,"access":if open{"workspace"}else{"owner"},"enabled":!paused && !archived,
                    "state":if archived{"archived"}else if paused{"paused"}else{"active"},
                    "name":"agent","description":"","active_runs":0,"max_concurrent_runs":1,
                    "capabilities":[],"skills":[],"created_at":now,"updated_at":now,
                    "supports":if self.returns_values.load(SeqCst){json!(["expected_values"])}else{json!([])},
                    "last_seen_at":"2023-01-01T12:00:00Z",
                    "may_start":{"allowed":!archived && (!foreign || open),"obstacles":obstacles}})
            }).collect();
            if target_query {
                let Some(mut agent) = agents
                    .into_iter()
                    .find(|a| path.ends_with(a["id"].as_str().unwrap()))
                else {
                    return StatusCode::NOT_FOUND.into_response();
                };
                if self.omit_decision.load(SeqCst) {
                    agent.as_object_mut().unwrap().remove("may_start");
                }
                return Json(agent).into_response();
            }
            if !eligibility {
                for agent in &mut agents {
                    agent.as_object_mut().unwrap().remove("may_start");
                }
            }
            return Json(json!({"items":agents})).into_response();
        }
        if path.ends_with("/departments") {
            return Json(json!({"items":[]})).into_response();
        }
        if path.ends_with("/team") {
            let agents:Vec<_>=(1..=25).map(|i| json!({"id":format!("agt_{i:026}"),"name":"Agent","revision":1,"runtime_id":runtime,
            "runtime_name":"local","external_id":"private","state":"active","enabled":true,"connected":i!=2 || !self.disconnected_target.load(SeqCst),
            "department_count":0,"department_ids":[],"capabilities":[],"active_runs":1,"max_concurrent_runs":1})).collect();
            return Json(json!({"agents":agents,"departments":[],"as_of":"0000000000000000001","partial":false})).into_response();
        }
        let fence = self.fence.load(SeqCst).max(1);
        let run_id = goal.as_ref().map_or_else(
            || format!("run_{fence:026}"),
            |g| g["run_id"].as_str().unwrap().to_owned(),
        );
        let mut active = run(runtime);
        if let Some(goal) = &goal {
            active["work_item_id"] = goal["id"].clone();
        }
        if self.reporter.load(SeqCst) {
            active["spend_reporter"] = json!("external");
        }
        active["id"] = json!(run_id);
        active["fence"] = json!(fence);
        let headers = req.headers();
        let other = format!("agt_{:026}", 2);
        if path.ends_with(&id("agt")) || path.ends_with(&other) {
            let now = Utc::now().to_rfc3339();
            let owner = if path.ends_with(&other) && self.foreign_target.load(SeqCst) {
                format!("mem_{:026}", 2)
            } else {
                self.owner_member()
            };
            let external = path.ends_with(&other);
            let open = if external {
                self.open_target.load(SeqCst)
            } else {
                self.shared.load(SeqCst)
            };
            let owner = if (external && self.organization_target.load(SeqCst))
                || (!external && self.organization_owner.load(SeqCst))
            {
                json!({"type":"workspace"})
            } else {
                json!({"type":"member","id":owner})
            };
            let enabled =
                !(self.switch_off_now.load(SeqCst) || external && self.stopped_target.load(SeqCst));
            let archived = !external && self.archived_agent.load(SeqCst);
            if !external && self.switch_after_read.swap(false, SeqCst) {
                self.switch_off_now.store(true, SeqCst);
            }
            let paused = !external && self.paused_creator.load(SeqCst);
            return Json(json!({"id":if path.ends_with(&other){other}else{id("agt")},"runtime_id":runtime,"revision":1,
                "external_id":self.agent.lock().unwrap().clone(),"name":"agent","description":"",
                "removed":(archived && self.removed_agent.load(SeqCst)).then(||json!({"at":now,"on_restore":"active"})),
                "owner":owner,"access":if open {"workspace"}else{"owner"},"state":if archived {"archived"}else if paused {"paused"}else{"active"},"enabled":enabled,
                "max_concurrent_runs":self.max_concurrent_runs.load(SeqCst).max(1),"active_runs":0,"capabilities":[],"skills":[],"created_at":now,"updated_at":now})).into_response();
        }
        if path.ends_with("/resume") {
            assert_eq!(headers["acting-as"], runtime);
            self.resume_keys
                .lock()
                .unwrap()
                .push(headers["idempotency-key"].to_str().unwrap().to_owned());
            let request: Value =
                serde_json::from_slice(&axum::body::to_bytes(req.into_body(), 4096).await.unwrap())
                    .unwrap();
            self.resumes.lock().unwrap().push(request);
            match self.resume_status.swap(0,SeqCst) {
                503 => return StatusCode::SERVICE_UNAVAILABLE.into_response(),
                409 => return (StatusCode::CONFLICT,Json(json!({"type":"about:blank","title":"Stale","status":409,"detail":"","code":"stale_fence","request_id":"test"}))).into_response(),
                _ => {}
            }
            let mut item = work();
            item["status"] = json!("queued");
            return Json(item).into_response();
        }
        if req.method() == reqwest::Method::GET
            && path.ends_with(&format!("wrk_{:026}", 3))
            && self.ancestor.lock().unwrap().is_some()
        {
            let ancestor = self.ancestor.lock().unwrap().clone().unwrap();
            if headers["acting-as"] != runtime || ancestor.is_null() {
                return StatusCode::NOT_FOUND.into_response();
            }
            self.ancestor_reads.fetch_add(1, SeqCst);
            return Json(ancestor).into_response();
        }
        if path.ends_with("/heartbeat")
            && let Some(n) = path.split('/').find_map(|p| p.strip_prefix("run_"))
            && n.parse::<usize>().unwrap() >= 100
        {
            assert_eq!(headers["acting-as"], format!("agt_{n}"));
            assert_eq!(headers["fencing-token"], "1");
            self.beats.fetch_add(1, SeqCst);
            active["id"] = json!(format!("run_{n}"));
            active["work_item_id"] = json!(format!("wrk_{n}"));
            active["holder"]["id"] = json!(format!("agt_{n}"));
            return Json(active).into_response();
        }
        assert_eq!(headers["acting-as"], id("agt"));
        let key = headers
            .get("idempotency-key")
            .map(|v| v.to_str().unwrap().to_string());
        if req.method() == reqwest::Method::POST
            && (path.ends_with("/asks") || path.ends_with("/guidance"))
        {
            let run = headers
                .get("acting-run")
                .map(|x| x.to_str().unwrap().to_string());
            let item = path.split('/').find(|s| s.starts_with("wrk_"));
            let mut body: Value =
                serde_json::from_slice(&axum::body::to_bytes(req.into_body(), 8192).await.unwrap())
                    .unwrap();
            body["held"] = json!(run);
            body["item"] = json!(item);
            self.messages
                .lock()
                .unwrap()
                .push((key.unwrap(), body.clone()));
            if path.ends_with("/guidance") && self.closed_guidance.swap(false, SeqCst) {
                return (StatusCode::CONFLICT, Json(json!({
                    "type":"about:blank","title":"Closed","status":409,"detail":"","code":"invalid_state",
                    "conflict":{"status":"completed"},"request_id":"test","run_ended":false}))).into_response();
            }
            if self.paused_question.swap(false, SeqCst) {
                return (StatusCode::CONFLICT, Json(json!({
                    "type":"about:blank","title":"Paused","status":409,"detail":"","code":"invalid_state",
                    "conflict":{"status":"paused"},"request_id":"test","run_ended":false}))).into_response();
            }
            match self.refused.swap(0,SeqCst) {
                503=>return StatusCode::SERVICE_UNAVAILABLE.into_response(),
                status @ (403|409)=>return (StatusCode::from_u16(status as u16).unwrap(),Json(json!({
                    "type":"about:blank","title":"Refused","status":status,"detail":"","code":if status==403{"forbidden"}else{"limit_reached"},"limit":self.named_limit.swap(false,SeqCst).then_some("messages"),"request_id":"test","run_ended":false}))).into_response(),
                _=>{}
            }
            if path.ends_with("/guidance") {
                let to = if body["to"] == "requester" {
                    json!(format!("agt_{:026}", 2))
                } else {
                    Value::Null
                };
                return (
                    StatusCode::CREATED,
                    Json(
                        json!({"id":id("gdn"),"work_item_id":item,"from":party(),"to":to,
                    "text":body["text"],"state":"pending","created_at":Utc::now().to_rfc3339()}),
                    ),
                )
                    .into_response();
            }
            let to = body
                .get("to")
                .cloned()
                .unwrap_or_else(|| json!({"type":"agent","id":format!("agt_{:026}",2)}));
            let mut questions = self.ask_data.lock().unwrap();
            let first = format!("/v1/workspaces/{}/asks/{}", id("wsp"), id("ask"));
            let ask = if questions
                .get(&first)
                .is_some_and(|q| q["state"] == "answered")
            {
                format!("ask_{:026}", 2)
            } else {
                id("ask")
            };
            let question = json!({"id":ask,"revision":1,"work_item_id":item,"from":party(),
                "to":to,"state":"open","body":{"kind":"question","text":body["text"],"choices":[]},"created_at":Utc::now().to_rfc3339()});
            questions.insert(
                format!("/v1/workspaces/{}/asks/{ask}", id("wsp")),
                question.clone(),
            );
            if self.uncertain.swap(false, SeqCst) {
                return (StatusCode::CREATED, "{").into_response();
            }
            return (StatusCode::CREATED, Json(question)).into_response();
        }
        if path.ends_with("/work-items") && req.method() == reqwest::Method::GET {
            self.lists.fetch_add(1, SeqCst);
            let query = req.uri().query().unwrap();
            if !query.contains("parent_id=") {
                self.work_queries.lock().unwrap().push(query.into());
                if query.contains("q=T-1")
                    && query.contains("involves_id=")
                    && let Some(later) = self
                        .ask_data
                        .lock()
                        .unwrap()
                        .get(&format!("{path}/involved"))
                {
                    return Json(if query.contains("cursor=proof") {
                        later.clone()
                    } else {
                        json!({"items":[],"next_cursor":"proof"})
                    })
                    .into_response();
                }
                let status = url::form_urlencoded::parse(query.as_bytes())
                    .find(|(name, _)| name == "status")
                    .map(|(_, s)| s)
                    .unwrap_or_default();
                return Json(
                    self.ask_data
                        .lock()
                        .unwrap()
                        .get(&format!("{path}/{status}"))
                        .cloned()
                        .unwrap_or_else(|| json!({"items":[]})),
                )
                .into_response();
            }
            if !query.contains("cursor=parts") {
                return Json(json!({"items":[],"next_cursor":"parts"})).into_response();
            }
            if let Some(page) = self.ask_data.lock().unwrap().get(&format!("{path}/parts")) {
                return Json(page.clone()).into_response();
            }
            let mut child = work();
            child["id"] = json!(format!("wrk_{:026}", 2));
            child["parent_id"] = json!(id("wrk"));
            child["depth"] = json!(1);
            return Json(json!({"items":[child]})).into_response();
        }
        if path.ends_with("/work-items") {
            let acting_run = headers.get("acting-run").cloned();
            let request: Value = serde_json::from_slice(
                &axum::body::to_bytes(req.into_body(), 128 * 1024)
                    .await
                    .unwrap(),
            )
            .unwrap();
            let key = key.unwrap();
            self.created
                .lock()
                .unwrap()
                .push((key.clone(), request.clone()));
            let reply = self.create_status.swap(0, SeqCst);
            if reply == 401 {
                return StatusCode::UNAUTHORIZED.into_response();
            }
            if let Some(stored) = self.stored.lock().unwrap().get(&key) {
                return (StatusCode::CREATED, Json(stored.clone())).into_response();
            }
            if self.uncertain.swap(false, SeqCst) {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            let mut item = work();
            if request["follows_id"].is_string()
                && self.created.lock().unwrap().len() > limits::FOLLOW_UPS as usize + 1
            {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({"type":"about:blank","title":"Refused","status":409,
                    "detail":"","code":"limit_reached","request_id":"test","run_ended":false})),
                )
                    .into_response();
            }
            item["created_by"] = party();
            item["creator_ref"] = request["creator_ref"].clone();
            item["assignee"] = request["assignee"].clone();
            if let Some(source) = request["follows_id"].as_str() {
                item["follows_id"] = json!(source);
                let n = self.created.lock().unwrap().len();
                item["id"] = json!(format!("wrk_{n:026}"));
                item["root_id"] = item["id"].clone();
            }
            item["status"] = json!("queued");
            if let Some(parent) = request.get("parent_id").filter(|v| !v.is_null()) {
                assert_eq!(acting_run.unwrap(), run_id);
                let n = self.stored.lock().unwrap().len() + 2;
                item["id"] = json!(format!("wrk_{n:026}"));
                item["parent_id"] = parent.clone();
                item["depth"] = json!(1);
                if self.ancestor.lock().unwrap().is_some() {
                    item["root_id"] = json!(format!("wrk_{:026}", 3));
                    item["depth"] = json!(2);
                }
            }
            let mut stored = self.stored.lock().unwrap();
            if request.get("parent_id").is_none_or(Value::is_null) {
                if request["follows_id"].is_null() && !stored.is_empty() {
                    let n = stored.len() + 1;
                    item["id"] = json!(format!("wrk_{n:026}"));
                    item["root_id"] = item["id"].clone();
                    item["key"] = json!(format!("T-{n}"));
                }
                self.returned
                    .lock()
                    .unwrap()
                    .get_or_insert_with(|| item.clone());
            }
            stored.insert(key, item.clone());
            if reply == 201 {
                // The write committed, but the client cannot decode the response.
                return (StatusCode::CREATED, "{").into_response();
            }
            return (StatusCode::CREATED, Json(item)).into_response();
        }
        if path.contains("/asks/") && req.method() == reqwest::Method::POST {
            let (resource, action) = path.rsplit_once('/').unwrap();
            let mut ask = self.ask_data.lock().unwrap()[resource].clone();
            let rev = ask["revision"].as_u64().unwrap();
            let original = if action == "answer"
                && ask["pass_reason"] == "agent_stopped"
                && ask["escalated_from"] == party()
                && ask["to"]["type"] == "member"
            {
                rev - 1
            } else {
                rev
            };
            assert_eq!(headers["if-match"], format!("\"{original}\""));
            assert!(!headers.contains_key("acting-run"));
            let mut body: Value = serde_json::from_slice(
                &axum::body::to_bytes(req.into_body(), 32768).await.unwrap(),
            )
            .unwrap();
            body["key"] = json!(key.unwrap());
            body["revision"] = json!(original);
            let mut writes = self.ask_writes.lock().unwrap();
            let duplicate = self.independent_reviews.load(SeqCst)
                && body["answer"]["kind"] == "routing"
                && writes.iter().any(|w| {
                    w["key"] != body["key"] && w["answer"]["assignee"] == body["answer"]["assignee"]
                });
            writes.push(body.clone());
            drop(writes);
            if duplicate {
                return (
                    StatusCode::CONFLICT,
                    Json(
                        json!({"type":"about:blank","title":"With another reviewer","status":409,
                        "code":"not_independent","detail":"","request_id":"test"}),
                    ),
                )
                    .into_response();
            }
            let status = self.ask_status.swap(0, SeqCst);
            if status == 400 {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(
                        json!({"type":"about:blank","title":"Invalid request","status":400,
                        "code":"invalid_request","detail":"Unknown field","request_id":"test"}),
                    ),
                )
                    .into_response();
            }
            if status == 409 {
                return self.stopped_response();
            }
            if status == 412 {
                return (
                    StatusCode::PRECONDITION_FAILED,
                    Json(json!({
                        "type":"about:blank","title":"Moved","status":412,"detail":"",
                        "code":"revision_mismatch","request_id":"test"
                    })),
                )
                    .into_response();
            }
            if status != 0 && status != 200 {
                return StatusCode::from_u16(status as u16).unwrap().into_response();
            }
            ask["revision"] = json!(rev + 1);
            match action {
                "answer" => {
                    assert!(body.get("reason").is_none());
                    ask["state"] = json!("answered");
                    ask["answer"] = body["answer"].clone();
                    ask["answered_by"] = party();
                }
                "pass" => {
                    assert!(body.get("answer").is_none());
                    ask["pass_reason"] = body["reason"].clone();
                    if status == 200 {
                        ask["state"] = json!("canceled");
                    } else {
                        ask["escalated_from"] = party();
                        ask["to"] = json!({"type":"member","id":id("mem")});
                    }
                }
                _ => panic!("unexpected workspace answer operation"),
            }
            return Json(ask).into_response();
        }
        if path.contains("/asks/") {
            return Json(json!({"id":id("ask"),"revision":1,"work_item_id":id("wrk"),"from":party(),
                "to":{"type":"member","id":id("mem")},"body":{"kind":"question","text":"Which option?","choices":["left","right"]},
                "state":"open","created_at":Utc::now().to_rfc3339()})).into_response();
        }
        if path
            .rsplit('/')
            .next()
            .is_some_and(|s| s.starts_with("wrk_"))
        {
            if !self.expected.lock().unwrap().is_empty() {
                assert_eq!(headers["acting-run"], run_id);
            }
            return Json(self.returned.lock().unwrap().clone().unwrap_or_else(work))
                .into_response();
        }
        if path.ends_with("/claim") {
            *self.claimed_at.lock().unwrap() = Some(tokio::time::Instant::now());
            self.claims.lock().unwrap().push(key.unwrap());
            let request: Value =
                serde_json::from_slice(&axum::body::to_bytes(req.into_body(), 4096).await.unwrap())
                    .unwrap();
            assert_eq!(
                request,
                json!({"lease_seconds":120,"accepts_guidance":true})
            );
            let status = StatusCode::from_u16(self.status.load(SeqCst) as u16)
                .unwrap_or(StatusCode::CREATED);
            if status == StatusCode::CONFLICT {
                return self.stopped_response();
            }
            let mut item = work();
            if self.discussion.linked.load(SeqCst) {
                item["input"] = json!({"topic_id":discussion::topic()});
            }
            if let Some(goal) = self.claim_goal.lock().unwrap().as_ref() {
                item["goal"] = json!(goal);
            }
            item["expected_values"] = json!(*self.expected.lock().unwrap());
            item["run_id"] = json!(run_id);
            item["fence"] = json!(fence);
            item["parent_id"] = json!(*self.parent.lock().unwrap());
            if let Some(actor) = self.creator.lock().unwrap().clone() {
                item["created_by"] = actor;
            }
            return (status,Json(json!({"run":active,"work_item":item,"inherited_resources":[],
                "skills":[],"peers":self.peers.lock().unwrap().clone(),"agent_resources":[],"related":self.related.lock().unwrap().clone(),"asks":self.briefing_asks.lock().unwrap().clone(),"comments":self.discussion.briefing.lock().unwrap().clone(),
                "continuation":self.checkpoint.lock().unwrap().clone(),"guidance":self.briefing.lock().unwrap().clone(),"earlier_runs":self.earlier.lock().unwrap().clone()}))).into_response();
        }
        let mut message = json!({"id":id("gdn"),"from":{"type":"member","id":id("mem")},"work_item_id":id("wrk"),
            "text":"Additional data","state":"pending","created_at":Utc::now().to_rfc3339()});
        if self.addressed.load(SeqCst) {
            let n = self.guidance_sequence.load(SeqCst).max(1);
            message["id"] = json!(format!("gdn_{n:026}"));
            message["to"] = json!(id("agt"));
            message["from"] = json!({"type":"agent","id":format!("agt_{:026}",2)});
            if path.contains(&format!("wrk_{:026}", 2)) {
                message["work_item_id"] = json!(format!("wrk_{:026}", 2));
            }
            message["from_work_item_id"] = message["work_item_id"].clone();
            if path.ends_with("/take") {
                assert!(
                    headers.get("acting-run").is_none() && headers.get("fencing-token").is_none()
                );
                self.taken.fetch_add(1, SeqCst);
                message["state"] = json!("taken");
                return Json(message).into_response();
            }
        }
        if path.ends_with("/guidance") {
            self.reads.fetch_add(1, SeqCst);
            let messages = self.live.lock().unwrap().clone();
            return Json(if messages.is_empty() {
                json!({"items":[message]})
            } else {
                json!({"items":messages})
            })
            .into_response();
        }
        if path.ends_with("/take") {
            assert_eq!(headers["acting-run"], run_id);
            if let Some(m) = self
                .live
                .lock()
                .unwrap()
                .iter()
                .find(|m| path.contains(m["id"].as_str().unwrap()))
            {
                message = m.clone();
            }
            self.taken.fetch_add(1, SeqCst);
            message["state"] = json!("taken");
            message["taken_by"] = json!(run_id);
            return Json(message).into_response();
        }
        assert_eq!(headers["fencing-token"], fence.to_string());
        if path.ends_with("/heartbeat") {
            self.beats.fetch_add(1, SeqCst);
            let bytes = axum::body::to_bytes(req.into_body(), 8192).await.unwrap();
            self.heartbeat_bodies
                .lock()
                .unwrap()
                .push(serde_json::from_slice(&bytes).unwrap());
            if self.heartbeat_unavailable.swap(false, SeqCst) {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            let mut r = active;
            if self.ended.load(SeqCst) || self.stopped.load(SeqCst) {
                r["state"] = json!("revoked")
            }
            return Json(r).into_response();
        }
        let request: Value =
            serde_json::from_slice(&axum::body::to_bytes(req.into_body(), 8192).await.unwrap())
                .unwrap();
        if path.ends_with("/pause") {
            *self.checkpoint.lock().unwrap() = request.get("continuation").cloned();
        }
        self.finish_paths.lock().unwrap().push(path.clone());
        self.finishes
            .lock()
            .unwrap()
            .push((key.unwrap(), request.clone()));
        if self.invalid_result.swap(false, SeqCst) {
            return (StatusCode::BAD_REQUEST,Json(json!({"type":"about:blank","title":"Invalid request",
                "code":"invalid_request","detail":"Do not show this detail","status":400,"request_id":"request",
                "errors":[{"field":"/result/output/values/amount","message":"must be a number"}]}))).into_response();
        }
        if self.open_children.swap(false, SeqCst) {
            return (StatusCode::CONFLICT,Json(json!({"type":"about:blank","title":"Open children",
                "code":"open_children","detail":"Child is open","status":409,"request_id":"request"}))).into_response();
        }
        if self.finish_unavailable.swap(false, SeqCst) {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        let mut item = work();
        if path.ends_with("/pause") {
            item["status"] = json!("waiting");
            item["waiting_for"] = request["until"].clone();
            if self.early_answer.load(SeqCst) {
                questions::answer(self);
                item["status"] = json!("queued");
                item.as_object_mut().unwrap().remove("waiting_for");
            }
        }
        if self.wrong_finish_item.swap(false, SeqCst) {
            item["id"] = json!(format!("wrk_{:026}", 2));
        }
        Json(item).into_response()
    }
}

pub(in crate::services::guild) async fn push(state: &AppState, n: u64, kind: &str, data: Value) {
    signed(state, n, kind, data, false).await
}
async fn signed(state: &AppState, n: u64, kind: &str, data: Value, member: bool) {
    let ws = data["work_item"]["workspace_id"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| id("wsp"));
    let subject = data["work_item"]["id"]
        .as_str()
        .or_else(|| data["work_item_id"].as_str())
        .or_else(|| {
            (kind.starts_with("ask.") || kind == "workspace.updated")
                .then(|| data["id"].as_str())
                .flatten()
        })
        .map(str::to_owned)
        .unwrap_or_else(|| id("wrk"));
    let bytes = serde_json::to_vec(&json!([{
        "id":format!("evt_{n:026}"),"type":kind,"source":format!("/v1/workspaces/{ws}"),
        "subject":subject,"workspaceid":ws,"specversion":"1.0","sequence":format!("{n:019}"),
        "actortype":if member {"member"}else{"system"},"actorid":member.then(||id("mem")),"time":"2026-12-23T01:00:00Z","datacontenttype":"application/json",
        "dataschema":format!("{SCHEMA_BASE}/{kind}.json"),"data":data
    }]))
    .unwrap();
    let config = state.guild.as_ref().unwrap();
    let timestamp = Utc::now().timestamp();
    let delivery = id("dlv");
    let signature = config.signing_secrets[0].sign(&delivery, timestamp, &bytes);
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(ID_HEADER, delivery.parse().unwrap());
    headers.insert(TIMESTAMP_HEADER, timestamp.into());
    headers.insert(SIGNATURE_HEADER, signature.parse().unwrap());
    assert!(
        guild::ingress::receive(&state.db, config, &headers, &bytes)
            .await
            .is_ok()
    );
}
pub(in crate::services::guild) async fn notice(state: &AppState, seq: u64, stopped: bool) {
    let mut data = json!({"id":id("wsp"),"revision":seq,"state":"active","fields":["stopped"]});
    if stopped {
        data["stopped"] = json!(true);
    }
    push(state, seq, "workspace.updated", data).await;
}

async fn offer(state: &AppState) {
    push(
        state,
        1,
        "work_item.offered",
        json!({"work_item":work(),"offer":1,"candidates":[party()]}),
    )
    .await;
}
async fn guidance(state: &AppState) {
    push(
        state,
        2,
        "guidance.sent",
        json!({"id":id("gdn"),"run_id":id("run"),"state":"pending","work_item_id":id("wrk")}),
    )
    .await;
}

// Bracket writes using the clock that supplies MongoDB's $$NOW.
async fn database_time(db: &Database) -> DateTime {
    *db.run_command(doc! {"hello":1})
        .await
        .unwrap()
        .get_datetime("localTime")
        .unwrap()
}

async fn acquire(state: &AppState) -> Run {
    store::acquire(&state.db, &state.guild.as_ref().unwrap().runtime_id)
        .await
        .unwrap()
        .unwrap()
}

#[derive(Default)]
pub(in crate::services::guild) struct Driver {
    pub(in crate::services::guild) questions: Mutex<Vec<(String, String, String)>>,
    pub(in crate::services::guild) reports: Mutex<Vec<String>>,
    pub(in crate::services::guild) guidance: Mutex<Vec<String>>,
    pub(in crate::services::guild) starts: AtomicUsize,
    pub(in crate::services::guild) steers: AtomicUsize,
    finish_before_dispatch: Mutex<Option<AssistantConversation>>,
    restart_before_correction: Mutex<Option<Value>>,
    check_discussion: Option<(bool, String)>,
    started: tokio::sync::Notify,
    steered: tokio::sync::Notify,
}
impl Driver {
    fn assert_edited_turn(&self) {
        let reports = self.reports.lock().unwrap();
        let (_, data) = reports.last().unwrap().split_once('\n').unwrap();
        let turn: Value = serde_json::from_str(data).unwrap();
        assert_eq!(turn["work"]["goal"], "Compare the new totals");
        assert!(
            turn["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["message"] == "Include the adjustment")
        );
    }

    pub(in crate::services::guild) fn paired(modern: bool, comment: String) -> Self {
        Self {
            check_discussion: Some((modern, comment)),
            ..Default::default()
        }
    }
}
#[async_trait::async_trait]
impl Engine for Driver {
    async fn question(
        &self,
        _state: &AppState,
        _thread: &AssistantConversation,
        origin: &assistant_conversation::ChannelOrigin,
        text: &str,
        receipt: &str,
    ) {
        self.questions.lock().unwrap().push((
            origin.nyxbot_channel_id.clone(),
            text.to_owned(),
            receipt.to_owned(),
        ));
    }
    async fn deliver(
        &self,
        state: &AppState,
        link: &crate::models::guild_link::Link,
        admission: crate::services::guild::requester::Admission,
        text: String,
    ) -> AppResult<bool> {
        let mut start = crate::handlers::assistant_team::event_turn(&link.conversation_id);
        start.agent_id = Some(link.agent_id.clone());
        start.text = text;
        start.guild = Some(crate::services::guild::Start::Return(Box::new(admission)));
        let thread = Box::pin(engine::begin_turn(
            &state.db,
            &link.user_id,
            &start,
            &state.encryption_keys,
        ))
        .await?;
        self.reports
            .lock()
            .unwrap()
            .push(engine::turn_input(&thread, &start));
        self.starts.fetch_add(1, SeqCst);
        Ok(true)
    }
    async fn guide(
        &self,
        state: &AppState,
        link: &crate::models::guild_link::Link,
        turn: &str,
        admission: crate::services::guild::requester::Admission,
        text: String,
    ) -> AppResult<bool> {
        let key = format!("guild-{}", admission.input.receipt_id);
        let receipt = steering::reserve_input(
            &state.db,
            &link.user_id,
            &link.conversation_id,
            turn,
            &key,
            &text,
            None,
            Some((steering::WorkspaceInput::Return(admission), 20)),
        )
        .await?;
        if let steering::Admission::Dispatch(m) = receipt {
            let finish = self.finish_before_dispatch.lock().unwrap().take();
            if let Some(thread) = finish {
                Box::pin(modes::finish_model(&state.db, &thread, "Waiting")).await;
                steering::requester_before_dispatch(&state.db, &m).await?;
                panic!("settled execution should reject the post-reservation read");
            }
            self.guidance.lock().unwrap().push(text);
            assert_eq!(m.role, "event");
            assert!(m.author.is_none());
            steering::settle(&state.db, &m, "applied", None, 200).await?;
            self.steers.fetch_add(1, SeqCst);
            return Ok(true);
        }
        Ok(false)
    }
    async fn start(
        &self,
        state: &AppState,
        row: &Run,
        claim: ClaimInput,
        text: String,
    ) -> AppResult<bool> {
        let mut start = crate::handlers::assistant_team::event_turn("");
        start.origin = assistant_conversation::TurnOrigin::Trigger;
        start.conversation_id = row.conversation_id.clone();
        start.agent_id = Some(row.agent_id.clone());
        start.note = claim
            .decision
            .clone()
            .or_else(|| claim.part_notice.map(str::to_owned));
        start.title = Some("Workspace task".into());
        start.text = text;
        if claim.correction() {
            let restart = self.restart_before_correction.lock().unwrap().take();
            if let Some(event) = restart {
                Box::pin(push(state, 12, "work_item.moved", event)).await;
            }
        }
        start.guild = Some(crate::services::guild::Start::Worker(Box::new(claim)));
        let thread = Box::pin(engine::begin_turn(
            &state.db,
            &row.user_id,
            &start,
            &state.encryption_keys,
        ))
        .await?;
        self.reports
            .lock()
            .unwrap()
            .push(engine::turn_input(&thread, &start));
        if let Some((modern, comment)) = &self.check_discussion {
            let directory = Directory::connect(state).await.ok().unwrap();
            let data = Box::pin(comments::older(
                row,
                &directory,
                &json!({"item":row.item,"q":"here","from_comment_id":comment}),
            ))
            .await
            .unwrap();
            assert_eq!(data["search_applied"], *modern);
            assert_eq!(data["comments"][0]["text"], "Look here");
        }
        self.starts.fetch_add(1, SeqCst);
        self.started.notify_one();
        assert_eq!(thread.guild_run_id.as_ref(), Some(&row.id));
        assert!(
            thread
                .active_turn
                .as_ref()
                .unwrap()
                .trigger_run_id
                .is_none()
        );
        Ok(true)
    }
    async fn steer(
        &self,
        state: &AppState,
        row: &Run,
        input: crate::models::guild_turn::Input,
        text: String,
    ) -> AppResult<bool> {
        self.reports.lock().unwrap().push(text.clone());
        let key = format!("guild-{}", input.receipt_id);
        let receipt = steering::reserve_input(
            &state.db,
            &row.user_id,
            row.conversation_id.as_ref().unwrap(),
            row.turn_id.as_ref().unwrap(),
            &key,
            &text,
            None,
            Some((steering::WorkspaceInput::Worker(input), 20)),
        )
        .await?;
        match receipt {
            steering::Admission::Dispatch(message) => {
                assert_eq!(message.role, "event");
                assert!(message.author.is_none());
                self.steers.fetch_add(1, SeqCst);
                steering::settle(&state.db, &message, "applied", None, 200).await?;
                self.steered.notify_one();
                Ok(true)
            }
            steering::Admission::Replay(m) => Ok(m.steering.unwrap().outcome == "applied"),
            _ => Ok(false),
        }
    }
}

async fn ready(state: &AppState) -> (Run, remote::Session) {
    let db = &state.db;
    let runtime = &state.guild.as_ref().unwrap().runtime_id;
    offer(state).await;
    offer(state).await;
    let (a, b) = tokio::join!(store::acquire(db, runtime), store::acquire(db, runtime));
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_ne!(a.is_some(), b.is_some());
    let row = store::reserve(db, &a.or(b).unwrap())
        .await
        .unwrap()
        .unwrap();
    let directory = Directory::connect(state).await.ok().unwrap();
    assert!(matches!(
        remote::eligible(db, &row, &directory).await.unwrap(),
        remote::Eligibility::Ready
    ));
    let row = remote::claim(state, db, &row, &directory)
        .await
        .unwrap()
        .unwrap();
    let session = remote::Session::resume(state, db, &row)
        .await
        .unwrap()
        .unwrap();
    (row, session)
}

async fn start(
    state: &AppState,
    driver: &Driver,
    row: &Run,
    session: &remote::Session,
) -> (Run, AssistantConversation) {
    let db = &state.db;
    assert!(
        Box::pin(input::start(state, db, row, session, driver))
            .await
            .unwrap()
    );
    driver.started.notified().await;
    let current = jobs(db).find_one(store::local(row)).await.unwrap().unwrap();
    assert_eq!(current.phase, "running");
    assert!(current.sealed.is_none() && current.admitted_at.is_some());
    let thread = engine::get(db, &row.user_id, current.conversation_id.as_ref().unwrap())
        .await
        .unwrap();
    (current, thread)
}
pub(in crate::services::guild) async fn response(db: &Database, thread: &AssistantConversation) {
    assert!(
        steering::set_running_response(
            db,
            thread,
            Some(&assistant_conversation::RunningResponse {
                credential_api_key_id: thread.credential_api_key_id.clone(),
                session_id: "test-session".into(),
                response_id: "test-response".into(),
            })
        )
        .await
        .unwrap()
    );
}

#[tokio::test]
async fn switching_off_after_claim_prevents_the_next_turn() {
    registration::TEST_READY
        .scope((), async {
            let (state, _, stub, server) = guild::sync::tests::fixture().await;
            let (row, session) = ready(&state).await;
            let driver = Driver::default();
            stub.switch_off_now.store(true, SeqCst);
            Box::pin(input::start(&state, &state.db, &row, &session, &driver))
                .await
                .unwrap();
            assert_eq!(driver.starts.load(SeqCst), 0);
            let stopped = store::owned(&state.db, &row).await.unwrap();
            assert_eq!(stopped.reason.as_deref(), Some("agent_stopped"));
            remote::settle(&state, &state.db, &stopped, stopped.reason.as_deref())
                .await
                .unwrap();
            assert!(stub.finish_paths.lock().unwrap()[0].ends_with("/release"));
            let release = stub.finishes.lock().unwrap()[0].1.clone();
            assert_eq!(release["counts"], false);
            assert_eq!(
                release["reason"],
                "agent is paused or switched off. The work goes on when it is switched on again."
            );
            server.abort();
            state.db.drop().await.unwrap();
        })
        .await;
}

#[tokio::test]
async fn only_201_admits_and_changed_live_access_denies_claim() {
    registration::TEST_READY.scope((),async{
        let (state,_,stub,server)=guild::sync::tests::fixture().await;
        let db=&state.db;
        let driver=Driver::default();
        for status in [200,202,201]{
            stub.status.store(status,SeqCst);
            push(&state,status as u64,"work_item.offered",json!({"work_item":work(),"offer":status,"candidates":[party()]})).await;
            let row=acquire(&state).await;
            if status==201{
                db.collection::<Document>("feature_flag_overrides").update_one(doc!{"_id":crate::services::feature_flag_service::ASSISTANT_GUILD_FLAG_KEY},doc!{"$set":{"enabled":false}}).await.unwrap();
            }
            let mut wake=state.guild.as_ref().unwrap().wake.subscribe();
            Box::pin(drive(&state,db,row,&driver,&mut wake)).await.unwrap();
        }
        assert_eq!(stub.claims.lock().unwrap().len(),2);
        assert_eq!(driver.starts.load(SeqCst),0);
        server.abort();db.drop().await.unwrap();
    }).await;
}

#[tokio::test]
async fn duplicate_offer_input_before_response_and_fenced_settlement() {
    registration::TEST_READY.scope((),async {
        let (state,owner,stub,server)=guild::sync::tests::fixture().await;
        let db=&state.db;
        let (held,session)=ready(&state).await;
        guidance(&state).await;
        let driver=Driver::default();
        let (row,thread)=start(&state,&driver,&held,&session).await;
        assert_eq!(row.delivered,vec![id("gdn")]);
        assert_eq!(stub.taken.load(SeqCst),0);
        assert_eq!(stub.claims.lock().unwrap().len(),1);
        assert!(db.collection::<Document>(crate::models::assistant_message::COLLECTION_NAME)
            .find_one(doc!{"conversation_id":&thread.id,"role":"event","text":{"$regex":"Additional data"}}).await.unwrap().is_some());
        response(db,&thread).await;
        input::deliver(&state,db,&row,&session,&driver).await.unwrap();
        assert_eq!(stub.taken.load(SeqCst),1);
        let result=engine::TurnResult{text:"Final answer".into(),session_id:None,response_id:None,error:None};
        Box::pin(engine::finish_turn(db,&thread,&thread.credential_api_key_id,&Uuid::new_v4().to_string(),&result)).await.unwrap();
        let row=jobs(db).find_one(store::local(&row)).await.unwrap().unwrap();
        assert_eq!(row.phase,"settled");
        remote::settle(&state,db,&row,None).await.unwrap();
        assert!(acks::chat_for_conversation(db,&thread).await.ok().flatten().is_none());
        assert_eq!(stub.finishes.lock().unwrap()[0].1["result"]["summary"],"Final answer");
        assert!(row.model_label.is_none());
        assert!(stub.finishes.lock().unwrap()[0].1.get("model").is_none());
        assert_eq!(driver.starts.load(SeqCst),1);
        assert_eq!(owner,thread.user_id);
        server.abort();db.drop().await.unwrap();
    }).await
}

#[tokio::test]
async fn live_guidance_waits_for_response_and_work_has_no_webhook_floor() {
    registration::TEST_READY
        .scope((), async {
            let (state, _, stub, server) = guild::sync::tests::fixture().await;
            let db = &state.db;
            let (held, session) = ready(&state).await;
            let driver = Driver::default();
            let (row, thread) = start(&state, &driver, &held, &session).await;
            guidance(&state).await;
            guidance(&state).await;
            input::deliver(&state, db, &row, &session, &driver)
                .await
                .unwrap();
            assert_eq!(stub.reads.load(SeqCst), 0);
            response(db, &thread).await;
            input::deliver(&state, db, &row, &session, &driver)
                .await
                .unwrap();
            let current = jobs(db)
                .find_one(store::local(&row))
                .await
                .unwrap()
                .unwrap();
            input::deliver(&state, db, &current, &session, &driver)
                .await
                .unwrap();
            assert_eq!(stub.taken.load(SeqCst), 1);
            assert_eq!(stub.reads.load(SeqCst), 1);
            assert_eq!(driver.steers.load(SeqCst), 1);
            let chat = acks::chat_for_conversation(db, &thread)
                .await
                .unwrap()
                .unwrap();
            assert!(!acks::webhook_confirmation_required(&chat, false, false));
            assert!(matches!(
                acks::confirmation_needed(
                    db,
                    &chat,
                    acks::ActionFacts::of(acks::OwnerActionClass::Change),
                    false
                )
                .await,
                Ok(acks::Gate::Proceed)
            ));
            check_turn(db, &thread).await.unwrap();
            turn::lost(db, &row).await.unwrap();
            server.abort();
            db.drop().await.unwrap();
        })
        .await
}

const PRIVATE_ROLE: &str = "Use only the reviewed examples.";

fn long_roles() -> [String; 2] {
    ["Read \"A\".\n".repeat(800), "请核对。\n".repeat(1600)]
}

async fn seed_role(state: &AppState, held: &Run, text: &str) {
    use crate::models::workspace_template::{COLLECTION_NAME, Template};
    use crate::services::assistant_workspaces::setup::templates::role;

    let role = role::prepare(
        state,
        &held.user_id,
        &held.agent_id,
        &held.workspace_id,
        held.generation,
        text,
    )
    .await
    .unwrap();
    state
        .db
        .collection::<Template>(COLLECTION_NAME)
        .insert_one(role)
        .await
        .unwrap();
}

#[tokio::test]
async fn crash_before_tools_releases_and_repeats_only_on_a_new_claim() {
    repeat_after_role_change(false).await;
}

#[tokio::test]
async fn workspace_role_instructions_on_repeat_follow_a_new_share() {
    repeat_after_role_change(true).await;
}

async fn repeat_after_role_change(withdraw: bool) {
    registration::TEST_READY
        .scope((), async {
            let (state, _, stub, server) = guild::sync::tests::fixture().await;
            let db = &state.db;
            let (held, session) = ready(&state).await;
            let driver = Driver::default();
            seed_role(&state, &held, PRIVATE_ROLE).await;
            let (row, thread) = start(&state, &driver, &held, &session).await;
            store::defer(db, &row, Duration::ZERO).await.unwrap();
            let next = acquire(&state).await;
            assert!(next.epoch > row.epoch);
            assert!(store::renew(db, &row).await.is_err());
            assert!(check_turn(db, &thread).await.is_err());
            let mut wake = state.guild.as_ref().unwrap().wake.subscribe();
            Box::pin(drive(&state, db, next, &driver, &mut wake))
                .await
                .unwrap();
            assert_eq!(driver.starts.load(SeqCst), 1);
            assert_eq!(stub.finishes.lock().unwrap()[0].1["counts"], false);
            let auth = crate::test_utils::test_auth_user(&held.user_id);
            if withdraw {
                registration::withdraw(
                    &state,
                    &auth,
                    &held.agent_id,
                    held.workspace_id.clone().try_into().unwrap(),
                    held.generation,
                )
                .await
                .unwrap();
            }
            let choice = serde_json::from_value(json!({"workspace_id":held.workspace_id})).unwrap();
            registration::update(&state, &auth, &held.agent_id, Some(choice))
                .await
                .unwrap();
            assert!(guild::sync::one(&state, &held.runtime_id).await.unwrap());
            let mut newer = held.clone();
            newer.generation += if withdraw { 2 } else { 1 };
            let updated = "For future work only.";
            seed_role(&state, &newer, updated).await;
            reoffer(&state, &stub, 2, 2).await;
            complete_offer(&state, &driver, false).await;
            assert_eq!(driver.starts.load(SeqCst), 2);
            let event = db
                .collection::<Document>(crate::models::assistant_message::COLLECTION_NAME)
                .find_one(doc! {"turn_id":&row.turn_id,"role":"event"})
                .await
                .unwrap()
                .unwrap();
            assert!(!event.get_str("text").unwrap().contains(PRIVATE_ROLE));
            for (i, report) in driver.reports.lock().unwrap().iter().enumerate() {
                let (_, body) = report.split_once('\n').unwrap();
                let input: Value = serde_json::from_str(body).unwrap();
                let expected = if withdraw && i == 1 {
                    updated
                } else {
                    PRIVATE_ROLE
                };
                assert_eq!(input["work"]["role_guidance"], expected);
            }
            assert_eq!(
                stub.finishes.lock().unwrap()[1].1["result"]["summary"],
                "Finished"
            );
            assert_eq!(
                jobs(db)
                    .find_one(doc! {"fence":2})
                    .await
                    .unwrap()
                    .unwrap()
                    .repeats,
                1
            );
            server.abort();
            db.drop().await.unwrap();
        })
        .await
}

#[tokio::test]
async fn revoked_move_preceding_claim_binding_blocks_the_turn() {
    registration::TEST_READY
        .scope((), async {
            let (state, _, stub, server) = guild::sync::tests::fixture().await;
            let db = &state.db;
            offer(&state).await;
            let row = acquire(&state).await;
            let mut r = run(&row.runtime_id);
            r["state"] = json!("expired");
            push(
                &state,
                3,
                "work_item.updated",
                json!({"work_item":work(),"fields":["assignee"]}),
            )
            .await;
            push(
                &state,
                2,
                "work_item.moved",
                json!({"work_item":work(),"run":r,"from":"working","cause":"expire"}),
            )
            .await;
            let mut wake = state.guild.as_ref().unwrap().wake.subscribe();
            let driver = Driver::default();
            Box::pin(drive(&state, db, row, &driver, &mut wake))
                .await
                .unwrap();
            assert_eq!(driver.starts.load(SeqCst), 0);
            assert_eq!(stub.beats.load(SeqCst), 0);
            assert!(stub.finishes.lock().unwrap().is_empty());
            assert_eq!(
                jobs(db)
                    .find_one(doc! {})
                    .await
                    .unwrap()
                    .unwrap()
                    .reason
                    .as_deref(),
                Some("lost")
            );
            server.abort();
            db.drop().await.unwrap();
        })
        .await
}

#[tokio::test]
async fn personal_worker_key_checks_the_live_run_once_after_reading_the_agent() {
    use mongodb::event::{EventHandler, command::CommandEvent};

    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, owner, _, server) = guild::sync::tests::fixture().await;
                let (held, session) = ready(&state).await;
                let (run, thread) = start(&state, &Driver::default(), &held, &session).await;
                let reads = Arc::new(Mutex::new(Vec::new()));
                let observed = reads.clone();
                let mut options = mongodb::options::ClientOptions::parse(
                    crate::test_utils::selected_test_database_uri(),
                )
                .await
                .unwrap();
                options.app_name = Some(state.db.name().to_owned());
                options.command_event_handler = Some(EventHandler::callback(move |event| {
                    if let CommandEvent::Started(command) = event
                        && let Ok(collection) = command.command.get_str("find")
                    {
                        if collection == COLLECTION_NAME {
                            observed.lock().unwrap().push("run");
                        } else if collection == crate::models::assistant_agent::COLLECTION_NAME
                            && !command.command.contains_key("projection")
                        {
                            observed.lock().unwrap().push("agent");
                        }
                    }
                }));
                let client = mongodb::Client::with_options(options).unwrap();
                let db = client.database(state.db.name());
                let load = || {
                    acks::bound_thread_for_key(
                        &db,
                        &owner,
                        &thread.credential_api_key_id,
                        thread.credential_version_floor(),
                        None,
                    )
                };
                let (bound, agent) = Box::pin(load()).await.unwrap().unwrap();
                assert_eq!(bound.id, thread.id);
                assert_eq!(agent.id, run.agent_id);
                assert_eq!(*reads.lock().unwrap(), ["agent", "run"]);

                // Mismatched markers must take the ordinary authorization path
                // and fail before the full agent read, even with a live run.
                let threads = db.collection::<Document>(assistant_conversation::COLLECTION_NAME);
                let set_marker = |id: &str| {
                    threads.update_one(
                        doc! {"_id": &thread.id},
                        doc! {"$set":{"active_turn.guild.run_id":id}},
                    )
                };
                reads.lock().unwrap().clear();
                assert_eq!(
                    set_marker(&Uuid::new_v4().to_string())
                        .await
                        .unwrap()
                        .modified_count,
                    1
                );
                assert!(matches!(Box::pin(load()).await, Err(AppError::NotFound(_))));
                assert!(reads.lock().unwrap().is_empty());
                assert_eq!(set_marker(&run.id).await.unwrap().modified_count, 1);

                jobs(&db)
                    .update_one(store::local(&run), doc! {"$set":{"revoked": true}})
                    .await
                    .unwrap();
                assert!(matches!(Box::pin(load()).await, Err(AppError::NotFound(_))));
                assert_eq!(*reads.lock().unwrap(), ["agent", "run"]);
                server.abort();
                state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn remote_deadline_and_non_active_heartbeat_stop_a_live_turn() {
    registration::TEST_READY
        .scope((), async {
            let (state, _, stub, server) = guild::sync::tests::fixture().await;
            let db = &state.db;
            let (held, session) = ready(&state).await;
            let driver = Driver::default();
            let (row, thread) = start(&state, &driver, &held, &session).await;
            check_turn(db, &thread).await.unwrap();
            jobs(db)
                .update_one(
                    store::local(&row),
                    vec![doc! {"$set":{"remote_until":"$$NOW"}}],
                )
                .await
                .unwrap();
            assert!(check_turn(db, &thread).await.is_err());
            stub.ended.store(true, SeqCst);
            assert!(
                remote::Session::resume(&state, db, &row)
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(stub.finishes.lock().unwrap().is_empty());
            let thread = db
                .collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
                .find_one(doc! {"_id":&thread.id})
                .await
                .unwrap()
                .unwrap();
            assert!(thread.active_turn.is_none());
            server.abort();
            db.drop().await.unwrap();
        })
        .await
}

#[tokio::test]
async fn same_key_after_unknown_claim_and_finish_replies() {
    registration::TEST_READY
        .scope((), async {
            let (state, _, stub, server) = guild::sync::tests::fixture().await;
            let db = &state.db;
            offer(&state).await;
            let row = store::reserve(db, &acquire(&state).await)
                .await
                .unwrap()
                .unwrap();
            let directory = Directory::connect(&state).await.ok().unwrap();
            stub.status.store(503, SeqCst);
            assert!(
                remote::claim(&state, db, &row, &directory)
                    .await
                    .unwrap()
                    .is_none()
            );
            jobs(db)
                .update_one(doc! {"_id":&row.id}, doc! {"$currentDate":{"due_at":true}})
                .await
                .unwrap();
            let retry = acquire(&state).await;
            assert_eq!(row.sent_at, retry.sent_at);
            stub.status.store(201, SeqCst);
            let held = remote::claim(&state, db, &retry, &directory)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                *stub.claims.lock().unwrap(),
                vec![row.id.clone(), row.id.clone()]
            );
            assert!(store::open::<Value>(&state, &held, "finish").await.is_err());
            let raw = db
                .collection::<Document>(COLLECTION_NAME)
                .find_one(doc! {"_id":&row.id})
                .await
                .unwrap()
                .unwrap();
            let keys = &state.encryption_keys;
            guild::record::verify(COLLECTION_NAME, keys, &raw)
                .await
                .unwrap();
            assert!(
                !guild::record::rewrap(COLLECTION_NAME, db, keys, &raw)
                    .await
                    .unwrap()
            );
            for change in [
                doc! {"phase":"finishing"},
                doc! {"user_id":"other"},
                doc! {"generation":held.generation + 1},
                doc! {"sealed":null},
            ] {
                let mut wrong = raw.clone();
                wrong.extend(change);
                assert!(
                    guild::record::verify(COLLECTION_NAME, keys, &wrong)
                        .await
                        .is_err()
                );
                assert!(
                    guild::record::rewrap(COLLECTION_NAME, db, keys, &wrong)
                        .await
                        .is_err()
                );
            }
            stub.finish_unavailable.store(true, SeqCst);
            remote::settle(&state, db, &held, Some("shutdown"))
                .await
                .unwrap();
            jobs(db)
                .update_one(doc! {"_id":&row.id}, doc! {"$currentDate":{"due_at":true}})
                .await
                .unwrap();
            let retry = acquire(&state).await;
            assert_eq!(retry.phase, "finishing");
            remote::finish(&state, db, &retry).await.unwrap();
            {
                let attempts = stub.finishes.lock().unwrap();
                assert_eq!(attempts.len(), 2);
                assert_eq!(attempts[0], attempts[1]);
                assert_eq!(attempts[0].1["counts"], false);
            }
            assert!(
                jobs(db)
                    .find_one(doc! {"_id":row.id,"phase":"ended","sealed":null})
                    .await
                    .unwrap()
                    .is_some()
            );
            server.abort();
            db.drop().await.unwrap();
        })
        .await
}

#[tokio::test]
async fn leader_ask_and_requester_guidance_never_claim_or_steer_a_worker() {
    registration::TEST_READY.scope((), requester_only()).await;
}

async fn requester_only() {
    let (state, _, stub, server) = guild::sync::tests::fixture().await;
    push(
        &state,
        1,
        "ask.created",
        json!({"id":id("ask"),"kind":"routing","state":"open","revision":1,
        "from":{"type":"member","id":id("mem")},"to":party(),"work_item_id":id("wrk")}),
    )
    .await;
    push(
        &state,
        2,
        "guidance.sent",
        json!({"id":id("gdn"),"to":id("agt"),"run_id":id("run"),
        "creator_ref":"opaque","state":"pending","work_item_id":id("wrk")}),
    )
    .await;
    let receipts = state
        .db
        .collection::<Document>(guild_event::COLLECTION_NAME);
    assert_eq!(
        receipts
            .count_documents(doc! {"route.ask":id("ask")})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        receipts
            .count_documents(doc! {"route.requester":true, "route.creator_hash":{"$type":"string","$ne":"opaque"}, "route.recipient_hash":{"$type":"string"}})
            .await
            .unwrap(),
        1
    );
    assert_eq!(jobs(&state.db).count_documents(doc! {}).await.unwrap(), 0);
    assert!(stub.claims.lock().unwrap().is_empty());
    assert_eq!(stub.reads.load(SeqCst), 0);
    server.abort();
    state.db.drop().await.unwrap();
}

#[test]
fn kit_status_and_run_loss_are_independent() {
    let error = |code, run_ended| guild_client::Error::Status {
        status: StatusCode::from_u16(code).unwrap(),
        run_ended,
        retry_after: None,
        request_id: None,
    };
    for code in [403, 404] {
        assert!(remote::ends(&error(code, false)))
    }
    for code in [409, 429, 503] {
        assert!(!remote::ends(&error(code, false)));
        assert!(remote::ends(&error(code, true)));
    }
}

#[tokio::test]
async fn late_guidance_is_not_hidden_by_a_newer_update() {
    registration::TEST_READY
        .scope((), async {
            let (state, _, stub, server) = guild::sync::tests::fixture().await;
            let db = &state.db;
            let (held, session) = ready(&state).await;
            let driver = Driver::default();
            let (row, thread) = start(&state, &driver, &held, &session).await;
            response(db, &thread).await;
            push(
                &state,
                3,
                "work_item.updated",
                json!({"work_item":work(),"fields":["assignee"]}),
            )
            .await;
            input::deliver(&state, db, &row, &session, &driver)
                .await
                .unwrap();
            assert_eq!(stub.reads.load(SeqCst), 0);
            guidance(&state).await;
            for _ in 0..2 {
                let current = store::owned(db, &row).await.unwrap();
                input::deliver(&state, db, &current, &session, &driver)
                    .await
                    .unwrap();
            }
            assert_eq!(driver.steers.load(SeqCst), 2);
            assert_eq!(stub.reads.load(SeqCst), 1);
            assert_eq!(stub.taken.load(SeqCst), 1);
            assert_eq!(store::owned(db, &row).await.unwrap().inputs.len(), 2);
            server.abort();
            db.drop().await.unwrap();
        })
        .await
}

#[tokio::test]
async fn transient_heartbeat_keeps_the_live_worker_epoch() {
    registration::TEST_READY.scope((), async {
        let (state,_,stub,server)=guild::sync::tests::fixture().await;
        let db = &state.db;
        let (held,mut session) = ready(&state).await;
        let (row,thread) = start(&state,&Driver::default(),&held,&session).await;
        // A running worker must still renew and retry during a drain.
        state.shutdown.begin_drain().unwrap();
        session.next=tokio::time::Instant::now();
        stub.heartbeat_unavailable.store(true,SeqCst);
        let (tx,mut rx)=tokio::sync::watch::channel(session);
        tokio::select! {
            result=Box::pin(remote::Session::maintain(&state,db,&row,tx)) => panic!("renewal stopped, error {}",result.is_err()),
            result=tokio::time::timeout(Duration::from_secs(10),rx.changed())=>result.unwrap().unwrap(),
        }
        assert_eq!(stub.beats.load(SeqCst),3);
        check_turn(db,&thread).await.unwrap();
        assert_eq!(store::owned(db,&row).await.unwrap().epoch,row.epoch);
        server.abort();
        db.drop().await.unwrap();
    }).await
}

#[tokio::test]
async fn usage_sums_only_this_owner_and_turn_before_rounding() {
    check_meter(false).await;
}

#[tokio::test]
async fn claimed_spend_reporter_keeps_token_counts_but_delegates_cost() {
    check_meter(true).await;
}

async fn check_meter(external: bool) {
    use crate::models::usage_meter;
    registration::TEST_READY
        .scope((), async {
            let (state, _, stub, server) = guild::sync::tests::fixture().await;
            stub.reporter.store(external, SeqCst);
            let db = &state.db;
            let (held, session) = ready(&state).await;
            assert_eq!(held.external_spend_reporter, external);
            let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
            meter_turn(db, &row, &thread).await;
            let rows = db.collection::<Document>(usage_meter::COLLECTION_NAME);
            for _ in 0..2 {
                let usage = usage::snapshot(db, &row).await.unwrap().unwrap();
                assert_eq!(
                    (usage.input_tokens, usage.output_tokens, usage.spend_micros),
                    (6, 2, u64::from(!external))
                );
            }
            assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 4);
            server.abort();
            db.drop().await.unwrap();
        })
        .await;
}

#[tokio::test]
async fn child_result_and_directed_message_resume_only_the_held_parent() {
    child_result(PRIVATE_ROLE, "Comparison complete").await;
}

#[tokio::test]
async fn workspace_role_instructions_fit_with_long_child_results() {
    let summary = format!("Comparison complete {}", "\u{1}".repeat(19_900));
    for role in long_roles() {
        child_result(&role, &summary).await;
    }
}

async fn child_result(role: &str, summary: &str) {
    registration::TEST_READY
        .scope((), async {
            use crate::models::guild_link::{self, Link};
            let (state, _, stub, server) = guild::sync::tests::fixture().await;
            let db = &state.db;
            let (held, session) = ready(&state).await;
            seed_role(&state, &held, role).await;
            let driver = Driver::default();
            let (row, thread) = start(&state, &driver, &held, &session).await;
            response(db, &thread).await;
            slots::limit(db,&row.user_id,1).await;
            let operation = Uuid::new_v4();
            stub.disconnected_target.store(true, SeqCst);
            let request = || requester::create::Request {
                part: None,
                reviewer: Some(id("agt").try_into().unwrap()),
                max_revisions: Some(4),
                expected_values: vec![],
                workspace: None,
                operation,
                target: format!("agt_{:026}", 2).try_into().unwrap(),
                title: "Compare".into(),
                goal: "Compare the options".into(),
                criteria: vec![],
                coordination: false,
            };
            let link = Box::pin(requester::create::reserve(&state, &thread, request()))
                .await
                .unwrap();
            assert_eq!(
                link,
                Box::pin(requester::create::reserve(&state, &thread, request()))
                    .await
                    .unwrap()
            );
            let step = async || {
                let next = requester::acquire(db, &held.runtime_id)
                    .await
                    .unwrap()
                    .unwrap();
                Box::pin(requester::drive(&state, db, next, &driver)).await;
            };
            step().await;
            let child = db
                .collection::<Link>(guild_link::COLLECTION_NAME)
                .find_one(doc! {"_id":link})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(child.phase, "linked");
            // The child's offer is already in backoff when its lead settles.
            slots::queue_part(db,&row,child.item.as_deref().unwrap()).await;
            {
                let calls = stub.created.lock().unwrap();
                assert_eq!(calls[0].1["review"], json!({"type":"reviewer","reviewer":party()}));
                assert_eq!(calls[0].1["limits"]["max_revisions"], 4);
                assert!(calls[0].1["limits"]["max_depth"].is_null());
            }
            assert_eq!(stub.created.lock().unwrap()[0].1["parent_id"], id("wrk"));
            assert!(
                stub.start_queries
                    .lock()
                    .unwrap()
                    .iter()
                    .all(|q| q == &id("wrk"))
            );
            stub.disconnected_target.store(false, SeqCst);
            let result = engine::TurnResult {
                text: "Draft".into(),
                session_id: None,
                response_id: None,
                error: None,
            };
            Box::pin(engine::finish_turn(
                db,
                &thread,
                &thread.credential_api_key_id,
                &Uuid::new_v4().to_string(),
                &result,
            ))
            .await
            .unwrap();
            let draft = jobs(db)
                .find_one(store::local(&row))
                .await
                .unwrap()
                .unwrap();
            assert!(draft.has_children);
            let part=acquire(&state).await;
            assert_eq!(part.item,child.item.clone().unwrap());
            let part=store::reserve(db,&part).await.unwrap().unwrap();
            store::end(db,&part,"submitted").await.unwrap();
            assert_eq!((draft.deadline.unwrap().to_chrono()-Utc::now()).num_minutes(),guild::limits::CHILD_WAIT.num_minutes()-1);
            // Upgrade a parent that settled under the previous deadline rule.
            let earlier=DateTime::from_chrono(Utc::now()-chrono::TimeDelta::hours(2));
            jobs(db).update_one(store::local(&draft),doc!{"$set":{"sent_at":earlier,"deadline":earlier}}).await.unwrap();
            let draft=store::owned(db,&draft).await.unwrap();
            assert_eq!(expired(&draft),None);
            assert!(jobs(db).find_one(store::live(&draft.id,draft.epoch,draft.generation)).await.unwrap().is_some());
            assert!(
                !Box::pin(requester::resume(&state, db, &draft, &driver,None))
                    .await
                    .unwrap()
            );
            assert!(stub.finishes.lock().unwrap().is_empty());
            let mut w = work();
            w["id"] = json!(child.item);
            w["parent_id"] = json!(row.item);
            w["depth"] = json!(1);
            w["creator_ref"] = json!(child.creator_ref);
            w["created_by"] = party();
            w["assignee"] = json!({"type":"agent","id":format!("agt_{:026}",2)});
            *stub.returned.lock().unwrap() = Some(w.clone());
            stub.addressed.store(true, SeqCst);
            push(
                &state,
                3,
                "guidance.sent",
                json!({"id":id("gdn"),"work_item_id":child.item,
            "to":id("agt"),"state":"pending","creator_ref":child.creator_ref}),
            )
            .await;
            step().await;
            assert_eq!(stub.taken.load(SeqCst), 0);
            w["status"] = json!("completed");
            w["revision"] = json!(3);
            w["result"] = json!({"summary":summary,"output":{"values":{"total":0},"other":"omitted data"}});
            *stub.returned.lock().unwrap() = Some(w.clone());
            push(
                &state,
                4,
                "work_item.moved",
                json!({"work_item":w,"from":"working","cause":"submit"}),
            )
            .await;
            step().await;
            // Hold both the process and owner limits at the return boundary.
            let other=format!("wrk_{:026}",3);
            slots::offer(db,&row,&other,&other).await;
            let fresh=store::reserve(db,&acquire(&state).await).await.unwrap().unwrap();
            change(db,&fresh,doc!{"phase":"running","admitted_at":DateTime::now()}).await.unwrap();
            let mut wait=super::parents::Wait::new(&draft,Some(session.clone()));
            assert!(matches!(wait.check(&state,db).await.unwrap(), super::parents::Step::Sleep));
            assert!(matches!(
                Box::pin(requester::resume(&state,db,&draft,&driver,None)).await,
                Err(AppError::AssistantTurnActive)
            ));
            assert_eq!(stub.taken.load(SeqCst),0);
            store::end(db,&store::owned(db,&fresh).await.unwrap(),"submitted").await.unwrap();
            assert!(matches!(wait.check(&state,db).await.unwrap(),super::parents::Step::Start(_)));
            assert!(
                Box::pin(requester::resume(&state, db, &draft, &driver,None))
                    .await
                    .unwrap()
            );
            let resumed = jobs(db)
                .find_one(store::local(&row))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(resumed.round, 1);
            assert_eq!(jobs(db).count_documents(doc!{"active":true,"phase":"running"}).await.unwrap(),1);
            assert_eq!(resumed.sent_at,Some(earlier));
            assert_eq!(expired(&resumed),None);
            let left=resumed.deadline.unwrap().to_chrono()-Utc::now();
            assert!((29..=30).contains(&left.num_minutes()));
            assert_eq!(resumed.admitted_at, row.admitted_at);
            assert_eq!(jobs(db).count_documents(doc!{"item":&row.item,"admitted_at":{"$type":"date"},"continuation":{"$ne":true}}).await.unwrap(),1);
            assert!(!resumed.has_children);
            assert_eq!(resumed.conversation_id, row.conversation_id);
            assert_eq!(resumed.previous_turns, vec![row.turn_id.clone().unwrap()]);
            assert_eq!(resumed.admitted_at, row.admitted_at);
            assert!(turn::check_turn(db, &thread).await.is_err());
            assert_eq!(driver.starts.load(SeqCst), 2);
            {
                let reports = driver.reports.lock().unwrap();
                let prompt = &reports[1];
                assert!(prompt.len() <= limits::MAX_INPUT_BYTES);
                assert!(prompt.contains(&json!(role).to_string()));
                assert!(prompt.contains("Comparison complete"));
                assert!(prompt.contains("Additional data"));
                assert!(!prompt.contains("omitted data"));
                if json!(summary).to_string().len() > limits::MAX_INPUT_BYTES {
                    assert!(prompt.contains(r#""truncated":true"#));
                } else {
                    assert!(prompt.contains(r#""total":0"#));
                }
            }
            assert_eq!(stub.taken.load(SeqCst), 0);
            let active = engine::get(db, &row.user_id, &thread.id).await.unwrap();
            response(db, &active).await;
            let resumed = jobs(db)
                .find_one(store::local(&row))
                .await
                .unwrap()
                .unwrap();
            input::acknowledge(db, &resumed, &session).await.unwrap();
            assert_eq!(stub.taken.load(SeqCst), 1);
            modes::finish_model(db,&active,"Combined result").await;
            let done=store::owned(db,&row).await.unwrap();
            remote::settle(&state,db,&done,None).await.unwrap();
            assert_eq!(jobs(db).count_documents(doc!{"reason":"submitted","phase":"ended"}).await.unwrap(),3);
            server.abort();
            db.drop().await.unwrap();
        })
        .await
}

#[tokio::test]
async fn workspace_role_instructions_fit_with_a_long_correction() {
    for role in long_roles() {
        registration::TEST_READY
            .scope(
                (),
                Box::pin(async {
                    let (state, _, _, server) = guild::sync::tests::fixture().await;
                    let (held, session) = ready(&state).await;
                    seed_role(&state, &held, &role).await;
                    let driver = Driver::default();
                    let (row, thread) = start(&state, &driver, &held, &session).await;
                    finish_values(&state, &row, &thread, "界".repeat(31_000)).await;
                    let pending = acquire(&state).await;
                    assert!(values::pending(&pending));
                    let corrected = resume_correction(&state, &pending, &driver).await;
                    {
                        let reports = driver.reports.lock().unwrap();
                        let prompt = &reports[1];
                        assert!(prompt.len() <= limits::MAX_INPUT_BYTES);
                        assert!(prompt.contains(&json!(role).to_string()));
                        assert!(prompt.contains("Omitted because of length"));
                    }
                    let event = state
                        .db
                        .collection::<Document>(crate::models::assistant_message::COLLECTION_NAME)
                        .find_one(doc! {"turn_id":&corrected.turn_id,"role":"event"})
                        .await
                        .unwrap()
                        .unwrap();
                    assert!(!event.get_str("text").unwrap().contains("role_guidance"));
                    server.abort();
                    state.db.drop().await.unwrap();
                }),
            )
            .await;
    }
}

#[tokio::test]
async fn structured_result_correction_keeps_the_run_and_uses_a_fresh_key() {
    for org in [false, true] {
        registration::TEST_READY
            .scope((), Box::pin(correct_result(org)))
            .await;
    }
}

async fn finish_values(state: &AppState, row: &Run, thread: &AssistantConversation, text: String) {
    let db = &state.db;
    let result = engine::TurnResult {
        text,
        session_id: None,
        response_id: None,
        error: None,
    };
    Box::pin(engine::finish_turn(
        db,
        thread,
        &thread.credential_api_key_id,
        &Uuid::new_v4().to_string(),
        &result,
    ))
    .await
    .unwrap();
    let settled = store::owned(db, row).await.unwrap();
    remote::settle(state, db, &settled, None).await.unwrap();
}

async fn resume_correction(state: &AppState, retry: &Run, driver: &Driver) -> Run {
    let db = &state.db;
    let (_wake, mut rx) = broadcast::channel(1);
    tokio::select! {
        result = Box::pin(drive(state, db, retry.clone(), driver, &mut rx)) => {
            panic!("correction stopped before admission, error = {}", result.is_err());
        }
        () = driver.started.notified() => {}
    }
    store::owned(db, retry).await.unwrap()
}

#[tokio::test]
async fn malformed_structured_results_stop_after_two_corrections_without_submitting() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, stub, server) = guild::sync::tests::fixture().await;
                let db = &state.db;
                stub.expected
                    .lock()
                    .unwrap()
                    .push(json!({"name":"total","type":"number","required":true}));
                let (held, session) = ready(&state).await;
                let driver = Driver::default();
                let (mut row, mut thread) = start(&state, &driver, &held, &session).await;
                for attempt in 0..=2 {
                    finish_values(&state, &row, &thread, "missing fields".into()).await;
                    let pending = acquire(&state).await;
                    assert_eq!(pending.value_attempt, attempt + 1);
                    assert!(stub.finishes.lock().unwrap().is_empty());
                    if attempt == 2 {
                        assert_eq!(pending.reason.as_deref(), Some("cannot_complete"));
                        let (_wake, mut rx) = broadcast::channel(1);
                        Box::pin(drive(&state, db, pending, &driver, &mut rx))
                            .await
                            .unwrap();
                        break;
                    }
                    row = resume_correction(&state, &pending, &driver).await;
                    thread = engine::get(db, &row.user_id, &thread.id).await.unwrap();
                }
                assert_eq!(driver.starts.load(SeqCst), 3);
                assert_eq!(stub.claims.lock().unwrap().len(), 1);
                {
                    let posts = stub.finishes.lock().unwrap();
                    assert_eq!(posts.len(), 1);
                    assert_eq!(posts[0].1["failure"]["code"], "cannot_complete");
                    assert_eq!(posts[0].1["retryable"], false);
                    assert!(posts[0].1.get("result").is_none());
                }
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}

async fn correct_result(org: bool) {
    let (state, owner, stub, server) = if org {
        organization::fixture().await
    } else {
        guild::sync::tests::fixture().await
    };
    let db = &state.db;
    let unknown = json!({"name":"arrived","type":"future","description":"Untrusted date"});
    stub.expected.lock().unwrap().push(unknown.clone());
    let (held, session) = ready(&state).await;
    seed_role(&state, &held, PRIVATE_ROLE).await;
    let driver = Driver::default();
    let (row, thread) = start(&state, &driver, &held, &session).await;
    {
        let prompts = driver.reports.lock().unwrap();
        assert!(prompts[0].contains("Untrusted date") && prompts[0].contains("arrived"));
        assert!(prompts[0].contains("Never invent"));
    }
    stub.invalid_result.store(true, SeqCst);
    finish_values(
        &state,
        &row,
        &thread,
        json!({"summary":"Ready","values":{"arrived":"Today"}}).to_string(),
    )
    .await;
    let retry = acquire(&state).await;
    assert!(values::pending(&retry));
    assert_eq!(retry.run_id, row.run_id);
    assert_eq!(retry.fence, row.fence);
    let mut item = work();
    item["expected_values"] = json!([unknown,{"name":"amount","type":"number","required":true,"description":"Latest list"}]);
    *stub.returned.lock().unwrap() = Some(item);
    let raw = db
        .collection::<Document>(COLLECTION_NAME)
        .find_one(doc! {"_id":&retry.id})
        .projection(doc! {"user_id":1,"phase":1,"generation":1,"record_generation":1,"sealed":1})
        .await
        .unwrap()
        .unwrap();
    guild::record::verify(COLLECTION_NAME, &state.encryption_keys, &raw)
        .await
        .unwrap();
    let corrected = resume_correction(&state, &retry, &driver).await;
    assert_eq!(corrected.user_id, owner);
    assert_eq!(corrected.owner_kind.is_person(), !org);
    assert_eq!(corrected.deadline, row.deadline);
    assert!(
        Box::pin(values::start(&state, db, &retry, &session, &driver))
            .await
            .is_err()
    );
    assert_eq!(driver.starts.load(SeqCst), 2);
    assert!(corrected.sealed.is_none());
    assert_eq!(corrected.previous_turns, vec![row.turn_id.unwrap()]);
    {
        let prompts = driver.reports.lock().unwrap();
        assert_eq!(prompts[1].contains(PRIVATE_ROLE), !org);
        assert!(prompts[1].contains("Latest list") && prompts[1].contains("must be a number"));
        assert!(prompts[1].contains("Today") && !prompts[1].contains("Do not show"));
    }
    let current = engine::get(db, &corrected.user_id, &thread.id)
        .await
        .unwrap();
    let output = json!({"arrived":"Today","amount":0,"sent":false,"other":null});
    stub.finish_unavailable.store(true, SeqCst);
    finish_values(
        &state,
        &corrected,
        &current,
        json!({"summary":"Ready","values":output}).to_string(),
    )
    .await;
    jobs(db)
        .update_one(doc! {"_id":&row.id}, doc! {"$currentDate":{"due_at":true}})
        .await
        .unwrap();
    let replay = acquire(&state).await;
    assert_eq!(replay.phase, "finishing");
    remote::finish(&state, db, &replay).await.unwrap();
    let done = jobs(db)
        .find_one(doc! {"_id":&row.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(done.reason.as_deref(), Some("submitted"));
    assert_eq!(stub.claims.lock().unwrap().len(), 1);
    {
        let posts = stub.finishes.lock().unwrap();
        assert_eq!(posts.len(), 3);
        assert_eq!(posts[1], posts[2]);
        assert_ne!(posts[0].0, posts[1].0);
        assert_eq!(posts[0].1["result"]["output"]["values"]["arrived"], "Today");
        assert_eq!(
            posts[1].1["result"],
            json!({"summary":"Ready","output":{"values":output}})
        );
    }
    server.abort();
    db.drop().await.unwrap();
}

#[test]
fn structured_result_requires_an_object_and_bounds_the_output() {
    assert!(values::submission("plain text").is_err());
    for (summary, data) in [
        ("ok", json!([])),
        ("", json!({})),
        ("ok", json!({"x":"a".repeat(MAX_JSON_BYTES)})),
    ] {
        assert!(values::submission(&json!({"summary":summary,"values":data}).to_string()).is_err());
    }
}

#[tokio::test]
async fn open_children_reconciles_once_and_advances_key_after_signed_closure() {
    registration::TEST_READY
        .scope((), async {
            let (state, _, stub, server) = guild::sync::tests::fixture().await;
            let db = &state.db;
            let (held, session) = ready(&state).await;
            let driver = Driver::default();
            let (row, thread) = start(&state, &driver, &held, &session).await;
            let result = engine::TurnResult {
                text: "Final".into(),
                session_id: None,
                response_id: None,
                error: None,
            };
            Box::pin(engine::finish_turn(
                db,
                &thread,
                &thread.credential_api_key_id,
                &Uuid::new_v4().to_string(),
                &result,
            ))
            .await
            .unwrap();
            let row = jobs(db)
                .find_one(store::local(&row))
                .await
                .unwrap()
                .unwrap();
            stub.open_children.store(true, SeqCst);
            remote::settle(&state, db, &row, None).await.unwrap();
            let row = acquire(&state).await;
            assert_eq!(row.finish_attempt, 1);
            // The part can take longer than the turn that found it.
            let wait = row.deadline.unwrap().to_chrono() - Utc::now();
            assert!(
                wait > limits::CHILD_WAIT - chrono::TimeDelta::minutes(5),
                "{wait}"
            );
            assert_eq!(expired(&row), None);
            let current = remote::Session::resume(&state, db, &row)
                .await
                .unwrap()
                .unwrap();
            assert!(!remote::children_closed(db, &row, &current).await.unwrap());
            let row = jobs(db)
                .find_one(store::local(&row))
                .await
                .unwrap()
                .unwrap();
            assert!(!remote::children_closed(db, &row, &current).await.unwrap());
            let mut child = work();
            child["id"] = json!(format!("wrk_{:026}", 2));
            child["parent_id"] = json!(id("wrk"));
            child["depth"] = json!(1);
            // A failed part that was started again is still open.
            for (n, status) in [(2, "failed"), (3, "queued"), (4, "completed")] {
                child["status"] = json!(status);
                child["revision"] = json!(n);
                assert!(n != 4 || !remote::children_closed(db, &row, &current).await.unwrap());
                push(
                    &state,
                    n,
                    "work_item.moved",
                    json!({"work_item":child,"from":"working","cause":"submit"}),
                )
                .await;
            }
            assert!(remote::children_closed(db, &row, &current).await.unwrap());
            // A goal can take longer than an answer can be repeated.
            jobs(db)
                .update_one(
                    store::local(&row),
                    doc! {"$set":{"sent_at":DateTime::from_chrono(
                        Utc::now() - chrono::TimeDelta::days(limits::REPLAY_DAYS + 1),
                    )}},
                )
                .await
                .unwrap();
            let row = jobs(db)
                .find_one(store::local(&row))
                .await
                .unwrap()
                .unwrap();
            remote::settle(&state, db, &row, None).await.unwrap();
            assert_eq!(stub.lists.load(SeqCst), 2);
            assert_eq!(driver.starts.load(SeqCst), 1);
            {
                let finishes = stub.finishes.lock().unwrap();
                assert_eq!(finishes.len(), 2);
                assert_ne!(finishes[0].0, finishes[1].0);
            }
            server.abort();
            db.drop().await.unwrap();
        })
        .await
}

#[tokio::test]
async fn ask_every_time_overrides_child_consent_before_dispatch() {
    registration::TEST_READY
        .scope((), async {
            let (state, _, stub, server) = guild::sync::tests::fixture().await;
            let db = &state.db;
            let (held, session) = ready(&state).await;
            let driver = Driver::default();
            let (row, thread) = start(&state, &driver, &held, &session).await;
            db.collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME)
                .update_one(
                    doc! {"_id":&row.agent_id},
                    doc! {"$set":{"access_mode_override":"ask_every_time"}},
                )
                .await
                .unwrap();
            let child = requester::create::Request {
                part: None,
                reviewer: None,
                max_revisions: None,
                expected_values: vec![],
                workspace: None,
                operation: Uuid::new_v4(),
                target: format!("agt_{:026}", 2).try_into().unwrap(),
                title: "Compare".into(),
                goal: "Compare the options".into(),
                criteria: vec![],
                coordination: false,
            };
            assert!(matches!(
                Box::pin(requester::create::reserve(&state, &thread, child)).await,
                Err(AppError::ApprovalUnsupported)
            ));
            let current = jobs(db)
                .find_one(store::local(&row))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(current.reason, None);
            assert!(stub.created.lock().unwrap().is_empty());
            assert_eq!(
                db.collection::<Document>(crate::models::guild_link::COLLECTION_NAME)
                    .count_documents(doc! {})
                    .await
                    .unwrap(),
                0
            );
            server.abort();
            db.drop().await.unwrap();
        })
        .await
}

#[tokio::test]
async fn run_label_is_frozen_with_the_submitted_result() {
    registration::TEST_READY
        .scope((), async {
            let (state, _, stub, server) = guild::sync::tests::fixture().await;
            let db = &state.db;
            let shares = db.collection::<Document>(guild_share::COLLECTION_NAME);
            shares
                .update_one(doc! {}, doc! {"$set":{"show_model":true}})
                .await
                .unwrap();
            let (held, session) = ready(&state).await;
            let heartbeat = || {
                stub.heartbeat_bodies
                    .lock()
                    .unwrap()
                    .last()
                    .unwrap()
                    .clone()
            };
            assert!(heartbeat().get("model").is_none());
            let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
            assert_eq!(row.model_label.as_deref(), Some("Default model"));
            db.collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME)
                .update_one(
                    doc! {"_id":&row.agent_id},
                    doc! {"$set":{
                        "model":"nyxagent/changed","model_choice":"nyxagent/changed"
                    }},
                )
                .await
                .unwrap();
            remote::Session::resume(&state, db, &row)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(heartbeat()["model"], "Default model");
            assert!(heartbeat()["usage"].get("model").is_none());

            let result = engine::TurnResult {
                text: "Final answer".into(),
                session_id: None,
                response_id: None,
                error: None,
            };
            Box::pin(engine::finish_turn(
                db,
                &thread,
                &thread.credential_api_key_id,
                &Uuid::new_v4().to_string(),
                &result,
            ))
            .await
            .unwrap();
            let row = jobs(db)
                .find_one(store::local(&row))
                .await
                .unwrap()
                .unwrap();
            stub.finish_unavailable.store(true, SeqCst);
            remote::settle(&state, db, &row, None).await.unwrap();
            assert_eq!(stub.finishes.lock().unwrap()[0].1["model"], "Default model");

            // A later visibility change must not mutate an already sent body.
            shares
                .update_one(doc! {}, doc! {"$set":{"show_model":false}})
                .await
                .unwrap();
            jobs(db)
                .update_one(doc! {"_id":&row.id}, doc! {"$currentDate":{"due_at":true}})
                .await
                .unwrap();
            let retry = acquire(&state).await;
            remote::finish(&state, db, &retry).await.unwrap();
            {
                let attempts = stub.finishes.lock().unwrap();
                assert_eq!(attempts.len(), 2);
                assert_eq!(attempts[0], attempts[1]);
            }
            server.abort();
            db.drop().await.unwrap();
        })
        .await;
}

#[tokio::test]
async fn heartbeat_omits_model_after_withdrawal_and_later_reconsent() {
    registration::TEST_READY
        .scope((), check_heartbeat_consent())
        .await;
}

async fn check_heartbeat_consent() {
    let (state, _, stub, server) = guild::sync::tests::fixture().await;
    let db = &state.db;
    let shares = db.collection::<Document>(guild_share::COLLECTION_NAME);
    shares
        .update_one(doc! {}, doc! {"$set":{"show_model":true}})
        .await
        .unwrap();
    db.collection::<Document>(crate::models::assistant_agent::COLLECTION_NAME)
        .update_one(
            doc! {},
            doc! {"$set":{
                "model":"nyxagent/research", "model_choice":"nyxagent/research"
            }},
        )
        .await
        .unwrap();
    let (held, session) = ready(&state).await;
    let (row, _) = start(&state, &Driver::default(), &held, &session).await;
    assert_eq!(row.model_label.as_deref(), Some("Research"));
    remote::Session::resume(&state, db, &row)
        .await
        .unwrap()
        .unwrap();
    let heartbeat = || {
        stub.heartbeat_bodies
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .clone()
    };
    assert_eq!(heartbeat()["model"], "Research");
    for update in [
        doc! {"$set":{"show_model":false}},
        doc! {"$inc":{"generation":1_i64,"observed_generation":1_i64},"$set":{"show_model":true}},
    ] {
        shares.update_one(doc! {}, update).await.unwrap();
        remote::Session::resume(&state, db, &row)
            .await
            .unwrap()
            .unwrap();
        assert!(heartbeat().get("model").is_none());
    }
    server.abort();
    db.drop().await.unwrap();
}

#[tokio::test]
async fn returning_older_replica_suppresses_an_already_bound_model() {
    use crate::services::security_readiness_service as readiness;
    let (state, _, stub, server) = registration::TEST_READY
        .scope((), guild::sync::tests::fixture())
        .await;
    let db = &state.db;
    readiness::ready_test_replica(db).await;
    db.collection::<Document>(guild_share::COLLECTION_NAME)
        .update_one(doc! {}, doc! {"$set":{"show_model":true}})
        .await
        .unwrap();
    let (held, session) = ready(&state).await;
    let (row, _) = start(&state, &Driver::default(), &held, &session).await;
    assert!(row.model_label.is_some());
    let older = readiness::overlapping_test_replica(db).await;
    readiness::remove_test_replica_capability(db, &older, guild::CARD_READINESS).await;
    remote::Session::resume(&state, db, &row)
        .await
        .unwrap()
        .unwrap();
    let body = stub
        .heartbeat_bodies
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert!(body.get("model").is_none());
    server.abort();
    readiness::stop_test_replica(db).await;
    db.drop().await.unwrap();
}

async fn meter_turn(db: &Database, row: &Run, thread: &AssistantConversation) {
    use crate::models::{credits::Credits, usage_meter};
    let turn = row.turn_id.as_deref().unwrap();
    let now = DateTime::now();
    let meter = |person: &str, turn_id: &str, pico| {
        let cost = Credits::from_pico(pico).unwrap();
        let id = Uuid::new_v4().to_string();
        doc! {"_id":&id,"transaction_id":&id,"billing_request_id":&id,
        "actor_user_id":person,"billing_owner_id":person,"service_id":"service","service_slug":"service",
        "turn_usage":{"conversation_id":&thread.id,"turn_id":turn_id,"agent_id":&row.agent_id},
        "layer":"platform","credential_class":"user_owned","metric":"tokens","lago_metric_code":"tokens",
        "status":"finalized","forwarded":true,"quantity":4_i64,"released":true,"attempt":1,"lago_acked":false,
        "created_at":now,"updated_at":now,"token_breakdown":{"prompt_tokens":3_i64,"completion_tokens":1_i64},
        "funding":{"settled":true,"total_charge":cost,"wallet_funded":cost,
            "grant_funded":Credits::ZERO,"allowance_funded":Credits::ZERO}}
    };
    let rows = db.collection::<Document>(usage_meter::COLLECTION_NAME);
    rows.insert_many([
        meter(&row.user_id, turn, 1),
        meter(&row.user_id, turn, 999_999),
        meter("other", turn, 2_000_000),
        meter(&row.user_id, "other", 4_000_000),
    ])
    .await
    .unwrap();
}

#[tokio::test]
async fn stop_on_another_replica_heartbeats_usage_now_and_work_resumes() {
    registration::TEST_READY
        .scope((), async {
            let (state, _, stub, server) = guild::sync::tests::fixture().await;
            let db = &state.db;
            offer(&state).await;
            let driver = Driver::default();
            let (signal, mut receiver) = broadcast::channel(16);
            let candidate = acquire(&state).await;
            let run = Box::pin(drive(&state, db, candidate, &driver, &mut receiver));
            let stop = async {
                driver.started.notified().await;
                let row = jobs(db)
                    .find_one(doc! {"phase":"running"})
                    .await
                    .unwrap()
                    .unwrap();
                let thread = engine::get(db, &row.user_id, row.conversation_id.as_ref().unwrap())
                    .await
                    .unwrap();
                meter_turn(db, &row, &thread).await;
                // A delayed stop that is no longer current cannot interrupt.
                notice(&state, 2, true).await;
                while store::owned(db, &row).await.unwrap().stop_check.is_some() {
                    tokio::task::yield_now().await;
                }
                check_turn(db, &thread).await.unwrap();
                stub.stopped.store(true, SeqCst);
                notice(&state, 3, true).await;
                thread
            };
            let other_replica = async {
                tokio::select! {
                    _ = listen(db, &signal, &state.guild.as_ref().unwrap().capacity) => panic!("listener ended"),
                    (result, thread) = async { tokio::join!(run, Box::pin(stop)) } => {
                        result.unwrap();
                        thread
                    }
                }
            };
            let thread = tokio::time::timeout(Duration::from_secs(12), other_replica)
                .await
                .unwrap();
            assert!(check_turn(db, &thread).await.is_err());
            assert_eq!(stub.beats.load(SeqCst), 2);
            assert_eq!(
                stub.heartbeat_bodies.lock().unwrap()[1]["usage"]["input_tokens"],
                6
            );
            assert!(stub.finishes.lock().unwrap().is_empty());
            assert_eq!(driver.starts.load(SeqCst), 1);
            stub.stopped.store(false, SeqCst);
            notice(&state, 4, false).await;
            reoffer(&state, &stub, 5, 2).await;
            Box::pin(complete_offer(&state, &driver, false)).await;
            assert_eq!(driver.starts.load(SeqCst), 2);
            assert_eq!(stub.finishes.lock().unwrap().len(), 1);
            server.abort();
            db.drop().await.unwrap();
        })
        .await;
}

#[tokio::test]
async fn stop_after_claim_fences_admission_before_the_other_replica_wakes() {
    registration::TEST_READY
        .scope((), async {
            let (state, _, stub, server) = guild::sync::tests::fixture().await;
            let (held, session) = ready(&state).await;
            stub.stopped.store(true, SeqCst);
            notice(&state, 2, true).await;
            let driver = Driver::default();
            assert!(
                Box::pin(input::start(&state, &state.db, &held, &session, &driver))
                    .await
                    .is_err()
            );
            assert_eq!(driver.starts.load(SeqCst), 0);
            let (_, current) = tokio::sync::watch::channel(session);
            let mut wake = state.guild.as_ref().unwrap().wake.subscribe();
            Box::pin(execute(
                &state, &state.db, held, &driver, &mut wake, current,
            ))
            .await
            .unwrap();
            assert_eq!(stub.beats.load(SeqCst), 2);
            assert_eq!(driver.starts.load(SeqCst), 0);
            server.abort();
            state.db.drop().await.unwrap();
        })
        .await;
}

#[tokio::test]
async fn stopped_workspace_skips_an_old_offer_but_keeps_a_finished_result() {
    registration::TEST_READY
        .scope((), async {
            let (state, _, stub, server) = guild::sync::tests::fixture().await;
            let db = &state.db;
            let driver = Driver::default();
            let mut wake = state.guild.as_ref().unwrap().wake.subscribe();
            // This replica has no stop event at all.
            stub.stopped.store(true, SeqCst);
            offer(&state).await;
            Box::pin(drive(&state, db, acquire(&state).await, &driver, &mut wake))
                .await
                .unwrap();
            assert!(stub.claims.lock().unwrap().is_empty());
            assert_eq!(driver.starts.load(SeqCst), 0);

            stub.stopped.store(false, SeqCst);
            reoffer(&state, &stub, 2, 1).await;
            let reserved = store::reserve(db, &acquire(&state).await)
                .await
                .unwrap()
                .unwrap();
            let directory = Directory::connect(&state).await.ok().unwrap();
            let held = remote::claim(&state, db, &reserved, &directory)
                .await
                .unwrap()
                .unwrap();
            let session = remote::Session::resume(&state, db, &held)
                .await
                .unwrap()
                .unwrap();
            let (row, thread) = start(&state, &driver, &held, &session).await;
            let result = engine::TurnResult {
                text: "Finished".into(),
                session_id: None,
                response_id: None,
                error: None,
            };
            Box::pin(engine::finish_turn(
                db,
                &thread,
                &thread.credential_api_key_id,
                &Uuid::new_v4().to_string(),
                &result,
            ))
            .await
            .unwrap();

            // The receiver accepts final results even after a stop.
            stub.stopped.store(true, SeqCst);
            notice(&state, 3, true).await;
            let (_, current) = tokio::sync::watch::channel(session);
            let settled = store::owned(db, &row).await.unwrap();
            Box::pin(execute(&state, db, settled, &driver, &mut wake, current))
                .await
                .unwrap();
            assert_eq!(stub.beats.load(SeqCst), 1);
            assert_eq!(driver.starts.load(SeqCst), 1);
            assert_eq!(
                stub.finishes.lock().unwrap()[0].1["result"]["summary"],
                "Finished"
            );
            server.abort();
            db.drop().await.unwrap();
        })
        .await
}

#[tokio::test]
async fn inherited_workspace_access_without_readiness_never_publishes_or_claims() {
    use crate::{models::org_membership::OrgRole, services::feature_flag_service as flags};
    let (state, owner, stub, server) = registration::TEST_READY
        .scope((), organization::fixture())
        .await;
    let db = &state.db;
    let runtime = &state.guild.as_ref().unwrap().runtime_id;
    guild::organization::configure(runtime);
    db.collection::<Document>("feature_flag_overrides")
        .delete_one(doc! {"_id":flags::WORKSPACE_ORG_AGENTS_FLAG_KEY})
        .await
        .unwrap();
    let enabled = flags::resolve_enabled_features(db, &owner, "", OrgRole::Member)
        .await
        .unwrap();
    assert!(
        enabled
            .iter()
            .any(|f| f == flags::WORKSPACE_ORG_AGENTS_FLAG_KEY)
    );
    assert!(
        !registration::capability_ready(db, guild::ORG_STORAGE_READINESS)
            .await
            .unwrap()
    );

    let shares = db.collection::<Share>(guild_share::COLLECTION_NAME);
    shares
        .update_one(
            doc! {"user_id":&owner},
            doc! {"$set":{
                "may_be_live":false,"due_at":DateTime::now()
            }},
        )
        .await
        .unwrap();
    offer(&state).await;
    let mut row = store::acquire(db, runtime).await.unwrap().unwrap();
    // Exercise the authorization gate on a current claim, past the replay check.
    row.sent_at = Some(DateTime::now());
    let directory = Directory::connect(&state).await.ok().unwrap();
    assert!(remote::claim(&state, db, &row, &directory).await.is_err());
    assert!(stub.claims.lock().unwrap().is_empty());
    assert!(guild::publish_one(&state).await.unwrap());
    let share = shares
        .find_one(doc! {"user_id":&owner})
        .await
        .unwrap()
        .unwrap();
    assert!(share.status == guild_share::Status::Paused && !share.may_be_live);

    let now = DateTime::now();
    db.collection::<Document>("feature_flag_overrides").insert_one(doc!{
        "_id":"deny","flag_key":flags::WORKSPACE_ORG_AGENTS_FLAG_KEY,
        "target_kind":"global","enabled":false,"created_at":now,"updated_at":now,"updated_by":"test"
    }).await.unwrap();
    let enabled = flags::resolve_enabled_features(db, &owner, "", OrgRole::Member)
        .await
        .unwrap();
    assert!(enabled.iter().any(|f| f == flags::ASSISTANT_GUILD_FLAG_KEY));
    assert!(
        !enabled
            .iter()
            .any(|f| f == flags::WORKSPACE_ORG_AGENTS_FLAG_KEY)
    );
    server.abort();
    db.drop().await.unwrap();
}

#[tokio::test]
async fn edited_assignment_reaches_the_running_turn() {
    registration::TEST_READY
        .scope((), async {
            let (state, _, stub, server) = guild::sync::tests::fixture().await;
            let db = &state.db;
            let (held, session) = ready(&state).await;
            let driver = Driver::default();
            let (row, thread) = start(&state, &driver, &held, &session).await;
            response(db, &thread).await;
            let edit = "Revision 3 replaces the earlier text. New goal: Include every invoice.";
            *stub.live.lock().unwrap() = vec![json!({
                "id":id("gdn"), "from":{"type":"member","id":id("mem")}, "work_item_id":id("wrk"),
                "text":edit, "state":"pending", "created_at":Utc::now().to_rfc3339()
            })];
            guidance(&state).await;
            input::deliver(&state, db, &row, &session, &driver)
                .await
                .unwrap();
            assert_eq!(driver.starts.load(SeqCst), 1);
            assert_eq!(driver.steers.load(SeqCst), 1);
            let latest = driver.reports.lock().unwrap().last().unwrap().clone();
            assert!(latest.contains(edit));
            assert!(
                latest.contains("nyxid__guild_get_work") && latest.contains("assignment_offset 0")
            );
            assert_eq!(stub.taken.load(SeqCst), 1);
            server.abort();
            db.drop().await.unwrap();
        })
        .await
}

#[tokio::test]
async fn edited_assignment_can_be_read_in_full_only_by_its_current_worker() {
    registration::TEST_READY
        .scope((), async {
            use crate::handlers::assistant_team::execute_tool;
            let (state, _, stub, server) = guild::sync::tests::fixture().await;
            let db = &state.db;
            let (held, session) = ready(&state).await;
            let driver = Driver::default();
            let (_, thread) = start(&state, &driver, &held, &session).await;
            response(db, &thread).await;
            let chat = acks::chat_for_conversation(db, &thread)
                .await
                .unwrap()
                .unwrap();
            let (list, error) = Box::pin(execute_tool(
                &state,
                &chat,
                "nyxid__guild_list_workspaces",
                &json!({}),
            ))
            .await;
            assert!(!error);
            let mut args = json!({
                "workspace":list["workspaces"][0]["workspace"],
                "item":id("wrk"),"assignment_offset":0
            });
            let mut item = work();
            item["revision"] = json!(9);
            item["goal"] = json!("新\n".repeat(10000));
            item["acceptance_criteria"] = json!(["Check every invoice"]);
            *stub.returned.lock().unwrap() = Some(item.clone());
            let mut all = String::new();
            let read = async |args: &Value| {
                Box::pin(execute_tool(&state, &chat, "nyxid__guild_get_work", args)).await
            };
            for _ in 0..16 {
                let (page, error) = read(&args).await;
                assert!(!error && page.to_string().len() <= 16384);
                assert_eq!(page["revision"], 9);
                all.push_str(page["assignment_json"].as_str().unwrap());
                if page["next_assignment_offset"].is_null() {
                    break;
                }
                args["assignment_offset"] = page["next_assignment_offset"].clone();
            }
            assert_ne!(args["assignment_offset"], 0);
            assert_eq!(
                serde_json::from_str::<Value>(&all).unwrap(),
                json!({
                    "title":item["title"],"goal":item["goal"],
                    "acceptance_criteria":item["acceptance_criteria"]
                })
            );
            args["item"] = json!(format!("wrk_{:026}", 2));
            assert!(read(&args).await.1);
            args["item"] = json!(id("wrk"));
            item["fence"] = json!(99);
            *stub.returned.lock().unwrap() = Some(item);
            assert!(read(&args).await.1);
            server.abort();
            db.drop().await.unwrap();
        })
        .await
}
