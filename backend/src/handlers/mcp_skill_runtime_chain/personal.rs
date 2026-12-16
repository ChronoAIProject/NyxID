use super::*;
use tower::ServiceExt;

pub(super) async fn ordinary_access_denied(chain: &Chain, turn: &Turn, published: &Published) {
    let before = chain.registry.count().await;
    let credential = credentials::load_for_conversation(
        &chain.f.state.db,
        &chain.f.state.encryption_keys,
        &chain.f.owner,
        &turn.row.id,
    )
    .await
    .unwrap()
    .unwrap();
    let (_, private) = crate::routes::build_router_with_state(chain.f.state.clone());
    let response = Box::pin(
        private.with_state(chain.f.state.clone()).oneshot(
            axum::http::Request::builder()
                .uri(format!(
                    "/api/v1/proxy/{}{}",
                    chain.connection.id,
                    published.download_path()
                ))
                .header("x-api-key", credential.raw_key.as_str())
                .body(axum::body::Body::empty())
                .unwrap(),
        ),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), axum::http::StatusCode::FORBIDDEN);
    let search = result(
        call(
            &chain.f,
            &turn.auth,
            "nyxid__search_agent_skills",
            json!({"query":"weekly review","page":1}),
        )
        .await,
        true,
    )
    .await;
    assert_eq!(search["error"], "orchestrator_only");
    assert_no_body(&search);
    assert_eq!(chain.registry.count().await, before);
}

#[tokio::test]
async fn personal_publication_reads_exact_pin_in_next_restricted_turn() {
    Box::pin(async {
        let chain = Chain::personal("runtime_chain_personal").await;
        let (published, next) = chain.initial().await;
        assert!(published.markdown.contains("Check outstanding work."));
        chain.read_files(&next, &published).await;
        ordinary_access_denied(&chain, &next, &published).await;
        chain.close().await;
    })
    .await;
}

#[tokio::test]
async fn republished_skill_reads_new_pin_on_following_turn() {
    Box::pin(async {
        use wiremock::{
            Mock, ResponseTemplate,
            matchers::{method, path},
        };
        let chain = Chain::personal("runtime_chain_republish").await;
        let (old, next) = chain.initial().await;
        let source = chain.read_files(&next, &old).await;
        chain.f.finish_turn(&next.row).await;
        let id = &old.pin.skill_id;
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/skills/{id}/versions")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"data":{"items":[{"version":old.pin.version}]}})),
            )
            .mount(&chain.registry.server)
            .await;
        let mut improvement = authored::input(&chain.f.chat.agent_id);
        improvement["base_skill"] = json!({"skill_id":id,"version":old.pin.version});
        improvement["skill_md"] = json!(
            "# Improved weekly review\n1. Review completed work.\n2. Summarize the evidence."
        );
        // Inspecting source metadata and the latest version requires the
        // owner's ordinary registry access. Keep the reader specialist restricted.
        let owner_row: AssistantConversation = chain
            .f
            .state
            .db
            .collection(crate::models::assistant_conversation::COLLECTION_NAME)
            .find_one(doc! {"_id": &chain.f.nyxbot_thread})
            .await
            .unwrap()
            .unwrap();
        let authority = authenticate_id(&chain.f, &owner_row.id).await;
        assert!(authority.chat.as_ref().unwrap().is_orchestrator());
        let owner_turn = Turn {
            row: owner_row,
            auth: authority,
        };
        let (proposal, card) = chain.draft(&owner_turn, improvement).await;
        let new = chain.publish(&proposal, &card, id, "PUT").await;
        assert_eq!(new.revision, 2);
        assert_ne!(new.pin.version, old.pin.version);
        assert_ne!(new.pin.sha256, old.pin.sha256);
        assert!(new.markdown.contains("Review completed work."));
        assert!(!new.markdown.contains("Check outstanding work."));
        Mock::given(method("GET"))
            .and(path(format!("/api/v1/skills/{id}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"data":{"guid":id,"version":"99.0","skillHash":"f".repeat(64)}}),
            ))
            .mount(&chain.registry.server)
            .await;
        let final_turn = chain.next(&next).await;
        chain.read_files(&final_turn, &new).await;
        let refusal = chain
            .read(
                &final_turn,
                json!({"skill":id,"path":"SKILL.md","offset":0,"source_fingerprint":source}),
                true,
            )
            .await;
        assert_eq!(refusal["details"]["reason"], "source_changed");
        assert_error(&refusal, "conflict", 1004);
        assert_eq!(refusal["details"]["complete"], false);
        assert_eq!(refusal["details"]["restart_required"], true);
        assert_eq!(refusal["details"]["next_offset"], 0);
        chain.assert_pin(&new).await;
        chain.close().await;
    })
    .await;
}
