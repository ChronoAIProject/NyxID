use super::*;

const AGENT: &str = "agt_00000000000000000000000000";
const MEMBER: &str = "mem_00000000000000000000000000";
const TRIGGER: &str = "trg_00000000000000000000000000";

fn workspace() -> Value {
    json!({"operation":"updateWorkspace","workspace_id":WS,"revision":3,
        "body":{"coordinator":AGENT,"coordinator_reads_all":true,
            "limits":{"max_depth":2,"period_seconds":86400}}})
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
        json!({"status":"ready","version":"1.2.0"}),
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
        json!({"id":AGENT,"name":"Reporter","state":"active"}),
    )
    .await;
    stored_trigger(
        c,
        revision,
        json!({"title":"Check","goal":"Check status"}),
        false,
        None,
    )
    .await;
}

async fn stored_trigger(
    c: &Case,
    revision: u64,
    template: Value,
    enabled: bool,
    off: Option<&str>,
) {
    c.target(
        format!("/v1/workspaces/{WS}/members"),
        json!({"items":[{"id":MEMBER,"display_name":"Editor","active":true}]}),
    )
    .await;
    c.target(
        format!("/v1/workspaces/{WS}/triggers/{TRIGGER}"),
        json!({"id":TRIGGER,"revision":revision,"name":"Weekly","enabled":enabled,
            "originator":MEMBER,"switched_off":off.map(|reason| json!({"reason":reason,"at":"2026-01-01T00:00:00Z"})),
            "source":{"type":"schedule","cron":"0 8 * * 1","time_zone":"UTC"},
            "template":template}),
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
    assert_eq!(c.review(&id).await["requests"][0]["limit_refused"], true);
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
        (
            "POST",
            "/triggers",
            json!({"trigger":{"id":TRIGGER,"enabled":true}}),
        ),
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
    assert_eq!(
        c.review(&id).await["requests"][3]["delivered_enabled"],
        true
    );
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
    job["body"]["template"]["assignee"] = json!({"type":"member","id":MEMBER});
    job["body"]["template"]["department_id"] = json!(DEPT);
    c.target(
        format!("/v1/workspaces/{WS}"),
        json!({"id":WS,"name":"Office","revision":3,"coordinator":AGENT,"limits":{}}),
    )
    .await;
    c.target(
        format!("/v1/workspaces/{WS}/members"),
        json!({"items":[{"id":MEMBER,"display_name":"Editor","active":true}]}),
    )
    .await;
    c.target(
        format!("/v1/workspaces/{WS}/departments/{DEPT}"),
        json!({"id":DEPT,"name":"Editing","state":"active"}),
    )
    .await;
    c.target(
        format!("/v1/workspaces/{WS}/agents/{AGENT}"),
        json!({"id":AGENT,"name":"Reporter","state":"active"}),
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

#[tokio::test]
async fn coordinator_only_service_rejects_limits_before_approval() {
    let c = Case::new().await;
    c.target(
        "/readyz".into(),
        json!({"status":"ready","version":"1.1.0"}),
    )
    .await;
    targets(&c, 3, 4).await;
    Mock::given(method("PATCH"))
        .respond_with(|request: &wiremock::Request| {
            if request
                .body_json::<Value>()
                .unwrap()
                .get("limits")
                .is_some()
            {
                refusal(403, "person_required")
            } else {
                ResponseTemplate::new(200).set_body_json(json!({"id":WS}))
            }
        })
        .mount(&c.server)
        .await;
    c.reject(json!([schedule(), workspace()]), "requests[1].body.limits")
        .await;
    let mut only = workspace();
    only["body"].as_object_mut().unwrap().remove("limits");
    let id = c.start(json!([only])).await;
    c.approve_pending(&id).await;
    sweep(&c.state).await.unwrap();
    assert_eq!(c.result(&id).await["status"], "sent");
}

#[tokio::test]
async fn removing_coordinator_cannot_grant_read_access() {
    let c = ready().await;
    let mut remove = workspace();
    remove["body"] = json!({"coordinator":null,"coordinator_reads_all":true});
    c.reject(json!([remove]), "requests[0].body.coordinator_reads_all")
        .await;
}

#[tokio::test]
async fn workspace_schedules_need_a_possible_start_and_five_minutes_between_starts() {
    let c = ready().await;
    for cron in ["* * * * *", "2,58 23,0 * * 1", "0 0 30 2 *", "0 0 L * *"] {
        for mut item in [schedule(), change()] {
            item["body"]["source"]["cron"] = json!(cron);
            c.reject(json!([item]), "requests[0].body.source.cron")
                .await;
        }
    }
    let mut item = schedule();
    item["body"]["source"]["cron"] = json!("*/5 * * * *");
    c.start(json!([item])).await;
}

#[test]
fn workspace_calendar_matches_service_days_gaps_and_folds() {
    for (cron, zone, after, expected) in [
        (
            "30 2 * * *",
            "America/New_York",
            "2026-03-08T00:00:00Z",
            "2026-03-08T07:00:00Z",
        ),
        (
            "30 1 * * *",
            "America/New_York",
            "2026-11-01T00:00:00Z",
            "2026-11-01T05:30:00Z",
        ),
        (
            "30 1 * * *",
            "America/New_York",
            "2026-11-01T06:10:00Z",
            "2026-11-02T06:30:00Z",
        ),
        (
            "0 0 13 * FRI",
            "UTC",
            "2026-01-09T00:00:00Z",
            "2026-01-13T00:00:00Z",
        ),
        (
            "0 9 */2 * 1",
            "UTC",
            "2026-01-05T09:00:00Z",
            "2026-01-19T09:00:00Z",
        ),
        (
            "0 9 1 * */2",
            "UTC",
            "2026-01-01T09:00:00Z",
            "2026-02-01T09:00:00Z",
        ),
    ] {
        let source = json!({"type":"schedule","cron":cron,"time_zone":zone});
        assert_eq!(
            schedule::next_start(&source, after.parse().unwrap()),
            Some(expected.parse().unwrap()),
            "{cron}"
        );
    }
}

#[tokio::test]
async fn inactive_destinations_block_approval_by_name_but_can_be_replaced() {
    let c = ready().await;
    async fn archived_coordinator(c: &Case) {
        c.target(
            format!("/v1/workspaces/{WS}"),
            json!({"id":WS,"name":"Studio","revision":3,"coordinator":AGENT,"limits":{}}),
        )
        .await;
        c.target(
            format!("/v1/workspaces/{WS}/agents/{AGENT}"),
            json!({"id":AGENT,"name":"Reporter","state":"archived"}),
        )
        .await;
    }
    archived_coordinator(&c).await;
    c.target(
        format!("/v1/workspaces/{WS}/departments/{DEPT}"),
        json!({"id":DEPT,"name":"Desk","state":"archived"}),
    )
    .await;
    c.target(
        format!("/v1/workspaces/{WS}/members"),
        json!({"items":[{"id":MEMBER,"display_name":"Editor","active":false}]}),
    )
    .await;
    let mut job = schedule();
    job["body"]["template"]["department_id"] = json!(DEPT);
    let mut other = schedule();
    other["body"]["template"]["assignee"] = json!({"type":"member","id":MEMBER});
    let mut reviewed = schedule();
    reviewed["body"]["template"]
        .as_object_mut()
        .unwrap()
        .remove("assignee");
    reviewed["body"]["template"]["review"] =
        json!({"type":"reviewer","reviewer":{"type":"member","id":MEMBER}});
    let id = c.start(json!([workspace(), job, other, reviewed])).await;
    let view = c.review(&id).await;
    assert!(view.get("digest").is_none());
    let items = &view["requests"];
    assert_eq!(items[0]["current_coordinator_name"], "Reporter");
    assert_eq!(
        items[0]["inactive"],
        json!([{"name":"Reporter","reason":"archived"}])
    );
    assert_eq!(
        items[1]["inactive"],
        json!([{"name":"Reporter","reason":"archived"},{"name":"Desk","reason":"archived"}])
    );
    assert_eq!(
        items[2]["inactive"],
        json!([{"name":"Editor","reason":"left"}])
    );
    assert_eq!(items[3]["reviewer_name"], "Editor");
    assert_eq!(items[3]["inactive"], items[2]["inactive"]);
    c.server.reset().await;
    archived_coordinator(&c).await;
    stored_trigger(&c, 3, schedule()["body"]["template"].clone(), false, None).await;
    let mut replace = change();
    replace["body"]["template"] = json!({"title":"New","goal":"Check"});
    let mut remove = workspace();
    remove["body"] = json!({"coordinator":null});
    let raw = RawValue::from_string(json!({"requests":[remove,replace]}).to_string()).unwrap();
    let receipt = post(&c.state, &c.app, Some("remove"), Some(&raw))
        .await
        .unwrap();
    let review = c.review(receipt["id"].as_str().unwrap()).await;
    assert_eq!(
        review["requests"][0]["current_coordinator_name"],
        "Reporter"
    );
    assert_eq!(
        review["requests"][1]["current"]["assignee_name"],
        "Reporter"
    );
    assert!(review["digest"].is_string());
}

#[tokio::test]
async fn resuming_keeps_originator_and_waits_for_actual_enabled_state() {
    let c = ready().await;
    c.names().await;
    stored_trigger(
        &c,
        3,
        schedule()["body"]["template"].clone(),
        false,
        Some("admin"),
    )
    .await;
    c.target(
        format!("/v1/workspaces/{WS}/agents/{AGENT}"),
        json!({"id":AGENT,"name":"Reporter","state":"active"}),
    )
    .await;
    let id = c.start(json!([change()])).await;
    let view = c.review(&id).await;
    let item = &view["requests"][0];
    assert_eq!(item["current"]["originator_name"], "Editor");
    assert_eq!(item["current"]["switched_off"], "admin");
    assert!(item.get("next_start").is_none());
    let reply = json!({"id":TRIGGER,"enabled":false,
        "switched_off":{"reason":"owner"},"private":"hidden"});
    Mock::given(method("PATCH"))
        .respond_with(ResponseTemplate::new(200).set_body_json(reply))
        .mount(&c.server)
        .await;
    c.approve_pending(&id).await;
    sweep(&c.state).await.unwrap();
    let sent = c.review(&id).await;
    assert_eq!(sent["requests"][0]["delivered_enabled"], false);
    assert!(sent["requests"][0].get("next_start").is_none());
    assert!(!sent.to_string().contains("hidden"));
}

#[tokio::test]
async fn stored_schedule_fields_survive_review_and_change_the_digest() {
    let c = ready().await;
    let mut edit = change();
    edit["body"]["template"] = json!({"title":"New","goal":"Check"});
    let id = c.start(json!([edit])).await;
    let mut digest = Value::Null;
    for failure in ["end", "ask"] {
        c.server.reset().await;
        c.names().await;
        let template = json!({"title":"Check","goal":"Check status","priority":"high",
            "on_failure":failure,"blocker_failed":"cancel","future":{"mode":"keep"}});
        stored_trigger(&c, 3, template.clone(), false, None).await;
        let view = c.review(&id).await;
        assert!(view["digest"].is_string());
        assert_ne!(digest, view["digest"]);
        digest = view["digest"].clone();
        assert_eq!(view["requests"][0]["current"]["template"], template);
    }
}

#[tokio::test]
async fn stored_targets_only_block_switching_a_schedule_on() {
    for body in [
        json!({"enabled":false}),
        json!({"name":"Evening"}),
        json!({"source":schedule()["body"]["source"]}),
        json!({"enabled":true}),
    ] {
        let c = ready().await;
        c.names().await;
        c.target(
            format!("/v1/workspaces/{WS}/agents/{AGENT}"),
            json!({"id":AGENT,"name":"Reporter","state":"archived"}),
        )
        .await;
        let resume = body["enabled"] == true;
        stored_trigger(&c, 3, schedule()["body"]["template"].clone(), !resume, None).await;
        let mut edit = change();
        edit["body"] = body;
        let id = c.start(json!([edit])).await;
        let view = c.review(&id).await;
        assert_eq!(view["requests"][0]["current"]["assignee_name"], "Reporter");
        if resume {
            assert!(view.get("digest").is_none());
            assert_eq!(view["requests"][0]["inactive"][0]["name"], "Reporter");
        } else {
            assert!(view["digest"].is_string(), "{view}");
            Mock::given(method("PATCH"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":TRIGGER})))
                .mount(&c.server)
                .await;
            c.approve_pending(&id).await;
            sweep(&c.state).await.unwrap();
            assert_eq!(c.review(&id).await["requests"][0]["status"], "sent");
        }
    }
}

#[tokio::test]
async fn renaming_needs_the_originator_but_not_the_stored_agent() {
    for active in [true, false] {
        let c = ready().await;
        c.names().await;
        c.target(
            format!("/v1/workspaces/{WS}/members"),
            json!({"items":[{"id":MEMBER,"display_name":"Editor","active":active}]}),
        )
        .await;
        stored_trigger(&c, 3, schedule()["body"]["template"].clone(), false, None).await;
        let mut edit = change();
        edit["body"] = json!({"name":"Evening"});
        let id = c.start(json!([edit])).await;
        let view = c.review(&id).await;
        assert_eq!(view["digest"].is_string(), active);
        if !active {
            assert_eq!(view["requests"][0]["inactive"][0]["reason"], "left");
        }
    }
}

#[tokio::test]
async fn department_archive_blocks_scheduled_work_in_either_order() {
    for archive_first in [true, false] {
        let c = ready().await;
        c.names().await;
        c.target(
            format!("/v1/workspaces/{WS}/departments/{DEPT}"),
            json!({"id":DEPT,"name":"Desk","revision":3,"state":"active"}),
        )
        .await;
        let mut archive = update();
        archive["body"] = json!({"state":"archived"});
        let mut job = schedule();
        job["body"]["template"]["assignee"] = json!({"type":"department","id":DEPT});
        let mut scoped = schedule();
        scoped["body"]["template"]["department_id"] = json!(DEPT);
        c.target(
            format!("/v1/workspaces/{WS}/agents/{AGENT}"),
            json!({"id":AGENT,"name":"Reporter","state":"active"}),
        )
        .await;
        let list = if archive_first {
            json!([archive, job, scoped])
        } else {
            json!([job, scoped, archive])
        };
        let id = c.start(list).await;
        let view = c.review(&id).await;
        assert!(view.get("digest").is_none(), "{view}");
        for offset in 0..2 {
            assert_eq!(
                view["requests"][usize::from(archive_first) + offset]["inactive"],
                json!([{"name":"Desk","reason":"will_archive"}])
            );
        }
    }
}

#[tokio::test]
async fn archived_workspace_blocks_the_list_before_approval() {
    let c = ready().await;
    c.target(
        format!("/v1/workspaces/{WS}"),
        json!({"id":WS,"name":"Office","state":"archived","revision":3}),
    )
    .await;
    let mut remove = workspace();
    remove["body"] = json!({"coordinator":null});
    let id = c.start(json!([create(), remove])).await;
    let view = c.review(&id).await;
    assert!(view.get("digest").is_none());
    assert_eq!(
        view["requests"][1]["inactive"],
        json!([{"name":"Office","reason":"workspace_archived"}])
    );
    assert!(c.writes().await.is_empty());
}

#[tokio::test]
async fn unassigned_work_uses_the_coordinator_after_the_whole_list() {
    for install in [true, false] {
        let c = ready().await;
        c.target(
            format!("/v1/workspaces/{WS}"),
            json!({"id":WS,"name":"Office","revision":3,"limits":{},
                "coordinator":(!install).then_some(AGENT)}),
        )
        .await;
        c.target(
            format!("/v1/workspaces/{WS}/agents/{AGENT}"),
            json!({"id":AGENT,"name":"Reporter","state":"active"}),
        )
        .await;
        let mut update = workspace();
        if !install {
            update["body"] = json!({"coordinator":null});
        }
        let mut job = schedule();
        job["body"]["template"]
            .as_object_mut()
            .unwrap()
            .remove("assignee");
        let id = c.start(json!([job, update, job])).await;
        let view = c.review(&id).await;
        assert_eq!(view["requests"][0]["has_coordinator"], install);
        assert_eq!(view["requests"][2]["has_coordinator"], install);
    }
}

#[test]
fn approved_example_does_not_shorten_the_default_period() {
    let defaults = json!(guild_client::contract::common::WorkspaceLimits::DEFAULTS);
    assert!(
        workspace()["body"]["limits"]["period_seconds"]
            .as_u64()
            .unwrap()
            >= defaults["period_seconds"].as_u64().unwrap()
    );
}

async fn accept_runtime(c: &Case) {
    Mock::given(method("POST"))
        .and(path("/v1/runtimes"))
        .respond_with(ResponseTemplate::new(201).set_body_json(runtime_answer()))
        .mount(&c.server)
        .await;
}

async fn blocked(c: &Case, list: Value) -> Value {
    accept_runtime(c).await;
    let id = c.start(list).await;
    let view = c.review(&id).await;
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
    sweep(&c.state).await.unwrap();
    assert!(c.writes().await.is_empty());
    view["requests"].clone()
}

#[tokio::test]
async fn missing_template_requirements_block_the_list_before_approval() {
    for (stored, replacement, missing) in [
        (
            json!({"limits":{"max_depth":2}}),
            json!({}),
            json!(["limits.max_depth"]),
        ),
        (
            json!({"review":{"type":"leader"}}),
            json!({}),
            json!(["review"]),
        ),
        (
            json!({"limits":{"max_depth":2,"max_children":4},"review":{"type":"leader"}}),
            json!({"limits":{"max_depth":1},"review":{"type":"none"}}),
            json!(["limits.max_children", "review"]),
        ),
    ] {
        let c = ready().await;
        c.names().await;
        let mut template = stored;
        template["title"] = json!("Old");
        template["goal"] = json!("Check");
        stored_trigger(&c, 3, template, false, None).await;
        let mut edit = change();
        edit["body"]["template"] = replacement;
        edit["body"]["template"]["title"] = json!("New");
        edit["body"]["template"]["goal"] = json!("Check");
        Mock::given(method("PATCH"))
            .respond_with(refusal(403, "person_required"))
            .mount(&c.server)
            .await;
        let items = blocked(&c, json!([create(), edit])).await;
        assert_eq!(items[1]["missing_template_fields"], missing);
    }
}

#[tokio::test]
async fn lower_limits_and_no_required_review_allow_template_replacement() {
    let c = ready().await;
    c.names().await;
    let stored =
        json!({"title":"Old","goal":"Check","limits":{"max_depth":2},"review":{"type":"none"}});
    stored_trigger(&c, 3, stored, false, None).await;
    let mut edit = change();
    edit["body"]["template"] = json!({"title":"New","goal":"Check","limits":{"max_depth":1}});
    let id = c.start(json!([edit])).await;
    assert!(c.review(&id).await["digest"].is_string());
}

#[tokio::test]
async fn raised_schedule_limits_block_the_list_with_both_values() {
    let c = ready().await;
    c.names().await;
    let old = json!({"title":"Old","goal":"Check","limits":{
        "max_depth":0,"max_children":3,"max_spend_micros_per_root":4294967296_u64}});
    stored_trigger(&c, 3, old, false, None).await;
    let mut edit = change();
    edit["body"]["template"] = json!({"title":"Next","goal":"Check","limits":{
        "max_depth":2,"max_children":2,"max_spend_micros_per_root":4294967297_u64}});
    Mock::given(method("PATCH"))
        .respond_with(refusal(403, "person_required"))
        .mount(&c.server)
        .await;
    let items = blocked(&c, json!([create(), edit])).await;
    assert_eq!(
        items[1]["raised_template_limits"],
        json!([
            {"key":"max_depth","before":0,"after":2},
            {"key":"max_spend_micros_per_root","before":4294967296_u64,"after":4294967297_u64}
        ])
    );
    assert!(items[1].get("missing_template_fields").is_none());
}

#[tokio::test]
async fn changing_required_review_blocks_only_when_the_effective_policy_changes() {
    let leader = json!({"type":"leader","role":"Editor"});
    let named = json!({"type":"reviewer","reviewer":{"type":"member","id":MEMBER}});
    let other = json!({"type":"reviewer","reviewer":{"type":"agent","id":AGENT}});
    let another = "dep_00000000000000000000000001";
    for (old, new, dept, allowed) in [
        (
            leader.clone(),
            json!({"type":"leader","role":"Writer"}),
            DEPT,
            false,
        ),
        (leader.clone(), json!({"type":"leader"}), another, false),
        (leader.clone(), named.clone(), DEPT, false),
        (named.clone(), other, DEPT, false),
        (leader, json!({"type":"leader"}), DEPT, true),
        (named.clone(), named, DEPT, true),
        (json!({"type":"none"}), json!({"type":"leader"}), DEPT, true),
    ] {
        let c = ready().await;
        c.names().await;
        for id in [DEPT, another] {
            c.target(
                format!("/v1/workspaces/{WS}/departments/{id}"),
                json!({"id":id,"name":"Desk","state":"active"}),
            )
            .await;
        }
        c.target(
            format!("/v1/workspaces/{WS}/agents/{AGENT}"),
            json!({"id":AGENT,"name":"Reporter","state":"active"}),
        )
        .await;
        let stored = json!({"title":"Old","goal":"Check","limits":{"max_depth":2},
            "assignee":{"type":"department","id":DEPT},"review":old});
        stored_trigger(&c, 3, stored, false, None).await;
        let mut edit = change();
        edit["body"]["template"] = json!({"title":"New","goal":"Check","department_id":dept,
            "limits":{"max_depth":2,"max_children":4},"review":new});
        Mock::given(method("PATCH"))
            .respond_with(if allowed {
                ResponseTemplate::new(200).set_body_json(json!({"id":TRIGGER}))
            } else {
                refusal(403, "person_required")
            })
            .mount(&c.server)
            .await;
        if allowed {
            let id = c.start(json!([edit])).await;
            c.approve_pending(&id).await;
            sweep(&c.state).await.unwrap();
            assert_eq!(c.result(&id).await["status"], "sent");
            assert_eq!(
                c.writes().await[0].body_json::<Value>().unwrap(),
                edit["body"]
            );
        } else {
            let items = blocked(&c, json!([create(), edit])).await;
            assert_eq!(items[1]["template_review_changed"], true);
            assert!(items[1].get("missing_template_fields").is_none());
        }
    }
}

#[tokio::test]
async fn restoring_a_department_only_allows_later_schedules() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    for (restore_first, assigned) in [(false, true), (true, true), (false, false), (true, false)] {
        let c = ready().await;
        c.names().await;
        let route = format!("/v1/workspaces/{WS}/departments/{DEPT}");
        c.target(
            route.clone(),
            json!({"id":DEPT,"name":"Desk","revision":3,"state":"archived"}),
        )
        .await;
        let active = Arc::new(AtomicBool::new(false));
        let restored = active.clone();
        Mock::given(method("PATCH"))
            .and(path(route))
            .respond_with(move |request: &wiremock::Request| {
                if request.body_json::<Value>().unwrap()["state"] != "active" {
                    return refusal(409, "invalid_state");
                }
                restored.store(true, Ordering::SeqCst);
                ResponseTemplate::new(200).set_body_json(json!({"id":DEPT,"state":"active"}))
            })
            .mount(&c.server)
            .await;
        Mock::given(method("POST"))
            .and(path(format!("/v1/workspaces/{WS}/triggers")))
            .respond_with(move |_: &wiremock::Request| {
                if active.load(Ordering::SeqCst) {
                    ResponseTemplate::new(201).set_body_json(json!({"trigger":{"id":TRIGGER}}))
                } else {
                    refusal(400, "invalid_request")
                }
            })
            .mount(&c.server)
            .await;
        let mut restore = update();
        restore["body"] = json!({"state":"active"});
        let mut job = schedule();
        if assigned {
            job["body"]["template"]["assignee"] = json!({"type":"department","id":DEPT});
        } else {
            job["body"]["template"] = json!({"title":"Report","goal":"Check","department_id":DEPT});
        }
        job["body"]["template"]["review"] = json!({"type":"leader"});
        if restore_first {
            let id = c.start(json!([restore, job])).await;
            let view = c.review(&id).await;
            assert!(view["digest"].is_string());
            let field = if assigned {
                "assignee_name"
            } else {
                "department_name"
            };
            assert_eq!(view["requests"][1][field], "Desk");
            c.approve_pending(&id).await;
            sweep(&c.state).await.unwrap();
            let writes = c.writes().await;
            assert_eq!(writes.len(), 2);
            assert_eq!(writes[0].body_json::<Value>().unwrap(), restore["body"]);
            assert_eq!(writes[1].body_json::<Value>().unwrap(), job["body"]);
            assert_eq!(c.result(&id).await["status"], "sent");
        } else {
            let items = blocked(&c, json!([job, restore])).await;
            assert_eq!(
                items[0]["inactive"],
                json!([{"name":"Desk","reason":"archived"}])
            );
        }
    }
}

#[tokio::test]
async fn contradictory_schedule_reviews_fail_at_submission() {
    let c = ready().await;
    accept_runtime(&c).await;
    for mut entry in [schedule(), change()] {
        let (verb, route) = if entry["operation"] == "createTrigger" {
            ("POST", format!("/v1/workspaces/{WS}/triggers"))
        } else {
            ("PATCH", format!("/v1/workspaces/{WS}/triggers/{TRIGGER}"))
        };
        Mock::given(method(verb))
            .and(path(route))
            .respond_with(|request: &wiremock::Request| {
                let body = request.body_json::<Value>().unwrap();
                let template = &body["template"];
                if template["review"]["type"] == "leader"
                    && template["department_id"].is_null()
                    && template["assignee"]["type"] != "department"
                {
                    return refusal(400, "invalid_request");
                }
                if template["review"]["type"] == "reviewer"
                    && template["review"]["reviewer"] == template["assignee"]
                {
                    return refusal(409, "not_independent");
                }
                ResponseTemplate::new(201).set_body_json(json!({"trigger":{"id":TRIGGER}}))
            })
            .mount(&c.server)
            .await;
        for party in [
            json!({"type":"member","id":MEMBER}),
            json!({"type":"agent","id":AGENT}),
        ] {
            entry["body"]["template"] = json!({"title":"Report","goal":"Check","assignee":party,
                "review":{"type":"reviewer","reviewer":party}});
            let reply = c
                .reject(
                    json!([create(), entry]),
                    "requests[1].body.template.review.reviewer.id",
                )
                .await;
            assert!(reply.get("digest").is_none());
        }
        entry["body"]["template"]["review"] = json!({"type":"leader"});
        let reply = c
            .reject(
                json!([create(), entry]),
                "requests[1].body.template.review.type",
            )
            .await;
        assert!(reply.get("digest").is_none());
    }
    assert!(c.writes().await.is_empty());
    let mut job = schedule();
    job["body"]["template"]["department_id"] = json!(DEPT);
    job["body"]["template"]["review"] = json!({"type":"leader"});
    let mut another = schedule();
    another["body"]["template"]["review"] =
        json!({"type":"reviewer","reviewer":{"type":"member","id":MEMBER}});
    c.start(json!([job, another])).await;
}

#[tokio::test]
async fn the_same_key_can_register_only_one_agent_per_workspace() {
    let c = ready().await;
    accept_runtime(&c).await;
    let route = format!("/v1/workspaces/{WS}/agents");
    Mock::given(method("POST"))
        .and(path(route.clone()))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id":AGENT})))
        .up_to_n_times(1)
        .mount(&c.server)
        .await;
    Mock::given(method("POST"))
        .and(path(route))
        .and(wiremock::matchers::body_partial_json(
            json!({"key_id":c.app.api_key_id}),
        ))
        .respond_with(refusal(409, "already_exists"))
        .mount(&c.server)
        .await;
    let mut second = agent(&c);
    second["body"]["agent"]["name"] = json!("Editor");
    let reply = c
        .reject(
            json!([agent(&c), create(), second]),
            "requests[2].body.key_id",
        )
        .await;
    assert!(reply.get("digest").is_none());
    assert!(c.writes().await.is_empty());
    second["workspace_id"] = json!("wsp_00000000000000000000000001");
    let mut third = agent(&c);
    third["body"]["key_id"] = json!("another-key");
    c.start(json!([agent(&c), second, third])).await;
}

#[tokio::test]
async fn a_new_assignment_requires_an_agent_that_takes_work() {
    for (state, takes_work, kept) in [
        ("active", false, false),
        ("active", false, true),
        ("paused", true, false),
    ] {
        let c = ready().await;
        c.names().await;
        c.target(
            format!("/v1/workspaces/{WS}/agents/{AGENT}"),
            json!({"id":AGENT,"name":"Reporter","state":state,"takes_work":takes_work}),
        )
        .await;
        let mut job = schedule();
        if kept {
            stored_trigger(&c, 3, job["body"]["template"].clone(), true, None).await;
            job = change();
            job["body"]["template"] = schedule()["body"]["template"].clone();
            job["body"]["template"]["title"] = json!("Updated");
        }
        Mock::given(method(if kept { "PATCH" } else { "POST" }))
            .and(path(if kept {
                format!("/v1/workspaces/{WS}/triggers/{TRIGGER}")
            } else {
                format!("/v1/workspaces/{WS}/triggers")
            }))
            .respond_with(if kept {
                ResponseTemplate::new(200).set_body_json(json!({"id":TRIGGER}))
            } else if takes_work {
                ResponseTemplate::new(201).set_body_json(json!({"trigger":{"id":TRIGGER}}))
            } else {
                refusal(400, "invalid_request")
            })
            .mount(&c.server)
            .await;
        if takes_work || kept {
            let id = c.start(json!([job])).await;
            c.approve_pending(&id).await;
            sweep(&c.state).await.unwrap();
            assert_eq!(c.result(&id).await["status"], "sent");
        } else {
            let mut check = schedule();
            check["body"]["template"] = json!({"title":"Draft","goal":"Check",
                "review":{"type":"reviewer","reviewer":{"type":"agent","id":AGENT}}});
            let items = blocked(&c, json!([create(), job, check])).await;
            for i in [1, 2] {
                assert_eq!(
                    items[i]["inactive"],
                    json!([{"name":"Reporter","reason":"takes_no_work"}])
                );
            }
        }
    }
}

#[tokio::test]
async fn a_schedule_requiring_a_person_is_identified_after_delivery_stops() {
    let c = ready().await;
    let mut edit = change();
    edit["body"]["template"] = json!({"title":"Report","goal":"Check","limits":{"max_depth":4}});
    let id = c.start(json!([edit, schedule()])).await;
    // Delivery can resume with a list already approved by another replica.
    let mut row = stored(&c, &id).await;
    let mut data = open(&c.state, &row).await.unwrap();
    data.entries[0].review = json!({"current":{"enabled":true,"source":schedule()["body"]["source"],
        "template":{"title":"Report","goal":"Check","limits":{"max_depth":2}}}});
    data.start_until = Some(row.expires_at.timestamp_millis());
    row.state = super::super::State::Sending;
    row.due_at = Some(bson::DateTime::now());
    save(&c.state, &mut row, &data, None).await.unwrap();
    Mock::given(method("PATCH"))
        .and(path(format!("/v1/workspaces/{WS}/triggers/{TRIGGER}")))
        .and(wiremock::matchers::body_json(edit["body"].clone()))
        .respond_with(refusal(403, "person_required"))
        .mount(&c.server)
        .await;
    sweep(&c.state).await.unwrap();
    let view = c.review(&id).await;
    assert_eq!(view["reason_code"], "request_refused");
    assert_eq!(view["requests"][0]["schedule_refused"], true);
    assert!(view["requests"][0].get("limit_refused").is_none());
    assert_eq!(view["requests"][1]["status"], "not_sent");
    assert_eq!(
        c.result(&id).await["results"][0]["error"],
        "person_required"
    );
    assert_eq!(c.writes().await.len(), 1);
}
