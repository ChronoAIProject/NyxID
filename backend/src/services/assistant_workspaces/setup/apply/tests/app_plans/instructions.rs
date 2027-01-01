use super::*;

#[tokio::test]
async fn workspace_role_instructions_need_all_readers_and_fresh_personal_review() {
    let (f, person) = fixture().await;
    let auth = app(&f).await;
    let mut body = json!({"plan":plan(&f.chat.agent_id)});
    let text = "Keep examples private.\nQuote the source.";
    body["plan"]["agents"][1]["instructions"] = json!(text);
    for invalid in [Value::Null, json!(""), json!("文".repeat(8001))] {
        let mut request = body.clone();
        request["plan"]["agents"][1]["instructions"] = invalid;
        assert!(
            matches!(send(&f, &auth, "invalid", &request).await, Err(Error::Plan { path, .. }) if path.ends_with("agents[1].instructions"))
        );
    }
    let replica = security_readiness_service::overlapping_test_replica(&f.state.db).await;
    security_readiness_service::remove_test_replica_capability(
        &f.state.db,
        &replica,
        plans::INSTRUCTIONS_READY,
    )
    .await;
    assert_eq!(
        send(&f, &auth, "role", &body).await,
        Err(Error::Unavailable)
    );
    assert_eq!(
        Box::pin(propose(&f.state, &f.chat, "draft_workspace", &body)).await,
        Err(Error::Unavailable)
    );
    Box::pin(propose(
        &f.state,
        &f.chat,
        "draft_workspace",
        &json!({"plan":plan(&f.chat.agent_id)}),
    ))
    .await
    .unwrap();
    f.state
        .db
        .collection::<Document>(crate::models::security_replica::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&replica.id},
            doc! {"$addToSet":{"capabilities":plans::INSTRUCTIONS_READY}},
        )
        .await
        .unwrap();

    let created = send(&f, &auth, "role", &body).await.unwrap();
    let id = created["id"].as_str().unwrap();
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(card["plan"]["agents"][1]["instructions"], text);
    assert_eq!(card["confirm_team"], false);
    assert!(
        !plans::get(&f.state, &auth, id)
            .await
            .unwrap()
            .to_string()
            .contains("Keep examples")
    );
    assert_eq!(
        signed(&f, person, id, confirm(&card, "writer")).await,
        Err(Error::Conflict)
    );
    let confirmed = signed(
        &f,
        person,
        id,
        confirm_agent(&card, &card["plan"]["agents"][1]),
    )
    .await
    .unwrap();
    assert_eq!(confirmed["confirmed_agents"], json!(["writer"]));
    let mut plan = card["plan"].clone();
    plan["agents"][1]["instructions"] = json!("A different rule");
    let next = signed(&f, person, id, edit(&card, plan)).await.unwrap();
    assert_ne!(card["digest"], next["digest"]);
    assert_eq!(next["confirmed_agents"], json!([]));
    assert_eq!(
        signed(&f, person, id, confirm(&card, "writer")).await,
        Err(Error::Changed)
    );
}

#[tokio::test]
async fn workspace_role_instructions_require_individual_consent_for_hires() {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    guild::ensure_indexes(&f.state.db).await.unwrap();
    studio(&f, &records);
    let auth = app(&f).await;
    let mut request = hire();
    request["plan"]["agents"][0]["instructions"] = json!("Keep the checklist private.");
    let receipt = send(&f, &auth, "role", &request).await.unwrap();
    let id = receipt["id"].as_str().unwrap();
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(card["confirm_team"], false);
    assert_eq!(
        signed(&f, person, id, confirm_hire(&card)).await,
        Err(Error::Conflict)
    );
    assert_eq!(
        signed(&f, person, id, creation(&card, false)).await,
        Err(Error::Conflict)
    );
    let ready = signed(
        &f,
        person,
        id,
        confirm_agent(&card, &card["plan"]["agents"][0]),
    )
    .await
    .unwrap();
    assert_eq!(ready["can_approve"], true);
    let Request::Create(mut create) = confirm_hire(&ready) else {
        unreachable!()
    };
    create.confirm_team = false;
    signed(&f, person, id, Request::Create(create))
        .await
        .unwrap();
    Box::pin(finish_hire(&f, id)).await;
    let result = plans::get(&f.state, &auth, id).await.unwrap();
    assert!(!result.to_string().contains("checklist"));

    let agent = records.lock().unwrap().agents[0]["external_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let plan = json!({"workspace_id":WS,"coordinator":"chief","agents":[
        {"ref":"chief","kind":"specialist","id":agent,"job":"Coordinate","instructions":"Check the schedule."}
    ]});
    let draft = Box::pin(propose(
        &f.state,
        &f.chat,
        "draft_workspace",
        &json!({"plan":plan}),
    ))
    .await
    .unwrap();
    let id = proposal_id(&draft);
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(card["confirm_team"], false);
    signed(
        &f,
        person,
        id,
        confirm_agent(&card, &card["plan"]["agents"][0]),
    )
    .await
    .unwrap();
    signed(&f, person, id, creation(&card, false))
        .await
        .unwrap();
    Box::pin(finish_hire(&f, id)).await;
    for (generation, expected) in [
        (1, "Keep the checklist private."),
        (2, "Check the schedule."),
    ] {
        let mut work = json!({});
        templates::role::add_to_brief(&f.state, &f.owner, &agent, WS, generation, &mut work)
            .await
            .unwrap();
        assert_eq!(work["role_guidance"], expected);
    }
}

#[tokio::test]
async fn workspace_role_instructions_follow_only_the_reviewed_template_share() {
    use crate::models::{guild_share, workspace_template};
    use crate::services::{assistant_nyxagent, assistant_workspaces::setup::tests::flag};
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    flag(&f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, true).await;
    let db = &f.state.db;
    let text = "Check each sentence.\nUse the private checklist.";
    let content = json!({"plan":{"name":"Studio","key_prefix":"ST","coordinator":"chief",
        "agents":[{"ref":"chief","kind":"nyxbot","title":"Lead","job":"Coordinate"},
            {"ref":"writer","kind":"specialist","title":"Writer","job":"Write copy","instructions":text},
            {"ref":"editor","kind":"specialist","title":"Editor","job":"Edit","instructions":"x ".repeat(4000)+"x"}],
        "departments":[]}});
    let preview = template(&f, person, json!({"action":"preview","content":content}))
        .await
        .unwrap();
    let saved = template(&f, person, save_template(&preview)).await.unwrap();
    let draft = template(
        &f,
        person,
        json!({"action":"use","template_id":saved["template_id"],"version":1}),
    )
    .await
    .unwrap();
    let id = proposal_id(&draft);
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    let mut plan = card["plan"].clone();
    assert!(
        plan["agents"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a.get("instructions").is_none())
    );
    let legacy: Plan = serde_json::from_value(plan.clone()).unwrap();
    assert_eq!(json!(legacy), plan);
    let head = store::current(db, &f.owner, id).await.unwrap();
    let (_, mut payload) = store::open(&f.state, &head, head.generation).await.unwrap();
    payload["plan"] = json!(legacy);
    assert_eq!(store::digest(&head, &payload), head.digest);
    assert_eq!(payload["template"], preview["content"]);
    for (i, name) in [(1, "Writer"), (2, "Editor")] {
        plan["agents"][i]["kind"] = json!("new_specialist");
        plan["agents"][i]["name"] = json!(name);
    }
    let card = signed(&f, person, id, edit(&card, plan)).await.unwrap();
    assert_eq!(card["plan"]["agents"][1]["instructions"], text);
    assert!(card["plan"]["agents"][2].get("instructions").is_none());
    assert_eq!(card["agents"][2]["instructions_too_long"], true);
    let card = signed(&f, person, id, edit(&card, card["plan"].clone()))
        .await
        .unwrap();
    assert_eq!(card["agents"][2]["instructions_too_long"], true);
    for agent in card["plan"]["agents"].as_array().unwrap() {
        signed(&f, person, id, confirm_agent(&card, agent))
            .await
            .unwrap();
    }
    signed(&f, person, id, creation(&card, false))
        .await
        .unwrap();
    Box::pin(finish_hire(&f, id)).await;
    signed(&f, person, id, creation(&card, false))
        .await
        .unwrap();
    let rows = db.collection::<Document>(workspace_template::COLLECTION_NAME);
    let scope = doc! {"phase": templates::role::PHASE, "user_id":&f.owner};
    assert_eq!(rows.count_documents(scope.clone()).await.unwrap(), 1);
    let sealed = rows.find_one(scope.clone()).await.unwrap().unwrap();
    assert!(!format!("{sealed:?}").contains("checklist"));
    guild::record::verify(
        workspace_template::COLLECTION_NAME,
        &f.state.encryption_keys,
        &sealed,
    )
    .await
    .unwrap();

    let writer = db
        .collection::<assistant_agent::AssistantAgent>(assistant_agent::COLLECTION_NAME)
        .find_one(doc! {"user_id":&f.owner,"name":"writer"})
        .await
        .unwrap()
        .unwrap();
    let home = db
        .collection::<AssistantConversation>(assistant_conversation::COLLECTION_NAME)
        .find_one(doc! {"_id":writer.home_conversation_id.as_deref().unwrap()})
        .await
        .unwrap()
        .unwrap();
    let private = assistant_nyxagent::base_prompt(&home, Some(&writer));
    assert!(private.contains("Write copy"));
    assert!(!private.contains("checklist"));
    assert!(
        !json!(records.lock().unwrap().agents)
            .to_string()
            .contains("checklist")
    );
    let share = db
        .collection::<guild_share::Share>(guild_share::COLLECTION_NAME)
        .find_one(doc! {"agent_id":&writer.id,"desired":true})
        .await
        .unwrap()
        .unwrap();
    let mut work = json!({"department_guidance":"Review carefully"});
    templates::role::add_to_brief(
        &f.state,
        &f.owner,
        &writer.id,
        &share.workspace_id,
        share.generation,
        &mut work,
    )
    .await
    .unwrap();
    assert_eq!(work["role_guidance"], text);
    assert_eq!(work["department_guidance"], "Review carefully");
    let mut other = json!({});
    templates::role::add_to_brief(
        &f.state,
        &f.owner,
        &writer.id,
        "wsp_00000000000000000000000002",
        share.generation,
        &mut other,
    )
    .await
    .unwrap();
    assert!(other.get("role_guidance").is_none());
    let another = Box::pin(propose(
        &f.state,
        &f.chat,
        "draft_workspace",
        &json!({"template_id":saved["template_id"],"version":1}),
    ))
    .await
    .unwrap();
    let another_id = proposal_id(&another);
    let other_card = signed(&f, person, another_id, Request::Read(None))
        .await
        .unwrap();
    let mut other_plan = other_card["plan"].clone();
    other_plan.as_object_mut().unwrap().remove("goal");
    other_plan["agents"][1]["kind"] = json!("specialist");
    other_plan["agents"][1]["id"] = json!(writer.id);
    let args = json!({"proposal_id":another_id,"version":other_card["version"],
        "digest":other_card["digest"],"plan":other_plan});
    let revised = Box::pin(propose(&f.state, &f.chat, "revise_workspace", &args))
        .await
        .unwrap();
    let unchanged = signed(&f, person, proposal_id(&revised), Request::Read(None))
        .await
        .unwrap();
    assert!(unchanged["plan"]["agents"][1].get("instructions").is_none());
    assert_eq!(rows.count_documents(scope.clone()).await.unwrap(), 1);
    guild::registration::departed(db, &f.owner, &share.workspace_id.try_into().unwrap())
        .await
        .unwrap();
    assert_eq!(rows.count_documents(scope).await.unwrap(), 0);
}
