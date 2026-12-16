use super::registry::Download;
use super::*;

async fn archive_refusals(chain: &Chain, turn: &Turn, published: &Published) {
    chain.read_files(turn, published).await;
    for (mode, reason, error, code) in [
        (Download::Denied, "ornn_principal_denied", "forbidden", 1002),
        (
            Download::Corrupt,
            "pinned_version_mismatch",
            "validation_error",
            1008,
        ),
    ] {
        chain.registry.set_download(mode);
        let before = chain.registry.count().await;
        let refusal = chain
            .read(turn, json!({"skill":published.pin.skill_id}), true)
            .await;
        assert_eq!(refusal["details"]["reason"], reason);
        assert_error(&refusal, error, code);
        chain
            .registry
            .assert_download(before, published, &chain.f, &chain.connection.marker)
            .await;
        chain.assert_pin(published).await;
    }
    chain.registry.set_download(Download::Valid);
    chain.read_files(turn, published).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn runtime_read_preserves_connection_acl_and_archive_refusals() {
    Box::pin(async {
        let chain = Chain::personal("runtime_chain_archive").await;
        let (published, turn) = chain.initial().await;
        archive_refusals(&chain, &turn, &published).await;
        chain.close().await;
        let org = super::org::OrgChain::new("runtime_chain_org_archive").await;
        archive_refusals(&org.specialist, &org.turn, &org.published).await;
        let chain = &org.specialist;
        let services = chain
            .f
            .state
            .db
            .collection::<bson::Document>(crate::models::user_service::COLLECTION_NAME);
        services
            .update_one(
                doc! {"_id":&chain.connection.id},
                doc! {"$set":{"is_active":false}},
            )
            .await
            .unwrap();
        let before = chain.registry.count().await;
        let refusal = chain
            .read(&org.turn, json!({"skill":org.published.pin.skill_id}), true)
            .await;
        assert_eq!(refusal["details"]["reason"], "owner_connection_unavailable");
        assert_error(&refusal, "forbidden", 1002);
        assert_eq!(chain.registry.count().await, before);
        services
            .update_one(
                doc! {"_id":&chain.connection.id},
                doc! {"$set":{"is_active":true}},
            )
            .await
            .unwrap();
        chain.read_files(&org.turn, &org.published).await;
        org.org.revoke(&org.org.member).await;
        let before = chain.registry.count().await;
        let refusal = chain
            .read(&org.turn, json!({"skill":org.published.pin.skill_id}), true)
            .await;
        assert_error(&refusal, "not_found", 1003);
        assert_eq!(chain.registry.count().await, before);
        org.close().await;
    })
    .await;
}

#[tokio::test]
async fn unapproved_publication_cannot_enable_next_turn_read() {
    Box::pin(async {
        for case in ["pending", "denied", "expired"] {
            let chain = Chain::personal(&format!("runtime_chain_{case}_draft")).await;
            let first = chain.current().await;
            let (_, card) = chain
                .draft(&first, authored::input(&chain.f.chat.agent_id))
                .await;
            let id = Uuid::new_v4().to_string();
            match case {
                "pending" => {
                    let other = Uuid::new_v4().to_string();
                    chain
                        .f
                        .state
                        .db
                        .collection::<crate::models::user::User>(
                            crate::models::user::COLLECTION_NAME,
                        )
                        .insert_one(crate::test_utils::test_user(
                            &other,
                            crate::models::user::UserType::Person,
                        ))
                        .await
                        .unwrap();
                    fixture::reviewed(&chain.f.state, &other).await;
                    let Err(error) = chain.decide(&card, &other, "allow").await else {
                        panic!("different user must not decide the card");
                    };
                    assert_eq!(error.error_key(), "not_found");
                    assert_eq!(error.error_code(), 1003);
                }
                "denied" => {
                    assert_eq!(
                        chain.decide(&card, &chain.f.owner, "deny").await.unwrap()["status"],
                        "denied"
                    );
                }
                "expired" => {
                    chain
                        .f
                        .state
                        .db
                        .collection::<bson::Document>(
                            crate::models::assistant_acknowledgement::COLLECTION_NAME,
                        )
                        .update_one(
                            doc! {"_id":&card.id},
                            doc! {"$set":{"expires_at":bson::DateTime::from_millis(0)}},
                        )
                        .await
                        .unwrap();
                    let Err(error) = chain.decide(&card, &chain.f.owner, "allow").await else {
                        panic!("expired card must not publish");
                    };
                    assert_eq!(error.error_key(), "conflict");
                    assert_eq!(error.error_code(), 1004);
                }
                _ => unreachable!(),
            }
            let current = agent(&chain.f, &chain.f.chat.agent_id).await;
            assert!(current.skills.is_empty());
            assert_eq!(current.skills_revision, 0);
            assert_eq!(chain.registry.writes().await, 0);
            chain.f.finish_turn(&first.row).await;
            let next = chain.next(&first).await;
            super::authority::unbound(&chain, &next, &id).await;
            chain.close().await;
        }
    })
    .await;
}
