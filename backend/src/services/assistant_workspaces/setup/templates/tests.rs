use super::super::tests::{confirm, fixture, flag};
use super::*;
use crate::models::workspace_template::COLLECTION_NAME;

async fn request(state: &AppState, person: Person, value: Value) -> Result<Value> {
    Box::pin(http(state, person, serde_json::from_value(value).unwrap())).await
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
        .review()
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
            .review()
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
fn only_explicit_choices_create_specialists_or_computer_agents() {
    let mut c = Content::builtin().unwrap();
    c.plan.agents[1].kind = schema::Kind::Specialist;
    let mut plan = c.expand("bot").unwrap();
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
