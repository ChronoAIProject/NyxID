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
