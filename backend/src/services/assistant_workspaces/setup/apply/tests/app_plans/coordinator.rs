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
async fn advance_to(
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
    signed(&f, person, id, Request::Remove(decision(&card)))
        .await
        .unwrap();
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
