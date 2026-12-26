use super::*;
use crate::{
    models::{assistant_agent, workspace_cma_link},
    services::{
        assistant_authority_tests::Fixture,
        assistant_workspaces::{
            operations::cma::tests::Test,
            setup::tests::{directory_fixture, fixture, flag},
            tests::WS,
        },
    },
    test_utils::test_auth_user,
};

async fn ready(mode: AccessMode) -> (Fixture, AuthUser, Test) {
    let (mut f, person) = fixture().await;
    let ws = directory_fixture(&mut f).await;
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
            let args = json!({"agent_id":"agt_one","workspace_id":WS,"action":action});
            let intent = Box::pin(propose(&f.state, &f.chat, "workspace_cma_end", &args))
                .await
                .unwrap();
            let button_id = button(db, &f.owner, &f.row.id).await.unwrap();
            let id = if mode == AccessMode::AskEveryTime {
                assert!(button_id.is_none());
                intent["acknowledgement_id"].as_str().unwrap()
            } else {
                assert!(intent.get("acknowledgement_id").is_none());
                assert_eq!(intent["button_id"], button_id.as_deref().unwrap());
                intent["button_id"].as_str().unwrap()
            };
            let view = Box::pin(review(&f.state, &auth, id, None)).await.unwrap();
            let view = if action == "unlink" {
                assert_eq!(view["stopping"], true);
                assert_eq!(view["can_confirm"], false);
                t.stopped();
                Box::pin(review(&f.state, &auth, id, None)).await.unwrap()
            } else {
                view
            };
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
            assert!(button(db, &f.owner, &f.row.id).await.unwrap().is_none());
        }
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
