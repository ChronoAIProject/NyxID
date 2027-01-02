use super::*;
use operations::{Error, change, read};
use wiremock::matchers::{body_json, header, query_param};

const ID: &str = "ctr_00000000000000000000000000";
const AT: &str = "2026-12-22T10:00:00Z";

fn query(fields: &str) -> operations::Read {
    serde_urlencoded::from_str(&format!("workspace={WS}&{fields}")).unwrap()
}

async fn enable(state: &AppState, auth: &AuthUser) {
    let user = auth.user_id.to_string();
    flags::set_platform_override(
        &state.db,
        flags::WORKSPACE_CONTRACTS_FLAG_KEY,
        &flags::FlagTarget::User(user.clone()),
        true,
        &user,
    )
    .await
    .unwrap();
}

fn write(command: Value, key: Uuid) -> operations::Change {
    request_change(json!({"kind":"workflow","command":command}), key)
}

fn version() -> Value {
    json!({
        "contract_id":ID,"number":1,"hash":"ab".repeat(32),"state":"built",
        "outline":{"name":"Check","roles":[],"steps":[],"states":[],"needs":[],"commands":[],
            "limits":{"steps":1,"at_once":1,"days":1}},
        "promises":[],"proven":false,"examples":[],
        "published_by":{"type":"system"},"published_at":AT,
        "source":{"outline":"private file","rust":"private file"}
    })
}

#[tokio::test]
async fn both_personal_features_and_exact_resources_are_required() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let add = || write(json!({"kind":"add","built_in":"check"}), Uuid::new_v4());
    assert_eq!(
        read(&state, person, query("view=contracts")).await,
        Err(Error::Missing)
    );
    assert_eq!(change(&state, person, add()).await, Err(Error::Missing));
    enable(&state, &auth).await;
    for invalid in [
        format!("view=work&contract={ID}"),
        format!("view=contract_version&contract={ID}&number=0"),
        format!("view=contract_run&contract={ID}&item={ITEM}"),
        "view=contract_history".to_owned(),
        format!("view=contract_graph&item={ITEM}&cursor=extra"),
    ] {
        assert_eq!(
            read(&state, person, query(&invalid)).await,
            Err(Error::Invalid)
        );
    }
    flag(&state, &auth, false).await;
    assert_eq!(change(&state, person, add()).await, Err(Error::Refused));
    assert!(server.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn reads_exact_versions_without_program_files_and_keeps_erasure() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    enable(&state, &auth).await;
    let person = Person::authenticated(&auth).unwrap();
    let root = format!("/v1/workspaces/{WS}");
    Mock::given(method("GET"))
        .and(path(format!("{root}/contracts/{ID}/versions/1")))
        .respond_with(ResponseTemplate::new(200).set_body_json(version()))
        .expect(1)
        .mount(&server)
        .await;
    let v = read(
        &state,
        person,
        query(&format!("view=contract_version&contract={ID}&number=1")),
    )
    .await
    .unwrap();
    assert_eq!(v["contract_id"], ID);
    assert!(v.get("source").is_none());
    let mut other = version();
    other["contract_id"] = json!("ctr_00000000000000000000000001");
    Mock::given(method("GET"))
        .and(path(format!("{root}/contracts/{ID}/versions")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":[other]})))
        .mount(&server)
        .await;
    assert_eq!(
        read(
            &state,
            person,
            query(&format!("view=contract_versions&contract={ID}"))
        )
        .await,
        Err(Error::Unavailable)
    );
    let hash = "ab".repeat(32);
    let row = json!({"number":1,"kind":"started","at":AT,"prev":"0".repeat(64),"hash":hash,
        "body_sha256":hash,"contract":hash,"erased":true});
    let future = json!({"number":2,"kind":"future_turn","at":AT,"prev":hash,"hash":hash,
        "body_sha256":hash,"contract":hash,"body":{"count":2}});
    Mock::given(method("GET"))
        .and(path(format!("{root}/work-items/{ITEM}/contract/history")))
        .and(query_param("cursor", "next"))
        .and(query_param("limit", "30"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":[row,future]})))
        .expect(1)
        .mount(&server)
        .await;
    let rows = read(
        &state,
        person,
        query(&format!("view=contract_history&item={ITEM}&cursor=next")),
    )
    .await
    .unwrap();
    assert_eq!(rows["items"], json!([row, future]));
    Mock::given(method("GET"))
        .and(path("/v1/built-in-contracts"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&server)
        .await;
    assert_eq!(
        read(&state, person, query("view=built_in_contracts")).await,
        Err(Error::Missing)
    );
}

#[tokio::test]
async fn approval_conflict_keeps_only_the_validated_role_pointer() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    enable(&state, &auth).await;
    let person = Person::authenticated(&auth).unwrap();
    let binding = json!({"roles":{"writer":{"type":"member","id":MEMBER},
        "review_id":{"type":"agent","id":AGENT}},"checks":{},"hash":"ab".repeat(32)});
    Mock::given(method("PUT"))
        .and(path(format!(
            "/v1/workspaces/{WS}/contracts/{ID}/versions/1/approval"
        )))
        .and(body_json(&binding))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({
            "code":"not_independent","errors":[
                {"field":"/roles/bad/extra","message":"private"},
                {"field":"/needs/writer","message":"private"},
                {"field":"/roles/review_id","message":"must be independent of writer"}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let approve = write(
        json!({"kind":"approve","id":ID,"number":1,"binding":binding}),
        Uuid::new_v4(),
    );
    assert_eq!(
        change(&state, person, approve).await,
        Err(Error::RequestBody {
            path: "/roles/review_id".to_owned(),
            reason: "not_independent",
            expected: Value::Null
        })
    );
}

#[tokio::test]
async fn approval_is_natural_start_is_keyed_and_only_safe_field_names_come_back() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    enable(&state, &auth).await;
    let person = Person::authenticated(&auth).unwrap();
    let root = format!("/v1/workspaces/{WS}/contracts/{ID}");
    let approval = format!("{root}/versions/1/approval");
    let hash = "ab".repeat(32);
    let binding = json!({"roles":{"writer":{"type":"member","id":MEMBER}},"checks":{"test":AGENT},"hash":hash});
    let mut reply = version();
    reply["approval"] = json!({"roles":binding["roles"],"checks":binding["checks"],"hash":hash,
        "approved_by":MEMBER,"approved_at":AT,"revision":2});
    Mock::given(method("PUT"))
        .and(path(&approval))
        .and(body_json(&binding))
        .respond_with(ResponseTemplate::new(200).set_body_json(reply))
        .expect(1)
        .mount(&server)
        .await;
    let approve = write(
        json!({"kind":"approve","id":ID,"number":1,"binding":binding}),
        Uuid::new_v4(),
    );
    assert_eq!(
        change(&state, person, approve).await.unwrap(),
        json!({"ok":true})
    );
    Mock::given(method("DELETE"))
        .and(path(&approval))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    let revoke = write(json!({"kind":"revoke","id":ID,"number":1}), Uuid::new_v4());
    assert_eq!(
        change(&state, person, revoke).await.unwrap(),
        json!({"ok":true})
    );
    assert!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|request| !request.headers.contains_key("idempotency-key"))
    );
    let key = Uuid::new_v4();
    Mock::given(method("POST"))
        .and(path(format!("{root}/runs")))
        .and(header("Idempotency-Key", key.to_string().as_str()))
        .and(body_json(json!({"version":1,"needs":{"draft.v1":false}})))
        .respond_with(ResponseTemplate::new(422).set_body_json(json!({
            "code":"invalid_request","detail":"private","errors":[
                {"field":"/needs/bad/value","message":"private"},
                {"field":"/needs/draft.v1","message":"private"}]
        })))
        .expect(1)
        .mount(&server)
        .await;
    let start = write(
        json!({"kind":"start","id":ID,"number":1,"needs":{"draft.v1":false}}),
        key,
    );
    assert_eq!(
        change(&state, person, start).await,
        Err(Error::RequestBody {
            path: "/needs/draft.v1".to_owned(),
            reason: "invalid_value",
            expected: Value::Null
        })
    );
}

#[tokio::test]
async fn built_in_directory_publishing_and_run_reads_use_the_person_and_exact_paths() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    enable(&state, &auth).await;
    let person = Person::authenticated(&auth).unwrap();
    let root = format!("/v1/workspaces/{WS}");
    let contracts = format!("{root}/contracts");
    let path_run = format!("{root}/work-items/{ITEM}/contract");
    let row = json!({"workspace_id":WS,"id":ID,"revision":1,"state":"active","name":"Check","built_in":"a-b_2",
        "newest_version":1,"created_at":AT,"updated_at":AT,"created_by":{"type":"member","id":MEMBER}});
    let mut builtin = version();
    builtin.as_object_mut().unwrap().remove("contract_id");
    builtin["outline"]["steps"] = json!([{"number":1,"name":"Build","kind":"work",
        "gives":[{"name":"link","type":"url","required":true},{"name":"commit","type":"commit","required":true}]}]);
    builtin["outline"]["states"] =
        json!([{"number":1,"name":"Writing","phase":"Building","steps":[1],"next":[]}]);
    builtin["outline"]["reviewed"] =
        json!({"replans":2,"repairs":3,"vote_input":"vote","replan_choice":"Plan again"});
    builtin["outline"]["steps"]
        .as_array_mut()
        .unwrap()
        .push(json!({"number":2,"name":"Test","kind":"check","run":"test","report":true}));
    let library =
        json!({"items":[{"key":"a-b_2","replaces":"earlier","name":"Check","version":builtin}]});
    let hash = "ab".repeat(32);
    let head = json!({"number":1,"hash":hash});
    let run = json!({"work_item_id":ITEM,"contract_id":ID,"version":1,"hash":hash,"head":head,"state":"stopped","ended":{"reason":"work_limit","limit":"depth","detail":"No room"},
        "steps":{"ordered":1,"open":0,"limit":2},"started_by":{"type":"member","id":MEMBER},"started_at":AT});
    let graph = json!({"contract":{"name":"Check","hash":hash,"id":ID,"version":2},
        "run":{"work_item_id":ITEM,"state":"running","head":1},"partial":false,"edges":[],
        "nodes":[{"id":"1","number":1,"step":3,"version":1,"wave":1,"name":"Test","kind":"check",
            "state":"done","outcome":"failed","evidence":{"kind":"check","command":"test",
            "report":"Timeout","reason":"Expired","exit_code":124,"timed_out":true,"passed":false,"duration_ms":100,
            "argv_sha256":hash,"output_bytes":0,"output_sha256":hash}}]});
    let verification = json!({"ok":true,"head":head,"entries":[{"number":1,"result":"follows"}]});
    for (resource, view, reply) in [
        (
            "/v1/built-in-contracts".to_owned(),
            "built_in_contracts".to_owned(),
            library,
        ),
        (
            contracts.clone(),
            "contracts".to_owned(),
            json!({"items":[row]}),
        ),
        (
            format!("{contracts}/{ID}"),
            format!("contract&contract={ID}"),
            row.clone(),
        ),
        (path_run.clone(), format!("contract_run&item={ITEM}"), run),
        (
            format!("{path_run}/graph"),
            format!("contract_graph&item={ITEM}"),
            graph,
        ),
        (
            format!("{path_run}/verification"),
            format!("contract_verification&item={ITEM}"),
            verification,
        ),
    ] {
        Mock::given(method("GET"))
            .and(path(resource))
            .respond_with(ResponseTemplate::new(200).set_body_json(reply.clone()))
            .expect(1)
            .mount(&server)
            .await;
        let result = read(&state, person, query(&format!("view={view}")))
            .await
            .unwrap();
        if view == "built_in_contracts" {
            assert!(result["items"][0]["version"].get("source").is_none());
            assert_eq!(result["items"][0]["key"], "a-b_2");
            let outline = &result["items"][0]["version"]["outline"];
            assert_eq!(result["items"][0]["replaces"], "earlier");
            assert_eq!(outline["reviewed"], builtin["outline"]["reviewed"]);
            assert_eq!(outline["steps"][1]["report"], true);
            assert_eq!(outline["states"][0]["phase"], "Building");
            assert_eq!(
                outline["steps"][0]["gives"],
                builtin["outline"]["steps"][0]["gives"]
            );
        } else if view == "contracts" {
            assert_eq!(result["items"], reply["items"]);
        } else {
            assert_eq!(result, reply);
        }
    }
    let source = json!({"built_in":"a-b_2"});
    let needs = json!({"draft.v1":false,"copies":0,"name":"Example"});
    let started = json!({"id":ITEM,"workspace_id":WS,"contract":{"contract_id":ID,"version":1,"hash":hash,"head":1,"state":"running"}});
    for (resource, command, body, reply, result) in [
        (
            contracts.clone(),
            json!({"kind":"add","built_in":"a-b_2"}),
            source.clone(),
            row,
            json!({"id":ID}),
        ),
        (
            format!("{contracts}/{ID}/versions"),
            json!({"kind":"publish","id":ID,"built_in":"a-b_2"}),
            source,
            version(),
            json!({"number":1}),
        ),
        (
            format!("{contracts}/{ID}/runs"),
            json!({"kind":"start","id":ID,"number":1,"needs":needs}),
            json!({"version":1,"needs":needs}),
            started,
            json!({"id":ITEM}),
        ),
    ] {
        let key = Uuid::new_v4();
        Mock::given(method("POST"))
            .and(path(resource))
            .and(header("Idempotency-Key", key.to_string().as_str()))
            .and(body_json(body))
            .respond_with(ResponseTemplate::new(201).set_body_json(reply))
            .expect(1)
            .mount(&server)
            .await;
        assert_eq!(
            change(&state, person, write(command, key)).await.unwrap(),
            result
        );
    }
    assert!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|r| r.headers.contains_key("authorization")
                && !r.headers.contains_key("acting-run"))
    );
}

#[test]
fn only_page_owned_workflow_fields_are_accepted() {
    for command in [
        json!({"kind":"start","id":ID,"number":1,"needs":{},"originator_subject":"other"}),
        json!({"kind":"start","id":ID,"number":1,"needs":{},"creator_ref":"other"}),
        json!({"kind":"start","id":ID,"number":1,"needs":{},"follows_id":ITEM}),
        json!({"kind":"add","source":"program","outline":"file"}),
        json!({"kind":"publish","id":ID,"built_in":"abc","source":"program"}),
    ] {
        assert!(
            serde_json::from_value::<operations::Change>(
                json!({"workspace":WS,"key":Uuid::new_v4(),
            "action":{"kind":"workflow","command":command}})
            )
            .is_err()
        );
    }
}

#[tokio::test]
async fn the_roster_only_projects_valid_command_capabilities_and_effective_roles() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let agent = json!({"id":AGENT, "runtime_id":"rtm_00000000000000000000000001",
        "name":"Runner","owner":{"type":"member","id":MEMBER},"access":"owner","state":"active",
        "enabled":true,"supports":["commands","other","check_reports","expected_values"],"capabilities":["other","command:test-1","command:bad value","command:",format!("command:{}", "a".repeat(57))]});
    let member = json!({"id":MEMBER,"display_name":"Reader","active":true,"effective_role":"viewer","role":"admin"});
    for (view, row) in [("members", member), ("agents", agent)] {
        Mock::given(method("GET"))
            .and(path(format!("/v1/workspaces/{WS}/{view}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":[row]})))
            .expect(if view == "agents" { 2 } else { 1 })
            .mount(&server)
            .await;
        if view == "agents" {
            let result = read(&state, person, query("view=agents")).await.unwrap();
            assert_eq!(result["items"][0]["supports"], json!(["commands"]));
            enable(&state, &auth).await;
        }
        let result = read(&state, person, query(&format!("view={view}")))
            .await
            .unwrap();
        let item = &result["items"][0];
        if view == "members" {
            assert_eq!(item["effective_role"], "viewer");
            assert!(item.get("role").is_none());
        } else {
            assert_eq!(
                item["supports"],
                json!(["commands", "check_reports", "expected_values"])
            );
            assert_eq!(item["capabilities"], json!(["command:test-1"]));
        }
    }
}

#[tokio::test]
async fn unknown_step_and_evidence_keep_their_labels_without_new_payloads() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    enable(&state, &auth).await;
    let person = Person::authenticated(&auth).unwrap();
    let graph = json!({
        "contract":{"name":"Test","hash":"ab".repeat(32),"id":ID,"version":1},
        "run":{"work_item_id":ITEM,"state":"running","head":1},"partial":false,"edges":[],
        "nodes":[{"id":"n1","number":1,"name":"Try","kind":"future_step","wave":1,
            "state":"future_state","waits_for":"future_reason","evidence":{"kind":"future_evidence","text":"private"}}]
    });
    Mock::given(method("GET"))
        .and(path(format!(
            "/v1/workspaces/{WS}/work-items/{ITEM}/contract/graph"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(graph))
        .mount(&server)
        .await;
    let result = read(
        &state,
        person,
        query(&format!("view=contract_graph&item={ITEM}")),
    )
    .await
    .unwrap();
    let row = &result["nodes"][0];
    assert_eq!(row["kind"], "future_step");
    assert_eq!(row["state"], "future_state");
    assert_eq!(row["waits_for"], "future_reason");
    assert_eq!(row["evidence"], json!({"kind":"future_evidence"}));
}

#[tokio::test]
async fn stopped_workflow_shows_only_public_result_fields_even_with_bad_rows() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    let person = Person::authenticated(&auth).unwrap();
    let item = json!({"id":ITEM,"key":"P-1","title":"Title","goal":"Goal","status":"completed",
        "originator":MEMBER,"holds":[],"blocked_by":[],"acceptance_criteria":[],
        "contract":{"contract_id":ID,"version":1,"hash":"ab".repeat(32),"state":"stopped","head":2},
        "result":{"summary":"Stopped","output":{"other":"private","partial":true,"omitted":1,
            "open_points":[{"step":"Test","reason":"Failed","order":2,"key":"P-2","work_item_id":ITEM,
                "cut":true,"report":"Evidence","findings":45,"commit":"abc","log":"private","item":"private","run_id":"private"},{}],
            "merges":[{"findings":"Merged","commit":"def"}]}}});
    Mock::given(method("GET"))
        .and(path(format!("/v1/workspaces/{WS}/work-items/{ITEM}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(item))
        .mount(&server)
        .await;
    let view = || query(&format!("view=item&item={ITEM}"));
    assert_eq!(
        read(&state, person, view()).await.unwrap()["result"],
        json!({"summary":"Stopped"})
    );
    enable(&state, &auth).await;
    assert_eq!(
        read(&state, person, view()).await.unwrap()["result"],
        json!({"summary":"Stopped","partial":true,"omitted":1,
            "open_points":[{"step":"Test","reason":"Failed","order":2,"key":"P-2","work_item_id":ITEM,
                "cut":true,"report":"Evidence","commit":"abc"},{}],"merges":[{"findings":"Merged","commit":"def"}]})
    );
}

#[tokio::test]
async fn plan_answer_sends_only_a_nonempty_note_and_preserves_the_refusal_path() {
    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    enable(&state, &auth).await;
    let person = Person::authenticated(&auth).unwrap();
    let action = |note: &str| {
        request_change(
            json!({"kind":"answer","ask":ASK,"text":"Plan again","note":note}),
            Uuid::new_v4(),
        )
    };
    assert!(matches!(
        change(&state, person, action(&"a".repeat(2001))).await,
        Err(Error::Invalid)
    ));
    for note in ["", "Try another plan"] {
        let mut answer = json!({"kind":"question","text":"Plan again"});
        if !note.is_empty() {
            answer["note"] = json!(note);
        }
        Mock::given(method("POST"))
            .and(path(format!("/v1/workspaces/{WS}/asks/{ASK}/answer")))
            .and(body_json(json!({"answer":answer})))
            .respond_with(ResponseTemplate::new(200))
            .expect(1)
            .mount(&server)
            .await;
        change(&state, person, action(note)).await.unwrap();
    }
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(422).set_body_json(json!({
            "code":"invalid","errors":[{"field":"/answer/note","message":"private"}]
        })))
        .mount(&server)
        .await;
    assert!(matches!(change(&state, person, action("New note")).await,
        Err(Error::RequestBody {path,..}) if path == "/answer/note"));
}
