use super::*;

fn appoint() -> Value {
    json!({"plan":{"workspace_id":WS,"coordinator":"chief","agents":[
        {"ref":"chief","kind":"new_specialist","name":"Clara","job":"Coordinate the team"}
    ]}})
}

fn incumbent(f: &fixtures::Fixture, records: &Mutex<Receiver>) {
    studio(f, records);
    let mut r = records.lock().unwrap();
    let old = "agt_00000000000000000000000008";
    r.place["coordinator"] = json!(old);
    r.agents.push(
        json!({"id":old,"name":"NyxBot","runtime_id":f.state.guild.as_ref().unwrap().runtime_id,
        "runtime_name":"local","external_id":f.chat.agent_id,"owner":{"type":"member","id":MEMBER},
        "revision":1,"state":"active","enabled":true,"description":"","connected":true,
        "access":"owner","department_count":0,"department_ids":[],"capabilities":[],"skills":[],
        "active_runs":0,"max_concurrent_runs":2,"created_at":NOW,"updated_at":NOW}),
    );
}

async fn review(f: &fixtures::Fixture, person: Person, input: &Value) -> Value {
    let (reference, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__draft_workspace",
        input,
    ))
    .await;
    assert!(
        !error,
        "draft failed {} {} {}",
        reference["error"], reference["path"], reference["reason"]
    );
    let card = signed(f, person, proposal_id(&reference), Request::Read(None))
        .await
        .unwrap();
    assert_eq!(card["confirm_team"], true);
    assert_eq!(card["agents"][0]["sharing"]["tools"], "read_and_create");
    assert!(card["agents"][0].get("department").is_none());
    card
}

// Keep control of the lease so tests can change the fleet or workspace
// between two steps without racing the background worker.
pub(super) async fn advance_to(
    f: &fixtures::Fixture,
    person: Person,
    card: &Value,
    before: &str,
) -> (Proposal, Plan, Value, usize) {
    let db = &f.state.db;
    let id = proposal_id(card);
    let head = store::current(db, &f.owner, id).await.unwrap();
    let (_, payload) = store::open(&f.state, &head, head.generation).await.unwrap();
    let plan: Plan = serde_json::from_value(payload["plan"].clone()).unwrap();
    let run = prepare(&head, &plan, person, false);
    let count = run.steps.len();
    store::save(
        &f.state,
        Actor::Human(person),
        &head,
        Write::CreateTeam(run, plan.agents.len()),
    )
    .await
    .unwrap();
    for slot in 0..count {
        let head = claim(db, Some(id)).await.unwrap().unwrap();
        let run = head.creation.as_ref().unwrap();
        let s = &run.steps[slot];
        assert!(runnable(&plan, run, s));
        if s.kind == before {
            return (head, plan, payload, slot);
        }
        if s.kind == "share" {
            while guild::publish_one(&f.state).await.unwrap() {}
        }
        let w = Work {
            state: &f.state,
            person,
            head: &head,
            payload: &payload,
            plan: &plan,
            run,
        };
        Box::pin(execute(&w, slot)).await.unwrap();
        let after = store::current(db, &f.owner, id)
            .await
            .unwrap()
            .creation
            .unwrap();
        assert!(
            after.steps[slot].result.is_some(),
            "{} failed {:?}",
            s.kind,
            after.steps[slot].reason
        );
        expire(db, id).await;
    }
    panic!("missing step {before}");
}

fn progress_step<'a>(card: &'a Value, kind: &str, index: Option<i32>) -> &'a Value {
    card["progress"]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["kind"] == kind && s["index"] == json!(index))
        .unwrap()
}

#[tokio::test]
async fn appointment_survives_a_rename_and_unrelated_changes_before_the_last_check() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    guild::ensure_indexes(&f.state.db).await.unwrap();
    incumbent(&f, &records);
    let card = review(&f, person, &appoint()).await;
    let (head, _, _, _) = Box::pin(advance_to(&f, person, &card, "hire_ready")).await;
    {
        let mut r = records.lock().unwrap();
        r.place["name"] = json!("Studio II");
        r.place["revision"] = json!(27);
        r.missing_incumbent = true;
        r.start_decision = Some(json!({"allowed":false,"obstacles":[]}));
    }
    Box::pin(drive(&f.state, &head)).await.unwrap();
    let run = store::current(&f.state.db, &f.owner, &head.id)
        .await
        .unwrap()
        .creation
        .unwrap();
    assert!(run.complete && !run.stopped);
    assert_eq!(result(&run, "hire_ready", None), Some(WS));
    let r = records.lock().unwrap();
    assert_eq!(r.place["coordinator"], json!(remote(&run, 0)));
    assert_eq!(r.writes.iter().filter(|s| s.ends_with(WS)).count(), 1);
}

// Seed the same sealed vacancy a workspace created from a template leaves.
async fn open_coordinator_role(f: &fixtures::Fixture, person: Person, card: &Value) {
    use crate::models::workspace_template;
    use crate::services::assistant_workspaces::setup::tests::flag;
    flag(f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, true).await;
    let head = store::current(&f.state.db, &f.owner, proposal_id(card))
        .await
        .unwrap();
    let mut template: Plan = serde_json::from_value(json!({
        "name":"Studio","key_prefix":"ST","coordinator":"chief",
        "agents":[{"ref":"chief","kind":"connected","job":"Coordinate the team"}]
    }))
    .unwrap();
    template.agents[0].open = true;
    let mut run = prepare(&head, &template, person, false);
    for step in &mut run.steps {
        step.result = Some(WS.into());
    }
    let payload = json!({"template":{"plan":{"agents":[{"kind":"specialist","ref":"chief","title":"Coordinator","needs":[]}]}}});
    let Some(templates::VacancyChange::Created(row)) =
        templates::snapshot(&f.state, &f.owner, &template, &run, &payload)
            .await
            .unwrap()
    else {
        panic!("missing template vacancy");
    };
    f.state
        .db
        .collection::<workspace_template::Template>(workspace_template::COLLECTION_NAME)
        .insert_one(row)
        .await
        .unwrap();
}

#[tokio::test]
async fn failed_last_check_keeps_the_appointment_receipt_and_stop_preserves_the_share() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    let db = &f.state.db;
    guild::ensure_indexes(db).await.unwrap();
    studio(&f, &records);
    let card = review(&f, person, &appoint()).await;
    open_coordinator_role(&f, person, &card).await;
    assert_eq!(
        templates::vacancies(&f.state, &f.owner, WS).await.unwrap()[0]["ref"],
        "chief"
    );
    let (head, _, _, _) = Box::pin(advance_to(&f, person, &card, "hire_ready")).await;
    assert_eq!(
        templates::vacancies(&f.state, &f.owner, WS).await.unwrap(),
        json!([])
    );
    let run = head.creation.as_ref().unwrap();
    let local = result(run, "agent", Some(0)).unwrap();
    assert_eq!(result(run, "coordinator", None), remote(run, 0));
    records.lock().unwrap().deny_workspace_read = true;
    Box::pin(drive(&f.state, &head)).await.unwrap();
    let id = &head.id;
    let unavailable = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(unavailable["progress"]["coordinator_unavailable"], true);
    assert!(unavailable["progress"].get("removal_review").is_none());
    assert!(
        signed(&f, person, id, Request::Remove(decision(&card)))
            .await
            .is_err()
    );
    records.lock().unwrap().deny_workspace_read = false;
    let paused = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(paused["progress"]["status"], "paused");
    assert_eq!(
        progress_step(&paused, "hire_ready", None)["reason"],
        "access"
    );
    assert_eq!(
        progress_step(&paused, "coordinator", None)["status"],
        "done"
    );
    let agent = progress_step(&paused, "agent", Some(0));
    assert_eq!(agent["live_coordinator"], true);
    assert_eq!(
        agent["active_share"],
        json!({"tools":"read_and_create","access":"owner"})
    );
    assert!(paused["progress"].get("removal_review").is_none());
    // Even a direct request from a stale page cannot retire the only coordinator.
    let kept = signed(&f, person, id, Request::Remove(decision(&card)))
        .await
        .unwrap();
    assert_eq!(kept["progress"]["status"], "paused");
    records.lock().unwrap().deny_workspace_read = true;
    let stopped = signed(&f, person, id, Request::Stop(decision(&card)))
        .await
        .unwrap();
    assert_eq!(stopped["progress"]["status"], "stopped");
    assert_eq!(
        progress_step(&stopped, "coordinator", None)["status"],
        "done"
    );
    assert_eq!(
        progress_step(&stopped, "agent", Some(0))["active_share"],
        agent["active_share"]
    );
    assert_eq!(
        records.lock().unwrap().place["coordinator"],
        json!(remote(run, 0))
    );
    assert!(
        db.collection::<Document>(assistant_agent::COLLECTION_NAME)
            .find_one(doc! {"_id":local,"destroyed_at":null})
            .await
            .unwrap()
            .is_some()
    );

    // Rereading a retained card must not describe a withdrawn share as active.
    db.collection::<Document>(crate::models::guild_share::COLLECTION_NAME)
        .update_one(doc! {"agent_id":local}, doc! {"$set":{"desired":false}})
        .await
        .unwrap();
    let later = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert!(
        progress_step(&later, "agent", Some(0))
            .get("active_share")
            .is_none()
    );
}

#[tokio::test]
async fn mixed_removal_rechecks_the_live_coordinator_and_retires_only_the_other_hire() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    let db = &f.state.db;
    guild::ensure_indexes(db).await.unwrap();
    studio(&f, &records);
    let card = review(&f, person, &mixed_appointment()).await;
    let (head, _, _, _) = Box::pin(advance_to(&f, person, &card, "hire_ready")).await;
    let run = head.creation.as_ref().unwrap();
    let id = &head.id;
    records.lock().unwrap().start_decision = Some(json!({"allowed":false,"obstacles":[]}));
    Box::pin(drive(&f.state, &head)).await.unwrap();
    let paused = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(paused["progress"]["status"], "paused");
    assert_eq!(
        progress_step(&paused, "agent", Some(0))["live_coordinator"],
        true
    );
    assert!(paused["progress"]["removal_review"].is_string());
    // Another administrator appoints the other hire after the card was read.
    // Its new registration ID is absent from this job's publication receipts.
    {
        let mut r = records.lock().unwrap();
        let replacement = json!("agt_00000000000000000000000007");
        let mut row = r
            .agents
            .iter()
            .find(|a| a["id"] == json!(remote(run, 1)))
            .unwrap()
            .clone();
        row["id"] = replacement.clone();
        r.agents.push(row);
        r.place["coordinator"] = replacement;
    }
    let changed = signed(&f, person, id, Request::Remove(decision(&paused)))
        .await
        .unwrap();
    assert_eq!(changed["progress"]["status"], "paused");
    assert_eq!(
        progress_step(&changed, "agent", Some(1))["live_coordinator"],
        true
    );
    assert_ne!(
        paused["progress"]["removal_review"],
        changed["progress"]["removal_review"]
    );
    assert!(
        signed(&f, person, id, Request::Resume(decision(&card)))
            .await
            .is_err()
    );
    records.lock().unwrap().place["coordinator"] = json!(remote(run, 0));
    let stopped = signed(&f, person, id, Request::Remove(decision(&paused)))
        .await
        .unwrap();
    assert_eq!(stopped["progress"]["status"], "stopped");
    assert_eq!(
        progress_step(&stopped, "agent", Some(0))["active_share"]["tools"],
        "read_and_create"
    );
    assert_eq!(
        progress_step(&stopped, "agent", Some(1))["reason"],
        "removed"
    );
    assert!(
        progress_step(&stopped, "agent", Some(1))
            .get("active_share")
            .is_none()
    );
    let agents = db.collection::<Document>(assistant_agent::COLLECTION_NAME);
    for (index, retired) in [(0, false), (1, true)] {
        let local = result(run, "agent", Some(index)).unwrap();
        let row = agents.find_one(doc! {"_id":local}).await.unwrap().unwrap();
        assert_eq!(row.get_datetime("destroyed_at").is_ok(), retired);
    }
}

#[tokio::test]
async fn mixed_fleet_between_publication_and_appointment_blocks_dispatch_until_ready() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    studio(&f, &records);
    let db = &f.state.db;
    guild::ensure_indexes(db).await.unwrap();
    let card = review(&f, person, &appoint()).await;
    let (head, plan, payload, slot) = Box::pin(advance_to(&f, person, &card, "coordinator")).await;
    let run = head.creation.as_ref().unwrap();
    let replica = security_readiness_service::overlapping_test_replica(db).await;
    security_readiness_service::remove_test_replica_capability(
        db,
        &replica,
        plans::COORDINATOR_READY,
    )
    .await;
    let w = Work {
        state: &f.state,
        person,
        head: &head,
        payload: &payload,
        plan: &plan,
        run,
    };
    Box::pin(execute(&w, slot)).await.unwrap();
    let waiting = store::current(db, &f.owner, &head.id).await.unwrap();
    let blocked = &waiting.creation.as_ref().unwrap().steps[slot];
    assert!(blocked.attempted_at.is_none() && blocked.result.is_none() && blocked.retry.is_some());
    assert_eq!(blocked.reason.as_deref(), Some("unavailable"));
    assert!(records.lock().unwrap().place["coordinator"].is_null());
    db.collection::<Document>(crate::models::security_replica::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&replica.id},
            doc! {"$addToSet":{"capabilities":plans::COORDINATOR_READY}},
        )
        .await
        .unwrap();
    Box::pin(drive(&f.state, &waiting)).await.unwrap();
    let done = store::current(db, &f.owner, &head.id)
        .await
        .unwrap()
        .creation
        .unwrap();
    assert!(done.complete && !done.stopped);
    assert_eq!(done.steps[slot].key, run.steps[slot].key);
    assert_eq!(
        records.lock().unwrap().place["coordinator"],
        json!(remote(&done, 0))
    );
}

#[tokio::test]
async fn incumbent_on_second_team_page_is_named_in_the_review() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    incumbent(&f, &records);
    records.lock().unwrap().later_coordinator = true;
    let card = review(&f, person, &appoint()).await;
    assert_eq!(records.lock().unwrap().team_pages, 2);
    assert_eq!(card["agents"][0]["appointment"]["replaces"], "NyxBot");
}

#[tokio::test]
async fn unnamed_incumbent_still_requires_the_same_reviewed_identity() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    incumbent(&f, &records);
    {
        let mut r = records.lock().unwrap();
        r.later_coordinator = true;
        r.missing_incumbent = true;
    }
    let card = review(&f, person, &appoint()).await;
    assert_eq!(
        card["agents"][0]["appointment"],
        json!({"replaces":null,"replaces_unnamed":true})
    );
    let id = proposal_id(&card);
    let old = records.lock().unwrap().place["coordinator"].take();
    assert!(signed(&f, person, id, click(&card, false)).await.is_err());
    assert_eq!(records.lock().unwrap().agents.len(), 1);
    records.lock().unwrap().place["coordinator"] = old;
    guild::ensure_indexes(&f.state.db).await.unwrap();
    signed(&f, person, id, click(&card, false)).await.unwrap();
    finish_hire(&f, id).await;
}

#[tokio::test]
async fn one_private_click_replaces_nyxbot_and_reconciles_a_lost_response() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    guild::ensure_indexes(&f.state.db).await.unwrap();
    incumbent(&f, &records);
    let mut request = appoint();
    let job = "Plan tasks. ".repeat(166) + "Review!!";
    assert_eq!(job.chars().count(), 2000);
    request["plan"]["agents"][0]["job"] = json!(job);
    let card = review(&f, person, &request).await;
    let id = proposal_id(&card);
    assert_eq!(card["agents"][0]["appointment"]["replaces"], "NyxBot");
    assert_eq!(card["agents"][0]["job"], job);
    assert_eq!(card["agents"][0]["access"], "owner");
    assert_eq!(records.lock().unwrap().agents.len(), 1);
    let mut no = click(&card, false);
    if let Request::Create(c) = &mut no {
        c.confirm_coordinator = false;
    }
    assert!(signed(&f, person, id, no).await.is_err());
    assert!(
        records
            .lock()
            .unwrap()
            .writes
            .iter()
            .all(|s| s == "/v1/people/workspaces")
    );
    records.lock().unwrap().lose_appointment = true;
    signed(&f, person, id, click(&card, false)).await.unwrap();
    finish_hire(&f, id).await;
    let share = f
        .state
        .db
        .collection::<crate::models::guild_share::Share>(
            crate::models::guild_share::COLLECTION_NAME,
        )
        .find_one(doc! {"workspace_id":WS,"desired":true})
        .await
        .unwrap()
        .unwrap();
    assert!(share.tools == crate::models::guild_share::Tools::ReadAndCreate);
    assert!(
        f.state
            .db
            .collection::<Document>(assistant_agent::COLLECTION_NAME)
            .find_one(doc! {"_id":&share.agent_id,"coordinator_workspaces":WS})
            .await
            .unwrap()
            .is_some()
    );
    let r = records.lock().unwrap();
    assert_eq!(r.agents.len(), 2);
    assert_eq!(r.agents[1]["description"], job);
    assert_eq!(r.place["coordinator"], r.agents[1]["id"]);
    assert_eq!(r.place["coordinator"], json!(share.remote_id));
    assert_eq!(r.departments[0]["revision"], 7);
    assert_eq!(r.writes.iter().filter(|s| s.ends_with(WS)).count(), 1);
    assert!(r.goals.is_empty());
}

#[tokio::test]
async fn appoints_an_existing_personal_specialist_and_upgrades_only_its_reviewed_share() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    guild::ensure_indexes(&f.state.db).await.unwrap();
    studio(&f, &records);
    let first = Box::pin(propose(
        &f.state,
        &f.chat,
        "draft_workspace",
        &json!({"plan":hire()["plan"]}),
    ))
    .await
    .unwrap();
    let id = proposal_id(&first);
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    signed(&f, person, id, click(&card, false)).await.unwrap();
    finish_hire(&f, id).await;
    let writer = records.lock().unwrap().agents[0].clone();
    let mut input = appoint();
    input["plan"]["agents"][0] =
        json!({"kind":"specialist","id":writer["external_id"],"ref":"chief","job":"Lead the team"});
    let card = review(&f, person, &input).await;
    assert_eq!(card["agents"][0]["access"], "workspace");
    let id = proposal_id(&card);
    let shares = f
        .state
        .db
        .collection::<Document>(crate::models::guild_share::COLLECTION_NAME);
    let filter = doc! {"workspace_id":WS,"desired":true};
    for delta in [1_i64, -1] {
        let updated = shares
            .update_one(
                filter.clone(),
                doc! {"$inc":{"generation":delta, "observed_generation":delta}},
            )
            .await
            .unwrap();
        assert_eq!(updated.matched_count, 1);
        if delta > 0 {
            assert!(signed(&f, person, id, click(&card, false)).await.is_err());
            assert!(records.lock().unwrap().place["coordinator"].is_null());
        }
    }
    signed(&f, person, id, click(&card, false)).await.unwrap();
    finish_hire(&f, id).await;
    let r = records.lock().unwrap();
    assert_eq!(r.agents.len(), 1);
    assert_eq!(r.place["coordinator"], writer["id"]);
    assert_eq!(r.agents[0]["access"], writer["access"]);
    assert_eq!(r.agents[0]["description"], "Lead the team");
    assert_eq!(r.departments[0]["revision"], 8);
}

#[tokio::test]
async fn review_expires_on_replacement_revision_or_demotion_and_is_unavailable_to_apps() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    incumbent(&f, &records);
    let auth = app(&f).await;
    assert!(matches!(
        send(&f, &auth, "appoint", &appoint()).await,
        Err(Error::Plan { .. })
    ));
    for (field, value) in [("access", "workspace"), ("tools", "off")] {
        let mut plan = appoint();
        plan["plan"]["agents"][0][field] = json!(value);
        assert_eq!(
            Box::pin(propose(&f.state, &f.chat, "draft_workspace", &plan)).await,
            Err(schema::issue(
                format!("agents[0].{field}"),
                "unexpected_field"
            ))
        );
    }
    let card = review(&f, person, &appoint()).await;
    let id = proposal_id(&card);
    for key in ["coordinator", "revision"] {
        let original = records.lock().unwrap().place[key].take();
        if key == "revision" {
            records.lock().unwrap().place[key] = json!(3);
        }
        assert!(signed(&f, person, id, click(&card, false)).await.is_err());
        records.lock().unwrap().place[key] = original;
    }
    records.lock().unwrap().member_role = Some("member".into());
    assert!(signed(&f, person, id, click(&card, false)).await.is_err());
    assert_eq!(records.lock().unwrap().agents.len(), 1);
    let replica = security_readiness_service::overlapping_test_replica(&f.state.db).await;
    security_readiness_service::remove_test_replica_capability(
        &f.state.db,
        &replica,
        plans::COORDINATOR_READY,
    )
    .await;
    assert!(signed(&f, person, id, Request::Read(None)).await.is_err());
    assert!(matches!(
        Box::pin(propose(&f.state, &f.chat, "draft_workspace", &appoint())).await,
        Err(Error::Unavailable)
    ));
}

#[tokio::test]
async fn mixed_hire_removal_keeps_the_existing_coordinator_candidate() {
    use crate::services::assistant_team_service as team;
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    guild::ensure_indexes(&f.state.db).await.unwrap();
    studio(&f, &records);
    let (existing, _) = team::create_specialist(
        &f.state.db,
        &f.state.encryption_keys,
        &f.owner,
        team::CreateRequest {
            name: "clara".into(),
            description: "Plan work".into(),
            display_name: None,
            persona: None,
            machines: None,
            logins: None,
            voice_instructions: None,
            targets: Default::default(),
            account_read: false,
            specialty: None,
            created_by: "user",
        },
    )
    .await
    .unwrap()
    .unwrap();
    let mut input = appoint();
    input["plan"]["agents"] = json!([
        {"ref":"chief","kind":"specialist","id":existing.id,"job":"Coordinate work"},
        hire()["plan"]["agents"][0]
    ]);
    let card = review(&f, person, &input).await;
    assert_eq!(card["agents"][0]["access"], "owner");
    let id = proposal_id(&card);
    records.lock().unwrap().start_decision = Some(json!({"allowed":false,"obstacles":[]}));
    signed(&f, person, id, click(&card, false)).await.unwrap();
    let run = wait_for_hire(&f, id).await;
    assert!(run.paused && result(&run, "coordinator", None).is_none());
    assert_eq!(result(&run, "agent", Some(0)), Some(existing.id.as_str()));
    assert!(result(&run, "share", Some(0)).is_some());
    assert!(records.lock().unwrap().place["coordinator"].is_null());
    let created = result(&run, "agent", Some(1)).unwrap();
    // A request without a review is only valid for a legacy department hire.
    let refreshed = signed(&f, person, id, Request::Remove(decision(&card)))
        .await
        .unwrap();
    assert_eq!(refreshed["progress"]["status"], "paused");
    assert!(refreshed["progress"]["removal_review"].is_string());
    let stopped = signed(&f, person, id, Request::Remove(decision(&refreshed)))
        .await
        .unwrap();
    assert_eq!(
        progress_step(&stopped, "agent", Some(0))["active_share"],
        json!({"tools":"read_and_create","access":"owner"})
    );
    assert_ne!(
        progress_step(&stopped, "coordinator", None)["status"],
        "done"
    );
    let agents = f
        .state
        .db
        .collection::<Document>(assistant_agent::COLLECTION_NAME);
    assert!(
        agents
            .find_one(doc! {"_id":&existing.id,"destroyed_at":null})
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        agents
            .find_one(doc! {"_id":created,"destroyed_at":{"$type":"date"}})
            .await
            .unwrap()
            .is_some()
    );
}

#[test]
fn a_single_personal_coordinator_has_no_department_or_account_edits() {
    let valid = appoint()["plan"].take();
    let check = |value: Value| {
        let mut p: Plan = serde_json::from_value(value).unwrap();
        p.default_hire();
        p.validate(true)
    };
    assert!(check(valid.clone()).is_ok());
    for (field, value) in [
        ("department_id", json!(DESIGN)),
        ("tools", json!("off")),
        ("kind", json!("nyxbot")),
        ("kind", json!("connected")),
        ("job", json!("a".repeat(2001))),
    ] {
        let mut bad = valid.clone();
        bad["agents"][0][field] = value;
        assert!(check(bad).is_err());
    }
    let mut bad = valid.clone();
    bad["coordinator"] = json!("other");
    assert!(check(bad).is_err());
    let mut bad = valid.clone();
    bad["agents"][0] =
        json!({"ref":"chief","kind":"specialist","id":"agent","job":"Lead","model":"another"});
    assert!(check(bad).is_err());
    let mut mixed = valid;
    mixed["agents"]
        .as_array_mut()
        .unwrap()
        .push(hire()["plan"]["agents"][0].clone());
    assert!(check(mixed.clone()).is_ok());
    mixed["agents"][1]
        .as_object_mut()
        .unwrap()
        .remove("department_id");
    assert!(check(mixed).is_err());
}

fn mixed_appointment() -> Value {
    let mut input = appoint();
    input["plan"]["agents"]
        .as_array_mut()
        .unwrap()
        .push(hire()["plan"]["agents"][0].clone());
    input
}

async fn workspace_updated(state: &AppState) {
    use guild_client::contract::{
        event::SCHEMA_BASE,
        signing::{ID_HEADER, SIGNATURE_HEADER, TIMESTAMP_HEADER},
    };
    let bytes = serde_json::to_vec(&json!([{
        "id":format!("evt_{:026}", 1),"type":"workspace.updated","source":format!("/v1/workspaces/{WS}"),
        "subject":WS,"workspaceid":WS,"specversion":"1.0","sequence":"0000000000000000001",
        "actortype":"member","actorid":MEMBER,"time":"2026-12-23T01:00:00Z","datacontenttype":"application/json",
        "dataschema":format!("{SCHEMA_BASE}/workspace.updated.json"),
        "data":{"id":WS,"revision":2,"state":"active","fields":["coordinator"]}
    }])).unwrap();
    let config = state.guild.as_ref().unwrap();
    let timestamp = Utc::now().timestamp();
    let delivery = format!("dlv_{:026}", 1);
    let signature = config.signing_secrets[0].sign(&delivery, timestamp, &bytes);
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(ID_HEADER, delivery.parse().unwrap());
    headers.insert(TIMESTAMP_HEADER, timestamp.into());
    headers.insert(SIGNATURE_HEADER, signature.parse().unwrap());
    assert!(
        guild::ingress::receive(&state.db, config, &headers, &bytes)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn mixed_appointment_waits_for_publication_after_a_workspace_update() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    let db = &f.state.db;
    guild::ensure_indexes(db).await.unwrap();
    studio(&f, &records);
    let card = review(&f, person, &mixed_appointment()).await;
    let (head, plan, payload, slot) = Box::pin(advance_to(&f, person, &card, "hire_ready")).await;
    let shares = db.collection::<Document>(crate::models::guild_share::COLLECTION_NAME);
    let active = doc! {"workspace_id":WS,"status":"active"};
    assert_eq!(shares.count_documents(active.clone()).await.unwrap(), 2);
    Box::pin(workspace_updated(&f.state)).await;
    assert_eq!(
        shares
            .count_documents(doc! {"workspace_id":WS,"status":"pending"})
            .await
            .unwrap(),
        2
    );
    let run = head.creation.as_ref().unwrap();
    let w = Work {
        state: &f.state,
        person,
        head: &head,
        payload: &payload,
        plan: &plan,
        run,
    };
    Box::pin(execute(&w, slot)).await.unwrap();
    let waiting = store::current(db, &f.owner, &head.id).await.unwrap();
    let step = &waiting.creation.as_ref().unwrap().steps[slot];
    assert!(
        step.retry.is_some() && step.result.is_none(),
        "hire_ready: {:?}",
        step.reason
    );
    let writer = doc! {"workspace_id":WS, "remote_id":remote(run, 1).unwrap()};
    for (status, expected) in [
        ("blocked", Error::Changed),
        ("retrying", Error::Unavailable),
    ] {
        shares
            .update_one(writer.clone(), doc! {"$set":{"status":status}})
            .await
            .unwrap();
        let checked = Box::pin(inventory::check_step(
            &f.state,
            person,
            &plan,
            &payload["resolved"],
            run,
            &[1],
        ))
        .await;
        assert_eq!(checked, Err(expected));
    }
    while guild::publish_one(&f.state).await.unwrap() {}
    assert_eq!(shares.count_documents(active).await.unwrap(), 2);
    Box::pin(drive(&f.state, &waiting)).await.unwrap();
    let done = signed(&f, person, &head.id, Request::Read(None))
        .await
        .unwrap();
    assert_eq!(done["progress"]["status"], "complete");
    assert_eq!(progress_step(&done, "hire_ready", None)["status"], "done");
}

#[tokio::test]
async fn lost_appointment_reply_needs_no_new_permission_to_start_work() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    guild::ensure_indexes(&f.state.db).await.unwrap();
    studio(&f, &records);
    let card = review(&f, person, &appoint()).await;
    open_coordinator_role(&f, person, &card).await;
    let (head, plan, payload, slot) = Box::pin(advance_to(&f, person, &card, "coordinator")).await;
    let run = head.creation.as_ref().unwrap();
    records.lock().unwrap().lose_appointment = true;
    let w = Work {
        state: &f.state,
        person,
        head: &head,
        payload: &payload,
        plan: &plan,
        run,
    };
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
        records.lock().unwrap().place["coordinator"],
        json!(remote(run, 0))
    );
    records.lock().unwrap().start_decision = Some(json!({"allowed":false,"obstacles":[]}));
    Box::pin(drive(&f.state, &waiting)).await.unwrap();
    let after = signed(&f, person, &head.id, Request::Read(None))
        .await
        .unwrap();
    let v = templates::vacancies(&f.state, &f.owner, WS).await.unwrap();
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
    assert_eq!(progress_step(&after, "coordinator", None)["status"], "done");
    assert_eq!(after["progress"]["status"], "complete");
    assert_eq!(v, json!([]));
}

#[tokio::test]
async fn fleet_support_lost_during_preflight_defers_the_appointment() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    let db = &f.state.db;
    guild::ensure_indexes(db).await.unwrap();
    studio(&f, &records);
    let card = review(&f, person, &appoint()).await;
    let (head, plan, payload, slot) = Box::pin(advance_to(&f, person, &card, "coordinator")).await;
    let run = head.creation.as_ref().unwrap();
    let w = Work {
        state: &f.state,
        person,
        head: &head,
        payload: &payload,
        plan: &plan,
        run,
    };
    let replica = security_readiness_service::overlapping_test_replica(db).await;
    let shares = db.collection::<Document>(crate::models::guild_share::COLLECTION_NAME);
    let share = doc! {"workspace_id":WS,"remote_id":remote(run,0).unwrap()};
    let before = shares.find_one(share.clone()).await.unwrap().unwrap();
    let listed = Arc::new(tokio::sync::Notify::new());
    records.lock().unwrap().signal_list = Some(listed.clone());
    // Suspend this worker at the receiver read until the fleet has changed.
    let mut attempt = Box::pin(execute(&w, slot));
    tokio::select! {
        biased;
        _ = listed.notified() => (),
        _ = &mut attempt => panic!("missing assignment preflight"),
    }
    security_readiness_service::remove_test_replica_capability(
        db,
        &replica,
        plans::COORDINATOR_READY,
    )
    .await;
    assert!(templates::plan_ready(&f.state, &plan).await.is_err());
    attempt.await.unwrap();
    let after = store::current(db, &f.owner, &head.id).await.unwrap();
    let step = &after.creation.as_ref().unwrap().steps[slot];
    assert!(records.lock().unwrap().place["coordinator"].is_null());
    assert!(step.attempted_at.is_none() && step.result.is_none() && step.retry.is_some());
    let unchanged = shares.find_one(share).await.unwrap().unwrap();
    assert_eq!(unchanged.get("sync_revision"), before.get("sync_revision"));
    assert_eq!(unchanged.get("due_at"), before.get("due_at"));
    db.collection::<Document>(crate::models::security_replica::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&replica.id},
            doc! {"$addToSet":{"capabilities":plans::COORDINATOR_READY}},
        )
        .await
        .unwrap();
    Box::pin(drive(&f.state, &after)).await.unwrap();
    assert_eq!(
        records.lock().unwrap().place["coordinator"],
        json!(remote(run, 0))
    );
}

#[tokio::test]
async fn appointment_fills_the_role_while_the_template_library_is_hidden() {
    use crate::services::assistant_workspaces::setup::tests::flag;
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    guild::ensure_indexes(&f.state.db).await.unwrap();
    studio(&f, &records);
    let card = review(&f, person, &appoint()).await;
    open_coordinator_role(&f, person, &card).await;
    let (head, _, _, _) = Box::pin(advance_to(&f, person, &card, "coordinator")).await;
    flag(&f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, false).await;
    Box::pin(drive(&f.state, &head)).await.unwrap();
    flag(&f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, true).await;
    let after = signed(&f, person, &head.id, Request::Read(None))
        .await
        .unwrap();
    assert_eq!(after["progress"]["status"], "complete");
    let v = templates::vacancies(&f.state, &f.owner, WS).await.unwrap();
    assert_eq!(v, json!([]));
}

#[tokio::test]
async fn removal_reports_a_coordinator_appointed_during_retirement() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    let db = &f.state.db;
    guild::ensure_indexes(db).await.unwrap();
    studio(&f, &records);
    let card = review(&f, person, &mixed_appointment()).await;
    let (head, _, _, _) = Box::pin(advance_to(&f, person, &card, "hire_ready")).await;
    let id = &head.id;
    let run = head.creation.as_ref().unwrap();
    let local = result(run, "agent", Some(1)).unwrap();
    let incoming = json!(remote(run, 1));
    records.lock().unwrap().start_decision = Some(json!({"allowed":false,"obstacles":[]}));
    Box::pin(drive(&f.state, &head)).await.unwrap();
    let paused = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert!(paused["progress"]["removal_review"].is_string());
    records.lock().unwrap().start_decision = None;
    // The last check sees Clara. Another manager appoints Writer before
    // the reviewed removal commits, leaving an unusable appointment.
    records.lock().unwrap().next_appointment = Some(incoming.clone());
    let stopped = signed(&f, person, id, Request::Remove(decision(&paused)))
        .await
        .unwrap();
    assert_eq!(records.lock().unwrap().place["coordinator"], incoming);
    let row = db
        .collection::<Document>(assistant_agent::COLLECTION_NAME)
        .find_one(doc! {"_id":local})
        .await
        .unwrap()
        .unwrap();
    let share = db
        .collection::<Document>(crate::models::guild_share::COLLECTION_NAME)
        .find_one(doc! {"agent_id":local,"workspace_id":WS})
        .await
        .unwrap()
        .unwrap();
    assert!(row.get_datetime("destroyed_at").is_ok());
    assert!(!share.get_bool("desired").unwrap());
    assert_eq!(stopped["progress"]["status"], "stopped");
    assert_eq!(
        progress_step(&stopped, "agent", Some(1))["reason"],
        "removed"
    );
    assert_eq!(stopped["progress"]["coordinator_missing"], true);
    records.lock().unwrap().place["coordinator"] = Value::Null;
    let vacant = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(vacant["progress"]["coordinator_missing"], true);
    records.lock().unwrap().deny_workspace_read = true;
    let unknown = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(unknown["progress"]["coordinator_unavailable"], true);
    assert!(unknown["progress"].get("coordinator_missing").is_none());
    records.lock().unwrap().deny_workspace_read = false;
    records.lock().unwrap().place["coordinator"] = json!(remote(run, 0));
    let restored = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert!(restored["progress"].get("coordinator_missing").is_none());
}

#[tokio::test]
async fn stop_distinguishes_a_lost_appointment_followed_by_a_denied_read_from_a_refusal() {
    for refusal in [Some(403), None, Some(429)] {
        let saved = refusal != Some(403);
        let throttled_first = refusal == Some(429);
        let (mut f, person) = fixture().await;
        let (_server, records) = serve(&mut f).await;
        let db = &f.state.db;
        guild::ensure_indexes(db).await.unwrap();
        studio(&f, &records);
        let card = review(&f, person, &appoint()).await;
        let (head, plan, payload, slot) =
            Box::pin(advance_to(&f, person, &card, "coordinator")).await;
        let run = head.creation.as_ref().unwrap();
        {
            let mut r = records.lock().unwrap();
            r.lose_appointment = saved;
            r.refuse_appointment = refusal;
        }
        let w = Work {
            state: &f.state,
            person,
            head: &head,
            payload: &payload,
            plan: &plan,
            run,
        };
        Box::pin(execute(&w, slot)).await.unwrap();
        let mut sent = store::current(db, &f.owner, &head.id).await.unwrap();
        if throttled_first {
            // A new dispatch supersedes the refusal without changing the key.
            let previous = sent.creation.as_ref().unwrap();
            let first = &previous.steps[slot];
            assert_eq!(first.appointment_refused_epoch, Some(previous.epoch));
            assert!(first.retry.is_some());
            assert!(!sent.write_attempts.contains_key(&first.key));
            let retry = Work {
                head: &sent,
                run: previous,
                ..w
            };
            Box::pin(execute(&retry, slot)).await.unwrap();
            let next = store::current(db, &f.owner, &head.id).await.unwrap();
            assert_eq!(
                next.creation.as_ref().unwrap().steps[slot].attempted_at,
                first.attempted_at
            );
            sent = next;
        }
        let step = &sent.creation.as_ref().unwrap().steps[slot];
        assert!(step.attempted_at.is_some() && step.result.is_none());
        assert_eq!(step.retry.is_some(), saved);
        assert_eq!(
            records.lock().unwrap().place["coordinator"].as_str(),
            if saved { remote(run, 0) } else { None }
        );
        // A denied verification read must not be confused with a denied PATCH.
        records.lock().unwrap().deny_workspace_read = true;
        Box::pin(drive(&f.state, &sent)).await.unwrap();
        let paused = signed(&f, person, &head.id, Request::Read(None))
            .await
            .unwrap();
        assert_eq!(paused["progress"]["status"], "paused");
        assert_eq!(
            progress_step(&paused, "coordinator", None)["reason"],
            "access"
        );
        let stopped = signed(&f, person, &head.id, Request::Stop(decision(&paused)))
            .await
            .unwrap();
        assert_eq!(stopped["progress"]["status"], "stopped");
        assert_eq!(
            progress_step(&stopped, "coordinator", None)["reason"],
            if saved { "unknown" } else { "access" }
        );
        assert_eq!(
            records
                .lock()
                .unwrap()
                .writes
                .iter()
                .filter(|path| path.ends_with(WS))
                .count(),
            if throttled_first { 2 } else { 1 }
        );
    }
}

#[tokio::test]
async fn coordinator_takeover_waits_for_fleet_support_and_keeps_the_session() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    let db = &f.state.db;
    guild::ensure_indexes(db).await.unwrap();
    studio(&f, &records);
    let card = review(&f, person, &appoint()).await;
    let (head, _, _, slot) = Box::pin(advance_to(&f, person, &card, "coordinator")).await;
    let prior = head.creation.as_ref().unwrap();
    let replica = security_readiness_service::overlapping_test_replica(db).await;
    security_readiness_service::remove_test_replica_capability(
        db,
        &replica,
        plans::COORDINATOR_READY,
    )
    .await;
    expire(db, &head.id).await;

    let before = bson::DateTime::now();
    let mut worker = Box::pin(process(&f.state, Some(&head.id)));
    let waiting = async {
        loop {
            let current = store::current(db, &f.owner, &head.id).await.unwrap();
            let run = current.creation.unwrap();
            if run.paused || run.steps[slot].retry.is_some() {
                break run;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    };
    let run = tokio::select! {
        result = &mut worker => panic!("takeover ended before retry: {result:?}"),
        run = tokio::time::timeout(Duration::from_secs(15), waiting) => run.unwrap(),
    };
    assert!(run.epoch > prior.epoch && !run.paused && !run.complete);
    assert_eq!(run.session_id, prior.session_id);
    let step = &run.steps[slot];
    let retry = step.retry.as_ref().unwrap();
    assert!(step.attempted_at.is_none() && step.result.is_none());
    assert_eq!(retry.delay_seconds, 3);
    assert!(
        (before.timestamp_millis() + 300_000..=later(300).timestamp_millis())
            .contains(&retry.deadline.timestamp_millis())
    );
    assert!(records.lock().unwrap().place["coordinator"].is_null());

    db.collection::<Document>(crate::models::security_replica::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&replica.id},
            doc! {"$addToSet":{"capabilities":plans::COORDINATOR_READY}},
        )
        .await
        .unwrap();
    worker.await.unwrap();
    let done = store::current(db, &f.owner, &head.id)
        .await
        .unwrap()
        .creation
        .unwrap();
    assert!(done.complete && !done.stopped);
    assert_eq!(done.steps[slot].key, prior.steps[slot].key);
    assert_eq!(
        records.lock().unwrap().place["coordinator"],
        json!(remote(&done, 0))
    );
}

#[tokio::test]
async fn department_hire_removal_reviews_the_hires_from_this_pause() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    let db = &f.state.db;
    guild::ensure_indexes(db).await.unwrap();
    studio(&f, &records);
    let auth = app(&f).await;
    let mut input = hire();
    input["plan"]["agents"].as_array_mut().unwrap().push(json!({
        "ref":"editor","kind":"new_specialist","name":"Editor","job":"Edit copy","department_id":DESIGN
    }));
    let request = send(&f, &auth, "hire", &input).await.unwrap();
    let id = request["id"].as_str().unwrap();
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    let (head, plan, payload, slot) = Box::pin(advance_to(&f, person, &card, "agent")).await;
    let w = Work {
        state: &f.state,
        person,
        head: &head,
        payload: &payload,
        plan: &plan,
        run: head.creation.as_ref().unwrap(),
    };
    Box::pin(execute(&w, slot)).await.unwrap();
    let first = store::current(db, &f.owner, id).await.unwrap();
    let run = first.creation.as_ref().unwrap();
    assert!(result(run, "agent", Some(0)).is_some());
    assert!(result(run, "agent", Some(1)).is_none());
    Box::pin(finish(db, &first, run, person, &payload, None))
        .await
        .unwrap();
    let writer = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert!(writer["progress"]["removal_review"].is_string());

    // Another tab resumes. Both specialists exist at the second pause.
    records.lock().unwrap().start_decision = Some(json!({"allowed":false,"obstacles":[]}));
    signed(&f, person, id, Request::Resume(decision(&card)))
        .await
        .unwrap();
    let second = wait_for_hire(&f, id).await;
    assert!(second.paused && result(&second, "agent", Some(1)).is_some());
    let both = signed(&f, person, id, Request::Remove(decision(&writer)))
        .await
        .unwrap();
    assert_eq!(both["version"], writer["version"]);
    assert_eq!(both["digest"], writer["digest"]);
    assert_eq!(both["progress"]["status"], "paused");
    assert_ne!(
        both["progress"]["removal_review"],
        writer["progress"]["removal_review"]
    );
    assert!(both["progress"]["removal_review"].is_string());
    for i in 0..2 {
        let agent = result(&second, "agent", Some(i)).unwrap();
        assert!(
            db.collection::<Document>(assistant_agent::COLLECTION_NAME)
                .find_one(doc! {"_id":agent,"destroyed_at":null})
                .await
                .unwrap()
                .is_some()
        );
    }
    let stopped = signed(&f, person, id, Request::Remove(decision(&both)))
        .await
        .unwrap();
    assert_eq!(stopped["progress"]["status"], "stopped");
    for i in 0..2 {
        assert_eq!(
            progress_step(&stopped, "agent", Some(i))["reason"],
            "removed"
        );
    }
}

#[tokio::test]
async fn stop_after_an_older_worker_retries_a_refused_appointment_is_uncertain() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    let db = &f.state.db;
    guild::ensure_indexes(db).await.unwrap();
    studio(&f, &records);
    let card = review(&f, person, &appoint()).await;
    let (head, plan, payload, slot) = Box::pin(advance_to(&f, person, &card, "coordinator")).await;
    let run = head.creation.as_ref().unwrap();
    records.lock().unwrap().refuse_appointment = Some(429);
    let w = Work {
        state: &f.state,
        person,
        head: &head,
        payload: &payload,
        plan: &plan,
        run,
    };
    Box::pin(execute(&w, slot)).await.unwrap();
    let sent = store::current(db, &f.owner, &head.id).await.unwrap();
    let first = &sent.creation.as_ref().unwrap().steps[slot];
    assert!(first.retry.is_some() && first.result.is_none());
    let attempted = first.attempted_at.unwrap();
    assert!(records.lock().unwrap().place["coordinator"].is_null());

    // The previous release updates individual paths. Its claim advances
    // the epoch, but its dispatch leaves unfamiliar refusal fields intact.
    let rows = db.collection::<Document>(COLLECTION_NAME);
    let prefix = format!("creation.steps.{slot}");
    let claimed = rows
        .update_one(
            doc! {"_id":&head.id,"creation.epoch":run.epoch},
            doc! {"$inc":{"creation.epoch":1_i64},"$set":{"creation.due_at":later(LEASE)}},
        )
        .await
        .unwrap();
    assert_eq!(claimed.modified_count, 1);
    rows.update_one(
        doc! {"_id":&head.id},
        doc! {"$set":{format!("{prefix}.reason"):null,format!("{prefix}.attempted_at"):attempted}},
    )
    .await
    .unwrap();
    // Guild saves the retry, but the worker loses the reply.
    records.lock().unwrap().place["coordinator"] = json!(remote(run, 0));
    rows.update_one(
        doc! {"_id":&head.id},
        doc! {"$set":{format!("{prefix}.reason"):"unavailable"}},
    )
    .await
    .unwrap();
    let stopped = signed(&f, person, &head.id, Request::Stop(decision(&card)))
        .await
        .unwrap();
    assert_eq!(stopped["progress"]["status"], "stopped");
    assert_eq!(
        progress_step(&stopped, "coordinator", None)["reason"],
        "unknown"
    );
}

mod workspace_agent;

#[tokio::test]
async fn disabled_personal_coordinators_cannot_resume_even_when_start_is_denied() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    guild::ensure_indexes(&f.state.db).await.unwrap();
    studio(&f, &records);
    let mut input = appoint();
    for kind in ["new_specialist", "specialist"] {
        let card = review(&f, person, &input).await;
        let (head, _, _, _) = Box::pin(advance_to(&f, person, &card, "coordinator")).await;
        {
            let mut r = records.lock().unwrap();
            r.agents[0]["enabled"] = json!(false);
            r.start_decision = Some(json!({"allowed":false,"obstacles":[]}));
        }
        Box::pin(drive(&f.state, &head)).await.unwrap();
        let paused = signed(&f, person, &head.id, Request::Read(None))
            .await
            .unwrap();
        assert_eq!(
            progress_step(&paused, "coordinator", None)["reason"],
            "changed",
            "{kind}"
        );
        assert_eq!(
            signed(&f, person, &head.id, Request::Resume(decision(&card))).await,
            Err(Error::Conflict)
        );
        let mut r = records.lock().unwrap();
        r.agents[0]["enabled"] = json!(true);
        input["plan"]["agents"][0] = json!({"kind":"specialist","id":r.agents[0]["external_id"],
            "ref":"chief","job":"Coordinate the team"});
    }
}
