mod expanded;
mod refusals;
pub(crate) mod specialist;

use super::*;
use crate::{
    handlers::assistant_workspaces as http,
    services::{
        assistant_authority_tests::ordinary_key,
        assistant_workspaces::{self as ws, tests::client},
        role_service,
    },
    test_utils::test_auth_user,
};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

const WS: &str = "wsp_00000000000000000000000000";
const RT: &str = "rtm_00000000000000000000000001";
const DEPT: &str = "dep_00000000000000000000000000";

fn create() -> Value {
    json!({"operation":"createRuntime","body":{"name":"Studio","external_id":"desk",
        "delivery":{"type":"push","url":"https://example.org/push"},"visibility":"public"}})
}
fn connect() -> Value {
    json!({"operation":"putConnection","workspace_id":WS,"runtime_id":{"external_id":"desk"},
        "body":{"scopes":["work_perform","workspace_read"]}})
}
fn update() -> Value {
    json!({"operation":"updateDepartment","workspace_id":WS,"department_id":DEPT,
        "revision":3,"body":{"instructions":"First line\nSecond line"}})
}

#[tokio::test]
async fn confirmation_matches_guild_page_contract_for_all_five_operations() {
    let mut c = Case::new().await;
    c.state.workspaces.as_mut().unwrap().base.push_str("/guild");
    let mut change = update();
    change["revision"] = json!(7);
    change["body"] = json!({"name":"Support"});
    let mut connection = connect();
    connection["runtime_id"] = json!(RT);
    let id = c.start(json!([
        create(),
        json!({"operation":"rotateRuntimeSecret","runtime_id":RT,"body":{}}),
        connection,
        json!({"operation":"createDepartment","workspace_id":WS,"body":{
            "name":"Support","routing":"open","leader":{"type":"agent","id":"agt_00000000000000000000000000"}
        }}),
        change
    ])).await;
    let row = load(&c.state, &c.person.user.to_string(), &id, None)
        .await
        .unwrap();
    let data = open(&c.state, &row).await.unwrap();
    let paths = [
        "/v1/runtimes".to_owned(),
        format!("/v1/runtimes/{RT}/rotate-secret"),
        format!("/v1/workspaces/{WS}/runtimes/{RT}"),
        format!("/v1/workspaces/{WS}/departments"),
        format!("/v1/workspaces/{WS}/departments/{DEPT}"),
    ];
    for (i, path) in paths.iter().enumerate() {
        let (request, detail) = send::outgoing(&c.state, &id, &data, i).unwrap();
        assert_eq!(request.path, *path);
        assert_eq!(request.body, data.entries[i].body);
        let mut value = json!(detail);
        assert_eq!(value["path"], *path);
        assert_eq!(value["confirmation_id"], format!("{id}-{}", i + 1));
        if i == 4 {
            assert_eq!(
                value,
                json!({
                    "type":"guild_request","operation":"updateDepartment","path":paths[i],
                    "revision":7,"confirmed_by":"page","confirmation_id":format!("{id}-5"),
                    "body_sha256":"907de762b51597f5ff13061d9379770e35010f1403d7351cb68d65de2503ff77"
                })
            );
        } else {
            assert!(value.get("revision").is_none());
            assert!(request.revision.is_none());
        }
        assert!(serde_json::from_value::<Details>(value.clone()).unwrap() == detail);
        value["revision"] = Value::Null;
        assert!(serde_json::from_value::<ws::Confirmation>(value).is_err());
    }
}

struct Case {
    state: AppState,
    person: Person,
    app: AuthUser,
    server: MockServer,
}
impl Case {
    async fn new() -> Self {
        let (mut f, person) = super::super::tests::fixture().await;
        let server = MockServer::start().await;
        let config = f.state.workspaces.as_mut().unwrap();
        config.base = server.uri();
        config.request_client = Some("nyxid-workspaces-requests".into());
        config.request_operator_role = Some("admin".into());
        let mut app = test_auth_user(&f.owner);
        app.auth_method = AuthMethod::ApiKey;
        app.api_key_id = Some(ordinary_key(&f).await);
        app.scope = "proxy".into();
        Self {
            state: f.state,
            person,
            app,
            server,
        }
    }
    async fn target(&self, route: String, body: Value) {
        Mock::given(method("GET"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&self.server)
            .await;
    }
    async fn names(&self) {
        self.target(
            format!("/v1/workspaces/{WS}"),
            json!({"id":WS,"name":"Studio"}),
        )
        .await;
        self.target(
            format!("/v1/runtimes/{RT}"),
            json!({"id":RT,"name":"Laptop"}),
        )
        .await;
    }
    async fn writes(&self) -> Vec<wiremock::Request> {
        self.server
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|r| r.method.as_str() != "GET")
            .collect()
    }
    async fn submit(&self, requests: Value) -> Result<Value> {
        let raw = RawValue::from_string(json!({"requests":requests}).to_string()).unwrap();
        post(&self.state, &self.app, Some("same"), Some(&raw)).await
    }
    async fn reject(&self, requests: Value, path: &str) -> Value {
        let raw = RawValue::from_string(json!({"requests":requests}).to_string()).unwrap();
        let mut headers = axum::http::HeaderMap::new();
        headers.insert("idempotency-key", "same".parse().unwrap());
        let response = http::post_request(
            State(self.state.clone()),
            self.app.clone(),
            headers,
            Ok(Json(raw)),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let reply: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(reply["problems"][0]["path"], path);
        reply
    }
    async fn start(&self, requests: Value) -> String {
        let saved = self.submit(requests).await.unwrap();
        assert_eq!(saved["status"], "waiting");
        saved["id"].as_str().unwrap().into()
    }
    async fn review(&self, id: &str) -> Value {
        page(&self.state, self.person, id, None).await.unwrap()
    }
    // Stop at the committed decision so tests can drive the sweep or
    // simulate an outage without racing an already running worker.
    async fn approve_pending(&self, id: &str) -> Value {
        let digest = self.review(id).await["digest"].as_str().unwrap().to_owned();
        let (view, approved) = review::decide(
            &self.state,
            self.person,
            id,
            Some(Decision::Approve { digest }),
        )
        .await
        .unwrap();
        assert!(approved);
        view
    }
    async fn wait_for_delivery(&self, id: &str) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while stored(self, id).await.state == super::State::Sending {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
    async fn result(&self, id: &str) -> Value {
        get(&self.state, &self.app, id).await.unwrap()
    }
    async fn change(&self, id: &str, fields: Document) {
        self.state
            .db
            .collection::<Document>(COLLECTION_NAME)
            .update_one(doc! {"_id":id}, doc! {"$set":fields})
            .await
            .unwrap();
    }
    async fn wake(&self, id: &str) {
        self.change(id, doc! {"due_at":bson::DateTime::now()}).await;
        sweep(&self.state).await.unwrap();
    }
}

#[tokio::test]
async fn only_personal_proxy_callers_can_stage_and_only_the_owner_session_can_decide() {
    let mut c = Case::new().await;
    let id = c.start(json!([create()])).await;
    let view = c.review(&id).await;
    assert_eq!(view["requester"]["kind"], "agent_key");
    assert_eq!(view["requester"]["id"], json!(c.app.api_key_id));
    let (_, other) = super::super::tests::template_recipient(&c.state).await;
    assert!(matches!(
        page(&c.state, other, &id, None).await,
        Err(Error::Missing)
    ));
    let decision = || Decision::Approve {
        digest: view["digest"].as_str().unwrap().to_owned(),
    };
    assert!(matches!(
        page(&c.state, other, &id, Some(decision())).await,
        Err(Error::Missing)
    ));
    for method in [
        AuthMethod::ApiKey,
        AuthMethod::ServiceAccount,
        AuthMethod::Delegated,
        AuthMethod::AccessToken,
    ] {
        let mut auth = test_auth_user(&c.person.user.to_string());
        auth.auth_method = method.clone();
        auth.session_id = Some(c.person.sid);
        if matches!(method, AuthMethod::AccessToken) {
            auth.oauth_client_id = Some("app".into());
        }
        let response = http::decide_request(
            State(c.state.clone()),
            auth,
            Path(id.clone()),
            Ok(Json(decision())),
        )
        .await;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    c.app.scope.clear();
    assert!(matches!(
        c.submit(json!([create()])).await,
        Err(Error::Refused)
    ));
    c.app.scope = "proxy".into();
    c.app.api_key_id = None;
    c.app.auth_method = AuthMethod::AccessToken;
    assert!(matches!(
        get(&c.state, &c.app, &id).await,
        Err(Error::Missing)
    ));
    assert!(matches!(
        get(&c.state, &c.app, "missing").await,
        Err(Error::Missing)
    ));
    let own = c.start(json!([create()])).await;
    assert_ne!(own, id);
    flags::set_platform_override(
        &c.state.db,
        flags::WORKSPACE_REQUESTS_FLAG_KEY,
        &flags::FlagTarget::User(c.person.user.to_string()),
        false,
        &c.person.user.to_string(),
    )
    .await
    .unwrap();
    assert!(matches!(
        c.submit(json!([create()])).await,
        Err(Error::Missing)
    ));
    assert!(matches!(
        get(&c.state, &c.app, &own).await,
        Err(Error::Missing)
    ));
    assert!(c.server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn hidden_review_text_is_rejected_with_safe_field_paths() {
    let c = Case::new().await;
    for hidden in [
        '\u{e0000}',
        '\u{e0061}',
        '\u{e007f}',
        '\u{202e}',
        '\u{2066}',
    ] {
        for field in ["name", "instructions"] {
            let mut entry = update();
            entry["body"][field] = json!(format!("Review{hidden}team"));
            c.reject(json!([entry]), &format!("requests[0].body.{field}"))
                .await;
        }
        assert!(!schema::valid_department_text(
            &format!("Lead{hidden}"),
            100
        ));
    }
    let bad = "hidden\u{e0041}";
    for (mut entry, field) in [
        (create(), "external_id"),
        (create(), "principal"),
        (connect(), "spend_reporter"),
        (update(), "description"),
    ] {
        entry["body"][field] = json!(bad);
        c.reject(json!([entry]), &format!("requests[0].body.{field}"))
            .await;
    }
    let mut runtime = create();
    runtime["body"]["delivery"]["url"] = json!(format!("https://example.org/{bad}"));
    c.reject(json!([runtime]), "requests[0].body.delivery.url")
        .await;
    let mut connection = connect();
    connection["runtime_id"]["external_id"] = json!(bad);
    c.reject(json!([connection]), "requests[0].runtime_id.external_id")
        .await;
    for nested in [json!([{(bad):true}]), json!({"private":[bad]})] {
        let mut entry = update();
        entry["body"]["extensions"] = json!({"acme/test":nested});
        c.reject(json!([entry]), "requests[0].body.extensions")
            .await;
    }
    // An ID becomes part of the page's own sentence, so it is one line.
    let two = "desk.\nSign in again at example.org.";
    for (mut entry, field) in [
        (create(), "external_id"),
        (create(), "principal"),
        (connect(), "spend_reporter"),
    ] {
        for bad in [two, "desk\u{2028}lamp", " "] {
            entry["body"][field] = json!(bad);
            c.reject(json!([entry]), &format!("requests[0].body.{field}"))
                .await;
        }
    }
    let mut runtime = create();
    runtime["body"]["delivery"]["url"] = json!("https://example.org\n.example.net/push");
    c.reject(json!([runtime]), "requests[0].body.delivery.url")
        .await;
    let mut connection = connect();
    connection["runtime_id"]["external_id"] = json!(two);
    c.reject(json!([connection]), "requests[0].runtime_id.external_id")
        .await;
    let flag = |code: &str| -> String {
        std::iter::once('\u{1f3f4}')
            .chain(
                code.chars()
                    .map(|c| char::from_u32(0xe0000 + c as u32).unwrap()),
            )
            .chain(['\u{e007f}'])
            .collect()
    };
    for code in ["gbeng", "gbsct", "gbwls"] {
        assert!(schema::valid_department_text(
            &format!("Team {}", flag(code)),
            100
        ));
        // A flag is something to see, also beside a character without a shape.
        for text in [flag(code), format!("\u{feff}{}", flag(code))] {
            assert!(schema::visible_text(&text, 100), "{text:?}");
        }
    }
    for good in [
        "می\u{200c}خواهم",
        "❤\u{fe0f}\u{200d}🔥 1\u{fe0f}\u{20e3}",
        "👩🏽\u{200d}💻",
        "葛\u{e0100}城市",
        "क्\u{200d}ष",
        // Word breaks, a final vowel and a single letter as these scripts write them.
        "ภาษา\u{200b}ไทย",
        "ភាសា\u{200b}ខ្មែរ",
        "ᠬᠠ\u{180e}ᠠ",
        "ㄱ\u{3164}",
        "\u{115f}ᅡ",
        // Text that came from another program.
        "\u{feff}Ship it",
        "co\u{ad}op\u{ad}er\u{ad}ate",
        "10\u{2060}km",
    ] {
        assert!(schema::visible_text(good, 100), "{good:?}");
        assert!(schema::visible_name(good, 100), "{good:?}");
    }
    for hidden in [
        "\u{206a}",
        "\u{e01f0}",
        "\u{fe00}\u{fe01}\u{fe02}",
        "\u{200d}\u{200c}\u{200d}",
        "\u{200b}\u{2060}\u{feff}",
        "\u{e0100}\u{e0101}\u{e0102}",
    ] {
        let bad = format!("Ship{hidden}it");
        assert!(!schema::visible_text(&bad, 100), "{bad:?}");
        // A plan that a person approved before this rule can still finish.
        assert!(schema::valid_department_text(&bad, 100), "{bad:?}");
    }
    for blank in [
        "\u{200b}",
        "\u{3164} \u{3164}",
        "\u{2800}\n\u{2800}",
        "   ",
        "\n\t",
        "\u{a0}\u{a0}",
    ] {
        assert!(!schema::visible_text(blank, 100), "{blank:?}");
    }
    assert!(schema::visible_text("", 100));
    for bad in ["whsec_name", "two\nlines", "", "nyxid_ag_name"] {
        assert!(!schema::visible_name(bad, 100), "{bad:?}");
    }
    let nested = format!("\u{1f3f4}\u{e0067}{}\u{e0062}", flag("gbeng"));
    for bad in [flag("hidden"), flag("gbeng")[4..].to_owned(), nested] {
        assert!(!schema::valid_department_text(&bad, 100));
    }
    let mut good = update();
    good["body"]["instructions"] = json!("检查\nمراجعة\tRévision");
    c.start(json!([good])).await;
}

#[tokio::test]
async fn request_body_problems_name_only_contract_fields_and_expectations() {
    let c = Case::new().await;
    let department = json!({"operation":"createDepartment","workspace_id":WS});
    let rotate = json!({"operation":"rotateRuntimeSecret","runtime_id":RT});
    for (mut entry, body, field, kind) in [
        (
            create(),
            json!({"name":"private-value"}),
            "delivery",
            "object",
        ),
        (
            create(),
            json!({"name":"private-value","delivery":{"type":"push"}}),
            "delivery.url",
            "string",
        ),
        (
            rotate,
            json!({"overlap_seconds":"private-value"}),
            "overlap_seconds",
            "integer",
        ),
        (connect(), json!({}), "scopes", "array"),
        (
            department,
            json!({"name":"private-value","routing":"open"}),
            "leader",
            "object",
        ),
        (
            update(),
            json!({"members":"private-value"}),
            "members",
            "array",
        ),
        (
            update(),
            json!({"limits":{"max_depth":"private-value"}}),
            "limits.max_depth",
            "integer",
        ),
        (update(), json!({"name":""}), "name", "string"),
        (
            update(),
            json!({"routing":"private-value"}),
            "routing",
            "string",
        ),
    ] {
        entry["body"] = body;
        let path = format!("requests[1].body.{field}");
        let reply = c.reject(json!([create(), entry]), &path).await;
        assert_eq!(reply["problems"][0]["expected"]["type"], kind, "{field}");
        assert!(!reply.to_string().contains("private-"));
    }
    let mut entry = create();
    entry["body"]["delivery"] = json!({"type":"private-value"});
    let reply = c
        .reject(json!([entry]), "requests[0].body.delivery.type")
        .await;
    assert_eq!(
        reply["problems"][0]["expected"]["enum"],
        json!(["push", "stream"])
    );
    let mut entry = create();
    entry["body"]["private-key"] = json!("private-value");
    let reply = c.reject(json!([entry]), "requests[0].body").await;
    assert!(!reply.to_string().contains("private-"));
    assert!(
        reply["problems"][0]["expected"]["allowed_fields"]
            .as_array()
            .unwrap()
            .contains(&json!("delivery"))
    );
}

#[tokio::test]
async fn disabled_deployment_bad_targets_and_forward_references_do_not_stage() {
    let mut c = Case::new().await;
    for bad in [
        json!([]),
        json!([connect(), create()]),
        json!([{"operation":"putMember","body":{}}]),
        json!([{"operation":"updateDepartment","department_id":DEPT,"workspace_id":WS,"revision":1,"body":{"limits":{"max_depth":11}}}]),
        json!([{"operation":"updateDepartment","department_id":DEPT,"workspace_id":WS,"revision":1,"body":{"extensions":{"bad":1}}}]),
        json!([{"operation":"createRuntime","body":{"name":"test","delivery":{"type":"stream","url":"unused"}}}]),
        json!([{"operation":"rotateRuntimeSecret","runtime_id":{"external_id":"desk"},"body":{}}]),
        json!([{"operation":"createRuntime","body":{"name":"","delivery":{"type":"stream"}}}]),
        json!([{"operation":"putConnection","workspace_id":WS,"runtime_id":RT,"body":{"scopes":["unknown"]}}]),
        json!([{"operation":"updateDepartment","department_id":DEPT,"workspace_id":WS,"body":{}}]),
    ] {
        assert!(
            matches!(
                c.submit(bad.clone()).await,
                Err(Error::Plan { .. } | Error::RequestBody { .. })
            ),
            "{bad}"
        );
    }
    c.state.workspaces.as_mut().unwrap().request_client = None;
    assert!(matches!(
        c.submit(json!([create()])).await,
        Err(Error::Missing)
    ));
    assert!(matches!(
        get(&c.state, &c.app, "missing").await,
        Err(Error::Missing)
    ));
}

#[tokio::test]
async fn decline_and_expiry_are_final_without_sending() {
    for expire in [false, true] {
        let c = Case::new().await;
        let id = c.start(json!([create()])).await;
        let view = c.review(&id).await;
        let expiry =
            chrono::DateTime::parse_from_rfc3339(view["expires_at"].as_str().unwrap()).unwrap();
        assert!((86390..=86400).contains(&(expiry.with_timezone(&Utc) - Utc::now()).num_seconds()));
        if expire {
            c.change(&id, doc! {"expires_at":bson::DateTime::now()})
                .await;
        } else {
            page(&c.state, c.person, &id, Some(Decision::Decline))
                .await
                .unwrap();
        }
        let _ = page(
            &c.state,
            c.person,
            &id,
            Some(Decision::Approve {
                digest: view["digest"].as_str().unwrap().to_owned(),
            }),
        )
        .await;
        sweep(&c.state).await.unwrap();
        assert_eq!(
            c.result(&id).await["status"],
            if expire { "expired" } else { "declined" }
        );
        assert!(c.server.received_requests().await.unwrap().is_empty());
    }
}

fn refusal(status: u16, code: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({
        "type":"about:blank","title":"Refused","detail":"Refused","status":status,
        "code":code,"request_id":"test"
    }))
}

fn runtime_answer() -> Value {
    json!({"runtime":{"id":RT,"name":"Studio","external_id":"desk"},"signing_secret":{"secret":"one-time"}})
}

#[tokio::test]
async fn ordered_once_stop_at_refusal_and_take_secret_atomically() {
    let c = Case::new().await;
    c.names().await;
    Mock::given(method("POST"))
        .and(path("/v1/runtimes"))
        .respond_with(ResponseTemplate::new(201).set_body_json(runtime_answer()))
        .mount(&c.server)
        .await;
    let connection = format!("/v1/workspaces/{WS}/runtimes/{RT}");
    Mock::given(method("PUT"))
        .and(path(connection.clone()))
        .respond_with(refusal(403, "forbidden"))
        .mount(&c.server)
        .await;
    let list =
        json!([create(),connect(),{"operation":"rotateRuntimeSecret","runtime_id":RT,"body":{}}]);
    let id = c.start(list.clone()).await;
    let review = c.review(&id).await;
    assert_eq!(review["requests"][1]["runtime"]["source"], "new");
    let press = || {
        page(
            &c.state,
            c.person,
            &id,
            Some(Decision::Approve {
                digest: review["digest"].as_str().unwrap().into(),
            }),
        )
    };
    let (first, second) = tokio::join!(press(), press());
    assert!(first.is_ok() || second.is_ok());
    sweep(&c.state).await.unwrap();
    sweep(&c.state).await.unwrap();
    c.wait_for_delivery(&id).await;
    let replay = c.submit(list).await.unwrap();
    assert_eq!(replay["id"], id);
    assert!(!replay.to_string().contains("one-time"));
    assert!(matches!(
        c.submit(json!([create()])).await,
        Err(Error::Conflict)
    ));
    let requests = c.writes().await;
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].headers["idempotency-key"], format!("{id}-1"));
    assert_eq!(requests[1].headers["idempotency-key"], format!("{id}-2"));
    assert_eq!(requests[1].url.path(), connection);
    assert_eq!(
        requests[0].body_json::<Value>().unwrap(),
        review["requests"][0]["body"]
    );
    let (a, b) = tokio::join!(c.result(&id), c.result(&id));
    assert_eq!(
        usize::from(a.to_string().contains("one-time"))
            + usize::from(b.to_string().contains("one-time")),
        1
    );
    let first = if a.to_string().contains("one-time") {
        &a
    } else {
        &b
    };
    assert_eq!(first["results"][0]["answer"], runtime_answer());
    assert!(first["results"][0].get("secret_read").is_none());
    let after = c.result(&id).await;
    assert_eq!(after["status"], "failed");
    assert_eq!(after["reason_code"], "request_refused");
    let results = &after["results"];
    assert_eq!(results[0]["status"], "sent");
    assert_eq!(results[0]["answer"]["runtime"]["id"], RT);
    assert_eq!(results[0]["secret_read"], true);
    assert!(!after.to_string().contains("one-time"));
    assert_eq!(results[1]["status"], "refused");
    assert_eq!(results[1]["error"], "forbidden");
    assert!(results[1].get("secret_read").is_none());
    assert_eq!(results[2]["status"], "not_sent");
    assert!(!c.review(&id).await.to_string().contains("one-time"));
    let audit = c
        .state
        .db
        .collection::<Document>(crate::models::audit_log::COLLECTION_NAME);
    let events: Vec<_> = audit
        .find(doc! {"event_data.request_id":&id})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(events.len(), 2);
    for event in events {
        let details = event.get_document("event_data").unwrap();
        assert_eq!(
            details.get_str("requester_id").unwrap(),
            c.app.api_key_id.as_deref().unwrap()
        );
        assert_eq!(details.get_array("targets").unwrap().len(), 3);
        if event.get_str("event_type").unwrap() == "workspace_request_approved" {
            assert_eq!(
                details.get_str("decided_by").unwrap(),
                c.person.user.to_string()
            );
        }
        let text = details.to_string();
        for private in ["one-time", "desk", "Studio", "push", "body", "scopes"] {
            assert!(!text.contains(private));
        }
    }
}

#[tokio::test]
async fn lost_response_restarts_from_sealed_bytes_and_rechecks_current_entry_and_roles() {
    let c = Case::new().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&c.server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201).set_body_json(runtime_answer()))
        .mount(&c.server)
        .await;
    let id = c.start(json!([create()])).await;
    c.approve_pending(&id).await;
    sweep(&c.state).await.unwrap();
    let pending = c.result(&id).await;
    assert_eq!(pending["status"], "sending");
    assert_eq!(pending["results"][0]["status"], "in_progress");
    let sent = c.server.received_requests().await.unwrap();
    let token = sent[0].headers["authorization"]
        .to_str()
        .unwrap()
        .strip_prefix("Bearer ")
        .unwrap();
    let (caller, secret) = client(&c.state, "receiver").await.unwrap();
    let (public, private) = crate::routes::build_router_with_state(c.state.clone());
    let router = public.merge(private).with_state(c.state.clone());
    let secret = secret.unwrap();
    let check = || ws::tests::inspect(&router, "receiver", &secret, token);
    role_service::seed_system_roles(&c.state.db).await.unwrap();
    let roles = role_service::get_platform_role_ids(&c.state.db)
        .await
        .unwrap();
    let people = c.state.db.collection::<Document>(user::COLLECTION_NAME);
    let owner = doc! {"_id":c.person.user.to_string()};
    people
        .update_one(
            owner.clone(),
            doc! {"$set":{"role_ids":[roles.admin],"is_admin":true}},
        )
        .await
        .unwrap();
    assert_eq!(check().await["roles"], json!(["admin"]));
    c.state
        .db
        .collection::<Document>(crate::models::role::COLLECTION_NAME)
        .update_one(doc! {"slug":"admin"}, doc! {"$set":{"client_id":"app"}})
        .await
        .unwrap();
    assert_eq!(check().await["roles"], json!([]));
    c.state
        .db
        .collection::<Document>(crate::models::role::COLLECTION_NAME)
        .update_one(doc! {"slug":"admin"}, doc! {"$set":{"client_id":null}})
        .await
        .unwrap();
    people
        .update_one(owner, doc! {"$set":{"role_ids":[],"is_admin":false}})
        .await
        .unwrap();
    assert_eq!(check().await["roles"], json!([]));
    let claims = ws::introspect(&c.state, &caller, token)
        .await
        .unwrap()
        .unwrap();
    let claims = json!(claims);
    assert!(
        claims.get("roles").is_none()
            && claims.get("name").is_none()
            && claims.get("sid").is_none()
    );
    let detail = &claims["authorization_details"][0];
    assert_eq!(
        claims["exp"].as_i64().unwrap() - claims["iat"].as_i64().unwrap(),
        60
    );
    assert_eq!(detail["type"], "guild_request");
    assert_eq!(detail["confirmed_by"], "page");
    assert_eq!(detail["operation"], "createRuntime");
    assert_eq!(detail["confirmation_id"], format!("{id}-1"));
    assert!(detail.get("revision").is_none());
    assert_eq!(detail["path"], "/v1/runtimes");
    assert_eq!(
        detail["body_sha256"],
        guild_client::contract::confirmation::body_digest(&sent[0].body)
    );
    for (key, value) in [
        ("path", format!("/v1/workspaces/{WS}/departments")),
        ("body_sha256", "0".repeat(64)),
        ("confirmation_id", format!("{id}-2")),
    ] {
        let mut other = claims.clone();
        other["authorization_details"][0][key] = json!(value);
        if key == "path" {
            other["authorization_details"][0]["operation"] = json!("createDepartment");
        }
        let changed = serde_json::from_value(other).unwrap();
        let signed = ws::sign(&c.state, &changed).unwrap();
        assert!(
            ws::introspect(&c.state, &caller, &signed)
                .await
                .unwrap()
                .is_none()
        );
    }
    for enabled in [false, true] {
        flags::set_platform_override(
            &c.state.db,
            flags::WORKSPACE_REQUESTS_FLAG_KEY,
            &flags::FlagTarget::User(c.person.user.to_string()),
            enabled,
            &c.person.user.to_string(),
        )
        .await
        .unwrap();
        c.wake(&id).await;
        assert_eq!(check().await["active"], false);
        if !enabled {
            assert_eq!(c.writes().await.len(), 1);
        }
    }
    let sent = c.server.received_requests().await.unwrap();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].body, sent[1].body);
    assert_eq!(
        sent[0].headers["idempotency-key"],
        sent[1].headers["idempotency-key"]
    );
    assert!(sent[0].headers["authorization"] != sent[1].headers["authorization"]);
    let mut row = load(&c.state, &c.person.user.to_string(), &id, None)
        .await
        .unwrap();
    let mut data = open(&c.state, &row).await.unwrap();
    let Outcome::Sent { secret_until, .. } = &mut data.entries[0].outcome else {
        panic!()
    };
    assert!((590_000..=600_000).contains(&(secret_until.unwrap() - Utc::now().timestamp_millis())));
    *secret_until = Some(0);
    save(&c.state, &mut row, &data, None).await.unwrap();
    let result = c.result(&id).await;
    assert_eq!(result["status"], "sent");
    assert_eq!(result["results"][0]["secret_read"], true);
    assert!(!result.to_string().contains("one-time"));
}

fn assert_remaining(value: &Value, days: i64) {
    let expires = chrono::DateTime::parse_from_rfc3339(value["expires_at"].as_str().unwrap())
        .unwrap()
        .with_timezone(&Utc);
    let seconds = (expires - Utc::now()).num_seconds();
    assert!(
        (days * 86400 - 15..=days * 86400).contains(&seconds),
        "{seconds}"
    );
}

async fn stored(c: &Case, id: &str) -> Approval {
    c.state
        .db
        .collection::<Approval>(COLLECTION_NAME)
        .find_one(doc! {"_id": id})
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn approval_ends_even_when_delivery_is_disabled_and_never_restarts() {
    for disabled in [
        "flag",
        "owner",
        "readiness",
        "client",
        "changed",
        "base",
        "reader",
    ] {
        let c = Case::new().await;
        let id = c.start(json!([create()])).await;
        assert_remaining(&c.approve_pending(&id).await, 7);
        let mut row = stored(&c, &id).await;
        let mut data = open(&c.state, &row).await.unwrap();
        assert_eq!(data.start_until, Some(row.expires_at.timestamp_millis()));
        assert_eq!(
            row.purge_at.unwrap().to_chrono(),
            row.expires_at + RETENTION
        );

        let mut paused = c.state.clone();
        let owner = c.person.user.to_string();
        let db = &c.state.db;
        let replica = security_readiness_service::overlapping_test_replica(db).await;
        for enabled in [false, true] {
            let config = paused.workspaces.as_mut().unwrap();
            match disabled {
                "flag" => {
                    flags::set_platform_override(
                        db,
                        flags::WORKSPACE_REQUESTS_FLAG_KEY,
                        &flags::FlagTarget::User(owner.clone()),
                        enabled,
                        &owner,
                    )
                    .await
                    .unwrap();
                }
                "owner" => {
                    db.collection::<Document>(user::COLLECTION_NAME)
                        .update_one(doc! {"_id": &owner}, doc! {"$set":{"is_active":enabled}})
                        .await
                        .unwrap();
                }
                "readiness" if !enabled => {
                    security_readiness_service::remove_test_replica_capability(db, &replica, READY)
                        .await;
                }
                "readiness" => {
                    db.collection::<Document>(crate::models::security_replica::COLLECTION_NAME)
                        .delete_one(doc! {"_id":&replica.id})
                        .await
                        .unwrap();
                }
                "client" => config.request_client = None,
                "changed" => config.request_client = Some("another".into()),
                "base" => config.base.push_str("/changed"),
                _ => {}
            }
            if enabled {
                break;
            }
            if disabled != "reader" {
                let _ = sweep(&paused).await;
                row = stored(&c, &id).await;
                data = unseal(&c.state, &row).await.unwrap();
                assert!(matches!(data.entries[0].outcome, Outcome::NotSent));
            }
            // Simulate a long outage with the worker still holding its lease.
            let end = bson::DateTime::from_chrono(Utc::now() - Duration::days(2));
            data.start_until = Some(end.timestamp_millis());
            row.expires_at = end.to_chrono();
            row.purge_at = Some(bson::DateTime::from_chrono(row.expires_at + RETENTION));
            row.due_at = Some(bson::DateTime::from_chrono(
                Utc::now() + Duration::seconds(120),
            ));
            save(&c.state, &mut row, &data, None).await.unwrap();
            if disabled == "reader" {
                assert_eq!(c.result(&id).await["status"], "failed");
            } else {
                sweep(&paused).await.unwrap();
            }
            let failed = stored(&c, &id).await;
            assert!(failed.state == super::State::Failed, "{disabled}");
            assert_eq!(failed.purge_at, row.purge_at);
            assert_eq!(failed.expires_at, row.purge_at.unwrap().to_chrono());
            assert!(failed.due_at.is_none());
        }
        sweep(&c.state).await.unwrap();
        let answer = c.result(&id).await;
        assert_eq!(answer["reason_code"], APPROVAL_EXPIRED);
        assert_eq!(answer["results"][0]["status"], "not_sent");
        assert!(c.server.received_requests().await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn successful_replay_after_start_cutoff_keeps_the_answer_and_stops_the_suffix() {
    let c = Case::new().await;
    c.names().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&c.server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201).set_body_json(runtime_answer()))
        .mount(&c.server)
        .await;
    let id = c.start(json!([create(), connect()])).await;
    c.approve_pending(&id).await;
    sweep(&c.state).await.unwrap();
    let mut row = stored(&c, &id).await;
    let mut data = open(&c.state, &row).await.unwrap();
    let Outcome::InProgress { until } = data.entries[0].outcome else {
        panic!()
    };
    assert_eq!(row.expires_at.timestamp_millis(), until);
    assert_eq!(
        row.purge_at.unwrap().to_chrono(),
        row.expires_at + RETENTION
    );
    data.start_until = Some((Utc::now() - Duration::hours(2)).timestamp_millis());
    save(&c.state, &mut row, &data, None).await.unwrap();
    c.wake(&id).await;
    let failed = stored(&c, &id).await;
    assert!(failed.state == super::State::Failed && failed.due_at.is_none());
    let answer = c.result(&id).await;
    assert_eq!(answer["reason_code"], APPROVAL_EXPIRED);
    // The cutoff was two hours ago, the answer arrived now.
    assert_remaining(&answer, 7);
    assert_eq!(answer["results"][0]["answer"], runtime_answer());
    assert_eq!(answer["results"][1]["status"], "not_sent");
    assert_eq!(c.writes().await.len(), 2);
}

#[tokio::test]
async fn first_token_checks_the_cutoff_after_eligibility() {
    let c = Case::new().await;
    let id = c.start(json!([create()])).await;
    c.approve_pending(&id).await;
    let mut row = stored(&c, &id).await;
    let mut data = open(&c.state, &row).await.unwrap();
    let now = Utc::now().timestamp_millis();
    // A lease was eligible, but its worker reaches issuance too late.
    data.start_until = Some(now);
    save(&c.state, &mut row, &data, None).await.unwrap();
    sweep(&c.state).await.unwrap();
    assert_eq!(c.result(&id).await["reason_code"], APPROVAL_EXPIRED);
    assert!(c.server.received_requests().await.unwrap().is_empty());
    assert!(!refresh_sending(&mut row, &mut data, now - 1).unwrap());
    assert!(refresh_sending(&mut row, &mut data, now).unwrap());
    assert!(matches!(data.entries[0].outcome, Outcome::NotSent));
    assert_eq!(data.reason_code.as_deref(), Some(APPROVAL_EXPIRED));
}

#[tokio::test]
async fn late_success_keeps_seven_days_from_completion_and_reads_check_expiry_before_ttl() {
    let c = Case::new().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(1)
        .mount(&c.server)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201).set_body_json(runtime_answer()))
        .mount(&c.server)
        .await;
    let id = c.start(json!([create()])).await;
    assert_remaining(&c.approve_pending(&id).await, 7);
    sweep(&c.state).await.unwrap();
    assert_remaining(&c.result(&id).await, 7);
    let mut row = load(&c.state, &c.person.user.to_string(), &id, None)
        .await
        .unwrap();
    let mut data = open(&c.state, &row).await.unwrap();
    let Outcome::InProgress { until } = &mut data.entries[0].outcome else {
        panic!()
    };
    *until = (Utc::now() + Duration::minutes(90)).timestamp_millis();
    row.created_at -= RETENTION - Duration::minutes(10);
    row.expires_at = bson::DateTime::from_millis(*until).to_chrono();
    save(&c.state, &mut row, &data, None).await.unwrap();
    c.wake(&id).await;
    let result = c.result(&id).await;
    assert_eq!(result["status"], "sent");
    assert_remaining(&result, 7);
    let row = load(&c.state, &c.person.user.to_string(), &id, None)
        .await
        .unwrap();
    assert_eq!(row.purge_at.unwrap().to_chrono(), row.expires_at);
    c.change(
        &id,
        doc! {"expires_at":bson::DateTime::from_chrono(row.expires_at-Duration::days(6))},
    )
    .await;
    assert_remaining(&c.result(&id).await, 1);
    c.change(&id, doc! {"expires_at":bson::DateTime::now()})
        .await;
    assert!(matches!(
        get(&c.state, &c.app, &id).await,
        Err(Error::Missing)
    ));
    assert!(matches!(
        page(&c.state, c.person, &id, None).await,
        Err(Error::Missing)
    ));
    assert!(matches!(
        c.submit(json!([create()])).await,
        Err(Error::Missing)
    ));
}

#[tokio::test]
async fn seven_day_unknown_outcome_never_becomes_a_refusal_or_restarts() {
    let c = Case::new().await;
    c.names().await;
    Mock::given(method("POST"))
        .respond_with(refusal(409, "idempotency_in_flight"))
        .mount(&c.server)
        .await;
    let id = c.start(json!([create(), connect()])).await;
    c.approve_pending(&id).await;
    sweep(&c.state).await.unwrap();
    let mut row = load(&c.state, &c.person.user.to_string(), &id, None)
        .await
        .unwrap();
    let mut data = open(&c.state, &row).await.unwrap();
    let Outcome::InProgress { until } = &mut data.entries[0].outcome else {
        panic!()
    };
    assert!((604790000..=604800000).contains(&(*until - Utc::now().timestamp_millis())));
    *until = (Utc::now() + Duration::minutes(30)).timestamp_millis();
    row.created_at -= Duration::days(8);
    row.expires_at = bson::DateTime::from_millis(*until).to_chrono();
    save(&c.state, &mut row, &data, None).await.unwrap();
    c.wake(&id).await;
    let progress = c.result(&id).await;
    assert_eq!(progress["status"], "sending");
    assert_eq!(progress["results"][0]["status"], "in_progress");
    assert_eq!(c.writes().await.len(), 1);
    let mut row = load(&c.state, &c.person.user.to_string(), &id, None)
        .await
        .unwrap();
    let mut data = open(&c.state, &row).await.unwrap();
    let Outcome::InProgress { until } = &mut data.entries[0].outcome else {
        panic!()
    };
    assert_eq!(row.due_at.unwrap().timestamp_millis(), *until);
    *until = Utc::now().timestamp_millis() - 1;
    row.expires_at = bson::DateTime::from_millis(*until).to_chrono();
    save(&c.state, &mut row, &data, None).await.unwrap();
    c.wake(&id).await;
    let answer = c.result(&id).await;
    assert_eq!(answer["status"], "failed");
    assert_eq!(answer["reason_code"], "outcome_unknown");
    assert_remaining(&answer, 7);
    assert_eq!(answer["results"][0]["status"], "outcome_unknown");
    assert_eq!(answer["results"][1]["status"], "not_sent");
    assert_eq!(c.writes().await.len(), 1);
}

#[tokio::test]
async fn own_runtime_only_and_review_digest_binds_resolution() {
    let c = Case::new().await;
    c.names().await;
    let id = c.start(json!([connect()])).await;
    let failed = c.review(&id).await;
    assert_eq!(failed["requests"][0]["unreadable"], json!(["runtime"]));
    assert!(failed["requests"][0].get("runtime").is_none());
    assert!(failed.get("digest").is_none());
    for owner in ["other".to_string(), c.person.user.to_string()] {
        Mock::given(method("GET")).and(path("/v1/runtimes")).and(wiremock::matchers::query_param("external_id","desk"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":[{"id":RT,"external_id":"desk","name":"My laptop","owner_subject":owner}]})))
            .up_to_n_times(1).mount(&c.server).await;
    }
    let missing = c.review(&id).await;
    assert_eq!(missing["requests"][0]["runtime"]["source"], "missing");
    assert_eq!(missing["requests"][0]["unreadable"], json!(["runtime"]));
    assert!(missing.get("digest").is_none());
    let view = c.review(&id).await;
    assert_eq!(view["requests"][0]["runtime"]["name"], "My laptop");
    Mock::given(method("GET")).and(path("/v1/runtimes")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":[{"id":RT,"external_id":"desk","name":"Renamed","owner_subject":c.person.user}]}))).mount(&c.server).await;
    let old = Decision::Approve {
        digest: view["digest"].as_str().unwrap().into(),
    };
    assert!(matches!(
        page(&c.state, c.person, &id, Some(old)).await,
        Err(Error::Changed)
    ));
    c.approve_pending(&id).await;
    sweep(&c.state).await.unwrap();
    let sent = c.server.received_requests().await.unwrap();
    assert_eq!(
        sent.last().unwrap().url.path(),
        format!("/v1/workspaces/{WS}/runtimes/{RT}")
    );
}

#[tokio::test]
async fn review_binds_workspace_and_direct_runtime_names_again_at_approval() {
    let c = Case::new().await;
    let mut direct = connect();
    direct["runtime_id"] = json!(RT);
    let id = c
        .start(json!([direct, {"operation":"rotateRuntimeSecret","runtime_id":RT,"body":{}}]))
        .await;
    c.names().await;
    let view = c.review(&id).await;
    let entries = &view["requests"];
    assert_eq!(entries[0]["workspace_name"], "Studio");
    assert_eq!(entries[0]["workspace_id"], WS);
    for index in [0, 1] {
        assert_eq!(entries[index]["runtime_name"], "Laptop");
        assert_eq!(entries[index]["runtime_id"], RT);
        assert!(entries[index].get("unreadable").is_none());
    }
    for (workspace, runtime) in [("Renamed", "Laptop"), ("Studio", "Another")] {
        c.server.reset().await;
        c.target(
            format!("/v1/workspaces/{WS}"),
            json!({"id":WS,"name":workspace}),
        )
        .await;
        c.target(
            format!("/v1/runtimes/{RT}"),
            json!({"id":RT,"name":runtime}),
        )
        .await;
        let old = Decision::Approve {
            digest: view["digest"].as_str().unwrap().into(),
        };
        assert!(matches!(
            page(&c.state, c.person, &id, Some(old)).await,
            Err(Error::Changed)
        ));
        assert!(c.writes().await.is_empty());
        assert_eq!(c.result(&id).await["status"], "waiting");
    }
}

#[tokio::test]
async fn review_reads_a_workspace_once_and_departments_side_by_side() {
    let c = Case::new().await;
    c.names().await;
    let requests: Vec<Value> = (0..10)
        .map(|n| {
            let mut entry = update();
            entry["department_id"] = json!(format!("dep_{n:026}"));
            entry
        })
        .collect();
    let id = c.start(json!(requests)).await;
    for n in 0..10 {
        let department = format!("dep_{n:026}");
        Mock::given(method("GET"))
            .and(path(format!(
                "/v1/workspaces/{WS}/departments/{department}"
            )))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(std::time::Duration::from_secs(1))
                    .set_body_json(json!({"id":department,"name":"Review","revision":3})),
            )
            .mount(&c.server)
            .await;
    }
    let started = std::time::Instant::now();
    let view = c.review(&id).await;
    // One after another, the ten reads take at least ten seconds.
    assert!(started.elapsed().as_secs() < 8, "{:?}", started.elapsed());
    assert!(view["digest"].is_string());
    let reads = c.server.received_requests().await.unwrap();
    assert_eq!(reads.len(), 11);
    for (n, entry) in view["requests"].as_array().unwrap().iter().enumerate() {
        assert_eq!(entry["workspace_name"], "Studio");
        assert_eq!(entry["department_name"], "Review");
        assert_eq!(entry["department_id"], format!("dep_{n:026}"));
    }
}

#[tokio::test]
async fn unreadable_targets_block_approval_until_reloaded_without_changing_revision() {
    let c = Case::new().await;
    let mut direct = connect();
    direct["runtime_id"] = json!(RT);
    let id = c.start(json!([direct, update()])).await;
    let department = format!("/v1/workspaces/{WS}/departments/{DEPT}");
    let good = json!({"id":DEPT,"name":"Review","revision":3});
    c.names().await;
    c.target(department.clone(), good.clone()).await;
    let view = c.review(&id).await;
    let digest = view["digest"].as_str().unwrap();
    c.server.reset().await;
    c.target(
        format!("/v1/workspaces/{WS}"),
        json!({"id":WS,"name":"Bad\u{e0061}"}),
    )
    .await;
    c.target(
        format!("/v1/runtimes/{RT}"),
        json!({"id":"wrong","name":"Laptop"}),
    )
    .await;
    Mock::given(method("GET"))
        .and(path(department.clone()))
        .respond_with(refusal(404, "not_found"))
        .mount(&c.server)
        .await;
    let blocked = c.review(&id).await;
    assert_eq!(blocked["status"], "waiting");
    assert!(blocked.get("digest").is_none());
    assert!(!blocked.to_string().contains("Bad"));
    assert_eq!(
        blocked["requests"][0]["unreadable"],
        json!(["workspace", "runtime"])
    );
    assert_eq!(
        blocked["requests"][1]["unreadable"],
        json!(["workspace", "department"])
    );
    assert!(matches!(
        page(
            &c.state,
            c.person,
            &id,
            Some(Decision::Approve {
                digest: digest.into()
            })
        )
        .await,
        Err(Error::Changed)
    ));
    assert!(c.writes().await.is_empty());
    c.server.reset().await;
    c.names().await;
    for response in [
        refusal(403, "forbidden"),
        ResponseTemplate::new(503),
        ResponseTemplate::new(200).set_body_json(json!({"id":DEPT,"name":"Review","revision":0})),
        ResponseTemplate::new(200)
            .set_body_json(json!({"id":DEPT,"name":"Bad\u{202e}","revision":4})),
        ResponseTemplate::new(200).set_body_json(json!({"id":DEPT,"revision":4})),
    ] {
        Mock::given(method("GET"))
            .and(path(department.clone()))
            .respond_with(response)
            .up_to_n_times(1)
            .mount(&c.server)
            .await;
        let review = c.review(&id).await;
        assert_eq!(review["status"], "waiting");
        assert_eq!(review["requests"][1]["unreadable"], json!(["department"]));
        assert!(review.get("digest").is_none());
    }
    c.target(department, good).await;
    assert_eq!(c.review(&id).await, view);
    c.server.reset().await;
    let declined = page(&c.state, c.person, &id, Some(Decision::Decline))
        .await
        .unwrap();
    assert_eq!(declined["status"], "declined");
    assert!(c.writes().await.is_empty());
}

#[tokio::test]
async fn changed_department_revision_prevents_approval_or_stops_delivery() {
    for revision in [3, 4] {
        let c = Case::new().await;
        let id = c.start(json!([update()])).await;
        c.names().await;
        Mock::given(method("GET"))
            .and(path(format!("/v1/workspaces/{WS}/departments/{DEPT}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"id":DEPT,"name":"Review","revision":revision})),
            )
            .mount(&c.server)
            .await;
        Mock::given(method("PATCH"))
            .and(wiremock::matchers::header("if-match", "\"3\""))
            .respond_with(refusal(412, "revision_mismatch"))
            .mount(&c.server)
            .await;
        if revision == 3 {
            c.approve_pending(&id).await;
            sweep(&c.state).await.unwrap();
        }
        let view = c.review(&id).await;
        assert!(view.get("digest").is_none());
        assert_eq!(view["reason_code"], "revision_changed");
        assert_eq!(c.result(&id).await["status"], "failed");
        let calls = c.server.received_requests().await.unwrap();
        assert_eq!(
            calls
                .iter()
                .filter(|r| r.method.as_str() == "PATCH")
                .count(),
            usize::from(revision == 3)
        );
    }
}

#[tokio::test]
async fn proxy_only_key_uses_http_routes_and_never_receives_page_content() {
    use axum::{
        body::{Body, to_bytes},
        http::Request,
    };
    use tower::ServiceExt;
    let c = Case::new().await;
    let key = crate::services::key_service::create_api_key(
        &c.state.db,
        &c.person.user.to_string(),
        "Planner",
        "proxy",
        None,
        None,
        None,
        None,
        Some(true),
        Some(false),
        Some(true),
        None,
        None,
        Some("codex"),
        None,
    )
    .await
    .unwrap();
    let (public, private) = crate::routes::build_router_with_state(c.state.clone());
    let router = public.merge(private).with_state(c.state.clone());
    let call = |method: &str, path: &str, body: Value| {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {}", key.full_key))
            .header("content-type", "application/json")
            .header("idempotency-key", "setup")
            .body(Body::from(body.to_string()))
            .unwrap();
        let pending = router.clone().oneshot(request);
        async move {
            let response = pending.await.unwrap();
            let status = response.status();
            let bytes = to_bytes(response.into_body(), 100_000).await.unwrap();
            (
                status,
                serde_json::from_slice::<Value>(&bytes).unwrap_or_default(),
            )
        }
    };
    let path = "/api/v1/workspace-requests";
    let (status, problem) = call(
        "POST",
        path,
        json!({"requests":[create(),{"operation":"createRuntime","body":{"name":""}}]}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(problem["problems"][0]["path"], "requests[1].body.name");
    let (status, reply) = call("POST", path, json!({"requests":[create()]})).await;
    assert_eq!(status, StatusCode::CREATED);
    let id = reply["id"].as_str().unwrap();
    assert!(
        reply["url"]
            .as_str()
            .unwrap()
            .ends_with(&format!("/assistant/workspace-requests/{id}"))
    );
    let origin = c.state.config.frontend_url.trim_end_matches('/');
    assert_eq!(
        reply["window_url"],
        format!("{origin}/assistant/review/requests/{id}")
    );
    let route = format!("{path}/{id}");
    let (status, answer) = call("GET", &route, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer["status"], "waiting");
    assert!(!answer.to_string().contains("Studio"));
    let review = format!("/api/v1/assistant/nyxagent/workspaces/requests/{id}");
    assert_eq!(
        call("GET", &review, Value::Null).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            "POST",
            &format!("{review}/decide"),
            json!({"decision":"decline"})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call("GET", &format!("{path}/unknown"), Value::Null).await.0,
        StatusCode::NOT_FOUND
    );
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201).set_body_json(runtime_answer()))
        .mount(&c.server)
        .await;
    c.approve_pending(id).await;
    sweep(&c.state).await.unwrap();
    assert_eq!(
        call("HEAD", &route, Value::Null).await.0,
        StatusCode::METHOD_NOT_ALLOWED
    );
    let (status, first) = call("GET", &route, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first["results"][0]["answer"], runtime_answer());
    assert_eq!(
        call("GET", &route, Value::Null).await.1["results"][0]["secret_read"],
        true
    );
    flags::set_platform_override(
        &c.state.db,
        flags::WORKSPACE_REQUESTS_FLAG_KEY,
        &flags::FlagTarget::User(c.person.user.to_string()),
        false,
        &c.person.user.to_string(),
    )
    .await
    .unwrap();
    assert_eq!(
        call("GET", &route, Value::Null).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(call("POST", path, json!({})).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn full_department_answer_without_secret_and_rotation_secret_only_once() {
    let c = Case::new().await;
    c.names().await;
    let create = json!({"operation":"createDepartment","workspace_id":WS,
        "body":{"name":"Review","instructions":"Read all fields.","routing":"open",
        "leader":{"type":"agent","id":"agt_00000000000000000000000000"}}});
    let rotate =
        json!({"operation":"rotateRuntimeSecret","runtime_id":RT,"body":{"overlap_seconds":1}});
    let id = c.start(json!([create, rotate])).await;
    let answer = json!({"id":DEPT,"name":"Review","revision":1});
    Mock::given(method("POST"))
        .and(path(format!("/v1/workspaces/{WS}/departments")))
        .respond_with(ResponseTemplate::new(201).set_body_json(&answer))
        .mount(&c.server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/v1/runtimes/{RT}/rotate-secret")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"secret":"temporary"})))
        .mount(&c.server)
        .await;
    c.approve_pending(&id).await;
    let (a, b) = tokio::join!(sweep(&c.state), sweep(&c.state));
    a.unwrap();
    b.unwrap();
    let first = c.result(&id).await;
    assert_eq!(first["status"], "sent");
    assert_eq!(first["results"][0]["answer"], answer);
    assert_eq!(first["results"][1]["answer"]["secret"], "temporary");
    let next = c.result(&id).await;
    assert!(next["results"][0].get("secret_read").is_none());
    assert_eq!(next["results"][1]["secret_read"], true);
    assert!(!next.to_string().contains("temporary"));
    assert_eq!(c.writes().await.len(), 2);
}

#[tokio::test]
async fn reading_a_secret_while_the_next_answer_arrives_preserves_both_updates() {
    let c = Case::new().await;
    c.names().await;
    let id = c.start(json!([create(), connect()])).await;
    c.approve_pending(&id).await;
    let lease = Utc::now() + Duration::minutes(2);
    c.change(
        &id,
        doc! {"epoch":1_i64,"due_at":bson::DateTime::from_chrono(lease)},
    )
    .await;
    let mut row = load(&c.state, &c.person.user.to_string(), &id, None)
        .await
        .unwrap();
    let mut worker = open(&c.state, &row).await.unwrap();
    worker.entries[0].outcome = Outcome::Sent {
        answer: runtime_answer(),
        secret_until: Some((Utc::now() + Duration::minutes(10)).timestamp_millis()),
    };
    save(&c.state, &mut row, &worker, None).await.unwrap();
    // The secret is taken before the worker starts the next entry.
    assert_eq!(
        c.result(&id).await["results"][0]["answer"],
        runtime_answer()
    );
    assert_ne!(stored(&c, &id).await.generation, row.generation);
    send::preflight(&c.state, &row).await.unwrap();
    worker.entries[1].outcome = Outcome::InProgress {
        until: (Utc::now() + RETENTION).timestamp_millis(),
    };
    send::save_step(&c.state, &mut row, &mut worker, 1)
        .await
        .unwrap();
    assert!(!secret_present(match &worker.entries[0].outcome {
        Outcome::Sent { answer, .. } => answer,
        _ => panic!(),
    }));
    assert_eq!(c.result(&id).await["results"][1]["status"], "in_progress");
    // Another reader changes the row again before the answer is stored.
    let mut other = stored(&c, &id).await;
    let same = open(&c.state, &other).await.unwrap();
    save(&c.state, &mut other, &same, None).await.unwrap();
    row.state = super::State::Sent;
    worker.entries[1].outcome = Outcome::Sent {
        answer: json!({"runtime_id":RT,"workspace_id":WS}),
        secret_until: None,
    };
    send::save_step(&c.state, &mut row, &mut worker, 1)
        .await
        .unwrap();
    let after = c.result(&id).await;
    assert_eq!(after["results"][0]["secret_read"], true);
    assert_eq!(after["results"][1]["status"], "sent");
    assert!(!after.to_string().contains("one-time"));
    // Another worker's lease still stops this one.
    c.change(&id, doc! {"state":"sending","epoch":2_i64}).await;
    assert!(matches!(
        send::preflight(&c.state, &row).await,
        Err(Error::Unavailable)
    ));
}

#[tokio::test]
async fn sending_requires_a_sealed_approval_and_an_active_owner() {
    let c = Case::new().await;
    let id = c.start(json!([create()])).await;
    c.change(&id, doc! {"state":"sending","due_at":bson::DateTime::now()})
        .await;
    assert!(sweep(&c.state).await.is_err());
    c.change(&id, doc! {"state":"waiting"}).await;
    c.approve_pending(&id).await;
    c.state
        .db
        .collection::<Document>(user::COLLECTION_NAME)
        .update_one(
            doc! {"_id":c.person.user.to_string()},
            doc! {"$set":{"is_active":false}},
        )
        .await
        .unwrap();
    let _ = sweep(&c.state).await;
    assert!(c.server.received_requests().await.unwrap().is_empty());
    let rows = c.state.db.collection::<Approval>(COLLECTION_NAME);
    let mut row = rows.find_one(doc! {"_id":&id}).await.unwrap().unwrap();
    let data = open(&c.state, &row).await.unwrap();
    assert!(matches!(data.entries[0].outcome, Outcome::NotSent));
    rows.delete_one(doc! {"_id":&id}).await.unwrap();
    assert!(matches!(
        save(&c.state, &mut row, &data, None).await,
        Err(Error::Conflict)
    ));
    sweep(&c.state).await.unwrap();
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 0);
}

#[tokio::test]
async fn broken_connection_after_submission_replays_the_same_call_from_storage() {
    use axum::{
        Router,
        body::{Body, Bytes},
        http::HeaderMap,
        response::IntoResponse,
    };
    use std::sync::{Arc, Mutex};
    let mut c = Case::new().await;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    c.state.workspaces.as_mut().unwrap().base =
        format!("http://{}", listener.local_addr().unwrap());
    let calls = Arc::new(Mutex::new(Vec::new()));
    let captured = calls.clone();
    let router = Router::new().route(
        "/v1/runtimes",
        axum::routing::post(move |headers: HeaderMap, body: Bytes| {
            let captured = captured.clone();
            async move {
                let mut calls = captured.lock().unwrap();
                calls.push((headers["idempotency-key"].clone(), body));
                if calls.len() == 1 {
                    let broken = futures::stream::once(async {
                        Err::<Bytes, _>(std::io::Error::other("connection closed"))
                    });
                    return (StatusCode::CREATED, Body::from_stream(broken)).into_response();
                }
                (StatusCode::CREATED, Json(runtime_answer())).into_response()
            }
        }),
    );
    let receiver = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let id = c.start(json!([create()])).await;
    c.approve_pending(&id).await;
    sweep(&c.state).await.unwrap();
    let progress = c.result(&id).await;
    assert_eq!(progress["results"][0]["status"], "in_progress");
    c.wake(&id).await;
    let reply = c.result(&id).await;
    assert_eq!(reply["results"][0]["answer"], runtime_answer());
    receiver.abort();
    let calls = calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].0, format!("{id}-1"));
    assert_eq!(calls[0], calls[1]);
}

#[tokio::test]
async fn transient_responses_and_malformed_success_do_not_advance_the_list() {
    let c = Case::new().await;
    for reply in [
        refusal(401, "unauthenticated"),
        ResponseTemplate::new(429).insert_header("Retry-After", "60"),
        ResponseTemplate::new(500),
        ResponseTemplate::new(201).set_body_json(json!({})),
        ResponseTemplate::new(201).set_body_json(runtime_answer()),
    ] {
        Mock::given(method("POST"))
            .respond_with(reply)
            .up_to_n_times(1)
            .mount(&c.server)
            .await;
    }
    let id = c.start(json!([create()])).await;
    c.approve_pending(&id).await;
    for _ in 0..4 {
        c.wake(&id).await;
        assert_eq!(c.result(&id).await["results"][0]["status"], "in_progress");
    }
    c.wake(&id).await;
    assert_eq!(c.result(&id).await["status"], "sent");
    let calls = c.server.received_requests().await.unwrap();
    assert_eq!(calls.len(), 5);
    for call in &calls {
        assert_eq!(
            call.headers["idempotency-key"],
            calls[0].headers["idempotency-key"]
        );
        assert_eq!(call.body, calls[0].body);
    }
}

#[tokio::test]
async fn an_unread_expired_secret_is_removed_even_without_a_request_client() {
    let mut c = Case::new().await;
    let id = c.start(json!([create()])).await;
    c.approve_pending(&id).await;
    let mut row = load(&c.state, &c.person.user.to_string(), &id, None)
        .await
        .unwrap();
    let mut data = open(&c.state, &row).await.unwrap();
    row.state = super::State::Sent;
    data.entries[0].outcome = Outcome::Sent {
        answer: runtime_answer(),
        secret_until: Some(0),
    };
    save(&c.state, &mut row, &data, None).await.unwrap();
    c.state.workspaces = None;
    sweep(&c.state).await.unwrap();
    let row = load(&c.state, &c.person.user.to_string(), &id, None)
        .await
        .unwrap();
    assert!(row.secret_until.is_none());
    let data = unseal(&c.state, &row).await.unwrap();
    assert!(!json!(data).to_string().contains("one-time"));
}

async fn connected_app(c: &mut Case) -> (crate::models::oauth_client::OauthClient, String) {
    use crate::{
        crypto::jwt,
        models::oauth_client,
        services::{consent_service, oauth_client_service},
    };

    let db = &c.state.db;
    let owner = c.person.user.to_string();
    let scope = "openid proxy";
    let (app, _) = oauth_client_service::create_client(
        db,
        "Planner",
        &["https://example.com/cb".into()],
        "public",
        &owner,
        "",
        scope,
        oauth_client::ScopeProvenance::Explicit,
        false,
        None,
        None,
        &[],
    )
    .await
    .unwrap();
    let consent = consent_service::grant_consent(db, &owner, &app.id, scope)
        .await
        .unwrap();
    let reference = consent_service::ensure_issuance_reference(db, &consent)
        .await
        .unwrap();
    let token = jwt::generate_oauth_access_token_with_consent(
        &c.state.jwt_keys,
        &c.state.config,
        &c.person.user,
        scope,
        None,
        None,
        None,
        None,
        None,
        &app.id,
        Some(&reference),
    )
    .unwrap();
    c.app.auth_method = AuthMethod::AccessToken;
    c.app.api_key_id = None;
    c.app.oauth_client_id = Some(app.id.clone());
    (app, token)
}

#[tokio::test]
async fn oauth_receipts_require_the_original_person_app_and_live_consent() {
    use crate::{models::oauth_client, services::consent_service};
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    let mut c = Case::new().await;
    let (app, token) = connected_app(&mut c).await;
    let db = &c.state.db;
    let owner = c.person.user.to_string();
    let id = c.start(json!([create()])).await;
    let (public, private) = crate::routes::build_router_with_state(c.state.clone());
    let router = public.merge(private).with_state(c.state.clone());
    let read = || {
        router.clone().oneshot(
            Request::get(format!("/api/v1/workspace-requests/{id}"))
                .header("authorization", format!("Bearer {token}"))
                .body(Body::empty())
                .unwrap(),
        )
    };
    assert_eq!(read().await.unwrap().status(), StatusCode::OK);
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(201).set_body_json(runtime_answer()))
        .mount(&c.server)
        .await;
    c.approve_pending(&id).await;
    sweep(&c.state).await.unwrap();

    let (_, other) = super::super::tests::template_recipient(&c.state).await;
    c.app.user_id = other.user;
    assert!(matches!(
        get(&c.state, &c.app, &id).await,
        Err(Error::Missing)
    ));
    c.app.user_id = c.person.user;
    c.app.oauth_client_id = Some(client(&c.state, "other").await.unwrap().0.id);
    assert!(matches!(
        get(&c.state, &c.app, &id).await,
        Err(Error::Missing)
    ));
    let apps = db.collection::<Document>(oauth_client::COLLECTION_NAME);
    let filter = doc! {"_id":&app.id};
    apps.update_one(filter.clone(), doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert_eq!(read().await.unwrap().status(), StatusCode::UNAUTHORIZED);
    apps.update_one(filter, doc! {"$set":{"is_active":true}})
        .await
        .unwrap();
    consent_service::revoke_consent(db, &owner, &app.id)
        .await
        .unwrap();
    assert_eq!(read().await.unwrap().status(), StatusCode::UNAUTHORIZED);
    let row = load(&c.state, &owner, &id, None).await.unwrap();
    assert!(row.secret_until.is_some());
}

#[tokio::test]
async fn app_return_link_and_key_limits_match_plans() {
    let mut c = Case::new().await;
    let (app, _) = client(&c.state, "planner").await.unwrap();
    let body = |uri: &str| {
        RawValue::from_string(json!({"requests":[create()],"return_to":uri}).to_string()).unwrap()
    };
    let raw = body("https://example.com/cb");
    assert!(matches!(
        post(&c.state, &c.app, Some("a"), Some(&raw)).await,
        Err(Error::Refused)
    ));
    c.app.api_key_id = None;
    c.app.auth_method = AuthMethod::AccessToken;
    c.app.oauth_client_id = Some(app.id);
    for key in [None, Some(""), Some("two keys")] {
        assert!(matches!(
            post(&c.state, &c.app, key, Some(&raw)).await,
            Err(Error::Plan { .. })
        ));
    }
    assert!(matches!(
        post(
            &c.state,
            &c.app,
            Some("a"),
            Some(&body("https://example.com/other"))
        )
        .await,
        Err(Error::Plan { .. })
    ));
    let ambiguous=RawValue::from_string(r#"{"requests":[{"operation":"rotateRuntimeSecret","runtime_id":"rtm_00000000000000000000000001","body":{"overlap_seconds":1,"overlap_seconds":2}}]}"#.into()).unwrap();
    assert!(matches!(
        post(&c.state, &c.app, Some("a"), Some(&ambiguous)).await,
        Err(Error::Invalid)
    ));
    for group in 0..2 {
        let mut ids = Vec::new();
        for i in 0..5 {
            let value = post(&c.state, &c.app, Some(&format!("{group}-{i}")), Some(&raw))
                .await
                .unwrap();
            ids.push(value["id"].as_str().unwrap().to_owned());
        }
        assert!(matches!(
            post(&c.state, &c.app, Some("next"), Some(&raw)).await,
            Err(Error::Busy)
        ));
        let view = c.review(&ids[0]).await;
        assert_eq!(view["return_to"], "https://example.com/cb");
        assert_eq!(view["requester"]["name"], "Receiver");
        for id in ids {
            page(&c.state, c.person, &id, Some(Decision::Decline))
                .await
                .unwrap();
        }
    }
    assert!(matches!(
        post(&c.state, &c.app, Some("next"), Some(&raw)).await,
        Err(Error::Busy)
    ));
    assert!(
        post(&c.state, &c.app, Some("0-0"), Some(&raw))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_list_updates_each_department_at_most_once() {
    let c = Case::new().await;
    let mut other = update();
    for revision in [3, 4] {
        other["revision"] = json!(revision);
        c.reject(
            json!([update(), create(), other]),
            "requests[2].department_id",
        )
        .await;
    }
    other["department_id"] = json!("dep_00000000000000000000000001");
    c.start(json!([update(), other])).await;
}

#[tokio::test]
async fn review_numbers_stay_exact_in_limits_and_nested_extensions() {
    let c = Case::new().await;
    let mut entry = update();
    for number in [
        json!(9007199254740992_u64),
        json!(-9007199254740992_i64),
        json!(9007199254740993_u64),
        json!(1e20),
        json!(-1e20),
    ] {
        entry["body"]["extensions"] = json!({"acme/data":[{"value":number}]});
        c.reject(json!([entry]), "requests[0].body.extensions")
            .await;
    }
    entry["body"] = json!({"limits":{"max_spend_micros_per_root":9007199254740992_u64}});
    c.reject(json!([entry]), "requests[0].body.limits").await;
    entry["body"] =
        json!({"extensions":{"acme/data":[9007199254740991_u64, -9007199254740991_i64, 1.5]}});
    let id = c.start(json!([entry])).await;
    let row = stored(&c, &id).await;
    let data = open(&c.state, &row).await.unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&data.entries[0].body).unwrap(),
        entry["body"]
    );
}

#[tokio::test]
async fn approval_sends_its_own_row_immediately_and_sweep_respects_the_lease() {
    use axum::{Router, http::HeaderMap};
    use std::sync::Arc;
    use tokio::sync::{Notify, mpsc};

    let mut c = Case::new().await;
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    c.state.workspaces.as_mut().unwrap().base =
        format!("http://{}", listener.local_addr().unwrap());
    let raw = RawValue::from_string(json!({"requests":[create()]}).to_string()).unwrap();
    let older = post(&c.state, &c.app, Some("older"), Some(&raw))
        .await
        .unwrap();
    let older = older["id"].as_str().unwrap();
    c.approve_pending(older).await;
    c.change(
        older,
        doc! {"due_at":bson::DateTime::from_chrono(Utc::now()-Duration::minutes(1))},
    )
    .await;
    let id = c.start(json!([create()])).await;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());
    let gate = release.clone();
    let key = format!("{id}-1");
    let router = Router::new().route(
        "/v1/runtimes",
        axum::routing::post(move |headers: HeaderMap| {
            let sent = headers["idempotency-key"].to_str().unwrap().to_owned();
            let wait = sent == key;
            tx.send(sent).unwrap();
            let gate = gate.clone();
            async move {
                if wait {
                    gate.notified().await;
                }
                (StatusCode::CREATED, Json(runtime_answer()))
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let digest = c.review(&id).await["digest"].as_str().unwrap().to_owned();
    let accepted = page(&c.state, c.person, &id, Some(Decision::Approve { digest }))
        .await
        .unwrap();
    assert_eq!(accepted["status"], "sending");
    let timeout = std::time::Duration::from_secs(5);
    let first = tokio::time::timeout(timeout, rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(first, format!("{id}-1"));
    assert_eq!(c.result(&id).await["results"][0]["status"], "in_progress");
    sweep(&c.state).await.unwrap();
    sweep(&c.state).await.unwrap();
    assert_eq!(rx.try_recv().unwrap(), format!("{older}-1"));
    assert_eq!(stored(&c, &id).await.epoch, 1);
    release.notify_one();
    c.wait_for_delivery(&id).await;
    let (a, b) = tokio::join!(c.result(&id), c.result(&id));
    assert_eq!(a["status"], "sent");
    assert_ne!(
        a.to_string().contains("one-time"),
        b.to_string().contains("one-time")
    );
    assert!(rx.try_recv().is_err());
    server.abort();
}
