use super::*;

const AGENT: &str = "agt_00000000000000000000000000";
const TRIGGER: &str = "trg_00000000000000000000000000";

fn workspace() -> Value {
    json!({"operation":"updateWorkspace","workspace_id":WS,"revision":3,
        "body":{"coordinator":AGENT,"coordinator_reads_all":true,
            "limits":{"max_depth":2,"period_seconds":3600}}})
}

fn schedule() -> Value {
    json!({"operation":"createTrigger","workspace_id":WS,"body":{
        "name":"Daily report","source":{"type":"schedule","cron":"0 9 * * *","time_zone":"Asia/Singapore"},
        "template":{"title":"Report","goal":"Summarize the day","assignee":{"type":"agent","id":AGENT}}
    }})
}

fn change() -> Value {
    json!({"operation":"updateTrigger","workspace_id":WS,"trigger_id":TRIGGER,"revision":3,
        "body":{"enabled":true,"source":schedule()["body"]["source"]}})
}

fn agent(c: &Case) -> Value {
    json!({"operation":"createAgent","workspace_id":WS,"body":{"key_id":c.app.api_key_id,
        "agent":{"name":"Reporter","owner":{"type":"person","id":c.person.user}}}})
}

fn department(name: &str) -> Value {
    json!({"operation":"createDepartment","workspace_id":WS,"body":{"name":name,"external_id":name,
        "routing":"open","leader":{"type":"agent","id":AGENT}}})
}

async fn ready() -> Case {
    let c = Case::new().await;
    c.target(
        "/readyz".into(),
        json!({"status":"ready","version":"1.1.0"}),
    )
    .await;
    c
}

#[tokio::test]
async fn original_five_keep_their_stored_entries_review_and_digest() {
    let c = Case::new().await;
    c.names().await;
    c.target(
        format!("/v1/workspaces/{WS}/departments/{DEPT}"),
        json!({"id":DEPT,"name":"Desk","revision":3}),
    )
    .await;
    let list = json!([create(), {"operation":"rotateRuntimeSecret","runtime_id":RT,"body":{}},
        connect(), department("Support"), update()]);
    let id = c.start(list.clone()).await;
    let data = open(&c.state, &stored(&c, &id).await).await.unwrap();
    let bytes = serde_json::to_vec(&data.entries).unwrap();
    assert_eq!(
        guild_client::contract::confirmation::body_digest(&bytes),
        "7cf35d5b82c1e3ea7a996aa055a8bc63ecc35f9e676661f49347cb90797bdac7"
    );
    let mut items = list;
    for item in items.as_array_mut().unwrap() {
        item["status"] = json!("not_sent");
        if item.get("workspace_id").is_some() {
            item["workspace_name"] = json!("Studio");
        }
    }
    items[1]["runtime_name"] = json!("Laptop");
    items[2]["runtime"] = json!({"source":"new","name":"Studio"});
    items[4]["current_revision"] = json!(3);
    items[4]["department_name"] = json!("Desk");
    let view = c.review(&id).await;
    let mut expected = json!({"id":id,"status":"waiting","requester":data.requester,
        "requests":items,"expires_at":view["expires_at"]});
    expected["digest"] = json!(canonical_digest(&expected));
    assert_eq!(view.to_string(), expected.to_string());
}

#[tokio::test]
async fn new_targets_store_submitted_bodies_without_contract_defaults() {
    let c = ready().await;
    let mut list = all(&c);
    list[3]["body"]["agent"]["access"] = json!("workspace");
    list[3]["body"]["agent"]["scopes"] = json!(["work_perform", "work_create"]);
    let id = c.start(list.clone()).await;
    let data = open(&c.state, &stored(&c, &id).await).await.unwrap();
    for (i, entry) in data.entries.iter().enumerate() {
        assert_eq!(entry.body, list[i]["body"].to_string());
    }
}

#[tokio::test]
async fn unknown_client_error_stops_the_list() {
    let c = Case::new().await;
    c.names().await;
    Mock::given(method("POST"))
        .respond_with(refusal(422, "future_code"))
        .mount(&c.server)
        .await;
    let id = c.start(json!([create(), connect()])).await;
    c.approve_pending(&id).await;
    sweep(&c.state).await.unwrap();
    let result = c.result(&id).await;
    assert_eq!(result["status"], "failed");
    assert_eq!(result["results"][0]["error"], "unknown");
    assert_eq!(result["results"][1]["status"], "not_sent");
}

fn all(c: &Case) -> Value {
    json!([workspace(), schedule(), change(), agent(c)])
}

async fn targets(c: &Case, revision: u64, depth: u32) {
    c.target(
        format!("/v1/workspaces/{WS}"),
        json!({"id":WS,"name":"Office","revision":revision,"limits":{"max_depth":depth}}),
    )
    .await;
    c.target(
        format!("/v1/workspaces/{WS}/agents/{AGENT}"),
        json!({"id":AGENT,"name":"Reporter"}),
    )
    .await;
    c.target(
        format!("/v1/workspaces/{WS}/triggers/{TRIGGER}"),
        json!({"id":TRIGGER,"revision":revision,"name":"Weekly","enabled":false,
            "source":{"type":"schedule","cron":"0 8 * * 1","time_zone":"UTC"},
            "template":{"title":"Check","goal":"Check status"}}),
    )
    .await;
}

#[tokio::test]
async fn only_lists_with_new_targets_require_both_rollout_gates() {
    for version in ["1.0.9", "1.1.0-rc.1", "1.1.0"] {
        let c = Case::new().await;
        c.target(
            "/readyz".into(),
            json!({"status":"ready","version":version}),
        )
        .await;
        if version == "1.1.0" {
            let db = &c.state.db;
            let replica = security_readiness_service::overlapping_test_replica(db).await;
            security_readiness_service::remove_test_replica_capability(
                db,
                &replica,
                EXPANDED_READY,
            )
            .await;
        }
        for entry in all(&c).as_array().unwrap() {
            c.reject(json!([create(), entry]), "requests[1].operation")
                .await;
        }
        c.start(json!([create()])).await;
    }
}

#[tokio::test]
async fn workspace_and_trigger_updates_are_unique_and_revisioned() {
    let c = ready().await;
    for (mut entry, field) in [(workspace(), "workspace_id"), (change(), "trigger_id")] {
        let first = entry.clone();
        entry["revision"] = json!(4);
        c.reject(json!([first, entry]), &format!("requests[1].{field}"))
            .await;
        for revision in [0, guild_client::contract::common::HIGHEST + 1] {
            entry["revision"] = json!(revision);
            c.reject(json!([entry]), "requests[0].revision").await;
        }
    }
    let mut remove = workspace();
    remove["body"] = json!({"coordinator":null});
    c.start(json!([remove])).await;
}

#[tokio::test]
async fn new_bodies_reject_foreign_fields_values_and_owners_at_safe_paths() {
    let c = ready().await;
    for (mut entry, pointer, value, field) in [
        (
            workspace(),
            "/coordinator_reads_all",
            json!(false),
            "coordinator_reads_all",
        ),
        (workspace(), "/limits", json!(null), "limits"),
        (workspace(), "/limits", json!({}), "limits"),
        (
            workspace(),
            "/limits",
            json!({"max_depth":null}),
            "limits.max_depth",
        ),
        (
            workspace(),
            "/limits",
            json!({"period_seconds":59}),
            "limits.period_seconds",
        ),
        (workspace(), "/limits", json!({"private-key":1}), "limits"),
        (
            schedule(),
            "/source",
            json!({"type":"webhook"}),
            "source.type",
        ),
        (
            change(),
            "/source",
            json!({"type":"webhook"}),
            "source.type",
        ),
        (
            schedule(),
            "/source/time_zone",
            json!("No/Such"),
            "source.time_zone",
        ),
        (schedule(), "/source/cron", json!("0 * * *"), "source.cron"),
        (
            schedule(),
            "/source/missed",
            json!("unknown"),
            "source.missed",
        ),
        (
            schedule(),
            "/template/title",
            json!("Two\nLines"),
            "template.title",
        ),
        (
            schedule(),
            "/template/assignee",
            json!({"type":"agent","id":AGENT,"private-key":true}),
            "template.assignee",
        ),
        (
            agent(&c),
            "/agent/owner",
            json!({"type":"workspace"}),
            "agent.owner",
        ),
        (
            agent(&c),
            "/agent/owner/id",
            json!(Uuid::new_v4()),
            "agent.owner",
        ),
        (agent(&c), "/agent/name", json!("Two\nLines"), "agent.name"),
        (agent(&c), "/key_id", json!("Two\nLines"), "key_id"),
    ] {
        let (parent, key) = pointer.rsplit_once('/').unwrap();
        entry["body"].pointer_mut(parent).unwrap()[key] = value;
        let response = c
            .reject(json!([entry]), &format!("requests[0].body.{field}"))
            .await;
        assert!(response["problems"][0]["expected"].is_object());
        assert!(!response.to_string().contains("private-key"));
    }
    let mut invalid = schedule();
    invalid["body"]["template"]["expected_values"] = json!([{"name":"item","type":"future"}]);
    c.reject(
        json!([invalid]),
        "requests[0].body.template.expected_values",
    )
    .await;
    let mut other = workspace();
    other["body"] = json!({"state":"active"});
    let response = c.reject(json!([other]), "requests[0].body").await;
    assert_eq!(
        response["problems"][0]["expected"]["allowed_fields"],
        json!(["coordinator", "coordinator_reads_all", "limits"])
    );
    let mut empty = change();
    empty["body"] = json!({});
    c.reject(json!([empty]), "requests[0].body").await;
    other["body"] = json!({"coordinator_reads_all":true});
    c.reject(json!([other]), "requests[0].body.coordinator_reads_all")
        .await;
}

#[tokio::test]
async fn review_binds_names_and_current_values_but_not_next_start() {
    let c = ready().await;
    targets(&c, 3, 4).await;
    let id = c.start(all(&c)).await;
    let before = Utc::now();
    let mut review = c.review(&id).await;
    let entries = &mut review["requests"];
    assert_eq!(entries[0]["coordinator_name"], "Reporter");
    assert_eq!(
        entries[0]["current_limits"],
        json!({"max_depth":4,"period_seconds":86400})
    );
    assert_eq!(entries[0]["default_limits"], json!(["period_seconds"]));
    assert_eq!(entries[1]["assignee_name"], "Reporter");
    assert_eq!(entries[2]["trigger_name"], "Weekly");
    assert_eq!(entries[2]["current"]["enabled"], false);
    assert_eq!(entries[2]["current"]["source"]["cron"], "0 8 * * 1");
    assert_eq!(entries[3]["key_name"], "ci-bot");
    for i in [1, 2] {
        let next = entries[i]
            .as_object_mut()
            .unwrap()
            .remove("next_start")
            .unwrap();
        let at: chrono::DateTime<Utc> = serde_json::from_value(next).unwrap();
        assert!(at > before && at <= Utc::now() + Duration::days(1));
        assert_eq!(at.format("%H:%M").to_string(), "01:00");
    }
    let digest = review.as_object_mut().unwrap().remove("digest").unwrap();
    assert_eq!(digest, canonical_digest(&review));
    let calls = c.server.received_requests().await.unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|r| r.url.path() == format!("/v1/workspaces/{WS}"))
            .count(),
        1
    );
    c.server.reset().await;
    targets(&c, 3, 3).await;
    assert!(matches!(
        page(
            &c.state,
            c.person,
            &id,
            Some(Decision::Approve {
                digest: digest.as_str().unwrap().into()
            })
        )
        .await,
        Err(Error::Changed)
    ));
    assert!(c.writes().await.is_empty());
}

#[tokio::test]
async fn another_owner_cannot_read_the_list_and_declining_never_sends() {
    let c = ready().await;
    let id = c.start(all(&c)).await;
    let (_, other) = super::super::super::tests::template_recipient(&c.state).await;
    assert!(matches!(
        page(&c.state, other, &id, None).await,
        Err(Error::Missing)
    ));
    let view = c.review(&id).await;
    for item in view["requests"].as_array().unwrap() {
        assert!(
            item["unreadable"]
                .as_array()
                .unwrap()
                .contains(&json!("workspace"))
        );
    }
    assert!(view.get("digest").is_none());
    let declined = page(&c.state, c.person, &id, Some(Decision::Decline))
        .await
        .unwrap();
    assert_eq!(declined["status"], "declined");
    sweep(&c.state).await.unwrap();
    assert!(c.writes().await.is_empty());
}

#[tokio::test]
async fn missing_agent_foreign_key_and_non_schedule_block_approval() {
    let c = ready().await;
    let mut list = all(&c);
    list[3]["body"]["key_id"] = json!(Uuid::new_v4());
    let id = c.start(list).await;
    c.target(
        format!("/v1/workspaces/{WS}"),
        json!({"id":WS,"name":"Studio","revision":3,"limits":{}}),
    )
    .await;
    c.target(
        format!("/v1/workspaces/{WS}/triggers/{TRIGGER}"),
        json!({"id":TRIGGER,"name":"Hook","revision":3,"enabled":true,
        "source":{"type":"webhook"},"template":{"title":"Check","goal":"Check status"}}),
    )
    .await;
    let view = c.review(&id).await;
    for (i, kind) in ["agent", "agent", "trigger", "key"].iter().enumerate() {
        assert_eq!(view["requests"][i]["unreadable"], json!([kind]));
    }
    assert!(view.get("digest").is_none());
    assert!(matches!(
        page(
            &c.state,
            c.person,
            &id,
            Some(Decision::Approve { digest: "".into() })
        )
        .await,
        Err(Error::Changed)
    ));
    assert!(c.writes().await.is_empty());
}

#[tokio::test]
async fn both_updates_stop_on_revision_change_at_review_or_delivery() {
    for entry in [workspace(), change()] {
        for revision in [3, 4] {
            let c = ready().await;
            targets(&c, revision, 4).await;
            let id = c.start(json!([entry])).await;
            if revision == 3 {
                Mock::given(method("PATCH"))
                    .respond_with(refusal(412, "revision_mismatch"))
                    .mount(&c.server)
                    .await;
                c.approve_pending(&id).await;
                sweep(&c.state).await.unwrap();
            }
            let view = c.review(&id).await;
            assert_eq!(view["status"], "failed");
            assert_eq!(view["reason_code"], "revision_changed");
            assert_eq!(c.writes().await.len(), usize::from(revision == 3));
        }
    }
}

#[tokio::test]
async fn raised_limit_refuses_the_whole_update_and_stops_the_suffix() {
    let c = ready().await;
    targets(&c, 3, 1).await;
    Mock::given(method("PATCH"))
        .respond_with(refusal(403, "person_required"))
        .mount(&c.server)
        .await;
    let id = c.start(json!([workspace(), schedule()])).await;
    c.approve_pending(&id).await;
    sweep(&c.state).await.unwrap();
    let result = c.result(&id).await;
    assert_eq!(result["status"], "failed");
    assert_eq!(result["reason_code"], "request_refused");
    assert_eq!(result["results"][0]["error"], "person_required");
    assert_eq!(result["results"][1]["status"], "not_sent");
    assert_eq!(c.writes().await.len(), 1);
}

#[tokio::test]
async fn each_new_call_retries_identical_bytes_and_only_updates_send_revisions() {
    for (i, (verb, suffix, reply)) in [
        ("PATCH", String::new(), json!({"id":WS})),
        (
            "POST",
            "/triggers".into(),
            json!({"trigger":{"id":TRIGGER}}),
        ),
        (
            "PATCH",
            format!("/triggers/{TRIGGER}"),
            json!({"id":TRIGGER}),
        ),
        ("POST", "/agents".into(), json!({"id":AGENT})),
    ]
    .into_iter()
    .enumerate()
    {
        let c = ready().await;
        targets(&c, 3, 4).await;
        let entry = all(&c)[i].clone();
        let list = json!([entry]);
        let id = c.start(list.clone()).await;
        assert_eq!(c.submit(list).await.unwrap()["id"], id);
        assert!(matches!(
            c.submit(json!([create()])).await,
            Err(Error::Conflict)
        ));
        let code = if verb == "PATCH" { 200 } else { 201 };
        for response in [
            ResponseTemplate::new(code)
                .set_body_json(reply.clone())
                .set_delay(std::time::Duration::from_secs(11)),
            refusal(429, "rate_limited").insert_header("Retry-After", "60"),
            refusal(409, "idempotency_in_flight").insert_header("Retry-After", "60"),
            refusal(401, "future_code").insert_header("Retry-After", "60"),
            refusal(503, "future_code").insert_header("Retry-After", "60"),
            ResponseTemplate::new(code).set_body_json(reply.clone()),
        ] {
            Mock::given(method(verb))
                .respond_with(response)
                .up_to_n_times(1)
                .mount(&c.server)
                .await;
        }
        c.approve_pending(&id).await;
        for seconds in [15, 60, 60, 15, 60] {
            let before = bson::DateTime::now().timestamp_millis();
            c.wake(&id).await;
            let after = bson::DateTime::now().timestamp_millis();
            let scheduled = stored(&c, &id).await.due_at.unwrap().timestamp_millis();
            assert!((before..=after).contains(&(scheduled - seconds * 1000)));
            assert_eq!(c.result(&id).await["results"][0]["status"], "in_progress");
        }
        let sent = c.writes().await;
        let token = sent[0].headers["authorization"]
            .to_str()
            .unwrap()
            .strip_prefix("Bearer ")
            .unwrap();
        let (receiver, _) = client(&c.state, "receiver").await.unwrap();
        let claims = json!(
            ws::introspect(&c.state, &receiver, token)
                .await
                .unwrap()
                .unwrap()
        );
        let detail = &claims["authorization_details"][0];
        let path = format!("/v1/workspaces/{WS}{suffix}");
        assert_eq!(detail["path"], path);
        assert_eq!(detail["operation"], entry["operation"]);
        assert_eq!(detail["confirmation_id"], format!("{id}-1"));
        assert_eq!(detail.get("revision"), entry.get("revision"));
        assert_eq!(
            detail["body_sha256"],
            guild_client::contract::confirmation::body_digest(&sent[0].body)
        );
        c.wake(&id).await;
        let result = c.result(&id).await;
        assert_eq!(result["status"], "sent");
        assert_eq!(result["results"][0]["answer"], reply);
        let calls = c.writes().await;
        assert_eq!(calls.len(), 6);
        for call in calls {
            assert_eq!(call.url.path(), path);
            assert_eq!(call.headers["idempotency-key"], format!("{id}-1"));
            assert_eq!(call.body, entry["body"].to_string().into_bytes());
            assert_eq!(
                call.headers.get("if-match").map(|h| h.to_str().unwrap()),
                (verb == "PATCH").then_some("\"3\"")
            );
        }
    }
}

#[tokio::test]
async fn one_approval_delivers_the_documented_example_in_order() {
    let c = Case::new().await;
    c.target(
        "/readyz".into(),
        json!({"status":"ready","version":"1.2.0"}),
    )
    .await;
    targets(&c, 3, 4).await;
    let example = include_str!("../../../../../../../docs/API.md")
        .split_once("#### Example setup list")
        .unwrap()
        .1
        .split_once("```json")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0;
    let payload: Value = serde_json::from_str(example).unwrap();
    let list = &payload["requests"];
    let id = c.start(list.clone()).await;
    let review = c.review(&id).await;
    assert_eq!(review["requests"][0]["coordinator_name"], "Reporter");
    assert_eq!(review["requests"][3]["assignee_name"], "Reporter");
    for (method_name, suffix, reply) in [
        ("PATCH", "", json!({"id":WS})),
        ("POST", "/departments", json!({"id":DEPT})),
        ("POST", "/triggers", json!({"trigger":{"id":TRIGGER}})),
    ] {
        Mock::given(method(method_name))
            .and(path(format!("/v1/workspaces/{WS}{suffix}")))
            .respond_with(
                ResponseTemplate::new(if method_name == "PATCH" { 200 } else { 201 })
                    .set_body_json(reply),
            )
            .mount(&c.server)
            .await;
    }
    c.approve_pending(&id).await;
    sweep(&c.state).await.unwrap();
    assert_eq!(c.result(&id).await["status"], "sent");
    let calls = c.writes().await;
    assert_eq!(calls.len(), 4);
    for (i, call) in calls.iter().enumerate() {
        assert_eq!(call.body_json::<Value>().unwrap(), list[i]["body"]);
        assert_eq!(call.headers["idempotency-key"], format!("{id}-{}", i + 1));
    }
}

#[tokio::test]
async fn changed_workspace_name_invalidates_each_new_operation() {
    for i in 0..4 {
        let c = ready().await;
        targets(&c, 3, 4).await;
        let id = c.start(json!([all(&c)[i]])).await;
        let digest = c.review(&id).await["digest"].as_str().unwrap().to_owned();
        c.server.reset().await;
        c.target(
            format!("/v1/workspaces/{WS}"),
            json!({"id":WS,"name":"Renamed","revision":3,"limits":{"max_depth":4}}),
        )
        .await;
        targets(&c, 3, 4).await;
        assert!(c.review(&id).await["digest"].is_string());
        assert!(matches!(
            page(&c.state, c.person, &id, Some(Decision::Approve { digest })).await,
            Err(Error::Changed)
        ));
        assert!(c.writes().await.is_empty());
    }
}

#[tokio::test]
async fn limits_alone_and_schedules_with_a_member_and_department_resolve() {
    let c = ready().await;
    let mut limits = workspace();
    limits["body"] = json!({"limits":{"max_runs_per_period":120}});
    let mut job = schedule();
    let member = "mem_00000000000000000000000000";
    job["body"]["template"]["assignee"] = json!({"type":"member","id":member});
    job["body"]["template"]["department_id"] = json!(DEPT);
    c.target(
        format!("/v1/workspaces/{WS}"),
        json!({"id":WS,"name":"Office","revision":3,"coordinator":AGENT,"limits":{}}),
    )
    .await;
    c.target(
        format!("/v1/workspaces/{WS}/members"),
        json!({"items":[{"id":member,"display_name":"Editor"}]}),
    )
    .await;
    c.target(
        format!("/v1/workspaces/{WS}/departments/{DEPT}"),
        json!({"id":DEPT,"name":"Editing"}),
    )
    .await;
    c.target(
        format!("/v1/workspaces/{WS}/agents/{AGENT}"),
        json!({"id":AGENT,"name":"Reporter"}),
    )
    .await;
    let id = c.start(json!([limits, job])).await;
    let view = c.review(&id).await;
    assert!(view["digest"].is_string());
    assert_eq!(view["requests"][0]["current_coordinator_name"], "Reporter");
    assert_eq!(
        view["requests"][0]["current_limits"]["max_runs_per_period"],
        500
    );
    assert_eq!(view["requests"][1]["department_name"], "Editing");
    assert_eq!(view["requests"][1]["assignee_name"], "Editor");
}
