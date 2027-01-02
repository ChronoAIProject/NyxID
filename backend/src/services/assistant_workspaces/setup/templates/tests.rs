use super::super::tests::{confirm, fixture, flag};
use super::*;
use crate::models::workspace_template::COLLECTION_NAME;

async fn request(state: &AppState, person: Person, value: Value) -> Result<Value> {
    Box::pin(http(state, person, serde_json::from_value(value).unwrap())).await
}

#[tokio::test]
async fn coordinator_vacancy_matches_only_a_personal_role_with_the_reviewed_ref_and_job() {
    let (f, _) = fixture().await;
    flag(&f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, true).await;
    let ws = "wsp_00000000000000000000000000";
    let mut plan: Plan = serde_json::from_value(json!({"workspace_id":ws,"coordinator":"chief",
        "agents":[{"ref":"chief","kind":"new_specialist","name":"Clara","job":"Plan work"}]}))
    .unwrap();
    plan.default_hire();
    let base = json!({"ref":"chief","job":"Plan work","coordinator":true,"can_create_specialist":true,
        "needs_computer":false,"departments":[]});
    let mut roles = Vec::new();
    for (key, value) in [
        ("ref", json!("other")),
        ("job", json!("Other work")),
        ("coordinator", json!(false)),
        ("needs_computer", json!(true)),
        ("departments", json!([{"lead":true}])),
    ] {
        let mut role = base.clone();
        role[key] = value;
        roles.push(role);
    }
    roles.push(base);
    let row = library::seal(&f.state, &f.owner, ws, 1, "vacancies", &json!(roles))
        .await
        .unwrap();
    f.state
        .db
        .collection::<crate::models::workspace_template::Template>(COLLECTION_NAME)
        .insert_one(row)
        .await
        .unwrap();
    let Some(VacancyChange::Hired(id, indices)) = coordinator_vacancy(&f.state, &f.owner, &plan)
        .await
        .unwrap()
    else {
        panic!("missing coordinator match")
    };
    assert_eq!(id, ws);
    assert_eq!(indices, [5]);
    plan.agents[0].job = "Plan another project".into();
    assert!(
        coordinator_vacancy(&f.state, &f.owner, &plan)
            .await
            .unwrap()
            .is_none()
    );
}

#[test]
fn closed_content_rejects_bindings_and_finds_private_text() {
    let mut value = json!(Content::builtin().unwrap());
    for field in [
        "id",
        "department_id",
        "access",
        "mode",
        "program",
        "model",
        "machine_ids",
        "services",
        "skill_ids",
        "repository_access",
    ] {
        value["plan"]["agents"][0][field] = json!("foreign");
        assert!(serde_json::from_value::<Content>(value.clone()).is_err());
        value["plan"]["agents"][0]
            .as_object_mut()
            .unwrap()
            .remove(field);
    }
    value["purpose"] = json!(
        "Ask user@example.org about /Users/person/private and 550e8400-e29b-41d4-a716-446655440000"
    );
    value["plan"]["departments"][0]["instructions"] = json!("password: private-value");
    let (clean, findings) = serde_json::from_value::<Content>(value)
        .unwrap()
        .review(true)
        .unwrap();
    assert!(!clean.to_string().contains("private-value"));
    assert!(!json!(findings).to_string().contains("private-value"));
    assert!(findings.iter().any(|f| f["kind"] == "credential"));
    assert!(
        findings
            .iter()
            .filter(|f| f["kind"] == "identifier")
            .count()
            >= 3
    );
    let mut bad = clean;
    bad["plan"]["departments"][0]["agents"] = json!(["missing-role"]);
    assert!(
        serde_json::from_value::<Content>(bad)
            .unwrap()
            .review(true)
            .is_err()
    );
}

#[tokio::test]
async fn preview_is_stateless_decisions_are_private_and_versions_are_independent() {
    let (f, person) = fixture().await;
    let db = &f.state.db;
    let rows = db.collection::<Document>(COLLECTION_NAME);
    let action = json!({"action":"list"});
    assert!(request(&f.state, person, action.clone()).await.is_err());
    assert!(
        propose(
            &f.state,
            &f.chat,
            "inspect_workspace_setup",
            &json!({"template":action})
        )
        .await
        .is_err()
    );
    assert!(
        propose(
            &f.state,
            &f.chat,
            "inspect_workspace_setup",
            &json!({"team":"engineering"})
        )
        .await
        .is_ok()
    );
    flag(&f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, true).await;
    let all = request(&f.state, person, action).await.unwrap();
    assert_eq!(all["templates"][0]["template_id"], "engineering");
    let mut content = json!(Content::builtin().unwrap());
    content["purpose"] = json!("Work for user@example.org");
    content["plan"]["agents"][1]["instructions"] = json!("password: private-value");
    let preview = request(
        &f.state,
        person,
        json!({"action":"preview","content":content}),
    )
    .await
    .unwrap();
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 0);
    let mut save = json!({"action":"save","content":preview["content"],"digest":preview["digest"],"confirm":true});
    assert!(request(&f.state, person, save.clone()).await.is_err());
    save["keep"] = json!(
        preview["findings"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .filter_map(|(i, finding)| (finding["kind"] != "credential").then_some(i))
            .collect::<Vec<_>>()
    );
    let mut bad = save.clone();
    bad["content"]["purpose"] = json!("Changed");
    assert!(request(&f.state, person, bad).await.is_err());
    let full = (0..library::MAX_TEMPLATES).map(|i| {
        doc! {"_id":i.to_string(),"user_id":&f.owner,"template_id":i.to_string(),"generation":1_i64,
        "current":true,"phase":"template","visibility":"private"}
    });
    rows.insert_many(full).await.unwrap();
    assert_eq!(
        request(&f.state, person, save.clone()).await.err(),
        Some(schema::issue("template_id", "template_limit"))
    );
    rows.delete_many(doc! {}).await.unwrap();
    let saved = request(&f.state, person, save).await.unwrap();
    let id = saved["template_id"].as_str().unwrap();
    let row = rows.find_one(doc! {}).await.unwrap().unwrap();
    assert!(!format!("{row:?}").contains("user@example.org"));
    assert!(row.get_binary_generic("sealed").is_ok());
    assert!(
        library::read(&f.state, "another-owner", id, None)
            .await
            .is_err()
    );
    let draft = Box::pin(propose(
        &f.state,
        &f.chat,
        "draft_workspace",
        &json!({"template_id":id,"version":1}),
    ))
    .await
    .unwrap();
    let proposal = draft["proposal_id"].as_str().unwrap();
    flag(&f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, false).await;
    let hidden = store::list(db, &f.owner, &f.chat.conversation_id)
        .await
        .unwrap();
    assert_eq!(hidden["proposals"], json!([]));
    flag(&f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, true).await;
    assert_eq!(
        store::list(db, &f.owner, &f.chat.conversation_id)
            .await
            .unwrap()["proposals"][0]["proposal_id"],
        proposal
    );
    let mut edit = preview["content"].clone();
    edit["purpose"] = json!("A different purpose");
    let preview = request(
        &f.state,
        person,
        json!({"action":"preview","template_id":id,"version":1,"content":edit}),
    )
    .await
    .unwrap();
    let update = json!({"action":"save","template_id":id,"version":1,"content":preview["content"],"digest":preview["digest"],"confirm":true,
        "keep":preview["findings"].as_array().unwrap().iter().enumerate()
            .filter_map(|(i, finding)| (finding["kind"] != "credential").then_some(i))
            .collect::<Vec<_>>()});
    assert_eq!(
        request(&f.state, person, update.clone()).await.unwrap()["version"],
        2
    );
    assert!(request(&f.state, person, update).await.is_err());
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 1);
    let mut delete = json!({"action":"delete","template_id":id,"version":2,"confirm":false});
    assert!(request(&f.state, person, delete.clone()).await.is_err());
    delete["confirm"] = json!(true);
    request(&f.state, person, delete).await.unwrap();
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 0);
    let card = Box::pin(human(&f.state, person, proposal, confirm(&draft, "nyxbot")))
        .await
        .unwrap();
    assert_eq!(card["template"]["purpose"], "Work for user@example.org");
    assert_eq!(card["can_approve"], true);
    assert!(
        card["open_roles"]
            .as_array()
            .unwrap()
            .iter()
            .all(|r| r["can_create_specialist"] == false)
    );
}

#[tokio::test]
async fn role_skills_keep_legacy_digests_during_rollout() {
    let (f, person) = fixture().await;
    flag(&f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, true).await;
    let mut content = json!(Content::builtin().unwrap());
    content["plan"]["agents"][1]["skills"] = json!(["editing"]);
    let replica = security_readiness_service::overlapping_test_replica(&f.state.db).await;
    security_readiness_service::remove_test_replica_capability(&f.state.db, &replica, SKILLS_READY)
        .await;
    let legacy = content.clone();
    assert!(legacy["plan"]["agents"][1].get("skill_refs").is_none());
    let digest = canonical_digest(&legacy);
    let preview = request(
        &f.state,
        person,
        json!({"action":"preview","content":content}),
    )
    .await
    .unwrap();
    assert_eq!(canonical_digest(&preview["content"]), digest);
    let saved = save_reviewed(&f.state, person, &preview).await.unwrap();
    assert_eq!(saved["format"], 1);
    let draft = request(
        &f.state,
        person,
        json!({"action":"use","template_id":saved["template_id"],"version":1}),
    )
    .await
    .unwrap();
    let head = store::current(
        &f.state.db,
        &f.owner,
        draft["proposal_id"].as_str().unwrap(),
    )
    .await
    .unwrap();
    let (_, mut payload) = store::open(&f.state, &head, 1).await.unwrap();
    assert!(
        payload["resolved"]["agents"][1]
            .get("role_skills")
            .is_none()
    );
    let mut plan: Plan = serde_json::from_value(payload["plan"].clone()).unwrap();
    restore(&f.state, &mut plan, &payload, &f.owner)
        .await
        .unwrap();
    payload["template"] = legacy;
    payload["plan"] = json!(plan);
    assert_eq!(store::digest(&head, &payload), head.digest);
}

#[tokio::test]
async fn role_skills_validate_saved_identities_and_require_all_readers() {
    let (f, person) = fixture().await;
    flag(&f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, true).await;
    let mut content = json!(Content::builtin().unwrap());
    content["plan"]["agents"][1]["skills"] = json!(["editing"]);
    let id = Uuid::new_v4().to_string();
    for (name, identity, version) in [
        ("other", id.as_str(), "1.0"),
        ("editing", "bad", "1.0"),
        ("editing", id.as_str(), "latest"),
    ] {
        content["plan"]["agents"][1]["skill_refs"] =
            json!([{"name":name,"id":identity,"version":version}]);
        assert!(
            request(
                &f.state,
                person,
                json!({"action":"preview","content":content})
            )
            .await
            .is_err()
        );
    }
    content["plan"]["agents"][1]["skill_refs"] =
        json!([{"name":"editing","id":id,"version":"1.0"}]);
    let preview = request(
        &f.state,
        person,
        json!({"action":"preview","content":content}),
    )
    .await
    .unwrap();
    assert!(!preview["findings"].to_string().contains(&id));
    let saved = save_reviewed(&f.state, person, &preview).await.unwrap();
    let read = request(
        &f.state,
        person,
        json!({"action":"read","template_id":saved["template_id"]}),
    )
    .await
    .unwrap();
    for action in [
        json!({"action":"list"}),
        json!({"action":"gallery","section":"mine"}),
    ] {
        let response = request(&f.state, person, action).await.unwrap();
        let summary = response["templates"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["template_id"] == saved["template_id"])
            .unwrap();
        assert_eq!(summary["format"], 2);
    }
    assert_eq!(read["format"], 2);
    assert_eq!(read["content"], content);
    let replica = security_readiness_service::overlapping_test_replica(&f.state.db).await;
    security_readiness_service::remove_test_replica_capability(&f.state.db, &replica, SKILLS_READY)
        .await;
    assert_eq!(
        save_reviewed(&f.state, person, &preview).await,
        Err(Error::Unavailable)
    );
}

#[test]
fn role_skills_redact_a_flagged_name_once_and_drop_its_identity() {
    let mut content = Content::builtin().unwrap();
    let role = &mut content.plan.agents[1];
    let name = "editing-abcdefghijklmnop";
    role.skills = vec![name.into()];
    role.skill_refs = vec![content::SkillRef {
        name: name.into(),
        id: Uuid::new_v4().to_string(),
        version: "1.0".into(),
        sha256: None,
    }];
    let (content, findings) = content.review(true).unwrap();
    assert_eq!(findings.len(), 1);
    let preview = json!({"content":content,"findings":findings});
    assert_eq!(content::decide(&preview, &[0], &[]).unwrap(), content);
    let clean = content::decide(&preview, &[], &[0]).unwrap();
    assert_eq!(clean["plan"]["agents"][1]["skills"], json!(["Removed"]));
    assert!(clean["plan"]["agents"][1].get("skill_refs").is_none());
}

#[tokio::test]
async fn full_map_preserves_nested_leads_and_gates_older_readers() {
    let (f, person) = fixture().await;
    let mut value = super::super::tests::plan(&f.chat.agent_id);
    value["agents"].as_array_mut().unwrap().truncate(1);
    for i in 1..32 {
        value["agents"].as_array_mut().unwrap().push(json!({"ref":format!("r{i}"),"kind":"new_specialist","job":"Check work","name":format!("Role{i}")}));
    }
    value["departments"]=json!((1..=16).map(|i|json!({"name":format!("Team {i}"),"lead":format!("r{i}"),
        "agents":if i<=4 {(0..3).map(|j|format!("r{}",5+(i-1)*3+j)).collect::<Vec<_>>()}else{vec![]}})).collect::<Vec<_>>());
    let plan: Plan = serde_json::from_value(value.clone()).unwrap();
    plan.validate(false).unwrap();
    crate::services::assistant_team_tools::validate("draft_workspace", &json!({"plan":value}))
        .unwrap();
    let prepared = apply::prepare(&store::initial(&f.chat).unwrap(), &plan, person, false);
    assert_eq!(
        prepared
            .steps
            .iter()
            .filter(|s| s.kind == "department")
            .count(),
        16
    );
    assert_eq!(
        prepared.steps.iter().filter(|s| s.kind == "agent").count(),
        32
    );
    let replica = security_readiness_service::overlapping_test_replica(&f.state.db).await;
    security_readiness_service::remove_test_replica_capability(&f.state.db, &replica, READY).await;
    assert!(plan_ready(&f.state, &plan).await.is_err());
    value["departments"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"Overflow","lead":"r17","agents":[]}));
    assert!(
        serde_json::from_value::<Plan>(value)
            .unwrap()
            .validate(true)
            .is_err()
    );
}

#[test]
fn workspace_role_instructions_default_only_on_first_fill_without_an_explicit_choice() {
    let mut content = Content::builtin().unwrap();
    let role = &mut content.plan.agents[1];
    role.kind = schema::Kind::Specialist;
    role.instructions = "Private checklist".into();
    let reference = role.reference.clone();
    let mut plan = content.expand("bot", true).unwrap();
    let original =
        json!({"template":content,"resolved":{"agents":[{"ref":reference,"open":true}]}});
    let existing = json!({"ref":reference,"kind":"specialist","id":"personal","job":"Write"});
    let new = json!({"ref":reference,"kind":"new_specialist","name":"Writer","job":"Write"});
    for (input, expected) in [
        (existing.clone(), None),
        (new.clone(), Some("Private checklist")),
        (
            {
                let mut a = new.clone();
                a["instructions"] = json!("");
                a
            },
            None,
        ),
        (
            {
                let mut a = existing;
                a["instructions"] = json!("Explicit");
                a
            },
            Some("Explicit"),
        ),
    ] {
        plan.agents[1] = serde_json::from_value(input).unwrap();
        apply_role_instructions(&mut plan, &original);
        assert_eq!(plan.agents[1].instructions.as_deref(), expected);
    }
    plan.agents[1] = serde_json::from_value(new).unwrap();
    let mut filled = original;
    filled["resolved"]["agents"][0]["open"] = json!(false);
    apply_role_instructions(&mut plan, &filled);
    assert!(json!(plan)["agents"][1].get("instructions").is_none());
}

#[test]
fn only_explicit_choices_create_specialists_or_computer_agents() {
    let mut c = Content::builtin().unwrap();
    c.plan.agents[1].kind = schema::Kind::Specialist;
    let mut plan = c.expand("bot", true).unwrap();
    assert!(plan.agents[1..].iter().all(|a| a.open
        && a.kind == schema::Kind::Connected
        && a.id.is_none()
        && a.name.is_none()
        && a.access.is_none()));
    let mut agent = json!({"kind":"new_specialist", "name":"Ruth","job":"Review","ref":plan.agents[1].reference});
    plan.agents[1] = serde_json::from_value(agent.clone()).unwrap();
    attach(&mut plan, &c).unwrap();
    assert!(!plan.agents[1].open);
    agent["ref"] = json!(plan.agents[2].reference);
    plan.agents[2] = serde_json::from_value(agent).unwrap();
    assert!(attach(&mut plan, &c).is_err());
    plan.agents[2].kind = schema::Kind::Connected;
    attach(&mut plan, &c).unwrap();
    assert!(!plan.agents[2].open);
}

#[tokio::test]
async fn a_chat_shows_all_new_template_text_and_a_person_keeps_theirs() {
    let (f, person) = fixture().await;
    flag(&f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, true).await;
    for field in [
        "/purpose",
        "/plan/agents/1/instructions",
        "/plan/departments/0/instructions",
    ] {
        let mut content = json!(Content::builtin().unwrap());
        *content.pointer_mut(field).unwrap() = json!("Ship\u{200b}\u{200b}\u{200b}it");
        let proposed = Box::pin(propose(
            &f.state,
            &f.chat,
            "inspect_workspace_setup",
            &json!({"template":{"action":"save","content":content}}),
        ))
        .await;
        assert!(proposed.is_err(), "{field}");
        // The page sends what this person wrote or saved before.
        let preview = json!({"action":"preview","content":content});
        let preview = request(&f.state, person, preview).await.unwrap();
        let save = json!({"action":"save","content":preview["content"],"digest":preview["digest"],"confirm":true,
            "keep":(0..preview["findings"].as_array().unwrap().len()).collect::<Vec<_>>()});
        request(&f.state, person, save).await.unwrap();
    }
}

#[tokio::test]
async fn chat_decision_is_private_single_use_and_reviews_each_finding() {
    let (f, person) = fixture().await;
    flag(&f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, true).await;
    let mut c = json!(Content::builtin().unwrap());
    c["purpose"] = json!("Check a@example.org and b@example.org");
    c["plan"]["agents"][0]["instructions"] = json!("password: private-value");
    let button = Box::pin(propose(
        &f.state,
        &f.chat,
        "inspect_workspace_setup",
        &json!({"template":{"action":"save","content":c}}),
    ))
    .await
    .unwrap();
    let rows = f.state.db.collection::<Document>(COLLECTION_NAME);
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 0);
    let mut read =
        json!({"action":"review","button_id":button["button_id"],"conversation_id":"elsewhere"});
    assert!(request(&f.state, person, read.clone()).await.is_err());
    read["conversation_id"] = json!(f.chat.conversation_id);
    let preview = request(&f.state, person, read).await.unwrap();
    assert!(!preview.to_string().contains("private-value"));
    let mut decline = json!({"action":"decide","button_id":button["button_id"],"conversation_id":f.chat.conversation_id,
        "digest":preview["digest"],"confirm":true});
    assert!(request(&f.state, person, decline.clone()).await.is_err());
    let mut remove = vec![];
    let mut keep = vec![];
    for (i, finding) in preview["findings"].as_array().unwrap().iter().enumerate() {
        if finding["text"] == "a@example.org" {
            remove.push(i);
        } else if finding["kind"] != "credential" {
            keep.push(i);
        }
    }
    decline["remove"] = json!(remove);
    decline["keep"] = json!(keep);
    let saved = request(&f.state, person, decline.clone()).await.unwrap();
    assert_eq!(saved["purpose"], "Check Removed and b@example.org");
    assert!(request(&f.state, person, decline).await.is_err());
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 1);
    let button = Box::pin(propose(
        &f.state,
        &f.chat,
        "inspect_workspace_setup",
        &json!({"template":{"action":"delete","template_id":saved["template_id"],"version":1}}),
    ))
    .await
    .unwrap();
    let mut read = json!({"action":"review","button_id":button["button_id"],"conversation_id":f.chat.conversation_id});
    let review = request(&f.state, person, read.clone()).await.unwrap();
    assert_eq!(review["decision"], "delete");
    read["action"] = json!("decide");
    read["confirm"] = json!(true);
    read["digest"] = review["digest"].clone();
    assert_eq!(
        request(&f.state, person, read).await.unwrap()["deleted"],
        true
    );
    assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 0);
}

async fn save_reviewed(state: &AppState, person: Person, preview: &Value) -> Result<Value> {
    let keep = preview["findings"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
        .filter_map(|(i, f)| (f["kind"] != "credential").then_some(i))
        .collect::<Vec<_>>();
    request(
        state,
        person,
        json!({"action":"save","confirm":true,"keep":keep,
        "template_id":preview["template_id"],"version":preview["version"],
        "digest":preview["digest"],"content":preview["content"]}),
    )
    .await
}

async fn design(state: &AppState, person: Person) -> Value {
    let mut content = json!(Content::builtin().unwrap());
    content["purpose"] = json!("Review copy");
    let preview = request(state, person, json!({"action":"preview","content":content}))
        .await
        .unwrap();
    save_reviewed(state, person, &preview).await.unwrap()["template_id"].take()
}

async fn chat_change(
    f: &crate::services::assistant_authority_tests::Fixture,
    person: Person,
    change: &Value,
) -> Value {
    let button = Box::pin(propose(
        &f.state,
        &f.chat,
        "inspect_workspace_setup",
        &json!({"template":{"action":"share","change":change}}),
    ))
    .await
    .unwrap();
    assert!(button["button_id"].is_string());
    assert!(button.get("secret").is_none());
    assert!(button.get("content").is_none());
    let mut body = json!({"action":"review","button_id":button["button_id"],"conversation_id":f.chat.conversation_id});
    let reviewed = request(&f.state, person, body.clone()).await.unwrap();
    assert_eq!(reviewed["decision"], "share");
    assert_eq!(reviewed["change"]["operation"], change["operation"]);
    assert_eq!(reviewed["content"]["purpose"], "Review copy");
    assert!(reviewed.get("secret").is_none());
    body["action"] = json!("decide");
    body["confirm"] = json!(true);
    body["digest"] = reviewed["digest"].clone();
    body
}

#[tokio::test]
async fn template_link_only_in_private_decision_and_renewal_retires_references() {
    let (f, person) = fixture().await;
    flag(&f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, true).await;
    let (other, recipient) = Box::pin(super::super::tests::template_recipient(&f.state)).await;
    let state = &f.state;
    let id = design(state, person).await;
    let change = |operation: &str| json!({"template_id":id,"version":1,"operation":operation});
    let options = json!({"action":"sharing","template_id":id,"version":1});
    let intent = Box::pin(chat_change(&f, person, &change("link"))).await;
    assert_eq!(
        request(state, person, options.clone()).await.unwrap()["link"],
        false
    );
    assert!(request(state, recipient, intent.clone()).await.is_err());
    let mut bad = intent.clone();
    bad["digest"] = json!("changed");
    assert!(request(state, person, bad).await.is_err());
    let issued = request(state, person, intent.clone()).await.unwrap();
    assert!(request(state, person, intent).await.is_err());
    let secret = issued["secret"].as_str().unwrap();
    assert_eq!(secret.len(), 64);
    let tool = Box::pin(propose(
        state,
        &f.chat,
        "inspect_workspace_setup",
        &json!({"template":options}),
    ))
    .await
    .unwrap();
    assert_eq!(tool["link"], true);
    assert!(!tool.to_string().contains(secret));
    assert!(
        crate::services::assistant_team_tools::validate(
            "inspect_workspace_setup",
            &json!({"template":{"action":"redeem","secret":"unavailable"}})
        )
        .is_err()
    );
    let redeem = json!({"action":"redeem","secret":secret});
    let received = request(state, recipient, redeem.clone()).await.unwrap();
    assert_eq!(received["shared_by"], "Test User");
    assert_ne!(received["template_id"], id);
    for private in [
        &f.owner,
        id.as_str().unwrap(),
        secret,
        "secret_hash",
        "share_revision",
        "organization_id",
    ] {
        assert!(!received.to_string().contains(private));
    }
    assert_eq!(
        request(state, recipient, redeem.clone()).await.unwrap(),
        received
    );
    let query = json!({"action":"read","template_id":received["template_id"]});
    assert!(request(state, person, query.clone()).await.is_err());
    assert!(request(state, recipient, options).await.is_err());
    flag(&other, flags::WORKSPACE_TEMPLATES_FLAG_KEY, false).await;
    assert!(request(state, recipient, query.clone()).await.is_err());
    flag(&other, flags::WORKSPACE_TEMPLATES_FLAG_KEY, true).await;
    flag(&f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, false).await;
    assert!(request(state, recipient, query.clone()).await.is_err());
    flag(&f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, true).await;
    let rows = state.db.collection::<Document>(COLLECTION_NAME);
    assert_eq!(
        rows.count_documents(doc! {"visibility":"received"})
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        rows.count_documents(doc! {"shares.secret_hash":crate::crypto::token::hash_token(secret)})
            .await
            .unwrap(),
        1
    );
    for collection in [
        COLLECTION_NAME,
        crate::models::workspace_proposal::COLLECTION_NAME,
        crate::models::assistant_message::COLLECTION_NAME,
        crate::models::audit_log::COLLECTION_NAME,
    ] {
        let mut rows = state
            .db
            .collection::<Document>(collection)
            .find(doc! {})
            .await
            .unwrap();
        while let Some(row) = rows.try_next().await.unwrap() {
            assert!(!row.to_string().contains(secret));
        }
    }
    let renew = Box::pin(chat_change(&f, person, &change("renew"))).await;
    let fresh = request(state, person, renew).await.unwrap();
    assert!(fresh["secret"].as_str().is_some_and(|v| v != secret));
    assert!(request(state, recipient, redeem).await.is_err());
    assert!(request(state, recipient, query).await.is_err());
    let redeem = json!({"action":"redeem","secret":fresh["secret"]});
    let new = request(state, recipient, redeem.clone()).await.unwrap();
    assert_ne!(new["template_id"], received["template_id"]);
    let stop = Box::pin(chat_change(&f, person, &change("stop"))).await;
    assert!(request(state, person, stop).await.unwrap()["secret"].is_null());
    assert!(request(state, recipient, redeem).await.is_err());
    let gallery = request(
        state,
        recipient,
        json!({"action":"gallery","section":"shared"}),
    )
    .await
    .unwrap();
    assert_eq!(gallery["templates"], json!([]));
}

async fn page_change(state: &AppState, person: Person, change: Value) -> Value {
    let mut body = json!({"action":"share","change":change});
    let preview = request(state, person, body.clone()).await.unwrap();
    body["digest"] = preview["digest"].clone();
    body["confirm"] = json!(true);
    body
}

#[tokio::test]
async fn template_page_edits_keep_grants_but_copies_and_private_chat_drafts_are_snapshots() {
    let (f, person) = fixture().await;
    let state = &f.state;
    flag(&f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, true).await;
    let (other, recipient) = Box::pin(super::super::tests::template_recipient(state)).await;
    let id = design(state, person).await;
    let mut content = json!(Content::builtin().unwrap());
    content["purpose"] = json!("Changed a@example.org");
    content["plan"]["agents"][0]["instructions"] = json!("password: sensitive");
    let edit = json!({"action":"preview","template_id":id,"version":1,"content":content});
    let stale = request(state, person, edit.clone()).await.unwrap();
    let link = page_change(
        state,
        person,
        json!({"template_id":id,"version":1,"operation":"link"}),
    )
    .await;
    let issued = request(state, person, link.clone()).await.unwrap();
    assert!(request(state, person, link).await.is_err());
    assert!(save_reviewed(state, person, &stale).await.is_err());
    let redeem = json!({"action":"redeem","secret":issued["secret"]});
    let shared = request(state, recipient, redeem.clone()).await.unwrap();
    let mut duplicate = json!({"action":"copy","template_id":shared["template_id"],"version":1});
    let preview = request(state, recipient, duplicate.clone()).await.unwrap();
    duplicate["confirm"] = json!(true);
    duplicate["digest"] = preview["digest"].clone();
    duplicate["keep"] =
        json!((0..preview["findings"].as_array().unwrap().len()).collect::<Vec<_>>());
    let copy = request(state, recipient, duplicate.clone()).await.unwrap();
    let use_shared = json!({"action":"use","template_id":shared["template_id"],"version":1});
    let draft = request(state, recipient, use_shared.clone()).await.unwrap();
    let chat = draft["conversation_id"].as_str().unwrap();
    assert_ne!(chat, other.chat.conversation_id);
    assert!(chat.starts_with("nyxa-"));
    assert_eq!(
        store::list(&state.db, &other.owner, chat).await.unwrap()["proposals"][0]["proposal_id"],
        draft["proposal_id"]
    );
    assert_eq!(
        store::list(&state.db, &f.owner, chat).await.unwrap()["proposals"],
        json!([])
    );
    let preview = request(state, person, edit).await.unwrap();
    assert_eq!(preview["shared"], true);
    let mut keep = vec![];
    let mut remove = vec![];
    for (i, f) in preview["findings"].as_array().unwrap().iter().enumerate() {
        if f["text"] == "a@example.org" {
            remove.push(i);
        } else if f["kind"] != "credential" {
            keep.push(i);
        }
    }
    let update=request(state,person,json!({"action":"save","template_id":id,"version":1,
        "content":preview["content"],"digest":preview["digest"],"keep":keep,"remove":remove,"confirm":true})).await.unwrap();
    assert_eq!(update["purpose"], "Changed Removed");
    assert!(request(state, recipient, use_shared).await.is_err());
    assert!(request(state, recipient, duplicate).await.is_err());
    assert_eq!(
        request(state, recipient, redeem.clone()).await.unwrap()["version"],
        2
    );
    request(
        state,
        person,
        json!({"action":"delete","template_id":id,"version":2,"confirm":true}),
    )
    .await
    .unwrap();
    assert!(request(state, recipient, redeem).await.is_err());
    assert_eq!(
        request(
            state,
            recipient,
            json!({"action":"read","template_id":copy["template_id"]})
        )
        .await
        .unwrap()["content"],
        shared["content"]
    );
    let card = Box::pin(human(
        state,
        recipient,
        draft["proposal_id"].as_str().unwrap(),
        Request::Read(None),
    ))
    .await
    .unwrap();
    assert_eq!(card["template"], shared["content"]);
}

#[tokio::test]
async fn a_shared_template_shows_all_its_text_before_another_person_uses_it() {
    let (f, person) = fixture().await;
    let state = &f.state;
    flag(&f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, true).await;
    let (other, recipient) = Box::pin(super::super::tests::template_recipient(state)).await;
    for field in [
        "/plan/agents/1/instructions",
        "/plan/departments/0/instructions",
    ] {
        let mut content = json!(Content::builtin().unwrap());
        *content.pointer_mut(field).unwrap() = json!("   ");
        let preview = json!({"action":"preview","content":content});
        let preview = request(state, person, preview).await.unwrap();
        let id = save_reviewed(state, person, &preview).await.unwrap()["template_id"].take();
        let own = json!({"action":"use","template_id":id,"version":1});
        request(state, person, own).await.unwrap();
        let link = json!({"template_id":id,"version":1,"operation":"link"});
        let link = page_change(state, person, link).await;
        let secret = request(state, person, link).await.unwrap()["secret"].take();
        let redeem = json!({"action":"redeem","secret":secret});
        let shared = request(state, recipient, redeem).await.unwrap();
        for action in ["copy", "use"] {
            let action = json!({"action":action,"template_id":shared["template_id"],"version":1});
            assert!(request(state, recipient, action).await.is_err(), "{field}");
        }
        let draft = json!({"template_id":shared["template_id"],"version":1});
        let draft = Box::pin(propose(state, &other.chat, "draft_workspace", &draft)).await;
        assert!(draft.is_err(), "{field}");
    }
}

#[tokio::test]
async fn template_organization_shares_require_live_membership_and_publisher_authority() {
    use crate::{models::org_membership, test_utils::test_user};
    let (f, person) = fixture().await;
    flag(&f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, true).await;
    let state = &f.state;
    let (other, recipient) = Box::pin(super::super::tests::template_recipient(state)).await;
    let mut content = json!(Content::builtin().unwrap());
    content["purpose"] = json!("Review copy");
    content["plan"]["agents"][1]["instructions"] = json!("   ");
    let preview = json!({"action":"preview","content":content});
    let preview = request(state, person, preview).await.unwrap();
    let id = save_reviewed(state, person, &preview).await.unwrap()["template_id"].take();
    let org = Uuid::new_v4().to_string();
    state
        .db
        .collection(user::COLLECTION_NAME)
        .insert_one(test_user(&org, user::UserType::Org))
        .await
        .unwrap();
    let members = state
        .db
        .collection::<Document>(org_membership::COLLECTION_NAME);
    for owner in [&f.owner, &other.owner] {
        members.insert_one(doc!{"_id":Uuid::new_v4().to_string(),"member_user_id":owner,"org_user_id":&org,"role":"member","created_at":bson::DateTime::now()}).await.unwrap();
    }
    let change = |operation: &str| json!({"template_id":id,"version":1,"operation":operation,"organization_id":org});
    let publish = change("organization");
    assert!(
        request(state, person, json!({"action":"share","change":publish}))
            .await
            .is_err()
    );
    let publisher = doc! {"member_user_id":&f.owner};
    members
        .update_one(publisher.clone(), doc! {"$set":{"role":"admin"}})
        .await
        .unwrap();
    let pending = page_change(state, person, publish.clone()).await;
    members
        .update_one(publisher.clone(), doc! {"$set":{"role":"member"}})
        .await
        .unwrap();
    assert!(request(state, person, pending).await.is_err());
    members
        .update_one(publisher.clone(), doc! {"$set":{"role":"admin"}})
        .await
        .unwrap();
    let pending = Box::pin(chat_change(&f, person, &publish)).await;
    assert!(request(state, person, pending).await.unwrap()["secret"].is_null());
    let gallery = json!({"action":"gallery","section":"organizations"});
    let entries = request(state, recipient, gallery.clone()).await.unwrap();
    let row = &entries["templates"][0];
    assert_eq!(row["shared_by"], "Test Org");
    for private in [&org, &f.owner, id.as_str().unwrap(), "Test User"] {
        assert!(!row.to_string().contains(private));
    }
    let read = json!({"action":"read","template_id":row["template_id"]});
    request(state, recipient, read.clone()).await.unwrap();
    // The publisher finds their own words in this list, everybody else new ones.
    for action in ["copy", "use"] {
        let action = json!({"action":action,"template_id":row["template_id"],"version":1});
        request(state, person, action.clone()).await.unwrap();
        assert!(request(state, recipient, action).await.is_err());
    }
    let users = state.db.collection::<Document>(user::COLLECTION_NAME);
    users
        .update_one(
            doc! {"_id":&f.owner},
            doc! {"$set":{"platform_personal_deleting":true}},
        )
        .await
        .unwrap();
    assert!(request(state, recipient, read.clone()).await.is_err());
    users
        .update_one(
            doc! {"_id":&f.owner},
            doc! {"$unset":{"platform_personal_deleting":1}},
        )
        .await
        .unwrap();
    members
        .update_one(
            doc! {"member_user_id":&other.owner},
            doc! {"$set":{"revoked_at":bson::DateTime::now()}},
        )
        .await
        .unwrap();
    assert!(request(state, recipient, read.clone()).await.is_err());
    members
        .update_one(
            doc! {"member_user_id":&other.owner},
            doc! {"$unset":{"revoked_at":1}},
        )
        .await
        .unwrap();
    request(state, recipient, read.clone()).await.unwrap();
    members
        .update_one(publisher, doc! {"$set":{"role":"member"}})
        .await
        .unwrap();
    assert!(request(state, recipient, read).await.is_err());
    let stop = page_change(state, person, change("stop")).await;
    request(state, person, stop).await.unwrap();
    assert_eq!(
        request(state, recipient, gallery).await.unwrap()["templates"],
        json!([])
    );
}
