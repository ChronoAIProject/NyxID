use super::*;
use operations::{Error, change, read};

const RUN: &str = "run_00000000000000000000000000";
const OTHER: &str = "wsp_00000000000000000000000001";

fn action() -> Value {
    json!({"kind":"guidance","run":RUN,"item":ITEM,"text":"Please use the updated brief."})
}

fn message() -> Value {
    json!({
        "id":"gdn_00000000000000000000000000","work_item_id":ITEM,
        "from":{"type":"member","id":MEMBER},"text":action()["text"],
        "created_at":"2026-12-27T16:00:00Z","state":"pending","private":"omit"
    })
}

async fn membership(server: &MockServer, user: Uuid, role: &str) {
    Mock::given(method("GET"))
        .and(path("/v1/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "person_present":true,"subject":user,
            "memberships":[{"workspace_id":WS,"member_id":MEMBER,"role":role}]
        })))
        .mount(server)
        .await;
}

async fn run(server: &MockServer, item: &str, state: &str, accepts: bool) {
    Mock::given(method("GET"))
        .and(path(format!("/v1/workspaces/{WS}/runs/{RUN}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":RUN,"work_item_id":item,"state":state,"accepts_guidance":accepts,
            "holder":{"type":"agent","id":AGENT}
        })))
        .mount(server)
        .await;
}

fn route() -> String {
    format!("/v1/workspaces/{WS}/work-items/{ITEM}/guidance")
}

#[tokio::test]
async fn sends_once_as_person_and_projects_the_receipt_and_pickup() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    membership(&server, person.user, "member").await;
    run(&server, ITEM, "active", true).await;
    Mock::given(method("GET")).and(path(format!("/v1/workspaces/{WS}/work-items/{ITEM}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":ITEM,"run_id":RUN,"key":"W-1","title":"Notes","goal":"Proofread",
            "status":"working","originator":MEMBER,"holds":[],"blocked_by":[],"acceptance_criteria":[]
        }))).mount(&server).await;
    let query =
        |view| serde_json::from_value(json!({"workspace":WS,"view":view,"item":ITEM})).unwrap();
    let detail = read(&state, person, query("item")).await.unwrap();
    assert_eq!(detail["edit_work"], "active");
    assert_eq!(detail["guidance"], json!({"run":RUN,"agent":AGENT}));
    Mock::given(method("POST"))
        .and(path(route()))
        .respond_with(ResponseTemplate::new(201).set_body_json(message()))
        .expect(1)
        .mount(&server)
        .await;
    let key = Uuid::new_v4();
    let sent = change(&state, person, request_change(action(), key))
        .await
        .unwrap();
    assert_eq!(sent["state"], "pending");
    assert_eq!(sent["id"], message()["id"]);
    assert!(sent.get("private").is_none());
    let calls = server.received_requests().await.unwrap();
    let post = calls.last().unwrap();
    assert_eq!(post.headers["idempotency-key"], key.to_string());
    assert!(post.headers.contains_key("authorization"));
    assert!(!post.headers.contains_key("acting-run"));
    assert_eq!(
        post.body_json::<Value>().unwrap(),
        json!({"text":action()["text"],"to":"worker","restart":false})
    );
    let mut taken = message();
    taken["state"] = json!("taken");
    taken["taken_by"] = json!(RUN);
    Mock::given(method("GET"))
        .and(path(route()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":[taken]})))
        .mount(&server)
        .await;
    let page = read(&state, person, query("messages")).await.unwrap();
    assert_eq!(page["items"][0]["state"], "taken");
    assert_eq!(page["items"][0]["taken_by"], RUN);
    assert!(page["items"][0].get("private").is_none());
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn retry_keeps_key_and_refusals_never_post_a_comment_or_restart() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let key = Uuid::new_v4();
    for (code, reply, result) in [
        (503, json!({}), Err(Error::Unavailable)),
        (
            403,
            json!({"code":"forbidden","detail":"private"}),
            Err(Error::Refused),
        ),
        (
            409,
            json!({"code":"invalid_state","current":"completed"}),
            Err(Error::Reason(StatusCode::CONFLICT, "invalid_state")),
        ),
        (
            409,
            json!({"code":"limit_reached","limit":"messages"}),
            Err(Error::Reason(StatusCode::CONFLICT, "limit_messages")),
        ),
        (
            409,
            json!({"code":"invalid_state","conflict":{"stopped":true}}),
            Err(Error::Reason(StatusCode::CONFLICT, "workspace_stopped")),
        ),
        (
            201,
            {
                let mut foreign = message();
                foreign["work_item_id"] = json!(format!("wrk_{:026}", 1));
                foreign
            },
            Err(Error::Unavailable),
        ),
    ] {
        server.reset().await;
        membership(&server, person.user, "member").await;
        run(&server, ITEM, "active", true).await;
        Mock::given(method("POST"))
            .and(path(route()))
            .respond_with(ResponseTemplate::new(code).set_body_json(reply))
            .mount(&server)
            .await;
        assert_eq!(
            change(&state, person, request_change(action(), key)).await,
            result
        );
        let calls = server.received_requests().await.unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[2].headers["idempotency-key"], key.to_string());
        assert_eq!(calls[2].url.path(), route());
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn stale_run_foreign_scope_and_viewer_never_dispatch() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let ended = || Error::Reason(StatusCode::CONFLICT, "guidance_ended");
    for (ws, role, item, status, accepts, error) in [
        (WS, "member", ITEM, "submitted", true, ended()),
        (WS, "member", ITEM, "active", false, ended()),
        (
            WS,
            "member",
            "wrk_00000000000000000000000001",
            "active",
            true,
            Error::Missing,
        ),
        (OTHER, "admin", ITEM, "active", true, Error::Refused),
        (WS, "viewer", ITEM, "active", true, Error::Refused),
    ] {
        server.reset().await;
        membership(&server, person.user, role).await;
        run(&server, item, status, accepts).await;
        let req =
            serde_json::from_value(json!({"workspace":ws,"action":action(),"key":Uuid::new_v4()}))
                .unwrap();
        assert_eq!(change(&state, person, req).await, Err(error));
        assert!(
            server
                .received_requests()
                .await
                .unwrap()
                .iter()
                .all(|r| r.method == "GET")
        );
    }
    server.reset().await;
    for field in ["restart", "to", "actor"] {
        let mut input = action();
        input[field] = json!(true);
        assert!(
            serde_json::from_value::<operations::Change>(
                json!({"workspace":WS,"action":input,"key":Uuid::new_v4()})
            )
            .is_err()
        );
    }
    for value in ["  ".to_owned(), "x".repeat(8001)] {
        let mut input = action();
        input["text"] = json!(value);
        assert_eq!(
            change(&state, person, request_change(input, Uuid::new_v4())).await,
            Err(Error::Invalid)
        );
    }
    flag(&state, &auth, false).await;
    assert_eq!(
        change(&state, person, request_change(action(), Uuid::new_v4())).await,
        Err(Error::Refused)
    );
    assert!(server.received_requests().await.unwrap().is_empty());
    state.db.drop().await.unwrap();
}

fn edit(fields: Value) -> Value {
    let mut action = json!({"kind":"edit_work","item":ITEM,"revision":7});
    action
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    action
}

async fn saved(server: &MockServer, goal: &str, running: Value) {
    let mut item = json!({"id":ITEM,"revision":8,"updated_at":"2026-12-27T16:00:00Z","goal":goal});
    item.as_object_mut()
        .unwrap()
        .extend(running.as_object().unwrap().clone());
    Mock::given(method("PATCH"))
        .and(path(format!("/v1/workspaces/{WS}/work-items/{ITEM}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(item))
        .mount(server)
        .await;
}

fn receipt(request: &wiremock::Request) -> ResponseTemplate {
    let mut reply = message();
    reply["text"] = request.body_json::<Value>().unwrap()["text"].clone();
    ResponseTemplate::new(201).set_body_json(reply)
}

#[tokio::test]
async fn edit_work_checks_the_active_run_once_before_telling_the_agent() {
    use mongodb::event::{EventHandler, command::CommandEvent};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let server = MockServer::start().await;
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let db = crate::test_utils::connect_transaction_test_database_with_command_handler(
        "edit_reads",
        EventHandler::callback(move |event| {
            if let CommandEvent::Started(e) = event
                && matches!(e.command_name.as_str(), "aggregate" | "find" | "getMore")
            {
                count.fetch_add(1, Ordering::Relaxed);
            }
        }),
    )
    .await;
    let mut state = test_app_state(db);
    state.workspaces = Config::new(&server.uri(), CLIENT.into(), "receiver".into());
    let auth = login(&state, false).await;
    flag(&state, &auth, true).await;
    let person = Person::authenticated(&auth).unwrap();
    let key = Uuid::new_v4();
    for (status, accepts, restart, key, outcome) in [
        ("active", false, false, key, "not_told"),
        ("active", false, true, key, "told"),
        ("active", true, false, Uuid::new_v4(), "told"),
        ("submitted", false, false, Uuid::new_v4(), "none"),
    ] {
        server.reset().await;
        membership(&server, person.user, "member").await;
        saved(&server, "New goal", json!({"run_id":RUN})).await;
        run(&server, ITEM, status, accepts).await;
        Mock::given(method("POST"))
            .and(path(route()))
            .respond_with(receipt)
            .mount(&server)
            .await;
        let action = edit(json!({"goal":"New goal","restart":restart}));
        reads.store(0, Ordering::Relaxed);
        let result = change(&state, person, request_change(action, key))
            .await
            .unwrap();
        let mut expected = json!({"ok":true,"agent":outcome});
        if outcome == "not_told" {
            expected["reason"] = json!("cannot_hear");
        }
        assert_eq!(result, expected);
        assert_eq!(reads.load(Ordering::Relaxed), 1);
        let calls = server.received_requests().await.unwrap();
        assert_eq!(calls[0].method, "PATCH");
        assert_eq!(
            calls[0].body_json::<Value>().unwrap(),
            json!({"goal":"New goal"})
        );
        assert_eq!(
            calls.iter().filter(|r| r.url.path().ends_with(RUN)).count(),
            1
        );
        let posts: Vec<_> = calls.iter().filter(|r| r.method == "POST").collect();
        assert_eq!(posts.len(), usize::from(outcome == "told"));
        if let Some(post) = posts.first() {
            assert_eq!(post.body_json::<Value>().unwrap()["restart"], restart);
        }
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn edit_work_reports_a_failed_delivery_if_the_work_closes_after_the_run_check() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    membership(&server, person.user, "member").await;
    saved(&server, "New goal", json!({"run_id":RUN})).await;
    run(&server, ITEM, "active", true).await;
    Mock::given(method("POST"))
        .and(path(route()))
        .respond_with(
            ResponseTemplate::new(409)
                .set_body_json(json!({"code":"invalid_state","current":"completed"})),
        )
        .expect(1)
        .mount(&server)
        .await;
    let action = edit(json!({"goal":"New goal"}));
    let result = change(&state, person, request_change(action, Uuid::new_v4()))
        .await
        .unwrap();
    assert_eq!(result, json!({"ok":true,"agent":"not_told"}));
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn edit_work_retries_identical_writes_after_guidance_fails() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    membership(&server, person.user, "member").await;
    saved(&server, "Revised goal", json!({"run_id":RUN})).await;
    run(&server, ITEM, "active", true).await;
    Mock::given(method("POST"))
        .and(path(route()))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(route()))
        .respond_with(receipt)
        .mount(&server)
        .await;
    let key = Uuid::new_v4();
    let fields =
        json!({"title":"New title","goal":"Revised goal","acceptance_criteria":["Check all"]});
    for outcome in ["not_told", "told"] {
        let mut action = edit(fields.clone());
        action["restart"] = json!(true);
        let result = change(&state, person, request_change(action, key))
            .await
            .unwrap();
        assert_eq!(result, json!({"ok":true,"agent":outcome}));
    }
    let calls = server.received_requests().await.unwrap();
    let writes: Vec<_> = calls.iter().filter(|r| r.method != "GET").collect();
    assert_eq!(writes.len(), 4);
    for i in 0..2 {
        assert_eq!(writes[i].body, writes[i + 2].body);
        assert_eq!(
            writes[i].headers["idempotency-key"],
            writes[i + 2].headers["idempotency-key"]
        );
        assert_ne!(writes[i].headers["idempotency-key"], key.to_string());
    }
    assert_ne!(
        writes[0].headers["idempotency-key"],
        writes[1].headers["idempotency-key"]
    );
    for patch in [writes[0], writes[2]] {
        assert_eq!(patch.headers["if-match"], r#""7""#);
        assert_eq!(patch.body_json::<Value>().unwrap(), fields);
    }
    let body = writes[1].body_json::<Value>().unwrap();
    assert_eq!(body["restart"], true);
    assert_eq!(body["to"], "worker");
    let note = body["text"].as_str().unwrap();
    for part in [
        MEMBER,
        "2026-12-27T16:00:00Z",
        "revision 8",
        "replaces",
        "higher revision",
        "Revised goal",
    ] {
        assert!(note.contains(part), "{note}");
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn edit_work_has_nobody_to_tell_once_no_agent_holds_the_run() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    // The restart was accepted, but its answer was lost.
    membership(&server, person.user, "member").await;
    saved(&server, "Revised goal", json!({"run_id":RUN})).await;
    let holder = |state: &str, holder: Value| {
        Mock::given(method("GET"))
            .and(path(format!("/v1/workspaces/{WS}/runs/{RUN}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id":RUN,"work_item_id":ITEM,"state":state,"accepts_guidance":false,"holder":holder
            })))
    };
    let agent = json!({"type":"agent","id":AGENT});
    holder("active", agent.clone())
        .up_to_n_times(1)
        .mount(&server)
        .await;
    holder("revoked", agent)
        .up_to_n_times(1)
        .mount(&server)
        .await;
    holder("active", json!({"type":"member","id":MEMBER}))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(route()))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    let key = Uuid::new_v4();
    for (key, outcome) in [(key, "not_told"), (key, "none"), (Uuid::new_v4(), "none")] {
        let mut action = edit(json!({"goal":"Revised goal"}));
        action["restart"] = json!(true);
        let result = change(&state, person, request_change(action, key))
            .await
            .unwrap();
        assert_eq!(result, json!({"ok":true,"agent":outcome}));
    }
    let calls = server.received_requests().await.unwrap();
    assert_eq!(calls.iter().filter(|r| r.method == "POST").count(), 1);
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn the_item_offers_a_new_start_only_while_an_agent_holds_the_run() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    membership(&server, person.user, "member").await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/workspaces/{WS}/work-items/{ITEM}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":ITEM,"run_id":RUN,"key":"W-1","title":"Notes","goal":"Proofread",
            "status":"working","originator":MEMBER,"holds":[],"blocked_by":[],"acceptance_criteria":[]
        })))
        .mount(&server)
        .await;
    let agent = json!({"type":"agent","id":AGENT});
    // The last read finds no run at all and keeps the offer.
    for (holder, listens, expected) in [
        (agent.clone(), true, "active"),
        (agent, false, "active"),
        (json!({"type":"member","id":MEMBER}), true, "idle"),
    ] {
        Mock::given(method("GET"))
            .and(path(format!("/v1/workspaces/{WS}/runs/{RUN}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id":RUN,"work_item_id":ITEM,"state":"active","accepts_guidance":listens,"holder":holder
            })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        let query = serde_json::from_value(json!({"workspace":WS,"view":"item","item":ITEM}));
        let detail = read(&state, person, query.unwrap()).await.unwrap();
        assert_eq!(detail["edit_work"], expected);
        assert_eq!(detail["guidance"].is_null(), !listens || expected == "idle");
        assert_eq!(
            detail["accepts_guidance"],
            json!((expected == "active").then_some(listens))
        );
    }
    let query = serde_json::from_value(json!({"workspace":WS,"view":"item","item":ITEM}));
    let detail = read(&state, person, query.unwrap()).await.unwrap();
    assert_eq!(detail["edit_work"], "active");
    assert!(detail.get("accepts_guidance").is_none());
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn edit_work_paused_queues_guidance_and_bounds_the_whole_message() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let mut room = 0;
    for n in 0..3 {
        server.reset().await;
        let goal = "改".repeat(match n {
            0 => 1,
            1 => room,
            _ => room + 1,
        });
        membership(&server, person.user, "member").await;
        saved(&server, &goal, json!({"paused_run_id":RUN})).await;
        run(&server, ITEM, "paused", false).await;
        Mock::given(method("POST"))
            .and(path(route()))
            .respond_with(receipt)
            .mount(&server)
            .await;
        let action = edit(json!({"title":"Only the title","restart":n==0}));
        let result = change(&state, person, request_change(action, Uuid::new_v4()))
            .await
            .unwrap();
        assert_eq!(result, json!({"ok":true,"agent":"told"}));
        let calls = server.received_requests().await.unwrap();
        assert_eq!(
            calls
                .iter()
                .find(|r| r.method == "PATCH")
                .unwrap()
                .body_json::<Value>()
                .unwrap(),
            json!({"title":"Only the title"})
        );
        let body = calls.last().unwrap().body_json::<Value>().unwrap();
        assert_eq!(body["restart"], n == 0);
        let note = body["text"].as_str().unwrap();
        if n == 0 {
            room = 8001 - note.chars().count();
        }
        if n == 1 {
            assert_eq!(note.chars().count(), 8000);
        }
        if n == 2 {
            assert!(!note.contains('改'));
            assert!(note.contains("read") && note.contains("work item"));
        } else {
            assert!(note.contains(&goal));
        }
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn edit_work_during_a_decision_only_clears_criteria_without_a_run() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    saved(
        &server,
        "Current goal",
        json!({"status":"waiting","waiting_for":{"type":"decision"}}),
    )
    .await;
    let action = edit(json!({"acceptance_criteria":[]}));
    let result = change(&state, person, request_change(action, Uuid::new_v4()))
        .await
        .unwrap();
    assert_eq!(result, json!({"ok":true,"agent":"none"}));
    let calls = server.received_requests().await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        calls[0].body_json::<Value>().unwrap(),
        json!({"acceptance_criteria":[]})
    );
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn edit_work_refuses_stale_unauthorized_and_closed_writes() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    for (code, body, expected) in [
        (
            412,
            json!({"code":"revision_mismatch","conflict":{"revision":9}}),
            Error::Changed,
        ),
        (403, json!({"code":"forbidden"}), Error::Refused),
        (
            409,
            json!({"code":"invalid_state","current":"completed"}),
            Error::Reason(StatusCode::CONFLICT, "invalid_state"),
        ),
        (
            409,
            json!({"code":"invalid_state","current":"canceled"}),
            Error::Reason(StatusCode::CONFLICT, "invalid_state"),
        ),
        (
            409,
            json!({"code":"invalid_state","current":"archived"}),
            Error::Reason(StatusCode::CONFLICT, "invalid_state"),
        ),
    ] {
        server.reset().await;
        Mock::given(method("PATCH"))
            .and(path(format!("/v1/workspaces/{WS}/work-items/{ITEM}")))
            .respond_with(ResponseTemplate::new(code).set_body_json(body))
            .mount(&server)
            .await;
        let request = request_change(edit(json!({"goal":"New goal"})), Uuid::new_v4());
        assert_eq!(change(&state, person, request).await, Err(expected));
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn edit_work_requires_a_valid_patch() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    for field in ["review", "expected_values", "assignee"] {
        let mut action = edit(json!({"title":"New title"}));
        action[field] = json!([]);
        assert!(
            serde_json::from_value::<operations::Change>(
                json!({"workspace":WS,"key":Uuid::new_v4(),"action":action})
            )
            .is_err()
        );
    }
    for fields in [
        json!({}),
        json!({"restart":true}),
        json!({"title":"a\nb"}),
        json!({"title":"x".repeat(201)}),
        json!({"goal":" "}),
        json!({"goal":"x".repeat(20001)}),
        json!({"acceptance_criteria":[""]}),
        json!({"acceptance_criteria":vec!["x";51]}),
        json!({"acceptance_criteria":["x".repeat(1001)]}),
    ] {
        let request = request_change(edit(fields), Uuid::new_v4());
        assert_eq!(change(&state, person, request).await, Err(Error::Invalid));
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn edit_delivery_effect_is_optional_and_bounded() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    for effect in ["woken", "told", "restarted", "next_start", "future"] {
        server.reset().await;
        membership(&server, person.user, "member").await;
        saved(&server, "New goal", json!({"paused_run_id":RUN})).await;
        run(&server, ITEM, "paused", false).await;
        Mock::given(method("POST"))
            .and(path(route()))
            .respond_with(move |req: &wiremock::Request| {
                let mut data = message();
                data["text"] = req.body_json::<Value>().unwrap()["text"].clone();
                data["effect"] = json!(effect);
                ResponseTemplate::new(201).set_body_json(data)
            })
            .mount(&server)
            .await;
        let action = edit(json!({"goal":"New goal","restart":true}));
        let result = change(&state, person, request_change(action, Uuid::new_v4()))
            .await
            .unwrap();
        assert_eq!(result["agent"], "told");
        assert_eq!(
            result["effect"].as_str(),
            (effect != "future").then_some(effect)
        );
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn continue_now_is_reported_on_lists_and_details_only_for_an_actionable_wait() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let path_items = format!("/v1/workspaces/{WS}/work-items");
    let future = "2099-01-01T00:00:00Z";
    for (fields, allowed) in [
        (
            json!({"status":"waiting","waiting_for":{"type":"time","until":future}}),
            false,
        ),
        (
            json!({"status":"waiting","waiting_for":{"type":"time","until":future},"paused_run_id":RUN}),
            true,
        ),
        (json!({"status":"queued","not_before":future}), true),
        (
            json!({"status":"queued","not_before":future,"closed_at":"2020-01-01T00:00:00Z"}),
            false,
        ),
    ] {
        server.reset().await;
        let mut row = json!({"id":ITEM,"revision":7,"key":"T-1","title":"Notes","goal":"Read",
            "originator":MEMBER,"holds":[],"blocked_by":[],"acceptance_criteria":[]});
        row.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        for (route, body) in [
            (path_items.clone(), json!({"items":[row]})),
            (format!("{path_items}/{ITEM}"), row),
        ] {
            Mock::given(method("GET"))
                .and(path(route))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .mount(&server)
                .await;
        }
        let view = async |query| {
            read(&state, person, serde_json::from_value(query).unwrap())
                .await
                .unwrap()
        };
        let list = view(json!({"workspace":WS,"view":"work"})).await;
        let item = view(json!({"workspace":WS,"view":"item","item":ITEM})).await;
        for result in [&list["items"][0], &item] {
            assert_eq!(result["can_continue_now"], allowed, "{fields}");
            assert!(result.get("paused_run_id").is_none());
        }
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn continue_now_returns_the_write_even_if_a_later_read_fails() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let route = format!("/v1/workspaces/{WS}/work-items/{ITEM}");
    let work = json!({"id":ITEM,"revision":7,"key":"T-1","title":"Notes","goal":"Read",
        "originator":MEMBER,"status":"queued","holds":[],"blocked_by":[],"acceptance_criteria":[]});
    for timed in [true, false] {
        server.reset().await;
        let mut original = work.clone();
        if timed {
            original["status"] = json!("waiting");
            original["waiting_for"] = json!({"type":"time","until":"2099-01-01T00:00:00Z"});
            original["paused_run_id"] = json!(RUN);
        } else {
            original["not_before"] = json!("2099-01-01T00:00:00Z");
        }
        let mut after = work.clone();
        after["holds"] = json!(["capacity"]);
        Mock::given(method("GET"))
            .and(path(&route))
            .respond_with(ResponseTemplate::new(200).set_body_json(original))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path(&route))
            .respond_with(ResponseTemplate::new(503))
            .mount(&server)
            .await;
        Mock::given(method(if timed { "POST" } else { "PATCH" }))
            .and(path(if timed {
                format!("{route}/resume")
            } else {
                route.clone()
            }))
            .respond_with(ResponseTemplate::new(200).set_body_json(after))
            .mount(&server)
            .await;
        let act = json!({"kind":"continue_now","item":ITEM,"revision":7});
        let result = change(&state, person, request_change(act, Uuid::new_v4()))
            .await
            .unwrap();
        assert_eq!(result["item"]["holds"], json!(["capacity"]));
        let calls = server.received_requests().await.unwrap();
        assert_eq!(calls.len(), 2);
        let write = &calls[1];
        if timed {
            assert_eq!(write.body_json::<Value>().unwrap()["run_id"], RUN);
            assert!(!write.headers.contains_key("if-match"));
        } else {
            assert_eq!(
                write.body_json::<Value>().unwrap(),
                json!({"not_before":null})
            );
            assert_eq!(write.headers["if-match"], r#""7""#);
        }
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn continue_now_refuses_a_changed_item_or_an_implicit_delay() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    for fields in [
        json!({"status":"waiting","waiting_for":{"type":"children"},"paused_run_id":RUN}),
        json!({"status":"waiting","waiting_for":{"type":"time","until":"2099-01-01T00:00:00Z"}}),
        json!({"status":"queued","holds":["not_before"]}),
        json!({"status":"queued","not_before":"2020-01-01T00:00:00Z"}),
        json!({"status":"queued","revision":8,"not_before":"2099-01-01T00:00:00Z"}),
    ] {
        server.reset().await;
        let mut row = json!({"id":ITEM,"revision":7,"key":"T-1","title":"Notes","goal":"Read",
            "originator":MEMBER,"holds":[],"blocked_by":[],"acceptance_criteria":[]});
        row.as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        Mock::given(method("GET"))
            .and(path(format!("/v1/workspaces/{WS}/work-items/{ITEM}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(row))
            .mount(&server)
            .await;
        let act = json!({"kind":"continue_now","item":ITEM,"revision":7});
        assert_eq!(
            change(&state, person, request_change(act, Uuid::new_v4())).await,
            Err(Error::Changed)
        );
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn continue_now_reports_a_stale_fence_as_changed() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let route = format!("/v1/workspaces/{WS}/work-items/{ITEM}");
    Mock::given(method("GET")).and(path(&route))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":ITEM,"revision":7,"key":"T-1","title":"Notes","goal":"Read","originator":MEMBER,
            "status":"waiting","paused_run_id":RUN,"waiting_for":{"type":"time","until":"2099-01-01T00:00:00Z"},
            "holds":[],"blocked_by":[],"acceptance_criteria":[]
        }))).mount(&server).await;
    Mock::given(method("POST"))
        .and(path(format!("{route}/resume")))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({"code":"stale_fence"})))
        .mount(&server)
        .await;
    let act = json!({"kind":"continue_now","item":ITEM,"revision":7});
    assert_eq!(
        change(
            &state,
            Person::authenticated(&auth).unwrap(),
            request_change(act, Uuid::new_v4())
        )
        .await,
        Err(Error::Changed)
    );
    state.db.drop().await.unwrap();
}
