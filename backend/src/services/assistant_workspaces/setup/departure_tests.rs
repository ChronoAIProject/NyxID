use super::*;
use crate::models::{guild_run, guild_share, workspace_proposal};
use crate::{
    models::{
        assistant_acknowledgement as approvals, assistant_agent, assistant_settings::AccessMode,
    },
    services::{
        assistant_acknowledgement_service as acks,
        assistant_workspaces::{operations, tests::WS},
    },
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

const ME: &str = "mem_00000000000000000000000001";
const NEXT: &str = "mem_00000000000000000000000002";
const ALSO: &str = "mem_00000000000000000000000003";

async fn services(server: &MockServer, person: Person, other: &[&str], status: u16, partial: bool) {
    let base = format!("/v1/workspaces/{WS}");
    let ws = json!({"id":WS,"name":"Team","revision":3,"state":"active","role":"owner","entered":true,"owner":{"type":"person","id":person.user}});
    Mock::given(method("POST"))
        .and(path("/v1/people/workspaces"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"workspaces":[ws],"can_create_for":[]})),
        )
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(base.clone()))
        .respond_with(ResponseTemplate::new(200).set_body_json(ws))
        .mount(server)
        .await;
    let owners: Vec<_> = other
        .iter()
        .map(|id| {
            let name = if *id == NEXT { "Alex" } else { "Sam" };
            json!({"id":id,"subject":id,"effective_role":"owner","revision":4,"role":"owner","active":true,"display_name":name})
        })
        .collect();
    let first = json!({"items":[
        {"id":ME,"subject":person.user,"effective_role":"owner","revision":4,"role":"owner","active":true,"display_name":"Me"},
        {"id":"mem_00000000000000000000000004","revision":7,"role":"owner","active":false,"subject":"former","display_name":"Former"}
    ],"next_cursor":"rest"});
    Mock::given(method("GET"))
        .and(path(format!("{base}/members")))
        .respond_with(move |r: &wiremock::Request| {
            let rest = r
                .url
                .query_pairs()
                .any(|(k, v)| k == "cursor" && v == "rest");
            if rest {
                ResponseTemplate::new(200).set_body_json(json!({"items":owners}))
            } else {
                ResponseTemplate::new(200).set_body_json(&first)
            }
        })
        .mount(server)
        .await;
    let user = person.user.to_string();
    let left = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let removed = left.clone();
    Mock::given(method("GET"))
        .and(path("/v1/me"))
        .respond_with(move |_: &wiremock::Request| {
            let memberships = if removed.load(std::sync::atomic::Ordering::SeqCst) {
                json!([])
            } else {
                json!([{"workspace_id":WS,"role":"owner","member_id":ME}])
            };
            ResponseTemplate::new(200).set_body_json(json!({
                "subject":user,"person_present":true,"partial":partial,"memberships":memberships
            }))
        })
        .mount(server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(format!("{base}/members/{}", person.user)))
        .respond_with(move |_: &wiremock::Request| {
            left.store(true, std::sync::atomic::Ordering::SeqCst);
            ResponseTemplate::new(status)
        })
        .mount(server)
        .await;
}

async fn review(state: &AppState, person: Person, id: Option<&str>) -> Result<Value> {
    let query = serde_json::from_value(
        json!({"view":"leave","proposal":id,"workspace":id.is_none().then_some(WS)}),
    )
    .unwrap();
    Box::pin(operations::read(state, person, query)).await
}

async fn leave(
    state: &AppState,
    person: Person,
    id: Option<&str>,
    review: &Value,
    to: Option<&str>,
) -> Result<Value> {
    let action = json!({"kind":"leave","proposal":id,"review":review,"new_owner":to});
    let input = serde_json::from_value(
        json!({"key":Uuid::new_v4(),"workspace":id.is_none().then_some(WS),"action":action}),
    )
    .unwrap();
    Box::pin(operations::change(state, person, input)).await
}

#[tokio::test]
async fn leaving_from_private_chat_requires_one_live_signed_action_in_each_mode() {
    for mode in [
        AccessMode::Nyxmode,
        AccessMode::AskEveryTime,
        AccessMode::Autopilot,
    ] {
        let (mut f, person) = tests::fixture().await;
        let server = tests::directory_fixture(&mut f).await;
        services(&server, person, &[NEXT, ALSO], 204, false).await;
        let db = &f.state.db;
        db.collection::<Document>(assistant_agent::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&f.chat.agent_id},
                doc! {"$set":{"access_mode_override":bson::to_bson(&mode).unwrap()}},
            )
            .await
            .unwrap();
        let args = json!({"workspace_id":WS});
        assert!(matches!(
            acks::known_action_class(LEAVE, &args),
            Some(acks::OwnerActionClass::Destructive)
        ));
        assert!(
            Box::pin(propose(
                &f.state,
                &f.chat,
                "workspace_leave",
                &json!({"workspace_id":WS,"new_owner":NEXT})
            ))
            .await
            .is_err()
        );
        assert!(
            Box::pin(propose(
                &f.state,
                &f.chat,
                "workspace_leave",
                &json!({"workspace_id":WS,"subject":"other"})
            ))
            .await
            .is_err()
        );
        f.chat.guest = true;
        assert_eq!(
            Box::pin(propose(&f.state, &f.chat, "workspace_leave", &args)).await,
            Err(Error::Refused)
        );
        f.chat.guest = false;
        let (prepared, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
            &f.state, &f.chat, LEAVE, &args,
        ))
        .await;
        assert!(!error, "leave preparation failed: {}", prepared["error"]);
        let button = mode == AccessMode::Autopilot;
        let id = prepared[if button {
            "button_id"
        } else {
            "acknowledgement_id"
        }]
        .as_str()
        .unwrap();
        if button {
            assert!(prepared.get("acknowledgement_id").is_none());
            let list = Box::pin(human(&f.state, person, "", Request::List(f.row.id.clone())))
                .await
                .unwrap();
            assert_eq!(list["leave_button"], id);
        } else {
            let card = db
                .collection::<approvals::AssistantAcknowledgement>(approvals::COLLECTION_NAME)
                .find_one(doc! {"_id":id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(card.status, "pending");
            assert_eq!(card.confirmation.unwrap().risk, "destructive");
            assert!(
                Box::pin(acks::decide(db, &f.owner, &f.row.id, id, true))
                    .await
                    .is_err()
            );
        }
        assert!(
            server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .all(|r| r.method != "DELETE")
        );
        let view = review(&f.state, person, Some(id)).await.unwrap();
        assert_eq!(view["button"], button);
        assert_eq!(view["conversation"], f.row.id);
        assert_eq!(view["owners"].as_array().unwrap().len(), 2);
        for bad in [None, Some(ME)] {
            assert_eq!(
                leave(&f.state, person, Some(id), &view["review"], bad).await,
                Err(Error::Invalid)
            );
        }
        let digest = &view["review"];
        assert!(
            review(
                &f.state,
                Person {
                    sid: Uuid::new_v4(),
                    ..person
                },
                Some(id)
            )
            .await
            .is_err()
        );
        assert!(
            Box::pin(intent::open(&f.state, person, id, false))
                .await
                .is_err()
        );
        assert!(
            leave(&f.state, person, Some(id), digest, Some(NEXT))
                .await
                .is_ok()
        );
        assert!(
            leave(&f.state, person, Some(id), digest, Some(NEXT))
                .await
                .is_err()
        );
        let calls = server.received_requests().await.unwrap();
        let sent: Vec<_> = calls.iter().filter(|r| r.method == "DELETE").collect();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].url.query().unwrap(), format!("new_owner={NEXT}"));
        assert_eq!(
            sent[0].url.path(),
            format!("/v1/workspaces/{WS}/members/{}", person.user)
        );
        assert!(sent[0].body.is_empty());
        assert!(!sent[0].headers.contains_key("acting-as"));
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn leaving_rechecks_owners_and_reads_back_a_lost_reply_without_repeating() {
    let (mut f, person) = tests::fixture().await;
    let server = tests::directory_fixture(&mut f).await;
    services(&server, person, &[], 204, false).await;
    let view = review(&f.state, person, None).await.unwrap();
    assert_eq!(view["last_owner"], true);
    assert!(
        leave(&f.state, person, None, &view["review"], None)
            .await
            .is_err()
    );
    assert!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|r| r.method != "DELETE")
    );
    for partial in [true, false] {
        server.reset().await;
        services(&server, person, &[NEXT], 503, partial).await;
        assert_eq!(
            leave(&f.state, person, None, &view["review"], Some(NEXT)).await,
            Err(Error::Changed)
        );
        let latest = review(&f.state, person, None).await.unwrap();
        let result = leave(&f.state, person, None, &latest["review"], Some(NEXT)).await;
        if partial {
            assert!(matches!(result, Err(Error::Reason(_, "leave_unconfirmed"))));
        } else {
            assert_eq!(result.unwrap()["ok"], true);
        }
        let calls = server.received_requests().await.unwrap();
        assert_eq!(calls.iter().filter(|r| r.method == "DELETE").count(), 1);
        assert_eq!(calls.last().unwrap().url.path(), "/v1/me");
        let sent = calls.iter().find(|r| r.method == "DELETE").unwrap();
        assert_eq!(sent.url.query(), Some(format!("new_owner={NEXT}").as_str()));
    }
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn switching_an_agent_checks_the_revision_and_projects_only_the_reason() {
    let (mut f, person) = tests::fixture().await;
    let server = tests::directory_fixture(&mut f).await;
    let id = "agt_00000000000000000000000001";
    let base = format!("/v1/workspaces/{WS}/agents");
    let mut agent = json!({"id":id,"name":"Research","owner":{"type":"member","id":ME},"state":"active","enabled":false,"access":"owner",
        "runtime_id":"rtm_00000000000000000000000001","revision":4,"switched_off":{"reason":"future","by":"never disclose"}});
    Mock::given(method("GET"))
        .and(path(base.clone()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":[agent]})))
        .mount(&server)
        .await;
    let data = operations::read(
        &f.state,
        person,
        serde_json::from_value(json!({"workspace":WS,"view":"agents"})).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(
        data["items"][0]["switched_off"],
        json!({"reason":"unknown"})
    );
    Mock::given(method("GET"))
        .and(path("/v1/me"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({"subject":person.user,"person_present":true,
            "memberships":[{"workspace_id":WS,"role":"admin","member_id":ME}]})),
        )
        .mount(&server)
        .await;
    let read = Mock::given(method("GET")).and(path(format!("{base}/{id}")));
    read.respond_with(ResponseTemplate::new(200).set_body_json(&agent))
        .up_to_n_times(1)
        .expect(1)
        .with_priority(1)
        .mount(&server)
        .await;
    let invalid=serde_json::from_value(json!({"workspace":WS,"key":Uuid::new_v4(),"action":{"kind":"switch_agent","agent":id,"revision":4,"enabled":true}})).unwrap();
    assert_eq!(
        Box::pin(operations::change(&f.state, person, invalid)).await,
        Err(Error::Refused)
    );
    agent["switched_off"]["reason"] = json!("admin");
    Mock::given(method("GET"))
        .and(path(format!("{base}/{id}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(&agent))
        .mount(&server)
        .await;
    agent["revision"] = json!(5);
    agent["switched_off"]["reason"] = json!("owner");
    Mock::given(method("PATCH"))
        .and(path(format!("{base}/{id}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(agent))
        .mount(&server)
        .await;
    let key = Uuid::new_v4();
    let change=serde_json::from_value(json!({"workspace":WS,"key":key,"action":{"kind":"switch_agent","agent":id,"revision":4,"enabled":true}})).unwrap();
    let result = Box::pin(operations::change(&f.state, person, change))
        .await
        .unwrap();
    assert_eq!(result["enabled"], false);
    assert_eq!(result["switched_off"], json!({"reason":"owner"}));
    let calls = server.received_requests().await.unwrap();
    let sent = calls.iter().find(|r| r.method == "PATCH").unwrap();
    assert_eq!(calls.iter().filter(|r| r.method == "PATCH").count(), 1);
    assert_eq!(sent.headers["if-match"], "\"4\"");
    assert_eq!(sent.headers["idempotency-key"], key.to_string());
    assert_eq!(sent.body_json::<Value>().unwrap(), json!({"enabled":true}));
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn a_denied_expired_or_downgraded_departure_cannot_send() {
    for case in ["denied", "expired", "mode"] {
        let (mut f, person) = tests::fixture().await;
        let server = tests::directory_fixture(&mut f).await;
        services(&server, person, &[NEXT], 204, false).await;
        let db = &f.state.db;
        let agents = db.collection::<Document>(assistant_agent::COLLECTION_NAME);
        let source = doc! {"_id":&f.chat.agent_id};
        agents
            .update_one(
                source.clone(),
                doc! {"$set":{"access_mode_override":if case=="mode" {"autopilot"}else{"nyxmode"}}},
            )
            .await
            .unwrap();
        let intent = Box::pin(propose(
            &f.state,
            &f.chat,
            "workspace_leave",
            &json!({"workspace_id":WS}),
        ))
        .await
        .unwrap();
        let id = intent[if case == "mode" {
            "button_id"
        } else {
            "acknowledgement_id"
        }]
        .as_str()
        .unwrap();
        let view = review(&f.state, person, Some(id)).await.unwrap();
        match case {
            "denied" => {
                Box::pin(acks::decide(db, &f.owner, &f.row.id, id, false))
                    .await
                    .unwrap();
            }
            "expired" => {
                db.collection::<Document>(workspace_proposal::COLLECTION_NAME)
                    .update_one(
                        doc! {"proposal_id":id},
                        doc! {"$set":{"expires_at":bson::DateTime::from_millis(0)}},
                    )
                    .await
                    .unwrap();
            }
            _ => {
                agents
                    .update_one(source, doc! {"$set":{"access_mode_override":"nyxmode"}})
                    .await
                    .unwrap();
            }
        }
        assert!(
            leave(&f.state, person, Some(id), &view["review"], None)
                .await
                .is_err()
        );
        assert!(
            server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .all(|r| r.method != "DELETE")
        );
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn viewer_can_leave_a_stopped_workspace_and_only_personal_shares_here_end() {
    let (mut f, person) = tests::fixture().await;
    let server = tests::directory_fixture(&mut f).await;
    let base = format!("/v1/workspaces/{WS}");
    let db = &f.state.db;
    let me = json!({"subject":person.user,"person_present":true,
        "memberships":[{"workspace_id":WS,"member_id":ME,"role":"viewer"}]});
    Mock::given(path("/v1/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(me))
        .mount(&server)
        .await;
    let place = json!({"id":WS,"name":"Studio","state":"active","revision":1,
        "owner":{"type":"organization","id":"org"},"stopped":{"at":"2026-12-01T00:00:00Z","reason":"Paused"}});
    Mock::given(path(base.clone()))
        .respond_with(ResponseTemplate::new(200).set_body_json(place))
        .mount(&server)
        .await;
    let roster = json!({"items":[{"id":ME,"subject":person.user,"effective_role":"viewer","revision":1,"active":true,"role":"viewer","display_name":"Reader"},
        {"id":NEXT,"subject":"other","effective_role":"owner","revision":1,"active":true,"role":"owner","display_name":"Owner"}]});
    Mock::given(path(format!("{base}/members")))
        .respond_with(ResponseTemplate::new(200).set_body_json(roster))
        .mount(&server)
        .await;
    let shares = db.collection::<Document>(guild_share::COLLECTION_NAME);
    let jobs = db.collection::<Document>(guild_run::COLLECTION_NAME);
    for (id, user, workspace) in [
        ("live", f.owner.as_str(), WS),
        ("pending", &f.owner, WS),
        ("other", &f.owner, "elsewhere"),
        ("peer", "another", WS),
        ("org", "org", WS),
    ] {
        let mut row = doc! {"_id":id,"user_id":user,"workspace_id":workspace,"agent_id":id,"generation":4_i64,"desired":true,"status":"pending","tools":"read"};
        if id == "org" {
            row.insert("organization", doc! {});
        }
        if id == "live" {
            row.insert("status", "active");
            row.insert("may_be_live", true);
        }
        shares.insert_one(row).await.unwrap();
        jobs.insert_one(doc!{"_id":id,"user_id":user,"workspace_id":workspace,"reason":"authorization","phase":"waiting"}).await.unwrap();
    }
    Mock::given(method("DELETE"))
        .and(path(format!("{base}/members/{}", person.user)))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let view = review(&f.state, person, None).await.unwrap();
    assert_eq!(view["owners"], json!([]));
    assert_eq!(view["last_owner"], false);
    assert_eq!(
        leave(&f.state, person, None, &view["review"], Some(NEXT)).await,
        Err(Error::Invalid)
    );
    assert_eq!(
        leave(&f.state, person, None, &view["review"], None)
            .await
            .unwrap()["ok"],
        true
    );
    let calls = server.received_requests().await.unwrap();
    let sent = calls.iter().find(|r| r.method == "DELETE").unwrap();
    assert!(sent.url.query().is_none());
    assert!(sent.headers.contains_key("authorization"));
    assert_eq!(
        shares
            .count_documents(
                doc! {"desired":false,"status":"archiving","generation":5_i64,"tools":"off"}
            )
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        shares.count_documents(doc! {"desired":true}).await.unwrap(),
        3
    );
    assert_eq!(
        jobs.count_documents(doc! {"revoked":true}).await.unwrap(),
        2
    );
    // The same member id appears again. Simply reading the review grants nothing.
    review(&f.state, person, None).await.unwrap();
    assert_eq!(
        shares
            .count_documents(doc! {"user_id":&f.owner,"workspace_id":WS,"desired":true})
            .await
            .unwrap(),
        0
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn a_refusal_or_hidden_organization_membership_is_not_a_confirmed_departure() {
    let (mut f, person) = tests::fixture().await;
    let server = tests::directory_fixture(&mut f).await;
    for status in [403, 409, 503] {
        server.reset().await;
        services(&server, person, &[NEXT], 503, false).await;
        Mock::given(path(format!("/v1/workspaces/{WS}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"id":WS,"name":"Studio","state":"active","revision":1,
                "owner":{"type":"organization","id":"no_longer_visible"}}),
            ))
            .with_priority(1)
            .mount(&server)
            .await;
        if status != 503 {
            Mock::given(method("DELETE"))
                .respond_with(
                    ResponseTemplate::new(status).set_body_json(json!({"code":"invalid_state"})),
                )
                .with_priority(1)
                .mount(&server)
                .await;
        }
        let review = review(&f.state, person, None).await.unwrap();
        let result = leave(&f.state, person, None, &review["review"], None).await;
        match status {
            409 => assert!(matches!(result, Err(Error::Reason(_, "last_owner")))),
            403 => assert_eq!(result, Err(Error::Refused)),
            _ => assert!(matches!(result, Err(Error::Reason(_, "leave_unconfirmed")))),
        }
        let calls = server.received_requests().await.unwrap();
        assert_eq!(calls.iter().filter(|r| r.method == "DELETE").count(), 1);
        assert_eq!(calls.last().unwrap().method == "DELETE", status != 503);
    }
    f.state.db.drop().await.unwrap();
}
