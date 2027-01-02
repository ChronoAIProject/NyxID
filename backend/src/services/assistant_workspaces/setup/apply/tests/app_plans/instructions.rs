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

async fn hire_writer(
    f: &fixtures::Fixture,
    person: Person,
    original: Option<(&str, &str)>,
) -> String {
    guild::ensure_indexes(&f.state.db).await.unwrap();
    let auth = app(f).await;
    let mut request = hire();
    let text = "Keep the checklist private.";
    let (reference, instructions) = original.unwrap_or(("writer", text));
    request["plan"]["agents"][0]["ref"] = json!(reference);
    request["plan"]["agents"][0]["instructions"] = json!(instructions);
    let receipt = send(f, &auth, "role", &request).await.unwrap();
    let id = receipt["id"].as_str().unwrap();
    let mut card = signed(f, person, id, Request::Read(None)).await.unwrap();
    if original.is_some() {
        let mut plan = card["plan"].clone();
        plan["agents"][0]["ref"] = json!("writer");
        plan["agents"][0]["instructions"] = json!(text);
        card = signed(f, person, id, edit(&card, plan)).await.unwrap();
    }
    assert_eq!(card["confirm_team"], false);
    assert_eq!(
        signed(f, person, id, confirm_hire(&card)).await,
        Err(Error::Conflict)
    );
    assert_eq!(
        signed(f, person, id, creation(&card, false)).await,
        Err(Error::Conflict)
    );
    let ready = signed(
        f,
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
    signed(f, person, id, Request::Create(create))
        .await
        .unwrap();
    Box::pin(finish_hire(f, id)).await;
    let result = plans::get(&f.state, &auth, id).await.unwrap();
    assert!(!result.to_string().contains("checklist"));
    id.to_owned()
}

#[tokio::test]
async fn workspace_role_instructions_require_individual_consent_for_hires() {
    appoint_writer(false).await;
}

#[tokio::test]
async fn workspace_role_instructions_can_be_cleared_for_future_work() {
    appoint_writer(true).await;
}

async fn appoint_writer(clear: bool) {
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    studio(&f, &records);
    Box::pin(hire_writer(&f, person, None)).await;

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
    if clear {
        let mut plan = card["plan"].clone();
        plan["agents"][0]["instructions"] = json!("");
        let cleared = signed(&f, person, id, edit(&card, plan)).await.unwrap();
        assert!(cleared["plan"]["agents"][0].get("instructions").is_none());
        signed(&f, person, id, click(&cleared, false))
            .await
            .unwrap();
    } else {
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
    }
    Box::pin(finish_hire(&f, id)).await;
    for (generation, expected) in [
        (1, Some("Keep the checklist private.")),
        (2, (!clear).then_some("Check the schedule.")),
    ] {
        let mut work = json!({});
        templates::role::add_to_brief(&f.state, &f.owner, &agent, WS, generation, &mut work)
            .await
            .unwrap();
        assert_eq!(work["role_guidance"].as_str(), expected);
    }
}

#[tokio::test]
async fn workspace_role_instructions_end_with_the_share() {
    use crate::models::{guild_share, workspace_template};
    use guild::registration;
    for (end, original) in [
        ("withdraw", Some(("author", "Keep the checklist private."))),
        ("depart", Some(("writer", "Keep this checklist private."))),
        ("disable", Some(("author", "Keep this checklist private."))),
        ("destroy", None),
        ("workspace", None),
        ("member", None),
    ] {
        let (mut f, person) = fixture().await;
        let (_server, records) = serve(&mut f).await;
        studio(&f, &records);
        let id = Box::pin(hire_writer(&f, person, original)).await;
        let db = &f.state.db;
        let shares = db.collection::<guild_share::Share>(guild_share::COLLECTION_NAME);
        let share = shares
            .find_one(doc! {"workspace_id":WS,"desired":true})
            .await
            .unwrap()
            .unwrap();
        let agent = &share.agent_id;
        let auth = test_auth_user(&f.owner);
        let rows = db.collection::<Document>(workspace_template::COLLECTION_NAME);
        let scope = doc! {"phase":templates::role::PHASE,"user_id":&f.owner};
        assert_eq!(rows.count_documents(scope.clone()).await.unwrap(), 1);
        let before = signed(&f, person, &id, Request::Read(None)).await.unwrap();
        if let Some((reference, text)) = original {
            let first = signed(&f, person, &id, Request::Read(Some(1)))
                .await
                .unwrap();
            assert_eq!(first["plan"]["agents"][0]["ref"], reference);
            assert_eq!(first["plan"]["agents"][0]["instructions"], text);
        }
        assert_eq!(
            before["plan"]["agents"][0]["instructions"],
            "Keep the checklist private."
        );
        match end {
            "withdraw" => registration::withdraw(
                &f.state,
                &auth,
                agent,
                WS.to_owned().try_into().unwrap(),
                share.generation,
            )
            .await
            .unwrap(),
            "depart" => registration::departed(db, &f.owner, &WS.to_owned().try_into().unwrap())
                .await
                .unwrap(),
            "disable" => {
                Box::pin(crate::services::admin_user_service::set_user_active(
                    db,
                    &Uuid::new_v4().to_string(),
                    &f.owner,
                    false,
                ))
                .await
                .unwrap();
            }
            "destroy" => {
                Box::pin(assistant_team_service::destroy(db, &f.owner, agent))
                    .await
                    .unwrap();
            }
            "workspace" => {
                let fence = doc! {"_id":&share.id, "generation":share.generation};
                let update =
                    doc! {"$set":{"ended_generation":share.generation, "status":"blocked"}};
                let written = transaction_service::run_db_only(
                    db,
                    &(db, &share, fence, update),
                    |tx, (db, share, fence, update)| {
                        Box::pin(registration::settle_in_session(
                            db, tx, share, fence, update,
                        ))
                    },
                )
                .await
                .unwrap();
                assert!(written);
            }
            "member" => {
                shares
                    .update_one(
                        doc! {"_id":&share.id},
                        doc! {"$set":{"member_id":"mem_00000000000000000000000009"}},
                    )
                    .await
                    .unwrap();
                let choice = serde_json::from_value(
                    json!({"workspace_id":WS, "generation":share.generation}),
                )
                .unwrap();
                registration::update(&f.state, &auth, agent, Some(choice))
                    .await
                    .unwrap();
            }
            _ => unreachable!(),
        }
        assert_eq!(rows.count_documents(scope).await.unwrap(), 0, "{end}");
        let head = store::current(db, &f.owner, &id).await.unwrap();
        assert_eq!(progress(&head)["status"], "complete");
        for version in 1..=head.generation {
            let (_, payload) = store::open(&f.state, &head, version).await.unwrap();
            assert!(
                payload["plan"]["agents"][0].get("instructions").is_none(),
                "{end} {version}"
            );
        }
    }
}

const SAVED: &str = "Keep the draft private.\nRead the checklist.";

async fn writer_vacancy() -> (fixtures::Fixture, Person, MockServer) {
    use crate::services::assistant_workspaces::setup::tests::flag;
    let (mut f, person) = fixture().await;
    let (server, records) = serve(&mut f).await;
    flag(&f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, true).await;
    let content = json!({"plan":{"name":"Studio","key_prefix":"ST","coordinator":"chief",
        "agents":[{"ref":"chief","kind":"nyxbot","title":"Lead","job":"Coordinate"},
            {"ref":"lead","kind":"specialist","title":"Editor","job":"Edit"},
            {"ref":"writer","kind":"specialist","title":"Writer","job":"Write copy","instructions":SAVED,"skills":["editing"]}],
        "departments":[{"name":"Design","lead":"lead","agents":["writer"]}]}});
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
    plan["agents"][1]["kind"] = json!("new_specialist");
    plan["agents"][1]["name"] = json!("Editor");
    let card = signed(&f, person, id, edit(&card, plan)).await.unwrap();
    for agent in ["chief", "lead"] {
        signed(&f, person, id, confirm(&card, agent)).await.unwrap();
    }
    signed(&f, person, id, creation(&card, false))
        .await
        .unwrap();
    Box::pin(finish_hire(&f, id)).await;
    {
        let mut r = records.lock().unwrap();
        r.place["entered"] = json!(true);
        r.place["role"] = json!("owner");
        let mut other = r.departments[0].clone();
        other["id"] = json!("dep_00000000000000000000000002");
        other["name"] = json!("Research");
        r.departments.push(other);
    }
    let open = templates::vacancies(&f.state, &f.owner, WS).await.unwrap();
    assert!(!open.to_string().contains("checklist"));
    assert!(open[0].get("skills").is_none());
    (f, person, server)
}

#[tokio::test]
async fn workspace_role_instructions_are_reviewed_when_a_vacancy_is_filled_later() {
    let (f, person, _server) = Box::pin(writer_vacancy()).await;
    let request = hire();
    let draft = Box::pin(propose(
        &f.state,
        &f.chat,
        "draft_workspace",
        &json!({"plan":request["plan"]}),
    ))
    .await
    .unwrap();
    let id = proposal_id(&draft);
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(card["plan"]["agents"][0]["instructions"], SAVED);
    assert_eq!(draft["saved_instructions_offered"], json!(["writer"]));
    assert!(!draft.to_string().contains("checklist"));
    assert_eq!(
        card["agents"][0]["role_skills"],
        json!([{"name":"editing","state":"missing"}])
    );
    assert_eq!(
        signed(&f, person, id, confirm_hire(&card)).await,
        Err(Error::Conflict)
    );
    let mut plan = card["plan"].clone();
    plan["agents"][0]["instructions"] = json!("Revised checklist.");
    let revised = signed(&f, person, id, edit(&card, plan)).await.unwrap();
    assert_ne!(revised["digest"], card["digest"]);
    assert_eq!(
        revised["plan"]["agents"][0]["instructions"],
        "Revised checklist."
    );
    let confirmed = signed(
        &f,
        person,
        id,
        confirm_agent(&revised, &revised["plan"]["agents"][0]),
    )
    .await
    .unwrap();
    assert_eq!(confirmed["can_approve"], true);
    let auth = app(&f).await;
    let receipt = send(&f, &auth, "fill", &request).await.unwrap();
    let card = signed(
        &f,
        person,
        receipt["id"].as_str().unwrap(),
        Request::Read(None),
    )
    .await
    .unwrap();
    assert_eq!(card["plan"]["agents"][0]["instructions"], SAVED);
    assert!(card["agents"][0].get("role_skills").is_none());
    assert_eq!(card["confirm_team"], false);
}

#[tokio::test]
async fn hire_revision_offers_a_new_vacancy_match_and_respects_owner_edits() {
    let (f, person, _server) = Box::pin(writer_vacancy()).await;
    for (field, value) in [
        ("ref", "reporter"),
        ("job", "Write reports"),
        ("department_id", "dep_00000000000000000000000002"),
    ] {
        let mut plan = hire()["plan"].take();
        plan["agents"][0][field] = json!(value);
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
        assert!(card["plan"]["agents"][0].get("instructions").is_none());
        if field == "ref" {
            plan["agents"][0]["name"] = json!("Reporter");
            plan["agents"]
                .as_array_mut()
                .unwrap()
                .insert(0, hire()["plan"]["agents"][0].take());
        } else {
            plan = hire()["plan"].take();
        }
        let revise = |card: &Value| {
            json!({"proposal_id":id,"version":card["version"],
            "digest":card["digest"],"plan":plan})
        };
        let reply = Box::pin(propose(
            &f.state,
            &f.chat,
            "revise_workspace",
            &revise(&card),
        ))
        .await
        .unwrap();
        let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
        assert_eq!(card["plan"]["agents"][0]["instructions"], SAVED, "{field}");
        assert_eq!(card["confirm_team"], false);
        assert_eq!(reply["saved_instructions_offered"], json!(["writer"]));
        assert!(!reply.to_string().contains("checklist"));
        let mut card = card;
        for choice in [None, Some("Use the revised outline."), Some("")] {
            if let Some(value) = choice {
                let mut edit_plan = card["plan"].clone();
                edit_plan["agents"][0]["instructions"] = json!(value);
                card = signed(&f, person, id, edit(&card, edit_plan))
                    .await
                    .unwrap();
            }
            let reply = Box::pin(propose(
                &f.state,
                &f.chat,
                "revise_workspace",
                &revise(&card),
            ))
            .await
            .unwrap();
            card = signed(&f, person, id, Request::Read(None)).await.unwrap();
            let expected = choice.unwrap_or(SAVED);
            assert_eq!(
                card["plan"]["agents"][0]["instructions"].as_str(),
                (!expected.is_empty()).then_some(expected)
            );
            assert_eq!(
                reply.get("saved_instructions_offered").is_some(),
                choice.is_none()
            );
        }
    }
}

#[tokio::test]
async fn template_revisions_report_the_saved_offer_without_repeating_its_text() {
    use crate::services::assistant_workspaces::setup::tests::flag;
    let (f, person) = fixture().await;
    flag(&f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, true).await;
    let content = json!({"plan":{"name":"Studio","key_prefix":"ST","coordinator":"chief",
        "agents":[{"ref":"chief","kind":"nyxbot","title":"Lead","job":"Coordinate"},
            {"ref":"writer","kind":"specialist","title":"Writer","job":"Write","instructions":SAVED},
            {"ref":"reader","kind":"specialist","title":"Reader","job":"Read","instructions":"x ".repeat(4001)}],
        "departments":[]}});
    let preview = template(&f, person, json!({"action":"preview","content":content}))
        .await
        .unwrap();
    let saved = template(&f, person, save_template(&preview)).await.unwrap();
    let draft = Box::pin(propose(
        &f.state,
        &f.chat,
        "draft_workspace",
        &json!({"template_id":saved["template_id"],"version":1}),
    ))
    .await
    .unwrap();
    let id = proposal_id(&draft);
    let mut card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    let mut plan = card["plan"].clone();
    plan.as_object_mut().unwrap().remove("goal");
    plan["agents"][1]["kind"] = json!("new_specialist");
    plan["agents"][1]["name"] = json!("Writer");
    plan["agents"][2]["kind"] = json!("new_specialist");
    plan["agents"][2]["name"] = json!("Reader");
    for _ in 0..2 {
        let args = json!({"proposal_id":id,"version":card["version"],
            "digest":card["digest"],"plan":plan});
        let reply = Box::pin(propose(&f.state, &f.chat, "revise_workspace", &args))
            .await
            .unwrap();
        assert_eq!(reply["saved_instructions_offered"], json!(["writer"]));
        assert_eq!(reply["saved_instructions_too_long"], json!(["reader"]));
        assert!(!reply.to_string().contains("checklist"));
        card = signed(&f, person, id, Request::Read(None)).await.unwrap();
        assert_eq!(card["plan"]["agents"][1]["instructions"], SAVED);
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
    let mut plan = card["plan"].clone();
    plan["agents"][2]["instructions"] = json!("Read each heading.");
    plan["agents"][1]["ref"] = json!("author");
    plan["agents"][2]["ref"] = json!("proofreader");
    plan["agents"][2]["name"] = json!("Proofreader");
    plan["agents"].as_array_mut().unwrap().swap(1, 2);
    let card = signed(&f, person, id, edit(&card, plan)).await.unwrap();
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
    assert_eq!(rows.count_documents(scope.clone()).await.unwrap(), 2);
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
    let head = store::current(db, &f.owner, id).await.unwrap();
    let history = db
        .collection::<Proposal>(COLLECTION_NAME)
        .find_one(doc! {"user_id":&f.owner,"phase":"proposal","proposal_id":{"$regex":"^role-"}})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(history.expires_at, head.expires_at);
    assert!(
        store::open_intent(&f.state, &history)
            .await
            .unwrap()
            .is_array()
    );
    for version in 1..=head.generation {
        let (row, payload) = store::open(&f.state, &head, version).await.unwrap();
        assert_eq!(store::digest(&row, &payload), row.digest);
        assert_eq!(
            payload["template"]["plan"]["agents"][1]["instructions"],
            text
        );
        if version > 1 {
            let index = if version == head.generation { 2 } else { 1 };
            assert_eq!(payload["plan"]["agents"][index]["instructions"], text);
        }
    }
    guild::registration::withdraw(
        &f.state,
        &test_auth_user(&f.owner),
        &writer.id,
        share.workspace_id.clone().try_into().unwrap(),
        share.generation,
    )
    .await
    .unwrap();
    assert_eq!(rows.count_documents(scope.clone()).await.unwrap(), 1);
    for version in 1..=head.generation {
        let (_, payload) = store::open(&f.state, &head, version).await.unwrap();
        assert_eq!(payload["template"]["plan"]["agents"][1]["instructions"], "");
        assert!(!payload.to_string().contains("checklist"));
    }
    let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(
        card["plan"]["agents"][1]["instructions"],
        "Read each heading."
    );
    guild::registration::departed(db, &f.owner, &share.workspace_id.try_into().unwrap())
        .await
        .unwrap();
    assert_eq!(rows.count_documents(scope).await.unwrap(), 0);
    for version in 1..=head.generation {
        let (_, payload) = store::open(&f.state, &head, version).await.unwrap();
        assert_eq!(payload["template"]["plan"]["agents"][2]["instructions"], "");
        for agent in payload["plan"]["agents"].as_array().unwrap() {
            assert!(agent.get("instructions").is_none());
        }
    }
}

#[tokio::test]
async fn owner_wording_survives_a_job_change_and_return() {
    let (f, person, _server) = Box::pin(writer_vacancy()).await;
    for choice in ["Use the short outline.", ""] {
        let draft = Box::pin(propose(
            &f.state,
            &f.chat,
            "draft_workspace",
            &json!({"plan":hire()["plan"]}),
        ))
        .await
        .unwrap();
        let id = proposal_id(&draft);
        let card = signed(&f, person, id, Request::Read(None)).await.unwrap();
        let mut plan = card["plan"].clone();
        plan["agents"][0]["instructions"] = json!(choice);
        let mut card = signed(&f, person, id, edit(&card, plan)).await.unwrap();
        for job in ["Draft copy", "Write copy"] {
            let mut plan = hire()["plan"].take();
            plan["agents"][0]["job"] = json!(job);
            card = role_skills::revise(&f, person, &card, plan).await;
            assert_eq!(
                card["plan"]["agents"][0]["instructions"].as_str(),
                (!choice.is_empty()).then_some(choice)
            );
        }
    }
}

#[tokio::test]
async fn second_vacancy_gets_its_saved_skills_when_first_matched() {
    use crate::services::{
        assistant_skill_authoring::tests::setup_ornn, assistant_workspaces::setup::tests::flag,
    };
    let (mut f, person) = fixture().await;
    let (_server, records) = serve(&mut f).await;
    flag(&f, flags::WORKSPACE_TEMPLATES_FLAG_KEY, true).await;
    let catalog = setup_ornn(&f).await;
    let id = role_skills::ONE;
    role_skills::publish(&catalog, id, "2.0", &f.owner).await;
    let mut content = role_skills::saved_role("editing");
    content["plan"]["agents"].as_array_mut().unwrap().extend([
        json!({"ref":"lead","kind":"specialist","title":"Lead","job":"Lead"}),
        json!({"ref":"reader","kind":"specialist","title":"Reader","job":"Read"}),
    ]);
    content["plan"]["departments"] =
        json!([{"name":"Design","lead":"lead","agents":["writer","reader"]}]);
    let draft = role_skills::start(&f, person, content).await;
    let setup = proposal_id(&draft);
    let mut plan = draft["plan"].clone();
    plan["agents"][2]["kind"] = json!("new_specialist");
    plan["agents"][2]["name"] = json!("Lead");
    let card = signed(&f, person, setup, edit(&draft, plan)).await.unwrap();
    for agent in ["chief", "lead"] {
        signed(&f, person, setup, confirm(&card, agent))
            .await
            .unwrap();
    }
    signed(&f, person, setup, creation(&card, false))
        .await
        .unwrap();
    Box::pin(finish_hire(&f, setup)).await;
    {
        let mut r = records.lock().unwrap();
        r.place["entered"] = json!(true);
        r.place["role"] = json!("owner");
    }
    let mut plan = json!({"workspace_id":WS,"agents":[
        {"ref":"reader","kind":"new_specialist","job":"Read","name":"Reader","department_id":DESIGN}
    ]});
    let draft = Box::pin(propose(
        &f.state,
        &f.chat,
        "draft_workspace",
        &json!({"plan":plan}),
    ))
    .await
    .unwrap();
    plan["agents"]
        .as_array_mut()
        .unwrap()
        .push(hire()["plan"]["agents"][0].take());
    let card = role_skills::revise(&f, person, &draft, plan.clone()).await;
    assert_eq!(card["plan"]["agents"][1]["skill_ids"], json!([id]));
    plan["agents"][1]["name"] = json!("Reporter");
    let card = role_skills::revise(&f, person, &card, plan).await;
    assert_eq!(card["plan"]["agents"][1]["skill_ids"], json!([id]));
}

async fn check_replaced_roles(insert: bool) {
    let (mut f, person) = fixture().await;
    let (_server, _) = serve(&mut f).await;
    let mut plan = plan(&f.chat.agent_id);
    plan["departments"] = json!([]);
    plan["agents"][1]["instructions"] = json!("First wording");
    if !insert {
        plan["agents"].as_array_mut().unwrap().push(json!({"ref":"editor","kind":"new_specialist","name":"Editor","job":"Edit","instructions":"Second wording"}));
    }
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
    let agents = plan["agents"].as_array_mut().unwrap();
    agents.truncate(1);
    agents.extend([
        json!({"ref":"reader","kind":"new_specialist","name":"Reader","job":"Read","instructions":"Check headings"}),
        json!({"ref":"author","kind":"new_specialist","name":"Author","job":"Publish","instructions":"Verify sources"}),
    ]);
    let card = signed(&f, person, id, edit(&card, plan)).await.unwrap();
    for agent in card["plan"]["agents"].as_array().unwrap() {
        signed(&f, person, id, confirm_agent(&card, agent))
            .await
            .unwrap();
    }
    signed(&f, person, id, creation(&card, false))
        .await
        .unwrap();
    Box::pin(finish_hire(&f, id)).await;
    let first = signed(&f, person, id, Request::Read(Some(1)))
        .await
        .unwrap();
    assert!(!first.to_string().contains("wording"));
    let approved = signed(&f, person, id, Request::Read(None)).await.unwrap();
    assert_eq!(
        approved["plan"]["agents"][1]["instructions"],
        "Check headings"
    );
    assert_eq!(
        approved["plan"]["agents"][2]["instructions"],
        "Verify sources"
    );
}

#[tokio::test]
async fn reordered_replacements_keep_only_their_own_wording() {
    Box::pin(check_replaced_roles(false)).await
}

#[tokio::test]
async fn inserted_role_and_replacement_keep_only_their_own_wording() {
    Box::pin(check_replaced_roles(true)).await
}
