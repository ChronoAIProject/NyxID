use super::super::{operations, tests::WS};
use super::*;
use crate::services::assistant_acknowledgement_service as acks;
use std::sync::{Arc, Mutex};
use wiremock::{Mock, MockServer, Request, ResponseTemplate, matchers::any};

mod github;

const ME: &str = "mem_00000000000000000000000001";
const SOMEONE: &str = "mem_00000000000000000000000002";
const COORD: &str = "agt_00000000000000000000000001";
const LEAD: &str = "agt_00000000000000000000000002";
const RUNNER: &str = "agt_00000000000000000000000003";
const DEPT: &str = "dep_00000000000000000000000001";
const ID: &str = "trg_00000000000000000000000001";
const ITEM: &str = "wrk_00000000000000000000000001";
const START: &str = "2027-03-14T07:00:00Z";
const NEXT: &str = "2027-03-15T06:30:00Z";

struct Service {
    role: &'static str,
    item: Value,
    stopped: bool,
    left: bool,
    keys: std::collections::HashMap<String, (Value, Value)>,
    hold: Option<(
        tokio::sync::oneshot::Sender<()>,
        std::sync::mpsc::Receiver<()>,
    )>,
    writes: usize,
    lose_creation: bool,
}

fn schedule() -> Value {
    json!({"id":ID,"revision":3,"name":"Issues","enabled":true,"originator":ME,
        "source":{"type":"schedule","cron":"30 2 * * *","time_zone":"America/New_York","missed":"skip","overlap":"skip"},
        "template":{"title":"Triage","goal":"Review issues","labels":["keep"],"assignee":{"type":"agent","id":COORD}},
        "last_fired_at":START,"next_fire_at":NEXT})
}

fn ok(data: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(data)
}

impl Service {
    fn answer(&mut self, r: &Request, subject: &str) -> ResponseTemplate {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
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
        if r.url.path() == "/v1/people/workspaces" {
            assert_ne!(claims["delegated"], true);
            return ok(
                json!({"can_create_for":[],"workspaces":[{"id":WS,"name":"Team","role":self.role,"state":"archived","entered":true,"owner":{"type":"person","id":subject}}]}),
            );
        }
        assert_eq!(claims["sub"], subject);
        let person = claims["sid"].is_string() && claims.get("delegated").is_none();
        if !person {
            assert_eq!(claims["delegated"], true);
            assert_eq!(claims["purpose"], "workspace_recurring");
            assert!(claims.get("sid").is_none());
            assert!(claims.get("name").is_none());
        }
        if r.url.path() == "/v1/me" && self.left {
            return ok(json!({"person_present":person,"subject":subject,"memberships":[]}));
        }
        if r.url.path() == "/v1/me" {
            return ok(
                json!({"person_present":person,"subject":subject,"memberships":[{
                "member_id":ME,"role":self.role,"workspace_id":WS,"workspace_name":"Team"}]}),
            );
        }
        let p = r
            .url
            .path()
            .strip_prefix(&format!("/v1/workspaces/{WS}"))
            .unwrap();
        let query = |k: &str, v: &str| r.url.query_pairs().any(|(a, b)| a == k && b == v);
        if r.method == "GET" {
            if p.is_empty() {
                let mut w = json!({"id":WS,"revision":1,"state":"active","owner":{"type":"person","id":subject},"name":"Team","coordinator":COORD});
                if self.stopped {
                    w["stopped"] = json!({"at":START,"reason":"maintenance"});
                }
                return ok(w);
            }
            let agent = |id: &str| {
                let mut row = json!({"id":id,"enabled":true,"state":"active","revision":1,"name":"Robin",
                    "access":"owner","owner":{"type":"member","id":ME},"runtime_id":"rtm_00000000000000000000000001",
                    "runtime_name":"local","external_id":id,"connected":true,"department_count":0,
                    "department_ids":[],"capabilities":[],"active_runs":0,"max_concurrent_runs":1,
                    "may_start":{"allowed":true,"obstacles":[]}});
                if id == RUNNER {
                    row["supports"] = json!(["other", "commands"]);
                }
                row
            };
            if p == "/team" {
                assert!(query("may_start_for", "new"));
                return ok(
                    json!({"as_of":"0000000000000000002","partial":false,"agents":[agent(COORD),agent(RUNNER)],"departments":[],"coordinator":COORD}),
                );
            }
            if let Some(id) = p.strip_prefix("/agents/") {
                assert!(query("may_start_for", "new"));
                return ok(agent(id));
            }
            if p == format!("/departments/{DEPT}") {
                return ok(
                    json!({"id":DEPT,"state":"active","revision":5,"name":"Engineering","description":"",
                    "leader":{"type":"agent","id":LEAD},"members":[],"routing":"leader"}),
                );
            }
            if p == "/events" {
                assert!(query("type", "trigger.fired") && query("order", "newest"));
                let fired = |n: u64, outcome: &str| {
                    json!({
                    "id":format!("evt_{n:026}"),"type":"trigger.fired","specversion":"1.0","source":"","subject":ID,
                    "time":START,"datacontenttype":"application/json","dataschema":"","workspaceid":WS,
                    "sequence":format!("{n:019}"),"actortype":"trigger","actorid":ID,
                    "data":{"id":ID,"outcome":outcome,"work_item_id":ITEM,"fired_for":START}})
                };
                return ok(
                    json!({"items":[fired(2,"skipped_overlap"),fired(1,"created")],"more":false,"through":"0000000000000000001"}),
                );
            }
            if p == format!("/work-items/{ITEM}") {
                if self.item["source"]["type"] == "github" {
                    return ok(
                        json!({"id":ITEM,"key":"A-2","status":"backlog","originator":ME,
                        "created_by":{"type":"trigger","id":ID},"input":{"repository":"octo/site","number":23,"body":"issue text stays out"}}),
                    );
                }
                return ok(
                    json!({"id":ITEM,"key":"A-2","status":"completed","originator":ME,
                    "created_by":{"type":"trigger","id":ID},"result":{"summary":"Checked","output":{"raw":"hidden"}}}),
                );
            }
            if p == "/triggers" {
                let mut hook = schedule();
                hook["source"] = json!({"type":"webhook"});
                if self.item.is_null() {
                    return ok(json!({"items":[]}));
                }
                return ok(json!({"items":[hook,self.item]}));
            }
            if p == format!("/triggers/{ID}") && !self.item.is_null() {
                if let Some((started, release)) = self.hold.take() {
                    started.send(()).unwrap();
                    release
                        .recv_timeout(std::time::Duration::from_secs(10))
                        .unwrap();
                }
                return ok(self.item.clone());
            }
            return ResponseTemplate::new(404);
        }
        if !person {
            return ResponseTemplate::new(403).set_body_json(json!({"code":"person_required"}));
        }
        if p == format!("/triggers/{ID}/rotate-secret") {
            assert_eq!(r.method, "POST");
            self.writes += 1;
            return ok(json!({"secret":format!("whsec_{}=","b".repeat(43))}));
        }
        if r.method == "DELETE" {
            assert_eq!(p, format!("/triggers/{ID}"));
            self.writes += 1;
            self.item = Value::Null;
            return ResponseTemplate::new(204);
        }
        if self.stopped {
            return ResponseTemplate::new(409);
        }
        let status = if r.method == "POST" { 201 } else { 200 };
        let key = r.headers["idempotency-key"].to_str().unwrap();
        let body: Value = r.body_json().unwrap();
        if let Some((first, answer)) = self.keys.get(key) {
            if first != &body {
                return ResponseTemplate::new(409);
            }
            return ResponseTemplate::new(status).set_body_json(answer);
        }
        if body["source"]["cron"] == "*/2 * * * *" {
            return ResponseTemplate::new(400).set_body_json(json!({"code":"invalid_request",
            "errors":[{"field":"/source/cron","message":"developer detail"}]}));
        }
        if body["name"] == "Full workspace" {
            return ResponseTemplate::new(409).set_body_json(json!({"code":"limit_reached",
            "limit":"triggers_per_workspace","detail":"developer detail"}));
        }
        let answer = if status == 201 {
            assert_eq!(p, "/triggers");
            let mut new = schedule();
            for k in ["name", "template", "source"] {
                new[k] = body[k].clone();
            }
            self.item = new;
            if self.item["source"]["type"] == "github" {
                json!({"trigger":self.item,"signing_secret":{"secret":format!("whsec_{}=","a".repeat(43))}})
            } else {
                json!({"trigger":self.item})
            }
        } else {
            assert_eq!(p, format!("/triggers/{ID}"));
            assert_eq!(r.method, "PATCH");
            let rev = self.item["revision"].as_u64().unwrap();
            if r.headers["if-match"].to_str().unwrap() != format!("\"{rev}\"") {
                return ResponseTemplate::new(412);
            }
            for (k, v) in body.as_object().unwrap() {
                self.item[k] = v.clone();
            }
            self.item["revision"] = json!(rev + 1);
            self.item.clone()
        };
        self.writes += 1;
        self.keys.insert(key.to_owned(), (body, answer.clone()));
        if status == 201 && std::mem::take(&mut self.lose_creation) {
            return ResponseTemplate::new(502);
        }
        ResponseTemplate::new(status).set_body_json(answer)
    }
}

async fn service(server: &MockServer, person: Person) -> Arc<Mutex<Service>> {
    let store = Arc::new(Mutex::new(Service {
        role: "member",
        item: schedule(),
        stopped: false,
        left: false,
        keys: Default::default(),
        hold: None,
        writes: 0,
        lose_creation: false,
    }));
    let remote = store.clone();
    Mock::given(any())
        .respond_with(move |r: &Request| remote.lock().unwrap().answer(r, &person.user.to_string()))
        .mount(server)
        .await;
    store
}

async fn page(state: &AppState, p: Person, workspace: &str, id: Option<&str>) -> Result<Value> {
    operations::read(
        state,
        p,
        serde_json::from_value(json!({"view":"recurring","workspace":workspace,"proposal":id}))
            .unwrap(),
    )
    .await
}
async fn write(state: &AppState, p: Person, mut action: Value, key: Uuid) -> Result<Value> {
    action["kind"] = json!("recurring");
    operations::change(
        state,
        p,
        serde_json::from_value::<operations::Change>(
            json!({"workspace":WS,"key":key,"action":action}),
        )
        .unwrap()
        .with_route(Some(
            crate::services::billing::route_inventory::BillingRoutePolicy::Exempt("Workspace test"),
        )),
    )
    .await
}
fn create() -> Value {
    json!({"action":"create","goal":"Check issues.\n分配给同事。","title":"Triage","cron":"30 2 * * *","time_zone":"America/New_York"})
}

#[tokio::test]
async fn workspace_recurring_preserves_goal_clock_result_revision_and_key() {
    let (mut f, p) = tests::fixture().await;
    let server = tests::directory_fixture(&mut f).await;
    let remote = service(&server, p).await;
    let rows = page(&f.state, p, WS, None).await.unwrap();
    assert_eq!(rows["items"].as_array().unwrap().len(), 1);
    let item = &rows["items"][0];
    assert_eq!(item["last"]["id"], ITEM);
    assert_eq!(item["last"]["summary"], "Checked");
    assert!(!rows.to_string().contains("hidden"));
    // Spring forward. 02:30 is missing and the service fires at 03:00.
    let local = |ts: &Value| {
        ts.as_str()
            .unwrap()
            .parse::<chrono::DateTime<Utc>>()
            .unwrap()
            .with_timezone(&chrono_tz::America::New_York)
            .format("%H:%M")
            .to_string()
    };
    assert_eq!(local(&item["last_fired_at"]), "03:00");
    assert_eq!(local(&item["next_fire_at"]), "02:30");
    let edit = json!({"command":{"action":"edit","revision":3,"id":ID,"title":"New title"}});
    write(&f.state, p, edit.clone(), Uuid::new_v4())
        .await
        .unwrap();
    assert_eq!(remote.lock().unwrap().item["template"]["labels"][0], "keep");
    assert_eq!(
        write(&f.state, p, edit, Uuid::new_v4()).await,
        Err(Error::Changed)
    );
    let mut too_often = create();
    too_often["cron"] = json!("*/2 * * * *");
    assert!(matches!(
        write(&f.state, p, json!({"command":too_often}), Uuid::new_v4()).await,
        Err(Error::Reason(_, "schedule_cron"))
    ));
    let mut full = create();
    full["name"] = json!("Full workspace");
    assert!(matches!(
        write(&f.state, p, json!({"command":full}), Uuid::new_v4()).await,
        Err(Error::Reason(_, "limit_triggers_per_workspace"))
    ));
    let mut cmd = create();
    cmd["assignee"] = json!(DEPT);
    cmd["expected_lead"] = json!(COORD);
    assert_eq!(
        write(&f.state, p, json!({"command":cmd}), Uuid::new_v4()).await,
        Err(Error::Changed)
    );
    cmd["expected_lead"] = json!(LEAD);
    let key = Uuid::new_v4();
    for _ in 0..2 {
        write(&f.state, p, json!({"command":cmd}), key)
            .await
            .unwrap();
    }
    let service = remote.lock().unwrap();
    assert_eq!(service.writes, 2);
    assert_eq!(service.item["source"]["overlap"], "skip");
    assert_eq!(service.item["template"]["goal"], cmd["goal"]);
    assert_eq!(service.item["template"]["department_id"], DEPT);
    assert_eq!(service.item["template"]["assignee"]["id"], LEAD);
}

#[tokio::test]
async fn workspace_recurring_checks_originator_admin_and_stopped_workspace() {
    let (mut f, p) = tests::fixture().await;
    let server = tests::directory_fixture(&mut f).await;
    let remote = service(&server, p).await;
    remote.lock().unwrap().item["originator"] = json!(SOMEONE);
    let cmd = |op: &str, rev: i32| json!({"command":{"action":op,"id":ID,"revision":rev}});
    for action in ["pause", "delete", "edit"] {
        assert_eq!(
            write(&f.state, p, cmd(action, 3), Uuid::new_v4()).await,
            Err(Error::Refused)
        );
    }
    remote.lock().unwrap().role = "admin";
    assert_eq!(
        write(&f.state, p, cmd("edit", 3), Uuid::new_v4()).await,
        Err(Error::Refused)
    );
    write(&f.state, p, cmd("pause", 3), Uuid::new_v4())
        .await
        .unwrap();
    remote.lock().unwrap().stopped = true;
    assert!(matches!(
        write(&f.state, p, json!({"command":create()}), Uuid::new_v4()).await,
        Err(Error::Reason(_, "workspace_stopped"))
    ));
    write(&f.state, p, cmd("delete", 4), Uuid::new_v4())
        .await
        .unwrap();
    assert_eq!(remote.lock().unwrap().writes, 2);
}

#[tokio::test]
async fn workspace_recurring_owner_switches_only_their_own_pause() {
    let (mut f, p) = tests::fixture().await;
    let server = tests::directory_fixture(&mut f).await;
    let remote = service(&server, p).await;
    let cmd = |op: &str, rev: i32| json!({"command":{"action":op,"id":ID,"revision":rev}});
    let paused = write(&f.state, p, cmd("pause", 3), Uuid::new_v4())
        .await
        .unwrap();
    assert_eq!(paused["enabled"], false);
    remote.lock().unwrap().item["switched_off"] = json!({"reason":"admin","at":START,
        "by":{"type":"member","id":SOMEONE}});
    let rows = page(&f.state, p, WS, None).await.unwrap();
    assert_eq!(rows["items"][0]["switched_off"]["by"]["id"], SOMEONE);
    assert_eq!(
        write(&f.state, p, cmd("resume", 4), Uuid::new_v4()).await,
        Err(Error::Refused)
    );
    remote.lock().unwrap().item["switched_off"] = json!({"reason":"owner","at":START,
        "by":{"type":"member","id":ME}});
    let resumed = write(&f.state, p, cmd("resume", 4), Uuid::new_v4())
        .await
        .unwrap();
    assert_eq!(resumed["enabled"], true);
    assert_eq!(remote.lock().unwrap().writes, 2);
}

#[tokio::test]
async fn recurring_chat_omits_command_agents_and_refuses_their_ids_in_proposals() {
    let (mut f, p) = tests::fixture().await;
    let server = tests::directory_fixture(&mut f).await;
    let remote = service(&server, p).await;
    let name = "workspace_recurring";
    let list = json!({"action":"list","workspace_id":WS});
    let listing = Box::pin(propose(&f.state, &f.chat, name, &list))
        .await
        .unwrap();
    assert_eq!(listing["agents"], json!([{"id":COORD,"name":"Robin"}]));

    let mut cmd = create();
    cmd["workspace_id"] = json!(WS);
    cmd["assignee"] = json!(RUNNER);
    assert!(matches!(
        Box::pin(propose(&f.state, &f.chat, name, &cmd)).await,
        Err(Error::Refused)
    ));
    cmd["assignee"] = json!(COORD);
    let proposal = Box::pin(propose(&f.state, &f.chat, name, &cmd))
        .await
        .unwrap();
    assert!(proposal["review_url"].is_string());
    assert_eq!(remote.lock().unwrap().writes, 0);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn workspace_recurring_private_link_bound_to_person_workspace_and_single_click() {
    let (mut f, p) = tests::fixture().await;
    let server = tests::directory_fixture(&mut f).await;
    let remote = service(&server, p).await;
    tests::flag(&f, flags::WORKSPACE_SETUP_FLAG_KEY, false).await;
    for include in [false, true] {
        let listing = Box::pin(propose(
            &f.state,
            &f.chat,
            "workspace_recurring",
            &json!({"action":"list","include_archived":include}),
        ))
        .await
        .unwrap();
        assert_eq!(
            listing["workspaces"].as_array().unwrap().len(),
            usize::from(include)
        );
    }
    let name = "workspace_recurring";
    let mut cmd = create();
    cmd["workspace_id"] = json!(WS);
    let listing = propose(
        &f.state,
        &f.chat,
        name,
        &json!({"action":"list","workspace_id":WS}),
    )
    .await
    .unwrap();
    assert_eq!(listing["items"][0]["id"], ID);
    let tools = Box::pin(
        crate::services::assistant_account_tools::virtual_service_for(&f.state.db, &f.chat),
    )
    .await;
    assert!(tools.endpoints.iter().any(|tool| tool.name == name));
    let captured = server.received_requests().await.unwrap();
    let token = captured[0].headers["authorization"]
        .to_str()
        .unwrap()
        .strip_prefix("Bearer ")
        .unwrap();
    let (client, _) = super::super::tests::client(&f.state, "receiver")
        .await
        .unwrap();
    let claims = super::super::introspect(&f.state, &client, token)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claims.delegated, Some(true));
    assert!(claims.sid.is_none());
    tests::flag(&f, flags::WORKSPACES_FLAG_KEY, false).await;
    assert!(
        super::super::introspect(&f.state, &client, token)
            .await
            .unwrap()
            .is_none()
    );
    tests::flag(&f, flags::WORKSPACES_FLAG_KEY, true).await;
    let (prepared, failed) = Box::pin(crate::handlers::assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__workspace_recurring",
        &cmd,
    ))
    .await;
    assert!(!failed, "{}", prepared["error"]);
    assert!(prepared.get("acknowledgement_id").is_none());
    let id = prepared["review_url"]
        .as_str()
        .unwrap()
        .split_once("recurring=")
        .unwrap()
        .1;
    assert_eq!(remote.lock().unwrap().writes, 0);
    assert!(
        page(&f.state, p, "wsp_00000000000000000000000001", Some(id))
            .await
            .is_err()
    );
    let other = super::super::tests::login(&f.state, false).await;
    super::super::tests::flag(&f.state, &other, true).await;
    let other = Person::authenticated(&other).unwrap();
    assert_eq!(
        page(&f.state, other, WS, Some(id)).await,
        Err(Error::Missing)
    );
    let view = page(&f.state, p, WS, Some(id)).await.unwrap();
    assert_eq!(view["change"]["assignee"]["id"], COORD);
    let mut click = json!({"proposal":id,"review":"changed"});
    assert_eq!(
        write(&f.state, p, click.clone(), Uuid::new_v4()).await,
        Err(Error::Changed)
    );
    click["review"] = view["review"].clone();
    write(&f.state, p, click.clone(), Uuid::new_v4())
        .await
        .unwrap();
    assert_eq!(
        write(&f.state, p, click.clone(), Uuid::new_v4()).await,
        Err(Error::Missing)
    );
    // The link now only says that its owner confirmed it, also after the
    // ten minutes of an open review.
    let again = page(&f.state, p, WS, Some(id)).await.unwrap();
    assert!(again["confirmed_at"].is_string());
    assert_eq!(again.as_object().unwrap().len(), 1);
    let rows = f
        .state
        .db
        .collection::<Document>(crate::models::workspace_proposal::COLLECTION_NAME);
    let kept = rows.find_one(doc! {"_id":id}).await.unwrap().unwrap();
    let expiry = kept.get_datetime("expires_at").unwrap().to_chrono();
    assert!(expiry > Utc::now() + chrono::Duration::days(6));
    assert_eq!(
        page(&f.state, other, WS, Some(id)).await,
        Err(Error::Missing)
    );
    assert_eq!(
        page(&f.state, p, "wsp_00000000000000000000000001", Some(id)).await,
        Err(Error::Missing)
    );
    remote.lock().unwrap().left = true;
    assert_eq!(page(&f.state, p, WS, Some(id)).await, Err(Error::Missing));
    remote.lock().unwrap().left = false;
    tests::flag(&f, flags::WORKSPACES_FLAG_KEY, false).await;
    assert!(page(&f.state, p, WS, Some(id)).await.is_err());
    tests::flag(&f, flags::WORKSPACES_FLAG_KEY, true).await;
    let past = bson::DateTime::from_chrono(Utc::now() - chrono::Duration::seconds(1));
    rows.update_one(doc! {"_id":id}, doc! {"$set":{"expires_at":past}})
        .await
        .unwrap();
    assert_eq!(page(&f.state, p, WS, Some(id)).await, Err(Error::Missing));
    // A review that nobody confirmed in time.
    let late = propose(&f.state, &f.chat, name, &cmd).await.unwrap();
    let late = late["review_url"].as_str().unwrap();
    let late = late.split_once("recurring=").unwrap().1;
    assert!(page(&f.state, p, WS, Some(late)).await.is_ok());
    rows.update_one(doc! {"_id":late}, doc! {"$set":{"expires_at":past}})
        .await
        .unwrap();
    assert_eq!(page(&f.state, p, WS, Some(late)).await, Err(Error::Missing));
    assert_eq!(remote.lock().unwrap().writes, 1);
    f.chat.guest = true;
    assert!(propose(&f.state, &f.chat, name, &cmd).await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn workspace_recurring_owner_channel_checks_live_private_binding() {
    use crate::models::nyxbot_channel as channel;
    let (mut f, p) = tests::fixture().await;
    let server = tests::directory_fixture(&mut f).await;
    let remote = service(&server, p).await;
    let db = &f.state.db;
    let channels = db.collection::<Document>(channel::COLLECTION_NAME);
    channels.insert_one(doc!{"_id":"bot","user_id":&f.owner,"status":"active","platform":"private","binding_id":"route"}).await.unwrap();
    db.collection::<Document>(channel::THREADS_COLLECTION_NAME).insert_one(doc!{"_id":"route","user_id":&f.owner,
        "channel_id":"bot","partition":"one","owner_chat":true,"kind":"private","platform_chat_id":"chat"}).await.unwrap();
    let channel =
        doc! {"nyxbot_channel_id":"bot","partition":"one","platform":"private","thread":null};
    db.collection::<Document>(assistant_conversation::COLLECTION_NAME).update_one(doc!{"_id":&f.row.id},
        doc!{"$set":{"active_turn.origin":"channel","active_turn.asked_from":&channel,"reply_channel":&channel}}).await.unwrap();
    let row = db
        .collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
        .find_one(doc! {"_id":&f.row.id})
        .await
        .unwrap()
        .unwrap();
    let chat = acks::chat_for_conversation(db, &row)
        .await
        .unwrap()
        .unwrap();
    let request = json!({"action":"pause","workspace_id":WS,"id":ID,"revision":3});
    let proposal = propose(&f.state, &chat, "workspace_recurring", &request)
        .await
        .unwrap();
    assert!(proposal["review_url"].is_string());
    // Keep the channel private but replace the route during the remote read.
    let (started, pending) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    remote.lock().unwrap().hold = Some((started, wait));
    let swap = async {
        tokio::time::timeout(std::time::Duration::from_secs(10), pending)
            .await
            .unwrap()
            .unwrap();
        channels
            .update_one(doc! {"_id":"bot"}, doc! {"$set":{"binding_id":"changed"}})
            .await
            .unwrap();
        release.send(()).unwrap();
    };
    let (result, ()) = tokio::join!(
        Box::pin(propose(&f.state, &chat, "workspace_recurring", &request)),
        swap
    );
    assert!(result.is_err());
    db.collection::<Document>(channel::THREADS_COLLECTION_NAME)
        .update_one(doc! {"_id":"route"}, doc! {"$set":{"owner_chat":false}})
        .await
        .unwrap();
    assert!(
        propose(&f.state, &chat, "workspace_recurring", &request)
            .await
            .is_err()
    );
    assert_eq!(remote.lock().unwrap().writes, 0);
}

#[tokio::test]
async fn workspace_recurring_modes_prepare_only_and_reject_a_stale_review() {
    use crate::models::{assistant_agent, assistant_settings::AccessMode, workspace_proposal};
    let (mut f, p) = tests::fixture().await;
    let server = tests::directory_fixture(&mut f).await;
    let store = service(&server, p).await;
    for mode in [
        AccessMode::Nyxmode,
        AccessMode::AskEveryTime,
        AccessMode::Autopilot,
    ] {
        f.state
            .db
            .collection::<Document>(assistant_agent::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&f.chat.agent_id},
                doc! {"$set":{"access_mode_override":bson::to_bson(&mode).unwrap()}},
            )
            .await
            .unwrap();
        let revision = store.lock().unwrap().item["revision"].as_u64().unwrap();
        let args = json!({"workspace_id":WS,"id":ID,"revision":revision,"action":"edit","goal":"Private issue triage"});
        let (prepared, failed) = Box::pin(crate::handlers::assistant_team::execute_tool(
            &f.state,
            &f.chat,
            "nyxid__workspace_recurring",
            &args,
        ))
        .await;
        assert!(!failed, "{}", prepared["error"]);
        assert!(prepared.get("acknowledgement_id").is_none());
        let id = prepared["review_url"]
            .as_str()
            .unwrap()
            .split_once("recurring=")
            .unwrap()
            .1;
        let stored = f
            .state
            .db
            .collection::<Document>(workspace_proposal::COLLECTION_NAME)
            .find_one(doc! {"_id":id})
            .await
            .unwrap()
            .unwrap();
        assert!(stored.get_binary_generic("sealed").is_ok());
        assert!(!stored.to_string().contains("Private issue triage"));
        let preview = page(&f.state, p, WS, Some(id)).await.unwrap();
        store.lock().unwrap().item["revision"] = json!(revision + 1);
        let click = json!({"proposal":id,"review":preview["review"]});
        assert_eq!(
            write(&f.state, p, click, Uuid::new_v4()).await,
            Err(Error::Changed)
        );
    }
    assert_eq!(store.lock().unwrap().writes, 0);
}
