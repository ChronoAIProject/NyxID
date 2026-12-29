use super::*;
use crate::models::{assistant_acknowledgement as approvals, assistant_settings::AccessMode};
use crate::{
    models::{assistant_agent, workspace_cma_link},
    services::{
        assistant_authority_tests::Fixture,
        assistant_workspaces::{
            operations::cma::tests::{RUNTIME, Test},
            setup::tests::{directory_fixture, fixture, flag},
            tests::WS,
        },
    },
    test_utils::test_auth_user,
};

async fn ready(mode: AccessMode) -> (Fixture, AuthUser, Test) {
    let (mut f, person) = fixture().await;
    let ws = directory_fixture(&mut f).await;
    f.state.workspaces.as_mut().unwrap().cma_runtime =
        Some(guild_client::contract::ids::RuntimeId::try_from(RUNTIME.to_owned()).unwrap());
    let mut auth = test_auth_user(&f.owner);
    auth.session_id = Some(person.sid);
    flag(&f, flags::ASSISTANT_CMA_SANDBOXES_FLAG_KEY, true).await;
    let t = Test::with_session(f.state.clone(), auth.clone(), ws, true, true).await;
    let db = &f.state.db;
    db.collection::<Document>(assistant_agent::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&f.chat.agent_id},
            doc! {"$set":{"access_mode_override":bson::to_bson(&mode).unwrap()}},
        )
        .await
        .unwrap();
    db.collection::<Document>(crate::models::api_key::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&f.chat.api_key_id},
            doc! {"$set":{"allow_all_services":true}},
        )
        .await
        .unwrap();
    assert_eq!(
        acks::effective_access_mode(db, &f.chat).await.unwrap(),
        mode
    );
    (f, auth, t)
}

fn link() -> Value {
    json!({"agent_id":"agt_one","workspace_id":WS,"action":"link","preset":"guarded","days":7})
}
fn accept(v: &Value) -> Option<Accept> {
    Some(Accept {
        review: v["review"].as_str().unwrap().to_owned(),
    })
}

#[tokio::test]
async fn chat_checks_the_connection_before_claiming_and_connects_only_on_confirmation() {
    for role in ["member", "owner"] {
        let (f, auth, t) = Box::pin(ready(AccessMode::Nyxmode)).await;
        t.connection(role, json!([]), 200).await;
        let intent = Box::pin(propose(&f.state, &f.chat, "workspace_cma_link", &link()))
            .await
            .unwrap();
        let id = intent["acknowledgement_id"].as_str().unwrap();
        let view = Box::pin(review(&f.state, &auth, id, None)).await;
        assert!(t.puts().is_empty());
        assert_eq!(t.grants(), 0);
        if role == "member" {
            assert_eq!(
                view,
                Err(Error::Reason(
                    reqwest::StatusCode::FORBIDDEN,
                    "connection_admin"
                ))
            );
            // Connecting outside the chat leaves this card available to the member.
            let _connected = wiremock::Mock::given(wiremock::matchers::path(format!("/v1/workspaces/{WS}/runtimes")))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(json!({
                    "items":[{"runtime_id":RUNTIME,"delivery_state":"healthy","scopes":["agents_manage","work_perform"]}]
                })))
                .with_priority(1)
                .mount_as_scoped(&t._ws)
                .await;
            let view = Box::pin(review(&f.state, &auth, id, None)).await.unwrap();
            assert_eq!(view["connects"], false);
            Box::pin(review(&f.state, &auth, id, accept(&view)))
                .await
                .unwrap();
            assert!(t.puts().is_empty());
            assert_eq!(t.grants(), 1);
        } else {
            let view = view.unwrap();
            assert_eq!(view["can_confirm"], true);
            assert_eq!(view["connects"], true);
            Box::pin(review(&f.state, &auth, id, accept(&view)))
                .await
                .unwrap();
            assert_eq!(
                t.puts(),
                [json!({"scopes":["agents_manage","work_perform"]})]
            );
            assert_eq!(t.grants(), 1);
        }
    }
}

#[tokio::test]
async fn chat_inventory_and_owner_decision_bind_the_exact_proposal_in_every_mode() {
    for mode in [
        AccessMode::Nyxmode,
        AccessMode::Autopilot,
        AccessMode::AskEveryTime,
    ] {
        let (f, auth, t) = Box::pin(ready(mode)).await;
        let db = &f.state.db;
        let inventory = Box::pin(propose(
            &f.state,
            &f.chat,
            "workspace_cma_agents",
            &json!({}),
        ))
        .await
        .unwrap();
        assert_eq!(inventory["agents"][0]["preset"], "guarded");
        let mut bad = link();
        bad["days"] = json!(31);
        assert!(
            Box::pin(propose(&f.state, &f.chat, "workspace_cma_link", &bad))
                .await
                .is_err()
        );
        let intent = Box::pin(propose(&f.state, &f.chat, "workspace_cma_link", &link()))
            .await
            .unwrap();
        let id = intent["acknowledgement_id"].as_str().unwrap();
        let row = db
            .collection::<approvals::AssistantAcknowledgement>(approvals::COLLECTION_NAME)
            .find_one(doc! {"_id":id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.arguments_digest, Some(acks::arguments_digest(&link())));
        assert_eq!(row.status, "pending");
        assert_eq!(row.confirmation.unwrap().reason, "delegation");
        assert!(
            Box::pin(acks::decide(db, &f.owner, &f.row.id, id, true))
                .await
                .is_err()
        );
        let mut stranger = auth.clone();
        stranger.user_id = Uuid::new_v4();
        assert!(
            Box::pin(review(&f.state, &stranger, id, None))
                .await
                .is_err()
        );
        assert!(Box::pin(review(&f.state, &f.auth, id, None)).await.is_err());
        assert_eq!(t.owner_calls(), 0);
        let view = Box::pin(review(&f.state, &auth, id, None)).await.unwrap();
        assert_eq!(view["agent_name"], "Writer");
        assert_eq!(view["workspace_name"], "Team");
        assert!(view["can_confirm"].as_bool().unwrap());
        assert_eq!(
            Box::pin(review(
                &f.state,
                &auth,
                id,
                Some(Accept {
                    review: "f".repeat(64)
                })
            ))
            .await,
            Err(Error::Changed)
        );
        assert_eq!(t.grants(), 0);
        let answer = Box::pin(review(&f.state, &auth, id, accept(&view)))
            .await
            .unwrap();
        assert_eq!(answer["grant"]["state"], "active");
        assert_eq!(answer["grant"]["expires_at"], view["expires_at"]);
        assert!(
            Box::pin(review(&f.state, &auth, id, accept(&view)))
                .await
                .is_err()
        );
        let receipt = db
            .collection::<workspace_cma_link::Receipt>(workspace_cma_link::COLLECTION_NAME)
            .find_one(doc! {"user_id":&f.owner,"source_id":id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(answer["grant"]["grant_id"], receipt.grant_id);
        assert_eq!(t.grants(), 1);
    }
}

#[tokio::test]
async fn invite_only_workspace_requires_live_membership_before_consuming_a_personal_cma_card() {
    use wiremock::{Mock, ResponseTemplate, matchers::path};
    let (f, auth, t) = Box::pin(ready(AccessMode::Nyxmode)).await;
    let _workspace = Mock::given(path(format!("/v1/workspaces/{WS}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":WS,"name":"Design","state":"active","revision":1,
            "owner":{"type":"organization","id":Uuid::new_v4()},"organization_access":"invite_only"
        })))
        .with_priority(1)
        .mount_as_scoped(&t._ws)
        .await;
    let intent = Box::pin(propose(&f.state, &f.chat, "workspace_cma_link", &link()))
        .await
        .unwrap();
    let id = intent["acknowledgement_id"].as_str().unwrap();
    let view = Box::pin(review(&f.state, &auth, id, None)).await.unwrap();
    assert_eq!(view["workspace_name"], "Design");
    // One answer whose role changes. Dropping a scoped mock with a priority
    // removes another one, because wiremock sorts its mocks after it has
    // handed out their positions.
    let role = std::sync::Arc::new(std::sync::Mutex::new(None));
    let (me, owner) = (role.clone(), f.owner.clone());
    Mock::given(path("/v1/me"))
        .respond_with(move |_: &wiremock::Request| {
            let role: Option<&str> = *me.lock().unwrap();
            let memberships: Vec<_> = role
                .map(|role| {
                    json!({"workspace_id":WS, "role":role,
                    "member_id":"mem_00000000000000000000000000"})
                })
                .into_iter()
                .collect();
            ResponseTemplate::new(200).set_body_json(json!({
                "subject":owner,"person_present":true,"memberships":memberships
            }))
        })
        .with_priority(1)
        .mount(&t._ws)
        .await;
    for outside in [None, Some("viewer")] {
        *role.lock().unwrap() = outside;
        assert_eq!(
            Box::pin(review(&f.state, &auth, id, accept(&view))).await,
            Err(Error::Refused)
        );
        assert_eq!(t.grants(), 0);
    }
    *role.lock().unwrap() = Some("member");
    t.future_mapping(true);
    let unknown = Box::pin(review(&f.state, &auth, id, None)).await.unwrap();
    assert_eq!(unknown["can_confirm"], false);
    assert_eq!(
        Box::pin(review(&f.state, &auth, id, accept(&unknown))).await,
        Err(Error::Changed)
    );
    t.future_mapping(false);
    // The same decision remains available to the invited member.
    let granted = Box::pin(review(&f.state, &auth, id, accept(&view)))
        .await
        .unwrap();
    assert_eq!(granted["grant"]["access"], "owner");
    assert_eq!(t.grants(), 1);
}

#[tokio::test]
async fn ending_needs_one_owner_click_or_the_normal_ask_decision() {
    for mode in [
        AccessMode::Autopilot,
        AccessMode::Nyxmode,
        AccessMode::AskEveryTime,
    ] {
        let (f, auth, t) = Box::pin(ready(mode)).await;
        let db = &f.state.db;
        let intent = Box::pin(propose(&f.state, &f.chat, "workspace_cma_link", &link()))
            .await
            .unwrap();
        let id = intent["acknowledgement_id"].as_str().unwrap();
        let v = Box::pin(review(&f.state, &auth, id, None)).await.unwrap();
        Box::pin(review(&f.state, &auth, id, accept(&v)))
            .await
            .unwrap();
        for action in ["stop", "unlink"] {
            // The owner can still withdraw an active grant with unfamiliar access,
            // and unlink an active mapping even when the grant status is unfamiliar.
            if action == "stop" {
                t.grant_field("access", "future");
            } else if mode != AccessMode::Autopilot {
                t.grant_field("state", "future");
            }
            let args = json!({"agent_id":"agt_one","workspace_id":WS,"action":action});
            let intent = Box::pin(propose(&f.state, &f.chat, "workspace_cma_end", &args))
                .await
                .unwrap();
            let button_id = intent::button(db, &f.owner, &f.row.id, intent::Kind::End)
                .await
                .unwrap();
            let id = if mode == AccessMode::AskEveryTime {
                assert!(button_id.is_none());
                intent["acknowledgement_id"].as_str().unwrap()
            } else {
                assert!(intent.get("acknowledgement_id").is_none());
                assert_eq!(intent["button_id"], button_id.as_deref().unwrap());
                intent["button_id"].as_str().unwrap()
            };
            let view = Box::pin(review(&f.state, &auth, id, None)).await.unwrap();
            assert_eq!(view["unavailable"], true);
            assert_eq!(view["can_confirm"], true);
            assert!(view["active_until"].is_null());
            if action == "unlink" {
                assert_eq!(view["stopping"], true);
            }
            assert_eq!(view["action"], action);
            assert_eq!(view["button"], mode != AccessMode::AskEveryTime);
            let result = Box::pin(review(&f.state, &auth, id, accept(&view)))
                .await
                .unwrap();
            if action == "stop" {
                assert_eq!(result["grant"]["state"], "ended");
            } else {
                assert_eq!(result["share"]["state"], "cancelled");
            }
            assert!(
                intent::button(db, &f.owner, &f.row.id, intent::Kind::End)
                    .await
                    .unwrap()
                    .is_none()
            );
        }
        t.grant_field("access", "owner");
        t.grant_field("state", "ended");
        t.stopped();
        let mut renew = link();
        renew["action"] = json!("renew");
        let next = Box::pin(propose(&f.state, &f.chat, "workspace_cma_link", &renew))
            .await
            .unwrap();
        let id = next["acknowledgement_id"].as_str().unwrap();
        let view = Box::pin(review(&f.state, &auth, id, None)).await.unwrap();
        assert_eq!(view["action"], "link");
        let restored = Box::pin(review(&f.state, &auth, id, accept(&view)))
            .await
            .unwrap();
        assert_eq!(restored["grant"]["state"], "active");
        assert_eq!(t.grants(), 2);
    }
}

#[tokio::test]
async fn a_denial_or_disabled_inventory_cannot_grant_work() {
    let (f, auth, t) = Box::pin(ready(AccessMode::Autopilot)).await;
    let intent = Box::pin(propose(&f.state, &f.chat, "workspace_cma_link", &link()))
        .await
        .unwrap();
    let id = intent["acknowledgement_id"].as_str().unwrap();
    Box::pin(acks::decide(&f.state.db, &f.owner, &f.row.id, id, false))
        .await
        .unwrap();
    assert!(Box::pin(review(&f.state, &auth, id, None)).await.is_err());
    flag(&f, flags::WORKSPACE_CMA_FLAG_KEY, false).await;
    assert!(
        Box::pin(propose(
            &f.state,
            &f.chat,
            "workspace_cma_agents",
            &json!({})
        ))
        .await
        .is_err()
    );
    assert_eq!(t.owner_calls(), 0);
}

#[tokio::test]
async fn reviewed_team_waits_for_the_signed_owner_to_link_the_exact_cma_agent() {
    use crate::services::assistant_workspaces::setup::tests::{confirm, plan, proposal_id};
    use wiremock::{Mock, ResponseTemplate, matchers::path};
    let (f, auth, t) = Box::pin(ready(AccessMode::Nyxmode)).await;
    let person = Person::authenticated(&auth).unwrap();
    let db = &f.state.db;
    let inv = Box::pin(human(&f.state, person, "", Request::Inventory))
        .await
        .unwrap();
    assert_eq!(inv["cma_available"], true);
    assert!(
        inv["agents"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["kind"] == "cma" && a["id"] == "agt_one")
    );
    let mut team = plan(&f.chat.agent_id);
    team["agents"][1] = json!({"ref":"writer","kind":"cma","id":"agt_one","job":"Write"});
    let mut invalid = team.clone();
    invalid["agents"][1]["mode"] = json!("autopilot");
    assert!(
        Box::pin(propose(
            &f.state,
            &f.chat,
            "draft_workspace",
            &json!({"plan":invalid})
        ))
        .await
        .is_err()
    );
    let reference = Box::pin(propose(
        &f.state,
        &f.chat,
        "draft_workspace",
        &json!({"plan":team}),
    ))
    .await
    .unwrap();
    let id = proposal_id(&reference);
    for who in ["chief", "writer"] {
        let review = Box::pin(human(&f.state, person, id, confirm(&reference, who)))
            .await
            .unwrap();
        assert_eq!(review["agents"][1]["cma_preset"], "guarded");
        assert_eq!(review["agents"][1]["name"], "Writer");
        if who == "writer" {
            assert_eq!(review["can_approve"], true);
        }
    }
    assert_eq!(t.grants(), 0);
    let head = store::current(db, &f.owner, id).await.unwrap();
    let plan = serde_json::from_value(team).unwrap();
    let mut creation = apply::prepare(&head, &plan, person, false);
    let kinds: Vec<_> = creation
        .steps
        .iter()
        .filter(|s| s.index == Some(1))
        .map(|s| s.kind.as_str())
        .collect();
    assert_eq!(kinds, ["cma_permission", "cma_registration"]);
    creation.paused = true;
    creation.session_id.clear();
    creation.steps[0].result = Some(WS.into());
    let key = creation.steps[0].key.clone();
    store::save(
        &f.state,
        Actor::Human(person),
        &head,
        Write::Create(creation),
    )
    .await
    .unwrap();
    assert!(
        Box::pin(planning::decision(&f.state, &auth, id, 1, None))
            .await
            .is_err()
    );
    let _place=Mock::given(path(format!("/v1/workspaces/{WS}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "state":"active","id":WS,"name":"Studio","owner":{"type":"person","id":f.owner},
            "key_prefix":"ST","revision":1,"spend_unit":"credit","extensions":{"nyxid.ai/setup":key},
            "limits":{"period_seconds":86400,"max_runs_per_period":200}}))).with_priority(1).mount_as_scoped(&t._ws).await;
    let _member=Mock::given(path("/v1/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"subject":f.owner,"person_present":true,
            "memberships":[{"workspace_id":WS,"member_id":"mem_00000000000000000000000000","role":"owner"}]})))
        .with_priority(1).mount_as_scoped(&t._ws).await;
    assert!(
        Box::pin(planning::decision(&f.state, &f.auth, id, 1, None))
            .await
            .is_err()
    );
    assert!(
        Box::pin(planning::decision(&f.state, &auth, id, 0, None))
            .await
            .is_err()
    );
    t.connection("owner", json!([]), 200).await;
    let view = Box::pin(planning::decision(&f.state, &auth, id, 1, None))
        .await
        .unwrap();
    assert_eq!(view["connects"], true);
    t.unfamiliar_access(true);
    let untrusted = Box::pin(planning::decision(&f.state, &auth, id, 1, None))
        .await
        .unwrap();
    assert_eq!(untrusted["can_confirm"], false);
    assert!(untrusted["active_until"].is_null());
    let acknowledge = serde_json::from_value(json!({"review":untrusted["review"]})).unwrap();
    assert_eq!(
        Box::pin(planning::decision(
            &f.state,
            &auth,
            id,
            1,
            Some(acknowledge)
        ))
        .await,
        Err(Error::Changed)
    );
    t.unfamiliar_access(false);
    t.future_mapping(true);
    let unknown = Box::pin(planning::decision(&f.state, &auth, id, 1, None))
        .await
        .unwrap();
    assert_eq!(unknown["can_confirm"], false);
    assert!(unknown["active_until"].is_null());
    t.future_mapping(false);
    assert_eq!(view["workspace_name"], "Studio");
    assert_eq!(view["agent"], "agt_one");
    let choice = |review: &Value| {
        Some(
            serde_json::from_value(json!({"review":review,
        "expires_at":Utc::now()+chrono::Duration::days(2)}))
            .unwrap(),
        )
    };
    assert_eq!(
        Box::pin(planning::decision(
            &f.state,
            &auth,
            id,
            1,
            choice(&json!("old"))
        ))
        .await,
        Err(Error::Changed)
    );
    assert_eq!(t.grants(), 0);
    assert!(t.puts().is_empty());
    let grant = Box::pin(planning::decision(
        &f.state,
        &auth,
        id,
        1,
        choice(&view["review"]),
    ))
    .await
    .unwrap();
    assert_eq!(grant["linked"], true);
    assert_eq!(
        t.puts(),
        [json!({"scopes":["agents_manage","work_perform"]})]
    );
    let receipt = db
        .collection::<workspace_cma_link::Receipt>(workspace_cma_link::COLLECTION_NAME)
        .find_one(doc! {"user_id":&f.owner,"source_id":id})
        .await
        .unwrap()
        .unwrap();
    let run = store::current(db, &f.owner, id)
        .await
        .unwrap()
        .creation
        .unwrap();
    assert_eq!(
        apply::result(&run, "cma_permission", Some(1)),
        Some(receipt.share_id.as_str())
    );
    assert!(run.epoch > 0);
    assert!(apply::remote(&run, 1).is_none());
    assert!(
        Box::pin(planning::decision(
            &f.state,
            &auth,
            id,
            1,
            choice(&view["review"])
        ))
        .await
        .is_err()
    );
    assert_eq!(t.grants(), 1);
}

#[tokio::test]
async fn only_the_last_of_two_link_decisions_wakes_creation() {
    use crate::services::assistant_workspaces::setup::tests::plan;
    let (f, person) = Box::pin(fixture()).await;
    let db = &f.state.db;
    let mut head = store::initial(&f.chat).unwrap();
    head.approved_at = Some(Utc::now());
    let mut team = plan(&f.chat.agent_id);
    for (i, name) in ["chief", "writer"].into_iter().enumerate() {
        team["agents"][i] =
            json!({"kind":"cma","ref":name,"id":format!("agt_{name}"),"job":"Write"});
    }
    let mut run = apply::prepare(&head, &serde_json::from_value(team).unwrap(), person, false);
    run.paused = true;
    run.session_id.clear();
    run.steps[0].result = Some(WS.into());
    let slots: Vec<_> = run
        .steps
        .iter()
        .enumerate()
        .filter_map(|(index, step)| (step.kind == "cma_permission").then_some(index))
        .collect();
    assert_eq!(slots.len(), 2);
    head.creation = Some(run);
    db.collection::<Proposal>(COLLECTION_NAME)
        .insert_one(&head)
        .await
        .unwrap();
    let mut fence = apply::identity(&head);
    fence.extend(doc! {"creation.epoch":0_i64,"creation.paused":true,"creation.stopped":false});
    let (one, two) = tokio::join!(
        planning::record(db, person, &fence, "share_one", slots[0]),
        planning::record(db, person, &fence, "share_two", slots[1])
    );
    assert_ne!(one.unwrap(), two.unwrap());
    let run = store::current(db, &f.owner, &head.id)
        .await
        .unwrap()
        .creation
        .unwrap();
    assert!(!run.paused);
    assert_eq!(run.epoch, 1);
    assert_eq!(
        apply::result(&run, "cma_permission", Some(0)),
        Some("share_one")
    );
    assert_eq!(
        apply::result(&run, "cma_permission", Some(1)),
        Some("share_two")
    );
    assert!(
        planning::record(db, person, &fence, "repeat", slots[0])
            .await
            .is_err()
    );
}
