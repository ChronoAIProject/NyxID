use super::*;
use crate::{
    models::{assistant_agent, assistant_settings::AccessMode, org_membership},
    services::{
        assistant_acknowledgement_service as acks,
        assistant_workspaces::{operations, tests::WS},
    },
    test_utils::test_user,
};
use std::sync::{Arc, Mutex};
use wiremock::{Mock, ResponseTemplate, matchers::any};

const ME: &str = "mem_00000000000000000000000001";
const ANA: &str = "mem_00000000000000000000000002";
const JAY: &str = "mem_00000000000000000000000003";
const VIEWER: &str = "mem_00000000000000000000000004";

struct Service {
    members: Vec<Value>,
    owner: Value,
    writes: Vec<Value>,
    refuse_leave: bool,
    lose_put: bool,
}

fn member(id: &str, name: &str, role: &str) -> Value {
    json!({"id":id,"subject":Uuid::new_v4(),"display_name":name,"role":role,"effective_role":role,"revision":1,"active":true})
}

impl Service {
    async fn mount(server: &wiremock::MockServer, person: Person) -> Arc<Mutex<Self>> {
        let mut me = member(ME, "Me", "owner");
        me["subject"] = json!(person.user);
        let service = Arc::new(Mutex::new(Self {
            members: vec![
                me,
                member(ANA, "Ana", "member"),
                member(JAY, "Jay", "admin"),
                member(VIEWER, "Viewer", "viewer"),
            ],
            owner: json!({"type":"person","id":person.user}),
            writes: vec![],
            refuse_leave: false,
            lose_put: false,
        }));
        let remote = service.clone();
        Mock::given(any())
            .respond_with(move |r: &wiremock::Request| remote.lock().unwrap().answer(r, person))
            .mount(server)
            .await;
        service
    }

    fn answer(&mut self, req: &wiremock::Request, person: Person) -> ResponseTemplate {
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let token = req.headers["authorization"].to_str().unwrap();
        let claims: Value = serde_json::from_slice(
            &URL_SAFE_NO_PAD
                .decode(token.split('.').nth(1).unwrap())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(claims["sub"], person.user.to_string());
        let human = claims["sid"].is_string() && claims.get("delegated").is_none();
        if !human {
            assert_eq!(claims["purpose"], "workspace_facts");
            assert_eq!(req.method, "GET");
        }
        let ok = |v: Value| ResponseTemplate::new(200).set_body_json(v);
        let base = format!("/v1/workspaces/{WS}");
        let path = req.url.path();
        if path == "/v1/me" {
            let memberships:Vec<_>=self.members.iter().filter(|m|m["id"]==ME && m["active"]==true).map(|m|json!({"workspace_id":WS,"workspace_name":"Desk","role":m["effective_role"],"member_id":ME})).collect();
            return ok(
                json!({"subject":person.user,"person_present":human,"memberships":memberships}),
            );
        }
        if path == base {
            let archive = req.method == "PATCH";
            if archive {
                assert!(
                    req.headers.contains_key("if-match")
                        && req.headers.contains_key("idempotency-key")
                );
                let body: Value = req.body_json().unwrap();
                assert_eq!(body["state"], "archived");
                self.writes.push(body);
            }
            return ok(
                json!({"id":WS,"name":"Desk","owner":self.owner,"state":if archive{"archived"}else{"active"},"key_prefix":"DK","revision":if archive{8}else{7},"escalation_contact":ME,"spend_unit":"credit","limits":{},"created_at":Utc::now(),"updated_at":Utc::now()}),
            );
        }
        if path == format!("{base}/members") {
            return ok(json!({"items":self.members}));
        }
        assert!(human);
        assert!(!req.headers.contains_key("acting-as"));
        if req.method == "DELETE" {
            assert_eq!(path, format!("{base}/members/{}", person.user));
            self.writes.push(json!({"delete":req.url.query()}));
            if self.refuse_leave {
                return ResponseTemplate::new(503);
            }
            self.members[0]["active"] = json!(false);
            return ResponseTemplate::new(204);
        }
        assert_eq!(req.method, "PUT");
        let m = self
            .members
            .iter_mut()
            .find(|m| path == format!("{base}/members/{}", m["subject"].as_str().unwrap()))
            .unwrap();
        let body: Value = req.body_json().unwrap();
        assert_eq!(body["display_name"], m["display_name"]);
        m["role"] = body["role"].clone();
        m["effective_role"] = m["role"].clone();
        m["revision"] = json!(m["revision"].as_u64().unwrap() + 1);
        self.writes.push(body);
        if self.lose_put {
            return ResponseTemplate::new(503);
        }
        ok(m.clone())
    }
}

async fn view(s: &AppState, p: Person, kind: &str, proposal: Option<&str>) -> Result<Value> {
    let q = json!({"view":kind,"workspace":proposal.is_none().then_some(WS),"proposal":proposal});
    Box::pin(operations::read(s, p, serde_json::from_value(q).unwrap())).await
}
async fn send(s: &AppState, p: Person, action: Value) -> Result<Value> {
    let q = json!({"key":Uuid::new_v4(),"workspace":action["proposal"].is_null().then_some(WS),"action":action});
    Box::pin(operations::change(s, p, serde_json::from_value(q).unwrap())).await
}

#[tokio::test]
async fn role_choices_enforce_owner_admin_member_and_organization_ceiling() {
    let (mut f, p) = tests::fixture().await;
    let server = tests::directory_fixture(&mut f).await;
    let remote = Service::mount(&server, p).await;
    let db = &f.state.db;
    let roles = || view(&f.state, p, "roles", None);
    let choose = |v: &Value, id: &str, role: &str| {
        send(
            &f.state,
            p,
            json!({"kind":"change_role","review":v["review"],"member":id,"role":role}),
        )
    };
    let first = roles().await.unwrap();
    assert_eq!(first["members"][0]["choices"], json!([]));
    assert_eq!(
        first["members"][1]["choices"],
        json!(["viewer", "admin", "owner"])
    );
    assert!(!first.to_string().contains("subject"));
    assert_eq!(choose(&first, ME, "admin").await, Err(Error::Refused));
    choose(&first, ANA, "owner").await.unwrap();
    assert_eq!(choose(&first, ANA, "admin").await, Err(Error::Changed));
    let second = roles().await.unwrap();
    assert!(choose(&second, ME, "member").await.is_err());
    send(&f.state,p,json!({"kind":"change_role","review":second["review"],"member":ME,"role":"admin","new_owner":ANA})).await.unwrap();
    {
        let mut r = remote.lock().unwrap();
        assert_eq!(r.writes[1]["new_owner"], ANA);
        r.owner["id"] = r.members[1]["subject"].clone();
    }
    let admin = roles().await.unwrap();
    assert_eq!(admin["members"][3]["choices"], json!(["member"]));
    for (id, role) in [(ANA, "admin"), (VIEWER, "admin"), (JAY, "member")] {
        assert_eq!(choose(&admin, id, role).await, Err(Error::Refused));
    }
    choose(&admin, VIEWER, "member").await.unwrap();
    remote.lock().unwrap().members[0] = json!({"id":ME,"display_name":"Me","active":true,"subject":p.user,"revision":3,"role":"member","effective_role":"member"});
    assert_eq!(roles().await, Err(Error::Refused));
    assert_eq!(choose(&admin, JAY, "member").await, Err(Error::Refused));
    let org = Uuid::new_v4().to_string();
    db.collection(user::COLLECTION_NAME)
        .insert_one(test_user(&org, user::UserType::Org))
        .await
        .unwrap();
    let members = remote.lock().unwrap().members.clone();
    for m in members {
        let id = m["subject"].as_str().unwrap();
        if m["id"] != ME {
            db.collection(user::COLLECTION_NAME)
                .insert_one(test_user(id, user::UserType::Person))
                .await
                .unwrap();
        }
        let role = if m["id"] == VIEWER { "member" } else { "admin" };
        db.collection::<Document>(org_membership::COLLECTION_NAME).insert_one(doc!{"_id":Uuid::new_v4().to_string(),"org_user_id":&org,"member_user_id":id,"role":role,"created_at":bson::DateTime::now()}).await.unwrap();
    }
    {
        let mut r = remote.lock().unwrap();
        r.owner = json!({"type":"organization","id":org});
        r.members[0]["role"] = json!("admin");
        r.members[0]["effective_role"] = json!("admin");
    }
    let org_admin = roles().await.unwrap();
    assert_eq!(org_admin["members"][3]["choices"], json!(["viewer"]));
    assert_eq!(choose(&org_admin, ANA, "member").await, Err(Error::Refused));
    assert_eq!(
        choose(&org_admin, VIEWER, "admin").await,
        Err(Error::Refused)
    );
    choose(&org_admin, JAY, "member").await.unwrap();
    choose(&roles().await.unwrap(), JAY, "admin").await.unwrap();
    // In an organization only organization administrators can become owners.
    // The organization keeps the workspace, so removal has no heir parameter.
    {
        let mut r = remote.lock().unwrap();
        for (i, role) in [(0, "owner"), (1, "member")] {
            r.members[i]["role"] = json!(role);
            r.members[i]["effective_role"] = json!(role);
        }
    }
    let v = view(&f.state, p, "leave", None).await.unwrap();
    assert_eq!(v["candidates"].as_array().unwrap().len(), 2);
    send(
        &f.state,
        p,
        json!({"kind":"leave","review":v["review"],"new_owner":ANA}),
    )
    .await
    .unwrap();
    assert_eq!(
        remote.lock().unwrap().writes.last(),
        Some(&json!({"delete":null}))
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn last_owner_picks_once_and_a_failed_leave_keeps_the_promotion() {
    let (mut f, p) = tests::fixture().await;
    let server = tests::directory_fixture(&mut f).await;
    let remote = Service::mount(&server, p).await;
    let read = || view(&f.state, p, "leave", None);
    let depart = |v: &Value, id: &str| {
        send(
            &f.state,
            p,
            json!({"kind":"leave","review":v["review"],"new_owner":id}),
        )
    };
    let first = read().await.unwrap();
    assert_eq!(first["candidates"].as_array().unwrap().len(), 2);
    assert_eq!(depart(&first, VIEWER).await, Err(Error::Invalid));
    remote.lock().unwrap().members[2]["active"] = json!(false);
    assert_eq!(depart(&first, JAY).await, Err(Error::Changed));
    let one = read().await.unwrap();
    assert_eq!(one["candidates"].as_array().unwrap().len(), 1);
    remote.lock().unwrap().refuse_leave = true;
    remote.lock().unwrap().lose_put = true;
    assert!(matches!(
        depart(&one, ANA).await,
        Err(Error::Reason(_, "owner_added_leave_unconfirmed"))
    ));
    assert_eq!(depart(&one, ANA).await, Err(Error::Changed));
    remote.lock().unwrap().refuse_leave = false;
    let retry = read().await.unwrap();
    assert_eq!(retry["last_owner"], false);
    let (a, b) = tokio::join!(depart(&retry, ANA), depart(&retry, ANA));
    assert_ne!(a.is_ok(), b.is_ok());
    assert_eq!(read().await, Err(Error::Missing));
    let del = json!({"delete":format!("new_owner={ANA}")});
    assert_eq!(
        remote.lock().unwrap().writes,
        vec![
            json!({"display_name":"Ana","role":"owner"}),
            del.clone(),
            del
        ]
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn role_chat_requires_one_signed_click_on_the_exact_proposal() {
    for mode in [
        AccessMode::Nyxmode,
        AccessMode::AskEveryTime,
        AccessMode::Autopilot,
    ] {
        let (mut f, p) = tests::fixture().await;
        let server = tests::directory_fixture(&mut f).await;
        let remote = Service::mount(&server, p).await;
        let db = &f.state.db;
        db.collection::<Document>(assistant_agent::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&f.chat.agent_id},
                doc! {"$set":{"access_mode_override":bson::to_bson(&mode).unwrap()}},
            )
            .await
            .unwrap();
        let args = json!({"workspace_id":WS,"person":"Ana","role":"admin"});
        remote.lock().unwrap().members[2]["display_name"] = json!("ANA");
        assert!(matches!(
            Box::pin(propose(&f.state, &f.chat, "workspace_role", &args)).await,
            Err(Error::Reason(_, "ambiguous_member"))
        ));
        remote.lock().unwrap().members[2]["display_name"] = json!("Jay");
        let (prepared, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
            &f.state, &f.chat, ROLE, &args,
        ))
        .await;
        assert!(!error, "{}", prepared["error"]);
        let card = mode == AccessMode::AskEveryTime;
        let id = prepared[if card {
            "acknowledgement_id"
        } else {
            "button_id"
        }]
        .as_str()
        .unwrap();
        if card {
            assert!(
                Box::pin(acks::decide(db, &f.owner, &f.row.id, id, true))
                    .await
                    .is_err()
            )
        } else {
            let list = Box::pin(human(&f.state, p, "", Request::List(f.row.id.clone())))
                .await
                .unwrap();
            assert_eq!(list["role_button"], id);
        }
        let v = view(&f.state, p, "roles", Some(id)).await.unwrap();
        assert_eq!(v["button"], !card);
        let click = |role: &str| {
            send(
                &f.state,
                p,
                json!({"kind":"change_role","proposal":id,"member":ANA,"role":role,"review":v["review"]}),
            )
        };
        assert_eq!(click("owner").await, Err(Error::Changed));
        remote.lock().unwrap().members[1]["revision"] = json!(2);
        assert_eq!(click("admin").await, Err(Error::Changed));
        remote.lock().unwrap().members[1]["revision"] = json!(1);
        assert!(remote.lock().unwrap().writes.is_empty());
        click("admin").await.unwrap();
        assert!(click("admin").await.is_err());
        assert_eq!(remote.lock().unwrap().writes.len(), 1);
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn deletion_review_checks_solo_deferred_and_stale_choices_before_personal_writes() {
    use operations::erasure;
    let (mut f, p) = tests::fixture().await;
    let server = tests::directory_fixture(&mut f).await;
    let remote = Service::mount(&server, p).await;
    let user = p.user.to_string();
    f.state.workspaces.as_mut().unwrap().operator_role = Some("cleanup".into());
    let preview = || erasure::preview(&f.state, p);
    let first = preview().await.unwrap();
    let desk = &first["items"][0];
    assert_eq!(desk["group"], "handover");
    assert_eq!(desk["candidates"].as_array().unwrap().len(), 2);
    let decide =
        |choice: &str, heir: Option<&str>| {
            erasure::plan(&serde_json::to_vec(&json!({"workspaces":{"choices":[{
        "member":ME,"workspace":WS,"choice":choice,"new_owner":heir,"review":desk["review"]
    }]}})).unwrap(),false)
        };
    let session = Some((&f.state, p));
    let mut defer = decide("decide", None);
    Box::pin(defer.prepare(session, &user, &user)).await;
    let mut transfer = decide("handover", Some(ANA));
    let others = remote.lock().unwrap().members.split_off(1);
    Box::pin(transfer.prepare(session, &user, &user)).await;
    assert!(remote.lock().unwrap().writes.is_empty());
    let alone = preview().await.unwrap();
    assert_eq!(alone["items"][0]["group"], "alone");
    let solo = view(&f.state, p, "leave", None).await.unwrap();
    let choice = json!({"kind":"leave","review":solo["review"],"archive":true});
    let mut disabled = f.state.clone();
    disabled.workspaces.as_mut().unwrap().operator_role = None;
    assert!(
        view(&disabled, p, "leave", None)
            .await
            .unwrap()
            .get("archive")
            .is_none()
    );
    assert_eq!(
        send(&disabled, p, choice.clone()).await,
        Err(Error::Changed)
    );
    assert!(remote.lock().unwrap().writes.is_empty());
    let result = send(&f.state, p, choice).await;
    assert_eq!(solo["archive"], true);
    assert_eq!(result.unwrap()["ok"], true);
    assert_eq!(remote.lock().unwrap().writes.len(), 1);
    {
        let mut service = remote.lock().unwrap();
        service.members.extend(others);
        service.writes.clear();
    }
    let mut plan = decide("handover", Some(ANA));
    Box::pin(plan.prepare(session, &user, &user)).await;
    assert_eq!(
        remote.lock().unwrap().writes,
        vec![
            json!({"display_name":"Ana","role":"owner"}),
            json!({"delete":format!("new_owner={ANA}")})
        ]
    );
    f.state.db.drop().await.unwrap();
}
