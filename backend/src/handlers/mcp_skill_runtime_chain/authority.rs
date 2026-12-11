use super::*;
use crate::models::{
    agent_operation_scope::{AgentOperationScope, ScopedOperation},
    downstream_service::ProxyOperationRule,
};
use std::collections::BTreeMap;

async fn scope(chain: &Chain, operations: Vec<ScopedOperation>) {
    let scopes = BTreeMap::from([(
        chain.catalog.id.clone(),
        AgentOperationScope {
            revision: 1,
            catalog_service_id: Some(chain.catalog.id.clone()),
            operations,
        },
    )]);
    chain
        .f
        .state
        .db
        .collection::<bson::Document>(AGENTS)
        .update_one(
            doc! {"_id":&chain.f.chat.agent_id},
            doc! {"$set":{"operation_scopes":bson::to_bson(&scopes).unwrap()}},
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn owner_preview_does_not_override_runtime_operation_denial() {
    Box::pin(async {
        let chain = Chain::personal("runtime_chain_preview").await;
        let (published, turn) = chain.initial().await;
        scope(
            &chain,
            vec![ScopedOperation {
                rule: ProxyOperationRule {
                    method: "GET".into(),
                    path_template: published.download_path(),
                    ..Default::default()
                },
                ..Default::default()
            }],
        )
        .await;
        chain.read_files(&turn, &published).await;
        super::personal::ordinary_access_denied(&chain, &turn, &published).await;
        scope(&chain, vec![]).await;
        let Json(preview) = Box::pin(crate::handlers::agent_skills::preview_attached(
            axum::extract::State(chain.f.state.clone()),
            test_auth_user(&chain.f.owner),
            axum::extract::Path((
                chain.f.chat.agent_id.clone(),
                published.pin.skill_id.clone(),
            )),
        ))
        .await
        .unwrap();
        assert!(preview.readable);
        assert_eq!(preview.version, published.pin.version);
        assert_eq!(preview.sha256, published.pin.sha256);
        let before = chain.registry.count().await;
        let active = turn;
        let refusal = chain
            .read(&active, json!({"skill":published.pin.skill_id}), true)
            .await;
        // docs/AGENT_SKILLS.md:70 preserves forbidden/1002 for access failures.
        assert_eq!(refusal["error"], "forbidden");
        assert_eq!(refusal["error_code"], 1002);
        assert_no_body(&refusal);
        chain.f.finish_turn(&active.row).await;
        let next = chain.next(&active).await;
        let refusal = chain
            .read(&next, json!({"skill":published.pin.skill_id}), true)
            .await;
        assert_eq!(refusal["error"], "forbidden");
        assert_eq!(refusal["error_code"], 1002);
        assert_no_body(&refusal);
        assert_eq!(chain.registry.count().await, before);
        chain.close().await;
    })
    .await;
}

pub(super) async fn unbound(chain: &Chain, turn: &Turn, id: &str) {
    let before = chain.registry.count().await;
    let refusal = chain.read(turn, json!({"skill":id}), true).await;
    assert_error(&refusal, "forbidden", 1002);
    assert_eq!(refusal["details"]["reason"], "skill_not_bound");
    assert_no_body(&refusal);
    assert_eq!(chain.registry.count().await, before);
}

#[tokio::test]
async fn runtime_read_requires_current_pin_and_live_specialist_authority() {
    Box::pin(async {
        for case in [
            "unknown",
            "disabled",
            "removed",
            "same_owner",
            "other_owner",
            "ended",
            "revoked",
        ] {
            let chain = Chain::personal(&format!("runtime_chain_{case}")).await;
            let (published, turn) = chain.initial().await;
            chain.read_files(&turn, &published).await;
            let before = chain.registry.count().await;
            let id = &published.pin.skill_id;
            match case {
                "unknown" => unbound(&chain, &turn, &Uuid::new_v4().to_string()).await,
                "disabled" | "removed" => {
                    let set = if case == "disabled" {
                        doc! {"skills.0.disabled":true}
                    } else {
                        doc! {"skills":[]}
                    };
                    chain
                        .f
                        .state
                        .db
                        .collection::<bson::Document>(AGENTS)
                        .update_one(doc! {"_id": &chain.f.chat.agent_id}, doc! {"$set": set})
                        .await
                        .unwrap();
                    unbound(&chain, &turn, id).await;
                }
                "same_owner" | "other_owner" => {
                    let owner = if case == "same_owner" {
                        chain.f.owner.clone()
                    } else {
                        let id = Uuid::new_v4().to_string();
                        chain
                            .f
                            .state
                            .db
                            .collection::<crate::models::user::User>(
                                crate::models::user::COLLECTION_NAME,
                            )
                            .insert_one(crate::test_utils::test_user(
                                &id,
                                crate::models::user::UserType::Person,
                            ))
                            .await
                            .unwrap();
                        id
                    };
                    let other =
                        super::fixture::specialist(&chain.f.state, &owner, "other-reader").await;
                    let auth = authenticate_id(&other, &other.row.id).await;
                    let refusal = result(
                        call(&other, &auth, "nyxid__skill_read", json!({"skill":id})).await,
                        true,
                    )
                    .await;
                    assert_error(&refusal, "forbidden", 1002);
                    assert_eq!(refusal["details"]["reason"], "skill_not_bound");
                    assert_no_body(&refusal);
                }
                "ended" => {
                    chain.f.finish_turn(&turn.row).await;
                    let response = call(
                        &chain.f,
                        &turn.auth,
                        "nyxid__skill_read",
                        json!({"skill":id}),
                    )
                    .await;
                    let bytes = axum::body::to_bytes(response.into_body(), 4096)
                        .await
                        .unwrap();
                    let envelope: Value = serde_json::from_slice(&bytes).unwrap();
                    assert_eq!(envelope["error"]["code"], -32603);
                    assert_eq!(
                        envelope["error"]["message"],
                        "Assistant turn is no longer active"
                    );
                    assert!(envelope.get("result").is_none());
                }
                "revoked" => {
                    chain
                        .f
                        .state
                        .db
                        .collection::<bson::Document>(crate::models::api_key::COLLECTION_NAME)
                        .update_one(
                            doc! {"_id":&turn.row.credential_api_key_id},
                            doc! {"$set":{"is_active":false}},
                        )
                        .await
                        .unwrap();
                    let refusal = chain.read(&turn, json!({"skill":id}), true).await;
                    assert_error(&refusal, "forbidden", 1002);
                }
                _ => unreachable!(),
            }
            assert_eq!(chain.registry.count().await, before);
            chain.close().await;
        }
    })
    .await;
}
