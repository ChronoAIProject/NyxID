use super::*;
use crate::{
    handlers::admin_ownership as api,
    models::{
        audit_log, org_membership,
        ownership_transfer::{PENDING_COLLECTION_NAME as OFFERS, PendingTransfer},
    },
    mw::auth::{AuthMethod, AuthUser},
    services::{
        api_key_mutation_service::TransactionCollisionHook, audit_chain_service, audit_service,
        notification_service::DECISION_NOTICES, security_readiness_service as readiness,
    },
    test_utils::test_auth_user as human,
};
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};

async fn offer(f: &Fixture, actor: AuthUser, destination: &str) -> PendingTransfer {
    readiness::ready_test_replica(&f.db).await;
    let state = test_utils::test_app_state(f.db.clone());
    let path = || Path((ResourceKind::Service, f.service.id.clone()));
    let Json(review) = Box::pin(api::preview(
        State(state.clone()),
        actor.clone(),
        path(),
        Json(api::PreviewRequest {
            new_owner_user_id: destination.into(),
            include_memory: None,
        }),
    ))
    .await
    .unwrap();
    let request = Uuid::new_v4().to_string();
    let _ = Box::pin(api::transfer(
        State(state),
        actor,
        path(),
        Json(api::TransferRequest {
            new_owner_user_id: destination.into(),
            include_memory: None,
            expected_version: review.version,
            request_id: request.clone(),
        }),
    ))
    .await
    .unwrap();
    f.db.collection::<PendingTransfer>(OFFERS)
        .find_one(doc! {"_id":request})
        .await
        .unwrap()
        .unwrap()
}

async fn sent(f: &Fixture, actor: AuthUser) -> Vec<serde_json::Value> {
    let Json(rows) = api::outgoing(
        State(test_utils::test_app_state(f.db.clone())),
        actor,
        Query(Default::default()),
    )
    .await
    .unwrap();
    rows.items
        .into_iter()
        .map(|row| serde_json::to_value(row).unwrap())
        .collect()
}

async fn member(f: &Fixture, org: &str, restricted: bool) -> String {
    let id = Uuid::new_v4().to_string();
    f.db.collection::<User>(USERS)
        .insert_one(test_utils::test_user(&id, UserType::Person))
        .await
        .unwrap();
    f.db.collection::<org_membership::OrgMembership>(org_membership::COLLECTION_NAME)
        .insert_one(test_utils::test_membership(
            org,
            &id,
            OrgRole::Admin,
            restricted.then(Vec::new),
        ))
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn person_declines_once_and_only_owner_metadata_enters_the_chain() {
    let f = fixture("consent_decline").await;
    let row = offer(&f, human(&f.owner), &f.admin).await;
    let state = || State(test_utils::test_app_state(f.db.clone()));
    let id = || Path(row.invitation_id.clone());
    assert_eq!(
        api::decline(state(), human(&f.owner), id())
            .await
            .unwrap_err()
            .status_code(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        api::withdraw(state(), human(&f.admin), id())
            .await
            .unwrap_err()
            .status_code(),
        StatusCode::NOT_FOUND
    );
    assert!(sent(&f, human(&f.admin)).await.is_empty());
    let list = sent(&f, human(&f.owner)).await;
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["invitation_id"], row.invitation_id);
    assert_eq!(list[0].as_object().unwrap().len(), 7);
    for _ in 0..2 {
        let Json(result) = api::decline(state(), human(&f.admin), id()).await.unwrap();
        assert_eq!(serde_json::to_value(result).unwrap()["outcome"], "declined");
    }
    assert_eq!(
        api::withdraw(state(), human(&f.owner), id())
            .await
            .unwrap_err()
            .status_code(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        Box::pin(api::accept(state(), human(&f.admin), id(), None))
            .await
            .unwrap_err()
            .status_code(),
        StatusCode::CONFLICT
    );
    assert!(sent(&f, human(&f.owner)).await.is_empty());
    assert!(consent::incoming(&f.db, &f.admin).await.unwrap().is_empty());
    let events = f.db.collection::<Document>(audit_log::COLLECTION_NAME);
    assert_eq!(
        events
            .count_documents(doc! {"event_type":"ownership_transfer_declined"})
            .await
            .unwrap(),
        2
    );
    for user in [&f.owner, &f.admin] {
        let event = events
            .find_one(doc! {"event_type":"ownership_transfer_declined","user_id":user})
            .await
            .unwrap()
            .unwrap();
        let data = event.get_document("event_data").unwrap();
        assert_eq!(data.get_str("actor_user_id").unwrap(), f.admin);
        assert_eq!(data.get_str("invitation_id").unwrap(), row.invitation_id);
        assert_eq!(data.get_str("resource_id").unwrap(), f.service.id);
        assert_eq!(data.get_str("outcome").unwrap(), "declined");
        assert!(!data.contains_key("resource_name"));
    }
    let report = audit_chain_service::verify_chain(
        &f.db,
        audit_service::audit_chain_hmac_key().unwrap(),
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert!(report.break_info.is_none());
    assert!(report.checked_count >= 2);
}

#[tokio::test]
async fn organization_recipient_and_sender_recheck_authority_and_replay_identity() {
    let f = fixture("consent_org").await;
    let first = member(&f, &f.destination, false).await;
    let second = member(&f, &f.destination, false).await;
    let scoped = member(&f, &f.destination, true).await;
    let state = || State(test_utils::test_app_state(f.db.clone()));
    let incoming = offer(&f, human(&f.owner), &f.destination).await;
    let decline =
        |user: &str| api::decline(state(), human(user), Path(incoming.invitation_id.clone()));
    assert!(decline(&first).await.is_ok());
    assert_eq!(
        decline(&second).await.unwrap_err().status_code(),
        StatusCode::CONFLICT
    );

    f.db.collection::<Document>(SERVICES)
        .update_one(
            doc! {"_id":&f.service.id},
            doc! {"$set":{"owner_user_id":&f.destination}},
        )
        .await
        .unwrap();
    let outgoing = offer(&f, human(&first), &f.owner).await;
    let withdraw =
        |user: &str| api::withdraw(state(), human(user), Path(outgoing.invitation_id.clone()));
    assert!(sent(&f, human(&scoped)).await.is_empty());
    assert_eq!(
        withdraw(&scoped).await.unwrap_err().status_code(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(sent(&f, human(&second)).await.len(), 1);
    assert!(withdraw(&second).await.is_ok());
    assert!(withdraw(&second).await.is_ok());
    assert_eq!(
        withdraw(&first).await.unwrap_err().status_code(),
        StatusCode::CONFLICT
    );
    f.db.collection::<Document>(org_membership::COLLECTION_NAME)
        .update_one(
            doc! {"member_user_id":&second},
            doc! {"$set":{"revoked_at":bson::DateTime::now()}},
        )
        .await
        .unwrap();
    assert_eq!(
        withdraw(&second).await.unwrap_err().status_code(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn platform_proposals_allow_live_platform_peers_but_not_the_asset_owner() {
    let f = fixture("consent_platform").await;
    let row = offer(&f, human(&f.admin), &f.destination).await;
    let peer = member(&f, &f.destination, false).await;
    let roles = role_service::get_platform_role_ids(&f.db).await.unwrap();
    f.db.collection::<Document>(USERS)
        .update_one(doc! {"_id":&peer}, doc! {"$set":{"role_ids":[roles.admin]}})
        .await
        .unwrap();
    let withdraw = |user: &str| {
        api::withdraw(
            State(test_utils::test_app_state(f.db.clone())),
            human(user),
            Path(row.invitation_id.clone()),
        )
    };
    assert!(sent(&f, human(&f.owner)).await.is_empty());
    assert_eq!(
        withdraw(&f.owner).await.unwrap_err().status_code(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(sent(&f, human(&peer)).await.len(), 1);
    assert!(withdraw(&peer).await.is_ok());
    assert_eq!(
        withdraw(&f.admin).await.unwrap_err().status_code(),
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn demoted_proposer_alone_keeps_fallback_for_another_owners_platform_offer() {
    for org_source in [false, true] {
        let f = fixture("consent_platform_proposer").await;
        let (source, recipient) = if org_source {
            f.db.collection::<Document>(SERVICES)
                .update_one(
                    doc! {"_id":&f.service.id},
                    doc! {"$set":{"owner_user_id":&f.destination}},
                )
                .await
                .unwrap();
            (member(&f, &f.destination, false).await, &f.owner)
        } else {
            (f.owner.clone(), &f.destination)
        };
        let row = offer(&f, human(&f.admin), recipient).await;
        assert!(row.platform_authority);
        let withdraw = |user: &str| {
            api::withdraw(
                State(test_utils::test_app_state(f.db.clone())),
                human(user),
                Path(row.invitation_id.clone()),
            )
        };
        assert!(sent(&f, human(&source)).await.is_empty());
        assert_eq!(
            withdraw(&source).await.unwrap_err().status_code(),
            StatusCode::NOT_FOUND
        );
        f.db.collection::<Document>(USERS)
            .update_one(doc! {"_id":&f.admin}, doc! {"$set":{"role_ids":[]}})
            .await
            .unwrap();
        let listed = sent(&f, human(&f.admin)).await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["invitation_id"], row.invitation_id);
        assert!(withdraw(&f.admin).await.is_ok());
    }
}

#[tokio::test]
async fn ordinary_offer_for_service_converted_to_tool_is_hidden_even_from_promoted_owner() {
    let f = fixture("consent_tool_change").await;
    let row = offer(&f, human(&f.owner), &f.destination).await;
    assert!(!row.platform_authority);
    let roles = role_service::get_platform_role_ids(&f.db).await.unwrap();
    f.db.collection::<Document>(USERS)
        .update_one(
            doc! {"_id":&f.owner},
            doc! {"$set":{"role_ids":[roles.admin]}},
        )
        .await
        .unwrap();
    assert_eq!(sent(&f, human(&f.owner)).await.len(), 1);
    f.db.collection::<Document>(SERVICES)
        .update_one(
            doc! {"_id":&f.service.id},
            doc! {"$set":{"offering_kind":"tool"}},
        )
        .await
        .unwrap();
    assert!(sent(&f, human(&f.owner)).await.is_empty());
    let error = api::withdraw(
        State(test_utils::test_app_state(f.db.clone())),
        human(&f.owner),
        Path(row.invitation_id),
    )
    .await
    .unwrap_err();
    assert_eq!(error.status_code(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn eligible_agent_key_can_only_see_and_withdraw_its_own_offers() {
    let f = fixture("consent_key").await;
    let a = management_key(&f, &f.owner, "write").await;
    let b = management_key(&f, &f.owner, "write").await;
    let key = |id: &str| {
        let mut user = human(&f.owner);
        user.auth_method = AuthMethod::ApiKey;
        user.api_key_id = Some(id.into());
        user.scope = "write".into();
        user
    };
    let row = offer(&f, key(&a.id), &f.admin).await;
    let mut recipient_key = human(&f.admin);
    recipient_key.auth_method = AuthMethod::ApiKey;
    recipient_key.api_key_id = Some(management_key(&f, &f.admin, "write").await.id);
    assert!(matches!(
        api::decline(
            State(test_utils::test_app_state(f.db.clone())),
            recipient_key,
            Path(row.invitation_id.clone())
        )
        .await,
        Err(AppError::ForbiddenWithGuidance { .. })
    ));
    let withdraw = |id: &str| {
        api::withdraw(
            State(test_utils::test_app_state(f.db.clone())),
            key(id),
            Path(row.invitation_id.clone()),
        )
    };
    assert!(sent(&f, key(&b.id)).await.is_empty());
    assert_eq!(
        withdraw(&b.id).await.unwrap_err().status_code(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(sent(&f, key(&a.id)).await.len(), 1);
    assert!(withdraw(&a.id).await.is_ok());
    assert!(withdraw(&a.id).await.is_ok());
    assert_eq!(f.db.collection::<Document>(audit_log::COLLECTION_NAME)
        .count_documents(doc!{"event_type":"ownership_transfer_withdrawn","event_data.actor_api_key_id":&a.id}).await.unwrap(),2);
}

#[tokio::test]
async fn expiry_is_terminal_before_ttl_and_invisible_to_others() {
    let f = fixture("consent_expired").await;
    let row = offer(&f, human(&f.owner), &f.admin).await;
    let deadline = bson::DateTime::from_chrono(row.expires_at);
    assert_eq!(
        consent::DEADLINE_CLOCK
            .scope(
                bson::DateTime::from_millis(deadline.timestamp_millis() - 1),
                sent(&f, human(&f.owner))
            )
            .await
            .len(),
        1
    );
    consent::DEADLINE_CLOCK
        .scope(deadline, async {
            let state = || State(test_utils::test_app_state(f.db.clone()));
            let id = || Path(row.invitation_id.clone());
            assert_eq!(
                api::decline(state(), human(&f.owner), id())
                    .await
                    .unwrap_err()
                    .status_code(),
                StatusCode::NOT_FOUND
            );
            assert_eq!(
                api::decline(state(), human(&f.admin), id())
                    .await
                    .unwrap_err()
                    .status_code(),
                StatusCode::GONE
            );
            assert_eq!(
                api::withdraw(state(), human(&f.owner), id())
                    .await
                    .unwrap_err()
                    .status_code(),
                StatusCode::GONE
            );
            assert!(sent(&f, human(&f.owner)).await.is_empty());
        })
        .await;
}

#[tokio::test]
async fn mixed_fleet_refuses_only_closures() {
    let f = fixture("consent_mixed").await;
    let row = offer(&f, human(&f.owner), &f.admin).await;
    let other = readiness::overlapping_test_replica(&f.db).await;
    readiness::remove_test_replica_capability(&f.db, &other, consent::READINESS).await;
    let state = || State(test_utils::test_app_state(f.db.clone()));
    let id = || Path(row.invitation_id.clone());
    for err in [
        api::decline(state(), human(&f.admin), id())
            .await
            .unwrap_err(),
        api::withdraw(state(), human(&f.owner), id())
            .await
            .unwrap_err(),
    ] {
        assert_eq!(err.status_code(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(matches!(err, AppError::SecurityReadinessUnavailable));
    }
    assert_eq!(sent(&f, human(&f.owner)).await.len(), 1);
    assert!(
        Box::pin(api::accept(state(), human(&f.admin), id(), None))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn another_destination_admin_gets_an_accurate_acceptance_conflict() {
    let f = fixture("consent_second_admin").await;
    let row = offer(&f, human(&f.owner), &f.destination).await;
    let first = member(&f, &f.destination, false).await;
    let second = member(&f, &f.destination, false).await;
    let accept = |user: &str| {
        Box::pin(api::accept(
            State(test_utils::test_app_state(f.db.clone())),
            human(user),
            Path(row.invitation_id.clone()),
            None,
        ))
    };
    assert!(accept(&first).await.is_ok());
    assert!(accept(&first).await.is_ok());
    assert!(
        matches!(accept(&second).await,Err(AppError::Conflict(msg)) if msg.contains("accepted by another administrator"))
    );
}

#[tokio::test]
async fn platform_proposer_keeps_non_tool_access_after_demotion_or_before_step_up() {
    for demote in [true, false] {
        let f = fixture("consent_fallback").await;
        let users = f.db.collection::<Document>(USERS);
        let roles = role_service::get_platform_role_ids(&f.db).await.unwrap();
        users
            .update_one(
                doc! {"_id":&f.owner},
                doc! {"$set":{"role_ids":[roles.admin],"mfa_enabled":true}},
            )
            .await
            .unwrap();
        let own = offer(&f, human(&f.owner), &f.destination).await;
        assert!(own.platform_authority);
        let mut admin = human(&f.owner);
        admin.session_id = Some(Uuid::new_v4());
        admin.mfa_enabled = Some(true);
        let mut state = test_utils::test_app_state(f.db.clone());
        if demote {
            users
                .update_one(doc! {"_id":&f.owner}, doc! {"$set":{"role_ids":[]}})
                .await
                .unwrap();
        } else {
            state.config.admin_mfa_enforcement = crate::config::AdminMfaEnforcement::Enforce;
        }
        let list = || {
            api::outgoing(
                State(state.clone()),
                admin.clone(),
                Query(Default::default()),
            )
        };
        let withdraw = || {
            api::withdraw(
                State(state.clone()),
                admin.clone(),
                Path(own.invitation_id.clone()),
            )
        };
        assert_eq!(list().await.unwrap().0.items.len(), 1);
        let catalog = f.db.collection::<Document>(SERVICES);
        catalog
            .update_one(
                doc! {"_id":&f.service.id},
                doc! {"$set":{"offering_kind":"tool"}},
            )
            .await
            .unwrap();
        assert!(list().await.unwrap().0.items.is_empty());
        let err = withdraw().await.unwrap_err();
        if demote {
            assert_eq!(err.status_code(), StatusCode::NOT_FOUND);
        } else {
            assert!(matches!(err, AppError::MfaStepUpRequired));
        }
        catalog
            .update_one(
                doc! {"_id":&f.service.id},
                doc! {"$unset":{"offering_kind":""}},
            )
            .await
            .unwrap();
        assert!(withdraw().await.is_ok());
    }
}

#[tokio::test]
async fn outgoing_cursor_breaks_expiry_ties_and_preserves_visibility() {
    let f = fixture("consent_cursor").await;
    let a = offer(&f, human(&f.admin), &f.destination).await;
    let b = offer(&f, human(&f.admin), &f.destination).await;
    f.db.collection::<Document>(OFFERS)
        .update_many(
            doc! {},
            doc! {"$set":{"expires_at":bson::DateTime::from_chrono(a.expires_at)}},
        )
        .await
        .unwrap();
    let page = |cursor, limit| {
        api::outgoing(
            State(test_utils::test_app_state(f.db.clone())),
            human(&f.admin),
            Query(consent::OutgoingQuery {
                limit: Some(limit),
                cursor,
                ..Default::default()
            }),
        )
    };
    let first = page(None, 1).await.unwrap().0;
    assert!(first.next_cursor.is_some());
    let second = page(first.next_cursor, 1).await.unwrap().0;
    assert!(second.next_cursor.is_none());
    let mut expected = [a.invitation_id, b.invitation_id];
    expected.sort();
    for (items, id) in [first.items, second.items].into_iter().zip(expected) {
        assert_eq!(items.len(), 1);
        assert_eq!(
            serde_json::to_value(&items[0]).unwrap()["invitation_id"],
            id
        );
    }
    assert!(page(None, 101).await.is_err());
    assert!(page(Some("bad".into()), 1).await.is_err());
}

async fn notice_recipients(
    f: &Fixture,
    row: &PendingTransfer,
    actor: &str,
    decline: bool,
) -> Vec<String> {
    DECISION_NOTICES.scope(Default::default(),async {
        for _ in 0..2 {
            let state = State(test_utils::test_app_state(f.db.clone()));
            let id = Path(row.invitation_id.clone());
            let _ = if decline { api::decline(state,human(actor),id).await } else { api::withdraw(state,human(actor),id).await }.unwrap();
        }
        let outcome = if decline {"declined"} else {"withdrawn"};
        let mut recipients = vec![];
        for notice in DECISION_NOTICES.with(|n| n.take()) {
            let user = notice["user"].as_str().unwrap();
            assert_eq!(notice,serde_json::json!({
                "user":user, "title":format!("Ownership transfer {outcome}"),
                "body":format!("Invitation {}",row.invitation_id),
                "data":{"type":format!("ownership_transfer_{outcome}"),"invitation_id":row.invitation_id}
            }));
            recipients.push(user.to_owned());
        }
        recipients.sort();
        recipients
    }).await
}

#[tokio::test]
async fn decision_notices_are_metadata_only_and_sent_once_to_current_people() {
    let f = fixture("consent_notices").await;
    let first = member(&f, &f.destination, false).await;
    let second = member(&f, &f.destination, false).await;
    let mut admins = vec![first.clone(), second.clone()];
    admins.sort();
    let row = offer(&f, human(&f.owner), &f.destination).await;
    assert_eq!(notice_recipients(&f, &row, &f.owner, false).await, admins);
    let row = offer(&f, human(&f.admin), &first).await;
    let mut expected = vec![f.admin.clone(), f.owner.clone()];
    expected.sort();
    assert_eq!(notice_recipients(&f, &row, &first, true).await, expected);
    f.db.collection::<Document>(SERVICES)
        .update_one(
            doc! {"_id":&f.service.id},
            doc! {"$set":{"owner_user_id":&f.destination}},
        )
        .await
        .unwrap();
    let row = offer(&f, human(&first), &f.owner).await;
    let next = offer(&f, human(&first), &f.owner).await;
    let memberships = f.db.collection::<Document>(org_membership::COLLECTION_NAME);
    memberships
        .update_one(
            doc! {"member_user_id":&first},
            doc! {"$set":{"role":"member"}},
        )
        .await
        .unwrap();
    assert_eq!(notice_recipients(&f, &row, &f.owner, true).await, admins);
    memberships
        .update_one(
            doc! {"member_user_id":&first},
            doc! {"$set":{"revoked_at":bson::DateTime::now()}},
        )
        .await
        .unwrap();
    assert_eq!(
        notice_recipients(&f, &next, &f.owner, true).await,
        vec![second]
    );
}

#[tokio::test]
async fn decline_notifies_the_active_proposer_once_even_if_the_previous_owner_is_inactive() {
    let f = fixture("consent_inactive_source").await;
    let recipient = member(&f, &f.destination, false).await;
    let row = offer(&f, human(&f.admin), &recipient).await;
    assert!(row.platform_authority);
    f.db.collection::<Document>(USERS)
        .update_one(doc! {"_id":&f.owner}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert_eq!(
        notice_recipients(&f, &row, &recipient, true).await,
        vec![f.admin]
    );
}

#[tokio::test]
async fn each_pair_of_decisions_commits_exactly_one_outcome() {
    for (left, right) in [
        ("accept", "decline"),
        ("accept", "withdraw"),
        ("decline", "withdraw"),
    ] {
        let f = fixture("consent_race").await;
        let row = offer(&f, human(&f.owner), &f.admin).await;
        let run = async |action: &'static str| {
            let state = State(test_utils::test_app_state(f.db.clone()));
            let id = Path(row.invitation_id.clone());
            match action {
                "accept" => Box::pin(api::accept(state, human(&f.admin), id, None))
                    .await
                    .map(|_| ()),
                "decline" => api::decline(state, human(&f.admin), id).await.map(|_| ()),
                _ => api::withdraw(state, human(&f.owner), id).await.map(|_| ()),
            }
        };
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let left_hook = TransactionCollisionHook::new(barrier.clone());
        let right_hook = TransactionCollisionHook::new(barrier);
        let (a, b) = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            tokio::join!(
                consent::COLLISION.scope(left_hook.clone(), Box::pin(run(left))),
                consent::COLLISION.scope(right_hook.clone(), Box::pin(run(right)))
            )
        })
        .await
        .unwrap();
        assert!(
            left_hook.attempts() + right_hook.attempts() >= 3,
            "{left} and {right} must retry"
        );
        assert_ne!(a.is_ok(), b.is_ok());
        let (winner, loser) = if a.is_ok() { (left, b) } else { (right, a) };
        assert_eq!(loser.unwrap_err().status_code(), StatusCode::CONFLICT);
        run(winner).await.unwrap();
        let accepted = winner == "accept";
        assert_eq!(
            f.db.collection::<Document>(TRANSFERS)
                .count_documents(doc! {})
                .await
                .unwrap(),
            u64::from(accepted)
        );
        let current =
            f.db.collection::<DownstreamService>(SERVICES)
                .find_one(doc! {"_id":&f.service.id})
                .await
                .unwrap()
                .unwrap();
        assert_eq!(
            catalog_owner(&current),
            if accepted { &f.admin } else { &f.owner }
        );
    }
}
