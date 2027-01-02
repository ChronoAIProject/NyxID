use super::*;

const CANDIDATE: &str = "agt_00000000000000000000000007";

fn appointment() -> Value {
    json!({"plan":{"workspace_id":WS,"coordinator":"chief","agents":[
        {"ref":"chief","kind":"workspace_agent","id":CANDIDATE,"job":"Coordinate the team"}
    ]}})
}

#[test]
fn only_the_coordinator_in_an_existing_workspace_can_be_a_workspace_agent() {
    let input = appointment();
    let check = |value: Value| {
        let mut plan: Plan = serde_json::from_value(value).unwrap();
        plan.default_hire();
        plan.validate(true)
    };
    assert!(crate::services::assistant_team_tools::validate("draft_workspace", &input).is_ok());
    let valid = &input["plan"];
    check(valid.clone()).unwrap();
    for (field, value) in [
        ("department_id", json!(DESIGN)),
        ("access", json!("owner")),
        ("tools", json!("off")),
        ("name", json!("Other")),
        ("instructions", json!("Check each heading.")),
        ("mode", json!("nyxmode")),
        ("model", json!("model")),
        ("services", json!([{"id":"service"}])),
        ("skill_ids", json!(["skill"])),
        ("machine_ids", json!(["machine"])),
        ("program", json!("codex")),
        ("repository_access", json!("read")),
        ("id", json!("personal-id")),
        ("id", Value::Null),
    ] {
        let mut bad = valid.clone();
        bad["agents"][0][field] = value;
        let Err(Error::Plan { path, reason, .. }) = check(bad) else {
            panic!("accepted {field}");
        };
        assert_eq!(path, format!("agents[0].{field}"));
        assert!(schema::diagnostic("draft_workspace", &path, reason)["fix"].is_string());
    }
    for (field, value) in [
        ("access", Value::Null),
        ("tools", Value::Null),
        ("services", json!([])),
        ("machine_ids", json!([])),
        ("skill_ids", json!([])),
    ] {
        let mut edit = json!({"version":1,"digest":"digest","plan":valid});
        edit["plan"]["agents"][0][field] = value;
        let raw = RawValue::from_string(edit.to_string()).unwrap();
        let Err(Error::Plan { path, reason, hint }) = Edit::parse(&raw) else {
            panic!("accepted {field}");
        };
        let problem = plan_failure("edit", &path, reason, hint);
        assert_eq!(problem["path"], "agents[0]");
        assert!(problem["fix"].is_string());
        assert_eq!(
            problem["expected"]["allowed_fields"],
            json!(["ref", "kind", "id", "job"])
        );
        assert_eq!(
            invalid_shape("draft_workspace", &json!({"plan":edit["plan"]})),
            problem
        );
    }
    let mut new = body()["plan"].take();
    new["agents"] = valid["agents"].clone();
    new["coordinator"] = json!("chief");
    for bad in [new, json!({"workspace_id":WS,"agents":valid["agents"]})] {
        let Err(Error::Plan { path, reason, hint }) = check(bad) else {
            panic!("accepted a workspace agent outside an existing coordinator role");
        };
        assert_eq!(path, "agents[0].kind");
        assert!(plan_failure("edit", &path, reason, hint)["fix"].is_string());
    }
}

#[tokio::test]
async fn specialist_and_department_reviews_keep_their_serialized_bytes() {
    use sha2::{Digest, Sha256};
    let (mut f, _) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    incumbent(&f, &records);
    let mut hashes = Vec::new();
    for input in [appoint(), json!({"plan":hire()["plan"]})] {
        let draft = Box::pin(propose(&f.state, &f.chat, "draft_workspace", &input))
            .await
            .unwrap();
        let head = store::current(&f.state.db, &f.owner, proposal_id(&draft))
            .await
            .unwrap();
        let (_, payload) = store::open(&f.state, &head, head.generation).await.unwrap();
        let bytes = payload
            .to_string()
            .replace(&f.owner, "owner")
            .replace(f.chat.turn_id.as_deref().unwrap(), "turn");
        hashes.push(hex::encode(Sha256::digest(bytes)));
    }
    // Serialized before workspace_agent, with only fixture IDs normalized.
    assert_eq!(
        hashes,
        [
            "0ef64ebb6da4d91ca556c7d42815b1e06fa5e249490fd3c9df7f1f6f7c029c52",
            "00d1983d0d0ce33ec437f9f6751da214c24b301089af469b89f9b179ef2a582e"
        ]
    );
}

fn candidate(f: &fixtures::Fixture, records: &Mutex<Receiver>) {
    incumbent(f, records);
    let mut r = records.lock().unwrap();
    r.member_role = Some("admin".into());
    r.agents[0]["key_ids"] = json!([]);
    let mut row = r.agents[0].clone();
    row["id"] = json!(CANDIDATE);
    row["runtime_id"] = json!(PRIVATE);
    row["external_id"] = json!("external");
    row["owner"]["id"] = json!("mem_00000000000000000000000003");
    row["name"] = json!("Planner");
    row["description"] = json!("Original description");
    r.agents.push(row);
}

async fn card(f: &fixtures::Fixture, person: Person, input: &Value) -> Value {
    let draft = Box::pin(propose(&f.state, &f.chat, "draft_workspace", input))
        .await
        .unwrap();
    let card = signed(f, person, proposal_id(&draft), Request::Read(None))
        .await
        .unwrap();
    assert_eq!(card["confirm_team"], true);
    card
}

#[tokio::test]
async fn appoints_the_reviewed_workspace_agent_once_even_after_a_lost_reply() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    guild::ensure_indexes(&f.state.db).await.unwrap();
    candidate(&f, &records);
    let input = appointment();
    let auth = app(&f).await;
    assert!(matches!(
        send(&f, &auth, "appoint", &input).await,
        Err(Error::Plan { .. })
    ));
    let card = card(&f, person, &input).await;
    assert_eq!(card["plan"]["agents"], input["plan"]["agents"]);
    let row = &card["agents"][0];
    assert_eq!(row["name"], "Planner");
    assert_eq!(row["appointment"]["replaces"], "NyxBot");
    assert_eq!(row["payer"], "agent_owner");
    assert!(row.get("sharing").is_none() && row.get("access").is_none());
    let id = proposal_id(&card);
    let head = store::current(&f.state.db, &f.owner, id).await.unwrap();
    let (_, payload) = store::open(&f.state, &head, head.generation).await.unwrap();
    let before = records.lock().unwrap().agents.clone();
    let pin = &payload["resolved"]["membership"]["workspace_agent"];
    for field in ["id", "owner", "runtime_id", "external_id", "name"] {
        assert_eq!(pin[field], before[1][field]);
    }
    assert!(row.get("external_id").is_none() && row.get("runtime_id").is_none());
    records.lock().unwrap().lose_appointment = true;
    signed(&f, person, id, click(&card, false)).await.unwrap();
    finish_hire(&f, id).await;
    assert_eq!(
        f.state
            .db
            .collection::<Document>(crate::models::guild_share::COLLECTION_NAME)
            .count_documents(doc! {"workspace_id":WS})
            .await
            .unwrap(),
        0
    );
    let r = records.lock().unwrap();
    assert_eq!(r.place["coordinator"], CANDIDATE);
    assert_eq!(r.agents, before);
    assert!(r.connections.is_empty());
    assert_eq!(r.writes.iter().filter(|p| p.ends_with(WS)).count(), 1);
    assert!(
        r.writes
            .iter()
            .all(|p| p.ends_with(WS) || p == "/v1/people/workspaces")
    );
}

#[tokio::test]
async fn review_refuses_an_unavailable_agent_or_the_incumbent_and_hides_unsafe_names() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    candidate(&f, &records);
    let input = appointment();
    for (field, value) in [
        ("id", json!("agt_00000000000000000000000004")),
        ("state", json!("archived")),
        ("enabled", json!(false)),
    ] {
        let original = std::mem::replace(&mut records.lock().unwrap().agents[1][field], value);
        assert!(
            Box::pin(propose(&f.state, &f.chat, "draft_workspace", &input))
                .await
                .is_err()
        );
        records.lock().unwrap().agents[1][field] = original;
    }
    let mut same = input.clone();
    same["plan"]["agents"][0]["id"] = records.lock().unwrap().place["coordinator"].clone();
    let Err(Error::Plan { path, reason, hint }) =
        Box::pin(propose(&f.state, &f.chat, "draft_workspace", &same)).await
    else {
        panic!("accepted the incumbent");
    };
    assert_eq!(
        (path.as_str(), reason),
        ("coordinator", "already_coordinator")
    );
    assert!(
        plan_failure("draft_workspace", &path, reason, hint)["fix"]
            .as_str()
            .unwrap()
            .contains("already coordinates this workspace")
    );
    records.lock().unwrap().agents[1]["owner"]["id"] = json!(MEMBER);
    for name in ["\u{200b}", "two\nlines"] {
        records.lock().unwrap().agents[1]["name"] = json!(name);
        let card = card(&f, person, &input).await;
        assert!(card["agents"][0]["name"].is_null());
        assert_eq!(card["agents"][0]["payer"], f.owner);
        records.lock().unwrap().agents[1]["name"] = json!("Renamed");
        assert!(
            signed(&f, person, proposal_id(&card), click(&card, false))
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn stale_workspace_agent_appointment_stops_before_the_write() {
    for change in [
        "coordinator",
        "archived",
        "owner",
        "runtime",
        "external",
        "name",
        "role",
        "start",
    ] {
        let (mut f, person) = fixture().await;
        let (_server, records) = serve(&mut f).await;
        candidate(&f, &records);
        let card = card(&f, person, &appointment()).await;
        let (head, plan, _, _) = Box::pin(advance_to(&f, person, &card, "coordinator")).await;
        {
            let mut r = records.lock().unwrap();
            match change {
                "coordinator" => r.place["coordinator"] = Value::Null,
                "archived" => r.agents[1]["state"] = json!("archived"),
                "owner" => r.agents[1]["owner"] = json!({"type":"workspace"}),
                "runtime" => r.agents[1]["runtime_id"] = r.agents[0]["runtime_id"].clone(),
                "external" => r.agents[1]["external_id"] = json!("replaced"),
                "name" => r.agents[1]["name"] = json!("Renamed"),
                "role" => r.member_role = Some("member".into()),
                "start" => r.start_decision = Some(json!({"allowed":false,"obstacles":[]})),
                _ => unreachable!(),
            }
        }
        Box::pin(drive(&f.state, &head)).await.unwrap();
        let run = store::current(&f.state.db, &f.owner, &head.id)
            .await
            .unwrap()
            .creation
            .unwrap();
        assert!(
            run.paused && result(&run, "coordinator", None).is_none(),
            "{change}"
        );
        assert!(removable(&plan, &run, None).is_empty());
        assert!(
            !records
                .lock()
                .unwrap()
                .writes
                .iter()
                .any(|p| p.ends_with(WS)),
            "{change}"
        );
    }
}

#[tokio::test]
async fn workspace_agent_needs_fleet_support_at_draft_and_dispatch() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    candidate(&f, &records);
    let db = &f.state.db;
    let input = appointment();
    let card = card(&f, person, &input).await;
    let (head, plan, payload, slot) = Box::pin(advance_to(&f, person, &card, "coordinator")).await;
    let replica = security_readiness_service::overlapping_test_replica(db).await;
    security_readiness_service::remove_test_replica_capability(
        db,
        &replica,
        plans::ANY_COORDINATOR_READY,
    )
    .await;
    assert!(matches!(
        Box::pin(propose(&f.state, &f.chat, "draft_workspace", &input)).await,
        Err(Error::Unavailable)
    ));
    let w = Work {
        state: &f.state,
        person,
        head: &head,
        payload: &payload,
        plan: &plan,
        run: head.creation.as_ref().unwrap(),
    };
    Box::pin(execute(&w, slot)).await.unwrap();
    let waiting = store::current(db, &f.owner, &head.id).await.unwrap();
    let blocked = &waiting.creation.as_ref().unwrap().steps[slot];
    assert!(blocked.attempted_at.is_none() && blocked.retry.is_some());
    assert!(
        !records
            .lock()
            .unwrap()
            .writes
            .iter()
            .any(|p| p.ends_with(WS))
    );
}

#[tokio::test]
async fn removal_after_a_paused_mixed_plan_leaves_the_workspace_agent_unchanged() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    guild::ensure_indexes(&f.state.db).await.unwrap();
    candidate(&f, &records);
    let mut input = mixed_appointment();
    input["plan"]["agents"][0] = appointment()["plan"]["agents"][0].take();
    input["plan"]["agents"][1]["tools"] = json!("read");
    let card = card(&f, person, &input).await;
    assert_eq!(card["agents"][1]["assigners"], json!([]));
    assert_eq!(card["agents"][1]["sharing"]["tools"], "read");
    let (head, _, _, _) = Box::pin(advance_to(&f, person, &card, "hire_ready")).await;
    let before = records.lock().unwrap().agents[1].clone();
    records.lock().unwrap().start_decision = Some(json!({"allowed":false,"obstacles":[]}));
    Box::pin(drive(&f.state, &head)).await.unwrap();
    let paused = signed(&f, person, &head.id, Request::Read(None))
        .await
        .unwrap();
    assert_eq!(paused["progress"]["status"], "paused");
    let stopped = signed(&f, person, &head.id, Request::Remove(decision(&paused)))
        .await
        .unwrap();
    assert_eq!(
        progress_step(&stopped, "agent", Some(1))["reason"],
        "removed"
    );
    let r = records.lock().unwrap();
    assert_eq!(r.agents[1], before);
    assert_eq!(r.place["coordinator"], CANDIDATE);
}

#[test]
fn signed_workspace_agent_edits_require_four_named_fields_and_a_text_kind() {
    let mut plan = mixed_appointment()["plan"].take();
    plan["agents"].as_array_mut().unwrap().reverse();
    let mut edit = json!({"version":1,"digest":"digest","plan":plan});
    let valid = appointment()["plan"]["agents"][0].take();
    let mut object_kind = valid.clone();
    object_kind["kind"] = json!({"workspace_agent":null});
    let mut extra = object_kind.clone();
    extra["access"] = Value::Null;
    extra["services"] = json!([]);
    for row in [
        json!([
            "chief",
            "workspace_agent",
            "Coordinate the team",
            null,
            null,
            null,
            null,
            CANDIDATE
        ]),
        object_kind,
        extra,
    ] {
        edit["plan"]["agents"][1] = row;
        let raw = RawValue::from_string(edit.to_string()).unwrap();
        assert!(matches!(
            Edit::parse(&raw),
            Err(Error::Plan { path, reason:"workspace_agent_fields", .. }) if path == "agents[1]"
        ));
    }
    edit["plan"]["agents"][1] = valid;
    edit["plan"]["agents"][0]["services"] = json!([]);
    let raw = RawValue::from_string(edit.to_string()).unwrap();
    Edit::parse(&raw).unwrap();
}

#[test]
fn existing_workspace_kind_hints_list_only_existing_workspace_choices() {
    for name in ["draft_workspace", "revise_workspace"] {
        let mut args = appointment();
        if name == "revise_workspace" {
            args["proposal_id"] = json!("draft");
            args["version"] = json!(1);
            args["digest"] = json!("digest");
        }
        for kind in ["connected", "nyxbot"] {
            args["plan"]["agents"][0]["kind"] = json!(kind);
            let error = invalid_shape(name, &args);
            assert_eq!(error["path"], "agents[0].kind");
            assert_eq!(
                error["expected"]["enum"],
                json!(["new_specialist", "specialist", "workspace_agent"])
            );
        }
    }
}

#[tokio::test]
async fn workspace_agent_lookup_distinguishes_incomplete_pages_from_absence() {
    let (mut f, _) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    candidate(&f, &records);
    let input = appointment();
    for cursors in [
        vec!["1", "2", "3", "4", "5", "6"],
        vec!["1", "2", "1"],
        vec![""],
    ] {
        records.lock().unwrap().agent_cursors = cursors.into();
        assert_eq!(
            Box::pin(propose(&f.state, &f.chat, "draft_workspace", &input)).await,
            Err(Error::Unavailable)
        );
    }
    records.lock().unwrap().agents.pop();
    assert_eq!(
        Box::pin(propose(&f.state, &f.chat, "draft_workspace", &input)).await,
        Err(Error::Missing)
    );
}

#[tokio::test]
async fn stale_workspace_agent_can_be_declined_but_not_confirmed() {
    for (field, value) in [("enabled", json!(false)), ("state", json!("archived"))] {
        let (mut f, person) = fixture().await;
        let (_server, records) = serve(&mut f).await;
        candidate(&f, &records);
        let original = card(&f, person, &appointment()).await;
        let id = proposal_id(&original);
        records.lock().unwrap().agents[1][field] = value;
        let stale = signed(&f, person, id, Request::Read(None)).await.unwrap();
        assert_eq!(stale["digest"], original["digest"]);
        assert_eq!(stale["changed_agents"], json!(["chief"]));
        assert_eq!(stale["needs_review"], true);
        assert_eq!(stale["confirm_team"], false);
        assert_eq!(
            signed(&f, person, id, click(&original, false)).await,
            Err(Error::Changed)
        );
        let stopped = signed(&f, person, id, decline_draft(&stale)).await.unwrap();
        assert_eq!(stopped["progress"]["status"], "stopped");
    }
}

#[tokio::test]
async fn workspace_agent_card_uses_the_reviewed_owner_and_safe_member_label() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    candidate(&f, &records);
    let other = records.lock().unwrap().agents[1]["owner"]["id"].clone();
    records.lock().unwrap().other_member =
        Some(json!({"id":other,"active":true,"display_name":"Design lead"}));
    let review = card(&f, person, &appointment()).await;
    assert_eq!(
        review["agents"][0]["owner"],
        json!({"type":"member","name":"Design lead"})
    );
    for name in ["\u{200b}\u{200b}\u{200b}", "two\nlines"] {
        records.lock().unwrap().other_member.as_mut().unwrap()["display_name"] = json!(name);
        let read = signed(&f, person, proposal_id(&review), Request::Read(None))
            .await
            .unwrap();
        assert_eq!(read["agents"][0]["owner"], json!({"type":"member"}));
        assert_eq!(read["digest"], review["digest"]);
        assert_eq!(read["confirm_team"], true);
    }
    for (owner, expected) in [
        (json!({"type":"workspace"}), "workspace"),
        (json!({"type":"member","id":MEMBER}), "you"),
    ] {
        records.lock().unwrap().agents[1]["owner"] = owner;
        let review = card(&f, person, &appointment()).await;
        assert_eq!(review["agents"][0]["owner"], json!({"type":expected}));
    }
}

#[tokio::test]
async fn hidden_incumbent_name_is_pinned_but_replaced_with_an_unnamed_label() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    candidate(&f, &records);
    let hidden = "\u{200b}\u{200b}\u{200b}";
    records.lock().unwrap().agents[0]["name"] = json!(hidden);
    let review = card(&f, person, &appointment()).await;
    assert_eq!(
        review["agents"][0]["appointment"],
        json!({"replaces":null,"replaces_unnamed":true})
    );
    assert!(!review.to_string().contains(hidden));
    let head = store::current(&f.state.db, &f.owner, proposal_id(&review))
        .await
        .unwrap();
    let (_, payload) = store::open(&f.state, &head, head.generation).await.unwrap();
    assert_eq!(
        payload["resolved"]["membership"]["coordinator_name"],
        hidden
    );
}

#[tokio::test]
async fn lost_workspace_appointment_after_rename_records_one_receipt_and_fills_the_template_role() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    guild::ensure_indexes(&f.state.db).await.unwrap();
    candidate(&f, &records);
    let review = card(&f, person, &appointment()).await;
    open_coordinator_role(&f, person, &review).await;
    let (head, plan, payload, slot) =
        Box::pin(advance_to(&f, person, &review, "coordinator")).await;
    let w = Work {
        state: &f.state,
        person,
        head: &head,
        payload: &payload,
        plan: &plan,
        run: head.creation.as_ref().unwrap(),
    };
    records.lock().unwrap().lose_appointment = true;
    Box::pin(execute(&w, slot)).await.unwrap();
    let waiting = store::current(&f.state.db, &f.owner, &head.id)
        .await
        .unwrap();
    assert!(
        waiting.creation.as_ref().unwrap().steps[slot]
            .retry
            .is_some()
    );
    assert_eq!(
        templates::vacancies(&f.state, &f.owner, WS).await.unwrap()[0]["ref"],
        "chief"
    );
    {
        let mut r = records.lock().unwrap();
        assert_eq!(r.place["coordinator"], CANDIDATE);
        r.agents[1]["name"] = json!("Renamed");
        r.start_decision = Some(json!({"allowed":false,"obstacles":[]}));
    }
    Box::pin(drive(&f.state, &waiting)).await.unwrap();
    let done = signed(&f, person, &head.id, Request::Read(None))
        .await
        .unwrap();
    assert_eq!(progress_step(&done, "coordinator", None)["status"], "done");
    assert_eq!(done["progress"]["status"], "complete");
    assert_eq!(
        templates::vacancies(&f.state, &f.owner, WS).await.unwrap(),
        json!([])
    );
    assert_eq!(
        records
            .lock()
            .unwrap()
            .writes
            .iter()
            .filter(|p| p.ends_with(WS))
            .count(),
        1
    );
}
