use super::super::tests::{
    approve, confirm, directory_fixture, draft, edit, fixture, plan, proposal_id,
};
use super::*;
use crate::{
    models::{api_key, assistant_agent, service_account},
    services::{assistant_authority_tests as fixtures, guild},
};
use std::sync::{Arc, Mutex};
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::any};

mod app_plans;

const WS: &str = "wsp_00000000000000000000000000";
const MEMBER: &str = "mem_00000000000000000000000000";
const PRIVATE: &str = "rtm_00000000000000000000000002";
const NOW: &str = "2026-12-22T10:00:00Z";

#[derive(Default)]
struct Receiver {
    place: Value,
    member_role: Option<String>,
    runtime: Value,
    connections: Vec<Value>,
    agents: Vec<Value>,
    agent_cursors: std::collections::VecDeque<&'static str>,
    other_member: Option<Value>,
    departments: Vec<Value>,
    goals: Vec<Value>,
    attempts: Vec<(String, String)>,
    modern: bool,
    version_reads: usize,
    workspace_lookups: usize,
    filtered_departments: usize,
    fail_workspace: bool,
    deny_workspace_read: bool,
    lose_join: bool,
    lose_appointment: bool,
    refuse_appointment: Option<u16>,
    next_appointment: Option<Value>,
    signal_list: Option<Arc<tokio::sync::Notify>>,
    later_coordinator: bool,
    missing_incumbent: bool,
    team_pages: usize,
    start_decision: Option<Value>,
    transient: Option<u16>,
    refusal: Option<&'static str>,
    writes: Vec<String>,
}

async fn serve(f: &mut fixtures::Fixture) -> (MockServer, Arc<Mutex<Receiver>>) {
    let server = directory_fixture(f).await;
    let configured = f.state.guild.as_ref().unwrap();
    let runtime = configured.runtime_id.clone();
    let principal = f
        .state
        .db
        .collection::<Document>(service_account::COLLECTION_NAME)
        .find_one(doc! {"client_id":&configured.service_account_id})
        .await
        .unwrap()
        .unwrap()
        .get_str("_id")
        .unwrap()
        .to_string();
    let owner = f.owner.clone();
    let records = Arc::new(Mutex::new(Receiver::default()));
    let data = records.clone();
    Mock::given(any())
        .respond_with(move |req: &wiremock::Request| {
            respond(req, &mut data.lock().unwrap(), &owner, &principal, &runtime)
        })
        .mount(&server)
        .await;
    (server, records)
}

fn respond(
    req: &wiremock::Request,
    r: &mut Receiver,
    owner: &str,
    principal: &str,
    runtime: &str,
) -> ResponseTemplate {
    let path = req.url.path();
    let method = req.method.as_str();
    let mut body: Value = req.body_json().unwrap_or(Value::Null);
    let mut code = 200;
    if path == "/readyz" {
        assert!(req.headers.get("authorization").is_none());
        r.version_reads += 1;
        let mut answer = json!({"status":"ready"});
        if r.modern {
            answer["version"] = json!("1.0.0-draft.10");
        }
        return ResponseTemplate::new(200).set_body_json(answer);
    }
    assert!(req.headers.get("authorization").is_some());
    if method != "GET" {
        r.writes.push(path.into());
        if (method == "POST" && path != "/v1/people/workspaces") || method == "PATCH" {
            let key = req.headers["idempotency-key"].to_str().unwrap().to_string();
            r.attempts.push((key, canonical_digest(&body)));
        }
    }
    let response = match (method, path) {
        ("GET", "/v1/me/workspaces") => {
            assert!(r.modern);
            r.workspace_lookups += 1;
            let mut place = r.place.clone();
            place["entered"] = json!(true);
            place["role"] = json!("owner");
            json!({"subject":owner,"workspaces":[place]})
        }
        ("GET", "/v1/me") => {
            // Public worker uses the service identity. Private creation uses the person.
            use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
            let token = req.headers["authorization"].to_str().unwrap();
            let claims: Value = serde_json::from_slice(
                &URL_SAFE_NO_PAD
                    .decode(token.split('.').nth(1).unwrap())
                    .unwrap(),
            )
            .unwrap();
            let person = claims["sid"].is_string() && claims.get("delegated").is_none();
            if person || claims["purpose"] == "workspace_facts" {
                assert_eq!(claims["sub"], owner);
                let memberships = if r.place.is_null() {
                    vec![]
                } else {
                    vec![
                        json!({"workspace_id":WS,"member_id":MEMBER,"workspace_name":r.place["name"],"role":r.member_role.as_deref().unwrap_or("owner")}),
                    ]
                };
                json!({"subject":owner,"person_present":person,"memberships":memberships})
            } else {
                json!({"subject":principal,"person_present":false,"memberships":[],"runtimes":[runtime]})
            }
        }
        ("POST", "/v1/people/workspaces") => {
            let places = if r.place.is_null() {
                vec![]
            } else {
                vec![&r.place]
            };
            json!({"workspaces":places,"can_create_for":[]})
        }
        ("POST", "/v1/workspaces") => {
            if let Some(code) = r.refusal {
                let status = if code == "person_required" { 403 } else { 409 };
                return ResponseTemplate::new(status).set_body_json(json!({"code":code}));
            }
            if let Some(status) = r.transient.take() {
                return ResponseTemplate::new(status).insert_header("Retry-After", "4");
            }
            if r.fail_workspace {
                return ResponseTemplate::new(503);
            }
            code = 201;
            body["id"] = json!(WS);
            body["state"] = json!("active");
            body["revision"] = json!(1);
            body["created_at"] = json!(NOW);
            body["updated_at"] = json!(NOW);
            body["escalation_contact"] = json!(MEMBER);
            r.place = body.clone();
            body
        }
        ("GET", p) if p.ends_with(WS) && r.deny_workspace_read => {
            return ResponseTemplate::new(403);
        }
        ("GET", p) if p.ends_with(WS) => {
            let read = r.place.clone();
            if let Some(new) = r.next_appointment.take() {
                r.place["coordinator"] = new;
                r.place["revision"] = json!(3);
            }
            read
        }
        ("PATCH", p) if p.ends_with(WS) => {
            assert_eq!(req.headers["if-match"], "\"1\"");
            assert_eq!(body["coordinator_reads_all"], true);
            if let Some(status) = r.refuse_appointment.take() {
                return ResponseTemplate::new(status);
            }
            r.place["coordinator"] = body["coordinator"].clone();
            r.place["revision"] = json!(2);
            if std::mem::take(&mut r.lose_appointment) {
                return ResponseTemplate::new(503);
            }
            r.place.clone()
        }
        ("GET", "/v1/runtimes") => {
            json!({"items":if r.runtime.is_null(){vec![]}else{vec![&r.runtime]}})
        }
        ("POST", "/v1/runtimes") => {
            code = 201;
            body["id"] = json!(PRIVATE);
            body["owner_subject"] = json!(owner);
            body["state"] = json!("active");
            r.runtime = body.clone();
            json!({"runtime":body})
        }
        ("GET", p) if p.ends_with(PRIVATE) => r.runtime.clone(),
        ("GET", p) if p.ends_with(runtime) => {
            json!({"id":runtime,"principal":principal,"owner_subject":owner,"revision":1,"name":"Public",
                "state":"active","visibility":"public","delivery":{"type":"push","url":"https://example.test/events"},"created_at":NOW,"updated_at":NOW})
        }
        ("GET", p) if p.ends_with("/connections") || p.ends_with("/runtimes") => {
            json!({"items":r.connections})
        }
        ("GET", p) if p.ends_with("/team") => {
            r.team_pages += 1;
            let later = req
                .url
                .query_pairs()
                .any(|(k, v)| k == "cursor" && v == "second");
            if r.later_coordinator && !later {
                return ResponseTemplate::new(200).set_body_json(json!({
                    "departments":[],"agents":[],"coordinator":r.place["coordinator"],
                    "partial":true,"as_of":"0000000000000000001","next_cursor":"second"
                }));
            }
            if r.missing_incumbent {
                return ResponseTemplate::new(503);
            }
            let departments: Vec<_> = r
                .departments
                .iter()
                .map(|d| {
                    json!({"id":d["id"],"name":d["name"],"leader":d["leader"]["id"],
             "revision":d["revision"],"person":false,"member_count":2,"max_concurrent_runs":6})
                })
                .collect();
            let agents: Vec<_> = r
                .agents
                .iter()
                .filter(|a| a["id"] == r.place["coordinator"])
                .map(|a| {
                    json!({"id":a["id"],"name":a["name"],"runtime_id":a["runtime_id"],
                    "runtime_name":"local","external_id":a["external_id"],"revision":1,
                    "state":"active","enabled":true,"connected":true,"department_count":0,
                    "department_ids":[],"capabilities":[],"active_runs":0,"max_concurrent_runs":2})
                })
                .collect();
            json!({"departments":departments,"coordinator":r.place["coordinator"],
             "agents":agents,"partial":false,"as_of":"0000000000000000001"})
        }
        ("GET", p) if p.ends_with("/members") => {
            let mut items = vec![
                json!({"id":MEMBER,"revision":1,"subject":owner,"display_name":"Test","role":"owner","effective_role":"owner","active":true,"created_at":NOW}),
            ];
            items.extend(r.other_member.clone());
            json!({"items":items})
        }
        ("PUT", p) if p.contains("/runtimes/") && !p.contains("/agents/") => {
            let v = json!({"runtime_id":p.rsplit('/').next().unwrap(),"scopes":body["scopes"],"delivery_state":"healthy",
                    "workspace_id":WS,"revision":1,"acknowledged":"0000000000000000000","created_at":NOW});
            r.connections.retain(|c| c["runtime_id"] != v["runtime_id"]);
            r.connections.push(v.clone());
            v
        }
        ("GET", p) if p.ends_with("/agents") => {
            if let Some(cursor) = r.agent_cursors.pop_front() {
                return ResponseTemplate::new(200)
                    .set_body_json(json!({"items":[],"next_cursor":cursor}));
            }
            let mut items = r.agents.clone();
            if r.place["entered"] == true
                && req
                    .url
                    .query_pairs()
                    .any(|(k, v)| k == "may_start_for" && v == "new")
            {
                for row in &mut items {
                    row["may_start"] = r
                        .start_decision
                        .clone()
                        .unwrap_or_else(|| json!({"allowed":true,"obstacles":[]}));
                }
            }
            if let Some(signal) = r.signal_list.take() {
                signal.notify_one();
            }
            if !req
                .url
                .query_pairs()
                .any(|(k, v)| k == "may_start_for" && v == "new")
            {
                for row in &mut items {
                    row.as_object_mut().unwrap().remove("last_seen_at");
                }
            }
            let offset = req
                .url
                .query_pairs()
                .find(|(k, _)| k == "cursor")
                .and_then(|(_, n)| n.parse::<usize>().ok())
                .unwrap_or(0);
            let end = (offset + 30).min(items.len());
            json!({"items":&items[offset..end],"next_cursor":(end<items.len()).then(||end.to_string())})
        }
        ("GET", p) if p.contains("/agents/") => {
            if r.missing_incumbent
                && r.place["coordinator"]
                    .as_str()
                    .is_some_and(|id| p.ends_with(id))
            {
                return ResponseTemplate::new(404);
            }
            let mut row = r
                .agents
                .iter()
                .find(|a| p.ends_with(a["id"].as_str().unwrap()))
                .unwrap()
                .clone();
            if !req
                .url
                .query_pairs()
                .any(|(k, v)| k == "may_start_for" && v == "new")
            {
                row.as_object_mut().unwrap().remove("last_seen_at");
            }
            row
        }
        ("PUT", p) if p.contains("/agents/") && p.contains("/runtimes/") => {
            assert!(body.get("model").is_none());
            assert_eq!(body["skills"], json!([]));
            let rt = req.headers["acting-as"].to_str().unwrap();
            assert!(p.contains(rt));
            if rt == PRIVATE {
                assert_eq!(body["owner"], json!({"type":"person","id":owner}));
            }
            let external = p.rsplit('/').next().unwrap();
            // Guild keeps an agent's id and keys when it is registered again.
            let known = r
                .agents
                .iter()
                .position(|a| a["runtime_id"] == rt && a["external_id"] == external);
            if let Some(known) = known {
                let v = &mut r.agents[known];
                for field in ["name", "description", "access", "max_concurrent_runs"] {
                    v[field] = body[field].clone();
                }
                v["supports"] = body.get("supports").cloned().unwrap_or(json!([]));
                v["revision"] = json!(v["revision"].as_i64().unwrap() + 1);
                v.clone()
            } else {
                let v = json!({"id":format!("agt_{:026}",r.agents.len()+1),"revision":1,"runtime_id":rt,"external_id":external,
                    "name":body["name"],"description":body["description"],"owner":{"type":"member","id":MEMBER},
                    "access":body["access"],"state":"active","enabled":true,"max_concurrent_runs":body["max_concurrent_runs"],"active_runs":0,
                    "key_ids":[],"supports":body.get("supports").cloned().unwrap_or(json!([])),
                    "capabilities":[],"skills":[],"created_at":NOW,"updated_at":NOW});
                r.agents.push(v.clone());
                v
            }
        }
        ("DELETE", p) if p.contains("/keys/") => {
            assert!(req.headers.get("acting-as").is_none() && req.body.is_empty());
            let agent = r
                .agents
                .iter_mut()
                .find(|a| p.contains(a["id"].as_str().unwrap()))
                .unwrap();
            let key = p.rsplit('/').next().unwrap();
            agent["key_ids"]
                .as_array_mut()
                .unwrap()
                .retain(|k| k != key);
            return ResponseTemplate::new(204);
        }
        ("PUT", p)
            if p.contains("/keys/")
                && r.agents.iter().any(|a| {
                    !p.contains(a["id"].as_str().unwrap())
                        && a["key_ids"]
                            .as_array()
                            .unwrap()
                            .contains(&json!(p.rsplit('/').next().unwrap()))
                }) =>
        {
            return ResponseTemplate::new(409).set_body_json(json!({"code":"already_exists"}));
        }
        ("PUT", p) if p.contains("/agents/") => {
            assert!(req.headers.get("acting-as").is_none() && req.body.is_empty());
            let agent = r
                .agents
                .iter_mut()
                .find(|a| p.contains(a["id"].as_str().unwrap()))
                .unwrap();
            let id = p.rsplit('/').next().unwrap();
            let keys = agent["key_ids"].as_array_mut().unwrap();
            if !keys.contains(&json!(id)) {
                keys.push(json!(id));
            }
            agent.clone()
        }
        ("POST", p) if p.ends_with("/departments") => {
            code = 201;
            body["id"] = json!(format!("dep_{:026}", r.departments.len() + 1));
            body["revision"] = json!(1);
            body["state"] = json!("active");
            let leader = body["leader"].clone();
            body.as_object_mut()
                .unwrap()
                .entry("members")
                .or_insert(json!([]))
                .as_array_mut()
                .unwrap()
                .insert(0, leader);
            r.departments.push(body.clone());
            body
        }
        ("PATCH", p) if p.contains("/departments/") => {
            let d = r
                .departments
                .iter_mut()
                .find(|d| p.ends_with(d["id"].as_str().unwrap()))
                .unwrap();
            assert_eq!(req.headers["if-match"], format!("\"{}\"", d["revision"]));
            assert_eq!(body.as_object().unwrap().len(), 1);
            let leader = d["leader"].clone();
            let roster = body["members"].as_array_mut().unwrap();
            assert!(!roster.contains(&leader));
            roster.insert(0, leader);
            d["members"] = body["members"].take();
            d["revision"] = json!(d["revision"].as_i64().unwrap() + 1);
            if std::mem::take(&mut r.lose_join) {
                return ResponseTemplate::new(503);
            }
            d.clone()
        }
        ("GET", p) if p.contains("/departments/") => r
            .departments
            .iter()
            .find(|d| p.ends_with(d["id"].as_str().unwrap()))
            .unwrap()
            .clone(),
        ("GET", p) if p.ends_with("/departments") => {
            if let Some((_, key)) = req.url.query_pairs().find(|(k, _)| k == "external_id") {
                assert!(r.modern);
                assert_eq!(r.departments[0]["external_id"], key.as_ref());
                r.filtered_departments += 1;
            }
            json!({"items":r.departments})
        }
        ("POST", p) if p.ends_with("/work-items") => {
            code = 201;
            assert_eq!(body["start"], true);
            body["id"] = json!("wrk_00000000000000000000000000");
            r.goals.push(body.clone());
            body
        }
        ("GET", p) if p.ends_with("/work-items") => json!({"items":r.goals}),
        _ => panic!("unexpected workspace operation {method} {path}"),
    };
    ResponseTemplate::new(code).set_body_json(response)
}

// The person can press Create after the drafting turn has finished,
// including while a fresh, enrolled private message is in flight.
async fn start_enrolled_turn(f: &mut fixtures::Fixture) {
    use crate::services::execution_permission_dispatch::phase_b_tests;
    Box::pin(f.finish_turn(&f.row)).await;
    phase_b_tests::enroll(&f.state.db, &f.owner).await;
    let request: assistant_nyxagent::TurnRequest = serde_json::from_value(json!({
        "conversation_id":f.row.id,"text":"Review the workspace"
    }))
    .unwrap();
    let mut start = assistant_nyxagent::TurnStart::from(&request);
    start.origin = TurnOrigin::User;
    // The generic test Fixture::begin_turn leaves this admission hint off.
    start.execution_enrollment = true;
    f.row = Box::pin(assistant_nyxagent::begin_turn(
        &f.state.db,
        &f.owner,
        start,
        &f.state.encryption_keys,
    ))
    .await
    .unwrap();
    f.chat = fixtures::chat_for_row(&f.state, &f.owner, &f.row).await;
    assert!(f.chat.execution_task.is_some());
}

fn confirm_agent(card: &Value, agent: &Value) -> Request {
    let Request::Confirm(mut c) = confirm(card, agent["ref"].as_str().unwrap()) else {
        unreachable!()
    };
    c.confirm_instructions = agent["instructions"].is_string();
    c.access = serde_json::from_value(agent["access"].clone()).unwrap();
    Request::Confirm(c)
}

async fn reviewed(f: &fixtures::Fixture, person: Person, p: &Value) -> Value {
    let proposal = propose(&f.state, &f.chat, "draft_workspace", &json!({"plan":p}))
        .await
        .unwrap();
    let id = proposal_id(&proposal);
    let mut card = proposal.clone();
    for agent in p["agents"].as_array().unwrap() {
        card = human(&f.state, person, id, confirm_agent(&proposal, agent))
            .await
            .unwrap();
    }
    assert_eq!(card["can_approve"], true);
    assert_eq!(card["create_ready"], true);
    card
}

fn creation(card: &Value, start_goal: bool) -> Request {
    Request::Create(Create {
        version: card["version"].as_i64().unwrap(),
        digest: card["digest"].as_str().unwrap().into(),
        confirm_coordinator: true,
        confirm_team: false,
        confirm_hire_access: false,
        start_goal,
    })
}

async fn prepared(f: &fixtures::Fixture, person: Person, card: &Value, start: bool) -> Proposal {
    let head = store::current(&f.state.db, &f.owner, proposal_id(card))
        .await
        .unwrap();
    let plan = serde_json::from_value(card["plan"].clone()).unwrap();
    store::save(
        &f.state,
        Actor::Human(person),
        &head,
        Write::Create(prepare(&head, &plan, person, start)),
    )
    .await
    .unwrap()
}

async fn expire(db: &Database, id: &str) {
    db.collection::<Document>(COLLECTION_NAME)
        .update_one(doc! {"_id":id}, doc! {"$set":{"creation.due_at":later(-1)}})
        .await
        .unwrap();
}

#[tokio::test]
async fn creation_crash_after_every_receipt_two_replicas_share_and_goal_once() {
    use crate::{
        models::service_endpoint,
        test_utils::{set_agent_operation_scopes_enabled, test_service_endpoint},
    };
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    computer::enable(&mut f);
    records.lock().unwrap().modern = true;
    let db = &f.state.db;
    set_agent_operation_scopes_enabled(db, &f.owner, true).await;
    let catalog = crate::test_utils::test_auto_connected_catalog_service();
    db.collection::<crate::models::downstream_service::DownstreamService>(
        crate::models::downstream_service::COLLECTION_NAME,
    )
    .insert_one(&catalog)
    .await
    .unwrap();
    let service = fixtures::connected(db, &f.owner, "publishing", "https://example.com").await;
    db.collection::<Document>(crate::models::user_service::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&service},
            doc! {"$set":{"catalog_service_id":&catalog.id}},
        )
        .await
        .unwrap();
    let read = test_service_endpoint(&catalog.id, "list_posts", "GET", "/posts");
    let write = test_service_endpoint(&catalog.id, "create_post", "POST", "/posts");
    let endpoints =
        db.collection::<service_endpoint::ServiceEndpoint>(service_endpoint::COLLECTION_NAME);
    endpoints.insert_many([&read, &write]).await.unwrap();
    let mut p = plan(&f.chat.agent_id);
    p["agents"][1]["services"] = json!([{"id":service,"endpoint_ids":[read.id]}]);
    p["agents"][1]["instructions"] = json!("Review the copy.");
    let key = fixtures::ordinary_key(&f).await;
    p["agents"]
        .as_array_mut()
        .unwrap()
        .push(json!({"kind":"connected","ref":"desk","id":key,"job":"Review"}));
    p["departments"][0]["agents"] = json!(["desk"]);
    let reviewed = reviewed(&f, person, &p).await;
    let head = prepared(&f, person, &reviewed, true).await;
    let id = &head.id;
    assert!(head.expires_at > Utc::now() + chrono::Duration::days(7));
    let (_, payload) = store::open(&f.state, &head, 1).await.unwrap();
    let plan: Plan = serde_json::from_value(payload["plan"].clone()).unwrap();
    let keys: std::collections::HashSet<_> = head
        .creation
        .as_ref()
        .unwrap()
        .steps
        .iter()
        .map(|s| &s.key)
        .collect();
    assert_eq!(keys.len(), head.creation.as_ref().unwrap().steps.len());
    for (slot, step) in head.creation.as_ref().unwrap().steps.iter().enumerate() {
        let (one, two) = tokio::join!(claim(db, Some(id)), claim(db, Some(id)));
        let (one, two) = (one.unwrap(), two.unwrap());
        assert_ne!(one.is_some(), two.is_some());
        let mine = one.or(two).unwrap();
        let run = mine.creation.as_ref().unwrap();
        assert!(runnable(&plan, run, step), "{}", step.kind);
        if step.kind == "share" {
            for _ in 0..2 {
                if !guild::publish_one(&f.state).await.unwrap() {
                    break;
                }
            }
        }
        let w = Work {
            state: &f.state,
            person,
            head: &mine,
            payload: &payload,
            plan: &plan,
            run,
        };
        if slot == 1 {
            records.lock().unwrap().place["stopped"] = json!({"at":NOW,"reason":"Maintenance"});
            let writes = records.lock().unwrap().writes.len();
            assert!(matches!(
                Box::pin(execute(&w, slot)).await,
                Err(Error::Reason(_, "workspace_stopped"))
            ));
            assert_eq!(records.lock().unwrap().writes.len(), writes);
            records.lock().unwrap().place["stopped"] = Value::Null;
        }
        Box::pin(execute(&w, slot)).await.unwrap();
        let saved = store::current(db, &f.owner, id).await.unwrap();
        let receipt = &saved.creation.as_ref().unwrap().steps[slot];
        assert!(
            receipt.result.is_some(),
            "{} failed {:?}",
            step.kind,
            receipt.reason
        );
        // Also simulate losing a remote reply. With the request window
        // closed the next worker must prove success without sending a write.
        if matches!(
            step.kind.as_str(),
            "workspace"
                | "connection"
                | "runtime"
                | "connect_runtime"
                | "register"
                | "bind"
                | "department"
                | "coordinator"
                | "goal"
        ) {
            let count = records.lock().unwrap().writes.len();
            db.collection::<Document>(COLLECTION_NAME)
                .update_one(
                    doc! {"_id":id},
                    doc! {"$set":{
                        format!("creation.steps.{slot}.result"):null,
                        format!("creation.steps.{slot}.attempted_at"):later(-8*86400),
                        "creation.due_at":later(-1)
                    }},
                )
                .await
                .unwrap();
            let next = claim(db, Some(id)).await.unwrap().unwrap();
            let run = next.creation.as_ref().unwrap();
            let proof = Work {
                state: &f.state,
                person,
                head: &next,
                payload: &payload,
                plan: &plan,
                run,
            };
            if matches!(step.kind.as_str(), "workspace" | "goal") {
                let mut data = records.lock().unwrap();
                data.place["name"] = json!("Renamed");
                data.place["limits"]["max_runs_per_period"] = json!(12);
            }
            Box::pin(execute(&proof, slot)).await.unwrap();
            if matches!(step.kind.as_str(), "workspace" | "goal") {
                records.lock().unwrap().place["limits"]["max_runs_per_period"] = json!(200);
            }
            let restored = store::current(db, &f.owner, id).await.unwrap();
            assert_eq!(
                restored.creation.unwrap().steps[slot].result,
                receipt.result,
                "{}",
                step.kind
            );
            assert_eq!(records.lock().unwrap().writes.len(), count);
        }
        // Kill this replica after commit, before the next step or lease release.
        expire(db, id).await;
        if step.kind == "consent" && step.index == Some(1) {
            let rows =
                db.collection::<Document>(crate::models::workspace_template::COLLECTION_NAME);
            let scope = doc! {"user_id":&f.owner, "phase":templates::role::PHASE};
            let sealed = rows.find_one(scope.clone()).await.unwrap().unwrap();
            assert_eq!(Box::pin(execute(&w, slot)).await, Err(Error::Changed));
            let retried = store::current(db, &f.owner, id).await.unwrap();
            assert_eq!(retried.creation.unwrap().steps[slot].result, receipt.result);
            assert_eq!(rows.count_documents(scope.clone()).await.unwrap(), 1);
            assert_eq!(rows.find_one(scope).await.unwrap().unwrap(), sealed);
        }
        assert!(
            Ticket::new(&mine, run, slot, person, &plan)
                .update(&f.state, doc! {"creation.paused":true})
                .await
                .is_err()
        );
    }
    Box::pin(process(&f.state, Some(id))).await.unwrap();
    let card = human(&f.state, person, id, creation(&reviewed, true))
        .await
        .unwrap();
    assert_eq!(card["progress"]["status"], "complete");
    let step = card["progress"]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["kind"] == "register")
        .unwrap();
    let file = computer::settings(&f, person, &step["computer_agent"])
        .await
        .unwrap();
    let parsed: toml::Value = toml::from_str(file["codex"]["read"].as_str().unwrap()).unwrap();
    assert_eq!(
        parsed["agents"][0]["id"].as_str(),
        head.creation
            .as_ref()
            .unwrap()
            .steps
            .iter()
            .find(|s| s.kind == "register")
            .map(|s| s.key.as_str())
    );
    assert!(claim(db, Some(id)).await.unwrap().is_none());
    assert_eq!(
        human(&f.state, person, id, creation(&reviewed, false))
            .await
            .unwrap_err(),
        Error::Conflict
    );
    let writer = db
        .collection::<assistant_agent::AssistantAgent>(assistant_agent::COLLECTION_NAME)
        .find_one(doc! {"user_id":&f.owner,"name":"writer"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(json!(writer.access_mode_override), "nyxmode");
    assert_eq!(writer.grants.service_ids, vec![service.clone()]);
    assert!(writer.grants.platform_service_ids.is_empty() && !writer.grants.account_read);
    // The writer leads the only department, so it can give parts of its work away.
    let share = db
        .collection::<Document>(crate::models::guild_share::COLLECTION_NAME)
        .find_one(doc! {"agent_id":&writer.id,"desired":true})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(share.get_str("tools"), Ok("read_and_create"));
    let ops = &writer.operation_scopes[&service].operations;
    assert_eq!(ops.len(), 1);
    assert_eq!(ops[0].endpoint_id.as_deref(), Some(read.id.as_str()));
    let home = db
        .collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
        .find_one(doc! {"_id":writer.home_conversation_id.as_deref().unwrap()})
        .await
        .unwrap()
        .unwrap();
    let issued = db
        .collection::<Document>(api_key::COLLECTION_NAME)
        .find_one(doc! {"_id":&home.credential_api_key_id})
        .projection(doc! {"assistant_operation_scopes":1,"allow_all_services":1})
        .await
        .unwrap()
        .unwrap();
    assert!(!issued.get_bool("allow_all_services").unwrap());
    assert!(
        issued
            .get_document("assistant_operation_scopes")
            .unwrap()
            .contains_key(&service)
    );
    assert!(!card.to_string().contains(&home.credential_api_key_id));
    assert_eq!(
        db.collection::<Document>(assistant_agent::COLLECTION_NAME)
            .count_documents(doc! {"user_id":&f.owner})
            .await
            .unwrap(),
        2
    );
    let thread = db
        .collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
        .find_one(doc! {"_id":&f.chat.conversation_id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        thread
            .pending_events
            .iter()
            .filter(|e| e.id.starts_with(&format!("workspace-setup-{id}-")))
            .count(),
        1
    );
    let data = records.lock().unwrap();
    assert_eq!(data.place["limits"]["period_seconds"], 86_400);
    assert_eq!(data.place["limits"]["max_runs_per_period"], 200);
    assert_eq!(data.place["limits"]["max_depth"], 6);
    assert_eq!(data.connections.len(), 2);
    let private = data
        .connections
        .iter()
        .find(|c| c["runtime_id"] == PRIVATE)
        .unwrap();
    assert_eq!(
        private["scopes"],
        json!(["agents_manage", "work_perform", "work_create"])
    );
    assert_eq!(data.agents.len(), 3);
    for index in [0, 1] {
        let agent = data
            .agents
            .iter()
            .find(|a| a["name"] == if index == 0 { "NyxBot" } else { "writer" })
            .unwrap();
        assert_eq!(agent["description"], p["agents"][index]["job"]);
        assert_eq!(agent["skills"], json!([]));
        assert!(agent.get("model").is_none());
    }
    assert_eq!(data.agents[2]["key_ids"], json!([key]));
    assert_eq!(data.agents[2]["name"], "ci-bot");
    assert_eq!(data.departments.len(), 1);
    assert_eq!(data.version_reads, 1);
    assert!(data.workspace_lookups > 0 && data.filtered_departments > 0);
    for row in [&data.place, &data.departments[0]] {
        assert_eq!(
            row["external_id"],
            format!(
                "nyxid.ai:{}",
                row["extensions"]["nyxid.ai/setup"].as_str().unwrap()
            )
        );
    }
    assert_eq!(data.goals.len(), 1);
    assert_eq!(data.goals[0]["assignee"]["id"], data.place["coordinator"]);
}

#[tokio::test]
async fn creation_requires_new_review_and_exact_human_and_version() {
    let (f, person) = fixture().await;
    let card = reviewed(&f, person, &plan(&f.chat.agent_id)).await;
    let id = proposal_id(&card);
    assert!(
        serde_json::from_value::<Create>(
            json!({"version":1,"digest":card["digest"],"confirm_coordinator":true})
        )
        .is_err()
    );
    let stranger = Person {
        user: Uuid::new_v4(),
        sid: person.sid,
    };
    assert!(
        human(&f.state, stranger, id, creation(&card, true))
            .await
            .is_err()
    );
    let second = human(&f.state, person, id, edit(&card, card["plan"].clone()))
        .await
        .unwrap();
    assert_eq!(
        human(&f.state, person, id, creation(&card, true))
            .await
            .unwrap_err(),
        Error::Changed
    );
    for agent in ["chief", "writer"] {
        human(&f.state, person, id, confirm(&second, agent))
            .await
            .unwrap();
    }
    human(&f.state, person, id, approve(&second, true))
        .await
        .unwrap();
    assert_eq!(
        human(&f.state, person, id, creation(&second, true))
            .await
            .unwrap_err(),
        Error::Conflict
    );
    assert!(claim(&f.state.db, Some(id)).await.unwrap().is_none());
    let replica = security_readiness_service::overlapping_test_replica(&f.state.db).await;
    security_readiness_service::remove_test_replica_capability(&f.state.db, &replica, CREATE_READY)
        .await;
    let staged = draft(&f).await;
    let row = human(&f.state, person, proposal_id(&staged), Request::Read(None))
        .await
        .unwrap();
    assert_eq!(row["create_ready"], false);
    assert_eq!(
        human(
            &f.state,
            person,
            proposal_id(&staged),
            creation(&row, false)
        )
        .await
        .unwrap_err(),
        Error::Changed
    );
}

#[tokio::test]
async fn creation_prefix_conflict_proposes_only_a_new_prefix_for_owner_review() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    let mut p = plan(&f.chat.agent_id);
    p["key_prefix"] = json!("ABCDEFGHI2");
    let card = reviewed(&f, person, &p).await;
    let id = proposal_id(&card);
    prepared(&f, person, &card, true).await;
    records.lock().unwrap().refusal = Some("already_exists");
    process(&f.state, Some(id)).await.unwrap();
    let paused = human(&f.state, person, id, Request::Read(None))
        .await
        .unwrap();
    assert_eq!(paused["progress"]["steps"][0]["reason"], "prefix_taken");
    let suggestion = paused["progress"]["suggested_prefix"].as_str().unwrap();
    assert_ne!(suggestion, p["key_prefix"]);
    let thread = f
        .state
        .db
        .collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
        .find_one(doc! {"_id":&f.chat.conversation_id})
        .await
        .unwrap()
        .unwrap();
    let notice = &thread.pending_events.last().unwrap().text;
    assert!(notice.contains(&format!("ABCDEFGHI2 is used. Shall I take {suggestion}?")));
    assert!(notice.contains("confirm it on the card"));
    let resume = |prefix| {
        Request::Resume(
            serde_json::from_value(json!({
                "version":card["version"],"digest":card["digest"],"key_prefix":prefix
            }))
            .unwrap(),
        )
    };
    assert!(
        human(&f.state, person, id, resume("ABCDEFGHI2"))
            .await
            .is_err()
    );
    assert!(human(&f.state, person, id, resume("!")).await.is_err());
    assert!(
        human(&f.state, person, id, Request::Resume(decision(&card)))
            .await
            .is_err()
    );
    assert_eq!(records.lock().unwrap().attempts.len(), 1);
    let next = human(&f.state, person, id, resume("ABCDEFGHI1"))
        .await
        .unwrap();
    assert_eq!(next["version"], 2);
    assert_eq!(next["changes"], json!(["key_prefix"]));
    let mut expected = card["plan"].clone();
    expected["key_prefix"] = json!("ABCDEFGHI1");
    assert_eq!(next["plan"], expected);
    assert_eq!(next["confirmed_agents"], card["confirmed_agents"]);
    assert_eq!(next["progress"]["start_goal"], true);
    assert_eq!(
        human(&f.state, person, id, Request::Read(Some(1)))
            .await
            .unwrap()["plan"],
        card["plan"]
    );
    assert_eq!(
        human(&f.state, person, id, resume("NEW"))
            .await
            .unwrap_err(),
        Error::Changed
    );
    for _ in 0..100 {
        let row = store::current(&f.state.db, &f.owner, id).await.unwrap();
        if progress(&row)["status"] == "paused" {
            let again = human(&f.state, person, id, Request::Read(None))
                .await
                .unwrap();
            assert_eq!(again["progress"]["suggested_prefix"], "ABCDEFGHI3");
            let data = records.lock().unwrap();
            assert_ne!(data.attempts[0].0, data.attempts[1].0);
            return;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    panic!("missing second refusal");
}

#[tokio::test]
async fn creation_rotates_only_a_refused_write_key_and_keeps_the_resource_marker() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    let card = reviewed(&f, person, &plan(&f.chat.agent_id)).await;
    let id = proposal_id(&card);
    let head = prepared(&f, person, &card, false).await;
    let marker = head.creation.unwrap().steps[0].key.clone();
    records.lock().unwrap().refusal = Some("limit_reached");
    process(&f.state, Some(id)).await.unwrap();
    records.lock().unwrap().refusal = None;
    let db = &f.state.db;
    for lost in [true, false] {
        db.collection::<Document>(COLLECTION_NAME).update_one(doc!{"_id":id},
            doc!{"$set":{"creation.paused":false,"creation.session_id":person.sid.to_string(),"creation.due_at":later(-1)}}).await.unwrap();
        let head = claim(db, Some(id)).await.unwrap().unwrap();
        let run = head.creation.as_ref().unwrap();
        let (_, payload) = store::open(&f.state, &head, head.generation).await.unwrap();
        let plan = serde_json::from_value(payload["plan"].clone()).unwrap();
        let w = Work {
            state: &f.state,
            person,
            head: &head,
            payload: &payload,
            plan: &plan,
            run,
        };
        records.lock().unwrap().fail_workspace = lost;
        execute(&w, 0).await.unwrap();
    }
    let data = records.lock().unwrap();
    assert_eq!(data.version_reads, 1);
    assert!(data.place.get("external_id").is_none());
    assert_eq!(data.attempts.len(), 3);
    assert_ne!(data.attempts[0].0, data.attempts[1].0);
    assert_eq!(data.attempts[0].1, data.attempts[1].1);
    assert_eq!(data.attempts[1], data.attempts[2]);
    assert_eq!(data.place["extensions"]["nyxid.ai/setup"], marker);
}

#[test]
fn creation_backoff_is_bounded_for_unavailable_and_pending_cma() {
    use reqwest::StatusCode;
    let now = bson::DateTime::now();
    for error in [
        Error::Unavailable,
        Error::Reason(StatusCode::CONFLICT, "cma_waiting"),
    ] {
        let mut retry = None;
        let mut at = now;
        for seconds in [3, 6, 12, 24, 48, 60, 60] {
            let next = backoff(retry.as_ref(), &error, at).unwrap();
            assert_eq!(
                next.due_at.timestamp_millis() - at.timestamp_millis(),
                seconds * 1000
            );
            assert_eq!(
                next.deadline.timestamp_millis() - now.timestamp_millis(),
                300_000
            );
            at = next.due_at;
            retry = Some(next);
        }
    }
    let delay = Error::RetryAfter(
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        Duration::from_secs(350),
    );
    let retry = backoff(None, &delay, now).unwrap();
    assert!(retry.due_at > retry.deadline);
    assert!(
        backoff(
            None,
            &Error::Reason(StatusCode::CONFLICT, "cma_paused"),
            now
        )
        .is_none()
    );
    assert!(backoff(None, &Error::Refused, now).is_none());
}

#[tokio::test]
async fn creation_recovers_a_retry_deadline_without_resending_after_expiry() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    let card = reviewed(&f, person, &plan(&f.chat.agent_id)).await;
    let id = proposal_id(&card);
    prepared(&f, person, &card, false).await;
    let db = &f.state.db;
    let head = claim(db, Some(id)).await.unwrap().unwrap();
    let (_, payload) = store::open(&f.state, &head, head.generation).await.unwrap();
    let plan = serde_json::from_value(payload["plan"].clone()).unwrap();
    let run = head.creation.as_ref().unwrap();
    let work = Work {
        state: &f.state,
        person,
        head: &head,
        payload: &payload,
        plan: &plan,
        run,
    };
    records.lock().unwrap().fail_workspace = true;
    execute(&work, 0).await.unwrap();
    let saved = store::current(db, &f.owner, id).await.unwrap();
    assert_eq!(progress(&saved)["steps"][0]["status"], "running");
    db.collection::<Document>(COLLECTION_NAME)
        .update_one(
            doc! {"_id":id},
            doc! {"$set":{"creation.due_at":later(-1),"creation.steps.0.retry.deadline":later(-1)}},
        )
        .await
        .unwrap();
    process(&f.state, Some(id)).await.unwrap();
    let paused = store::current(db, &f.owner, id).await.unwrap();
    assert_eq!(progress(&paused)["status"], "paused");
    assert_eq!(progress(&paused)["steps"][0]["reason"], "unavailable");
    assert_eq!(records.lock().unwrap().attempts.len(), 1);
}

#[tokio::test]
async fn workspace_private_agent_rotates_only_owned_live_service_keys() {
    use crate::models::{downstream_service, user_service};
    use crate::services::assistant_workspaces::{operations, tests::client};
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    let db = &f.state.db;
    client(&f.state, "receiver").await.unwrap();
    let mut service = downstream_service::test_helpers::dummy_service();
    service.id = Uuid::new_v4().to_string();
    service.is_active = true;
    service.introspection_client_ids = Some(vec!["receiver".into()]);
    db.collection::<downstream_service::DownstreamService>(downstream_service::COLLECTION_NAME)
        .insert_one(&service)
        .await
        .unwrap();
    let mut connection = crate::test_utils::test_user_service(
        &Uuid::new_v4().to_string(),
        &f.owner,
        "resource",
        &Uuid::new_v4().to_string(),
        Some(&service.id),
        None,
    );
    connection.source = Some("auto_provision".into());
    db.collection::<user_service::UserService>(user_service::COLLECTION_NAME)
        .insert_one(connection)
        .await
        .unwrap();
    let old = fixtures::ordinary_key(&f).await;
    let new = fixtures::ordinary_key(&f).await;
    let denied = fixtures::ordinary_key(&f).await;
    let stolen = fixtures::ordinary_key(&f).await;
    let keys = db.collection::<Document>(api_key::COLLECTION_NAME);
    keys.update_one(doc!{"_id":&denied},doc!{"$set":{"allow_all_services":false,"allowed_service_ids":[],"allow_auto_connected_services":false}}).await.unwrap();
    keys.update_one(
        doc! {"_id":&stolen},
        doc! {"$set":{"user_id":Uuid::new_v4().to_string()}},
    )
    .await
    .unwrap();
    let agent = format!("agt_{:026}", 1);
    {
        let mut r = records.lock().unwrap();
        r.member_role = Some("member".into());
        r.place = json!({"name":"Studio","state":"active","id":WS,"owner":{"type":"person","id":f.owner},"revision":1});
        r.runtime = json!({"id":PRIVATE,"owner_subject":f.owner,"principal":f.owner,"visibility":"private","state":"active","name":"External"});
        r.agents.push(json!({"id":agent,"name":"Editor","runtime_id":PRIVATE,"external_id":"self-registered",
            "owner":{"type":"member","id":MEMBER},"access":"owner","state":"active","enabled":true,"key_ids":[]}));
        r.agents
            .push(json!({"id":format!("agt_{:026}",2),"key_ids":[new]}));
    }
    let read = || {
        operations::read(
            &f.state,
            person,
            serde_json::from_value(json!({"view":"agent_keys","workspace":WS,"agent":agent}))
                .unwrap(),
        )
    };
    let change = |kind: &str, id: &str| {
        operations::change(
            &f.state,
            person,
            serde_json::from_value(json!({"workspace":WS,"key":Uuid::new_v4(),
        "action":{"kind":kind,"agent":agent,"key_id":id}}))
            .unwrap(),
        )
    };
    let available = Box::pin(read()).await.unwrap();
    let available = available["available"].as_array().unwrap();
    assert!(
        available
            .iter()
            .all(|v| v["id"] != stolen && v.as_object().unwrap().len() == 3)
    );
    assert!(
        available
            .iter()
            .any(|v| v["id"] == old && v["allowed"] == true)
    );
    assert!(
        available
            .iter()
            .any(|v| v["id"] == denied && v["allowed"] == false)
    );
    let link = "link_agent_key";
    let remove = "remove_agent_key";
    assert!(Box::pin(change(link, &stolen)).await.is_err());
    assert!(matches!(
        Box::pin(change(link, &denied)).await,
        Err(Error::Reason(_, "key_service_denied"))
    ));
    assert!(matches!(
        Box::pin(change(link, &new)).await,
        Err(Error::Reason(_, "key_taken"))
    ));
    records.lock().unwrap().agents.pop();
    Box::pin(change(link, &old)).await.unwrap();
    Box::pin(change(link, &new)).await.unwrap();
    assert_eq!(
        records.lock().unwrap().agents[0]["key_ids"],
        json!([old, new])
    );
    keys.update_one(doc! {"_id":&old}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert_eq!(
        Box::pin(read()).await.unwrap()["linked"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    Box::pin(change(remove, &old)).await.unwrap();
    assert_eq!(records.lock().unwrap().agents[0]["key_ids"], json!([new]));
    assert!(matches!(
        Box::pin(change(link, &old)).await,
        Err(Error::Reason(_, "key_inactive"))
    ));
    records.lock().unwrap().runtime["visibility"] = json!("public");
    assert!(Box::pin(read()).await.is_err());
    assert!(Box::pin(change(remove, &new)).await.is_err());
    records.lock().unwrap().runtime["visibility"] = json!("private");
    records.lock().unwrap().agents[0]["owner"] = json!({"type":"workspace"});
    assert!(Box::pin(read()).await.is_err());
    assert!(Box::pin(change(remove, &new)).await.is_err());
    assert_eq!(records.lock().unwrap().agents[0]["key_ids"], json!([new]));
}

#[tokio::test]
async fn workspace_computer_draft_creates_two_agents_and_one_verified_settings_file() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    let mut p = plan(&f.chat.agent_id);
    p["agents"] = json!([
        {"kind":"connected","ref":"chief","name":"Coder","job":"Write code","program":"codex","repository_access":"edit"},
        {"kind":"connected","ref":"review","name":"Reviewer","job":"Check code"}
    ]);
    p["departments"] = json!([]);
    assert!(matches!(
        propose(&f.state, &f.chat, "draft_workspace", &json!({"plan":p})).await,
        Err(Error::Plan {
            reason: "computer_unavailable",
            ..
        })
    ));
    Arc::get_mut(f.state.guild.as_mut().unwrap())
        .unwrap()
        .runner_client_id = Some("computer-app".into());
    let card = Box::pin(reviewed(&f, person, &p)).await;
    let id = proposal_id(&card);
    let head = prepared(&f, person, &card, false).await;
    assert!(
        !head
            .creation
            .as_ref()
            .unwrap()
            .steps
            .iter()
            .any(|s| s.kind == "bind")
    );
    Box::pin(process(&f.state, Some(id))).await.unwrap();
    let final_card = Box::pin(human(&f.state, person, id, Request::Read(None)))
        .await
        .unwrap();
    assert_eq!(
        final_card["progress"]["status"], "complete",
        "{}",
        final_card["progress"]
    );
    let read = || {
        super::super::super::operations::read(
            &f.state,
            person,
            serde_json::from_value(json!({"view":"computer","workspace":WS,"proposal":id}))
                .unwrap(),
        )
    };
    let file = Box::pin(read()).await.unwrap();
    assert_eq!(
        file["agents"][0]["plan"],
        json!({"program":"codex","repository_access":"edit"})
    );
    assert!(file["agents"][1].get("plan").is_none());
    let document = format!(
        "{}{}{}",
        file["header"].as_str().unwrap(),
        file["agents"][0]["codex"]["edit"].as_str().unwrap(),
        file["agents"][1]["claude"]["read"].as_str().unwrap()
    );
    let parsed: Value = toml::from_str(&document).unwrap();
    assert_eq!(parsed["runtime"], PRIVATE);
    assert_eq!(parsed["agents"][0]["name"], "Coder");
    assert_eq!(parsed["agents"][0]["access"], "edit");
    assert_eq!(parsed["agents"][1]["access"], "read");
    assert_eq!(parsed["agents"][1]["description"], "Check code");
    {
        let mut db = records.lock().unwrap();
        assert_eq!(db.agents.len(), 2);
        for i in 0..2 {
            assert_eq!(db.agents[i]["key_ids"], json!([]));
            assert_eq!(parsed["agents"][i]["id"], db.agents[i]["external_id"]);
            assert_ne!(parsed["agents"][i]["id"], db.agents[i]["id"]);
        }
        db.agents[1]["owner"] = json!({"type":"workspace"});
    }
    assert_eq!(Box::pin(read()).await.unwrap_err(), Error::Changed);
}

#[tokio::test]
async fn creation_retries_a_short_outage_and_reports_completion_after_a_pause() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    let key = fixtures::ordinary_key(&f).await;
    let mut p = plan(&f.chat.agent_id);
    p["agents"] = json!([{"kind":"connected","ref":"chief","id":key,"job":"Lead"}]);
    p["departments"] = json!([]);
    let card = reviewed(&f, person, &p).await;
    let id = proposal_id(&card);
    prepared(&f, person, &card, false).await;
    records.lock().unwrap().refusal = Some("limit_reached");
    process(&f.state, Some(id)).await.unwrap();
    {
        let mut data = records.lock().unwrap();
        data.refusal = None;
        data.transient = Some(429);
    }
    let start = std::time::Instant::now();
    human(&f.state, person, id, Request::Resume(decision(&card)))
        .await
        .unwrap();
    for _ in 0..300 {
        let head = store::current(&f.state.db, &f.owner, id).await.unwrap();
        let run = head.creation.unwrap();
        assert!(!run.paused, "a short outage paused the job");
        if run.complete {
            assert!(start.elapsed() >= Duration::from_secs(4));
            let thread = f
                .state
                .db
                .collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
                .find_one(doc! {"_id":&f.chat.conversation_id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(thread.pending_events.len(), 2);
            assert!(thread.pending_events[1].text.contains("\"complete\":true"));
            let data = records.lock().unwrap();
            assert_eq!(data.attempts[1], data.attempts[2]);
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("setup never completed");
}

#[tokio::test]
async fn creation_stop_and_resume_reuses_keys_survives_draft_expiry_and_skips_goal() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    // A private runner does not depend on the NyxID publication runtime.
    f.state.guild = None;
    let key = fixtures::ordinary_key(&f).await;
    let mut p = plan(&f.chat.agent_id);
    p["agents"] = json!([{"kind":"connected","ref":"chief","id":key,"job":"Lead"}]);
    p["departments"] = json!([]);
    let initial = reviewed(&f, person, &p).await;
    assert_eq!(initial["daily_starts"], 200);
    assert_eq!(
        initial["spend_limits"],
        json!({"goal":"20000000","period":"100000000"})
    );
    let id = proposal_id(&initial);
    let limit = |daily_starts| {
        Request::Edit(Edit {
            refresh_only: false,
            version: 1,
            digest: initial["digest"].as_str().unwrap().into(),
            plan: serde_json::from_value(p.clone()).unwrap(),
            daily_starts: Some(daily_starts),
        })
    };
    assert_eq!(
        human(&f.state, person, id, limit(0)).await.unwrap_err(),
        schema::issue("daily_starts", "invalid_count")
    );
    assert_eq!(
        human(&f.state, person, id, limit(100_001))
            .await
            .unwrap_err(),
        schema::issue("daily_starts", "invalid_count")
    );
    let edited = human(&f.state, person, id, limit(17)).await.unwrap();
    assert_eq!(edited["confirmed_agents"], json!([]));
    p["goal"] = json!("Updated goal");
    let revised = propose(
        &f.state,
        &f.chat,
        "revise_workspace",
        &json!({"plan":p, "proposal_id":id, "version":2, "digest":edited["digest"]}),
    )
    .await
    .unwrap();
    Box::pin(start_enrolled_turn(&mut f)).await;
    let card = human(&f.state, person, id, confirm(&revised, "chief"))
        .await
        .unwrap();
    assert_eq!(card["daily_starts"], 17);
    assert_ne!(f.chat.turn_id.as_deref(), card["turn_id"].as_str());
    records.lock().unwrap().refusal = Some("person_required");
    let accepted = human(&f.state, person, id, creation(&card, false))
        .await
        .unwrap();
    assert_eq!(accepted["progress"]["start_goal"], false);
    let f = &f;
    let wait = |want: &'static str| async move {
        for _ in 0..300 {
            let row = store::current(&f.state.db, &f.owner, id).await.unwrap();
            if progress(&row)["status"] == want {
                return;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        let row = store::current(&f.state.db, &f.owner, id).await.unwrap();
        panic!("missing progress {want}: {}", progress(&row));
    };
    wait("paused").await;
    let resume = || {
        Request::Resume(JobRequest {
            draft_only: false,
            key_prefix: None,
            removal_review: None,
            version: 3,
            digest: card["digest"].as_str().unwrap().into(),
        })
    };
    assert_eq!(
        pending(&f.state.db, &f.owner).await.unwrap()["proposals"][0]["proposal_id"],
        id
    );
    let db = &f.state.db;
    db.collection::<Document>(crate::models::session::COLLECTION_NAME)
        .update_one(
            doc! {"_id":person.sid.to_string()},
            doc! {"$set":{"revoked":true}},
        )
        .await
        .unwrap();
    assert_eq!(
        human(&f.state, person, id, resume()).await.unwrap_err(),
        Error::Refused
    );
    assert!(
        pending(db, &Uuid::new_v4().to_string()).await.unwrap()["proposals"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let session = crate::services::token_service::create_session(db, &f.owner, None, None)
        .await
        .unwrap();
    let live = Person {
        user: person.user,
        sid: session.session_id.parse().unwrap(),
    };
    assert_eq!(
        store::current(db, &f.owner, id)
            .await
            .unwrap()
            .creation
            .unwrap()
            .session_id,
        ""
    );
    records.lock().unwrap().refusal = None;
    human(&f.state, live, id, resume()).await.unwrap();
    wait("complete").await;
    let data = records.lock().unwrap();
    assert_eq!(data.attempts[0], data.attempts[1]);
    assert!(data.goals.is_empty());
    assert_eq!(data.place["limits"]["max_runs_per_period"], 17);
    assert_eq!(data.agents.len(), 1);
}

#[tokio::test]
async fn creation_revoked_key_blocks_only_its_branch_and_never_replays_after_seven_days() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    let (good, bad) = (
        fixtures::ordinary_key(&f).await,
        fixtures::ordinary_key(&f).await,
    );
    let mut p = plan(&f.chat.agent_id);
    p["agents"] = json!([{"kind":"connected","ref":"chief","id":good,"job":"Lead"},{"kind":"connected","ref":"writer","id":bad,"job":"Write"}]);
    let card = reviewed(&f, person, &p).await;
    let head = prepared(&f, person, &card, true).await;
    let db = &f.state.db;
    // Lose access between the workspace receipt and agent registration.
    let first = claim(db, Some(&head.id)).await.unwrap().unwrap();
    let (_, payload) = store::open(&f.state, &first, 1).await.unwrap();
    let reviewed_plan = serde_json::from_value(payload["plan"].clone()).unwrap();
    let work = Work {
        state: &f.state,
        person,
        head: &first,
        payload: &payload,
        plan: &reviewed_plan,
        run: first.creation.as_ref().unwrap(),
    };
    Box::pin(execute(&work, 0)).await.unwrap();
    expire(db, &head.id).await;
    db.collection::<Document>(api_key::COLLECTION_NAME)
        .update_one(doc! {"_id":bad}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    Box::pin(process(&f.state, Some(&head.id))).await.unwrap();
    let saved = store::current(db, &f.owner, &head.id).await.unwrap();
    assert_eq!(progress(&saved)["status"], "paused");
    let run = saved.creation.as_ref().unwrap();
    assert!(remote(run, 0).is_some(), "{}", progress(&saved));
    assert!(remote(run, 1).is_none());
    assert!(result(run, "coordinator", None).is_some());
    assert!(records.lock().unwrap().goals.is_empty());

    let paused = human(&f.state, person, &head.id, Request::Stop(decision(&card)))
        .await
        .unwrap();
    assert_eq!(paused["progress"]["status"], "stopped");
    assert_eq!(paused["progress"]["workspace_id"], WS);

    let next = reviewed(&f, person, &plan(&f.chat.agent_id)).await;
    let unknown = prepared(&f, person, &next, true).await;
    let writes = records.lock().unwrap().writes.len();
    db.collection::<Document>(COLLECTION_NAME)
        .update_one(
            doc! {"_id":&unknown.id},
            doc! {"$set":{"creation.steps.0.attempted_at":later(-8*86400)}},
        )
        .await
        .unwrap();
    Box::pin(process(&f.state, Some(&unknown.id)))
        .await
        .unwrap();
    let saved = store::current(db, &f.owner, &unknown.id).await.unwrap();
    assert_eq!(progress(&saved)["steps"][0]["reason"], "unknown");
    assert_eq!(records.lock().unwrap().writes.len(), writes);
}

fn decision(card: &Value) -> JobRequest {
    JobRequest {
        draft_only: false,
        key_prefix: None,
        removal_review: card["progress"]["removal_review"]
            .as_str()
            .map(str::to_owned),
        version: card["version"].as_i64().unwrap(),
        digest: card["digest"].as_str().unwrap().into(),
    }
}

#[tokio::test]
async fn creation_stop_fences_a_leased_worker_preserves_receipts_and_never_starts_goal() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    let card = reviewed(&f, person, &plan(&f.chat.agent_id)).await;
    let head = prepared(&f, person, &card, true).await;
    let db = &f.state.db;
    let id = &head.id;
    let first = claim(db, Some(id)).await.unwrap().unwrap();
    let (_, payload) = store::open(&f.state, &first, 1).await.unwrap();
    let plan = serde_json::from_value(payload["plan"].clone()).unwrap();
    let initial = Work {
        state: &f.state,
        person,
        head: &first,
        payload: &payload,
        plan: &plan,
        run: first.creation.as_ref().unwrap(),
    };
    Box::pin(execute(&initial, 0)).await.unwrap();
    let leased = store::current(db, &f.owner, id).await.unwrap();
    let run = leased.creation.as_ref().unwrap();
    let ticket = Ticket::new(&leased, run, 1, person, &plan);
    let stranger = Person {
        user: Uuid::new_v4(),
        sid: person.sid,
    };
    assert!(
        human(&f.state, stranger, id, Request::Stop(decision(&card)))
            .await
            .is_err()
    );
    let mut wrong_version = decision(&card);
    wrong_version.version += 1;
    let mut wrong_digest = decision(&card);
    wrong_digest.digest.clear();
    for request in [wrong_version, wrong_digest] {
        assert_eq!(
            human(&f.state, person, id, Request::Stop(request))
                .await
                .unwrap_err(),
            Error::Changed
        );
    }
    ticket.check_dispatch(&f.state).await.unwrap();
    for _ in 0..2 {
        let stopped = human(&f.state, person, id, Request::Stop(decision(&card)))
            .await
            .unwrap();
        assert_eq!(stopped["progress"]["status"], "stopped");
        assert_eq!(stopped["progress"]["workspace_id"], WS);
        assert_eq!(stopped["progress"]["steps"][1]["reason"], "unknown");
    }
    let work = Work {
        head: &leased,
        run,
        ..initial
    };
    // Even a worker which already persisted intent and finished its reads
    // must pass the dispatch fence, as well as the receipt fence.
    assert_eq!(
        provision::execute(&work, &ticket, &run.steps[1])
            .await
            .unwrap_err(),
        Error::Changed
    );
    assert!(
        ticket
            .update(&f.state, doc! {"creation.steps.1.result":WS})
            .await
            .is_err()
    );
    assert!(Box::pin(execute(&work, 1)).await.is_err());
    assert!(claim(db, Some(id)).await.unwrap().is_none());
    assert!(
        pending(db, &f.owner).await.unwrap()["proposals"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        human(&f.state, person, id, Request::Resume(decision(&card)))
            .await
            .unwrap_err(),
        Error::Conflict
    );
    let saved = store::current(db, &f.owner, id).await.unwrap();
    let stopped = saved.creation.as_ref().unwrap();
    assert!(stopped.epoch > run.epoch && stopped.session_id.is_empty());
    assert!(saved.expires_at > Utc::now() + chrono::Duration::days(6));
    assert!(saved.expires_at <= Utc::now() + chrono::Duration::days(7));
    assert!(stopped.steps[1..].iter().all(|s| s.result.is_none()));
    let (version, _) = store::open(&f.state, &saved, 1).await.unwrap();
    assert_eq!(saved.expires_at, version.expires_at);
    let inspect = propose(
        &f.state,
        &f.chat,
        "inspect_workspace_setup",
        &json!({"proposal_id":id}),
    )
    .await
    .unwrap();
    assert_eq!(inspect["progress"], progress(&saved));
    assert_eq!(inspect["setup_status"], "stopped");
    let audit: Vec<_> = db
        .collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
        .find(doc! {"user_id":&f.owner,"event_type":"workspace_creation_stopped"})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(audit.len(), 1);
    let details = audit[0].get_document("event_data").unwrap();
    assert_eq!(details.get_str("proposal_id").unwrap(), id);
    assert!(!details.contains_key("plan") && !details.contains_key("session_id"));
    let data = records.lock().unwrap();
    assert_eq!(data.writes, vec!["/v1/workspaces"]);
    assert!(data.goals.is_empty());
}

#[tokio::test]
async fn creation_idle_sweep_skips_readiness_and_worker_waits_for_share_without_sweep() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    guild::ensure_indexes(&f.state.db).await.unwrap();
    let original = super::super::tests::earlier_share(&f, 1).await;
    let mut p = plan(&f.chat.agent_id);
    p["agents"].as_array_mut().unwrap().truncate(1);
    p["departments"] = json!([]);
    let card = reviewed(&f, person, &p).await;
    let head = prepared(&f, person, &card, false).await;
    let db = &f.state.db;
    let worker = async {
        Box::pin(process(&f.state, Some(&head.id))).await.unwrap();
    };
    let publisher = async {
        for _ in 0..500 {
            let row = store::current(db, &f.owner, &head.id).await.unwrap();
            if row
                .creation
                .unwrap()
                .steps
                .iter()
                .any(|s| s.reason.as_deref() == Some(WAIT))
            {
                assert!(guild::publish_one(&f.state).await.unwrap());
                return;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
        panic!("did not wait for Share");
    };
    tokio::join!(Box::pin(worker), Box::pin(publisher));
    let saved = store::current(db, &f.owner, &head.id).await.unwrap();
    assert_eq!(progress(&saved)["status"], "complete");
    assert_eq!(saved.creation.unwrap().epoch, 1);
    let shares = db.collection::<Document>(crate::models::guild_share::COLLECTION_NAME);
    assert_eq!(
        shares
            .count_documents(doc! {"agent_id":&f.chat.agent_id})
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        shares
            .find_one(doc! {"_id":"share-1"})
            .await
            .unwrap()
            .unwrap(),
        original
    );
    assert_eq!(records.lock().unwrap().agents.len(), 1);
    let replica = security_readiness_service::overlapping_test_replica(db).await;
    security_readiness_service::remove_test_replica_capability(db, &replica, CREATE_READY).await;
    assert!(
        security_readiness_service::require_serving(db, CREATE_READY)
            .await
            .is_err()
    );
    sweep(&f.state).await.unwrap();
}

mod computer;
mod leadership;

mod mounted;

#[tokio::test]
async fn workspace_setup_creates_sixteen_departments_with_thirty_two_agents() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    Arc::get_mut(f.state.guild.as_mut().unwrap())
        .unwrap()
        .runner_client_id = Some("computer-app".into());
    let mut input = plan(&f.chat.agent_id);
    input["coordinator"] = json!("r0");
    input["agents"] = json!((0..32).map(|i|json!({
        "kind":"connected","ref":format!("r{i}"),"name":format!("Worker{i}"),"job":"Check changes"
    })).collect::<Vec<_>>());
    input["departments"]=json!((1..=16).map(|i|json!({
        "name":format!("Group {i}"), "lead":format!("r{i}"),
        "agents":if i<=4 {(0..3).map(|j|format!("r{}",5+(i-1)*3+j)).collect::<Vec<_>>()}else{vec![format!("r{}",i+12)]}
    })).collect::<Vec<_>>());
    let card = Box::pin(reviewed(&f, person, &input)).await;
    let id = proposal_id(&card);
    Box::pin(prepared(&f, person, &card, false)).await;
    Box::pin(process(&f.state, Some(id))).await.unwrap();
    let done = Box::pin(human(&f.state, person, id, Request::Read(None)))
        .await
        .unwrap();
    assert_eq!(
        done["progress"]["status"], "complete",
        "{}",
        done["progress"]
    );
    let r = records.lock().unwrap();
    assert_eq!(r.agents.len(), 32);
    assert_eq!(r.departments.len(), 16);
    assert!(
        r.departments[0]["members"]
            .as_array()
            .unwrap()
            .contains(&r.departments[4]["leader"])
    );
}
