mod decisions;

use super::ownership_transfer_service::*;
use crate::services::credential_record_service::fixtures;
use crate::{
    errors::AppError,
    models::{
        agent_service_binding::COLLECTION_NAME as AGENT_BINDINGS,
        channel_bot::{COLLECTION_NAME as BOTS, ChannelBot},
        channel_conversation::COLLECTION_NAME as CONVERSATIONS,
        downstream_service::{COLLECTION_NAME as SERVICES, DownstreamService},
        oauth_state::COLLECTION_NAME as OAUTH_STATES,
        org_membership::OrgRole,
        ownership_transfer::COLLECTION_NAME as TRANSFERS,
        provider_config::{COLLECTION_NAME as PROVIDERS, ProviderConfig},
        user::{COLLECTION_NAME as USERS, User, UserType},
        user_api_key::{COLLECTION_NAME as USER_API_KEYS, UserApiKey},
        user_provider_token::COLLECTION_NAME as USER_PROVIDER_TOKENS,
        user_service::{COLLECTION_NAME as USER_SERVICES, UserService},
    },
    services::{
        catalog_service, channel_adapters::x::REQUIRED_SCOPES as X_REQUIRED_SCOPES,
        channel_credentials, channel_routing_service, role_service,
    },
    test_utils,
};
use bson::{Document, doc};
use chrono::Utc;
use mongodb::Database;
use uuid::Uuid;

async fn owner_transfer(
    f: &Fixture,
    (actor, key): (&str, Option<&str>),
    kind: ResourceKind,
    id: &str,
    destination: &str,
    version: &str,
    request: &str,
) -> crate::errors::AppResult<crate::models::ownership_transfer::OwnershipTransfer> {
    transfer_with_keys(
        &f.db,
        Some(&test_utils::test_encryption_keys()),
        TransferCommand {
            actor,
            api_key_id: key,
            first_party_human: key.is_none(),
            kind,
            resource_id: id,
            destination,
            request_id: request,
            expected_version: version,
            capacity: 5,
        },
    )
    .await
}

async fn management_key(
    f: &Fixture,
    owner: &str,
    scopes: &str,
) -> crate::services::key_service::CreatedApiKey {
    crate::services::key_service::create_api_key(
        &f.db,
        owner,
        "Asset manager",
        scopes,
        None,
        None,
        None,
        None,
        Some(true),
        Some(false),
        Some(true),
        None,
        None,
        Some("codex"),
        None,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn owners_transfer_bots_and_catalog_and_replay_after_losing_access() {
    let f = fixture("ownership_owner_access").await;
    let bot = insert_bot(&f).await;
    for (kind, id) in [
        (ResourceKind::Service, &f.service.id),
        (ResourceKind::ChannelBot, &bot.id),
    ] {
        let reviewed = preview(&f.db, &f.owner, kind, id, &f.destination, 5)
            .await
            .unwrap();
        let request = Uuid::new_v4().to_string();
        let moved = owner_transfer(
            &f,
            (&f.owner, None),
            kind,
            id,
            &f.destination,
            &reviewed.version,
            &request,
        )
        .await
        .unwrap();
        assert_eq!(moved.previous_owner_user_id, f.owner);
        let replay = owner_transfer(
            &f,
            (&f.owner, None),
            kind,
            id,
            &f.destination,
            &reviewed.version,
            &request,
        )
        .await
        .unwrap();
        assert_eq!(moved.id, replay.id);
        assert!(
            preview(&f.db, &f.owner, kind, id, &f.owner, 5)
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn org_transfer_rechecks_membership_and_denies_members_viewers_and_restricted_admins() {
    use crate::models::org_membership::{COLLECTION_NAME as MEMBERSHIPS, OrgMembership};
    let f = fixture("ownership_org_authority").await;
    let bot = insert_bot(&f).await;
    f.db.collection::<Document>(BOTS)
        .update_one(
            doc! {"_id": &bot.id},
            doc! {"$set": {"user_id": &f.destination}},
        )
        .await
        .unwrap();
    let membership = test_utils::test_membership(&f.destination, &f.owner, OrgRole::Admin, None);
    f.db.collection::<OrgMembership>(MEMBERSHIPS)
        .insert_one(&membership)
        .await
        .unwrap();
    let reviewed = preview(
        &f.db,
        &f.owner,
        ResourceKind::ChannelBot,
        &bot.id,
        &f.owner,
        5,
    )
    .await
    .unwrap();
    for change in [
        doc! {"role": "member"},
        doc! {"role": "viewer"},
        doc! {"role": "admin", "allowed_service_ids": []},
        doc! {"allowed_service_ids": null, "revoked_at": bson::DateTime::now()},
    ] {
        f.db.collection::<Document>(MEMBERSHIPS)
            .update_one(doc! {"_id": &membership.id}, doc! {"$set": change})
            .await
            .unwrap();
        assert!(matches!(
            owner_transfer(
                &f,
                (&f.owner, None),
                ResourceKind::ChannelBot,
                &bot.id,
                &f.owner,
                &reviewed.version,
                &Uuid::new_v4().to_string()
            )
            .await,
            Err(AppError::Forbidden(_))
        ));
    }
    f.db.collection::<Document>(MEMBERSHIPS)
        .update_one(
            doc! {"_id": &membership.id},
            doc! {"$set": {"revoked_at": null}},
        )
        .await
        .unwrap();
    let moved = owner_transfer(
        &f,
        (&f.owner, None),
        ResourceKind::ChannelBot,
        &bot.id,
        &f.owner,
        &reviewed.version,
        &Uuid::new_v4().to_string(),
    )
    .await
    .unwrap();
    assert_eq!(moved.previous_owner_user_id, f.destination);
    assert_eq!(moved.new_owner_user_id, f.owner);
}

#[tokio::test]
async fn agent_transfer_checks_live_management_scope_and_binds_receipt_to_key() {
    use crate::models::api_key::COLLECTION_NAME as KEYS;
    let f = fixture("ownership_agent_authority").await;
    let bot = insert_bot(&f).await;
    let key = management_key(&f, &f.owner, "write").await;
    let other_key = management_key(&f, &f.owner, "admin").await;
    let reviewed = preview_with_agent(
        &f.db,
        &f.owner,
        Some(&key.id),
        true,
        ResourceKind::ChannelBot,
        &bot.id,
        &f.destination,
        5,
    )
    .await
    .unwrap();
    for change in [
        doc! {"scopes": "proxy"},
        doc! {"scopes": "write", "allow_all_services": false},
        doc! {"allow_all_services": true, "is_active": false},
        doc! {"is_active": true, "expires_at": bson::DateTime::from_millis(1)},
        doc! {"expires_at": null, "purpose": "scheduled_invocation"},
    ] {
        f.db.collection::<Document>(KEYS)
            .update_one(doc! {"_id": &key.id}, doc! {"$set": change})
            .await
            .unwrap();
        assert!(matches!(
            owner_transfer(
                &f,
                (&f.owner, Some(&key.id)),
                ResourceKind::ChannelBot,
                &bot.id,
                &f.destination,
                &reviewed.version,
                &Uuid::new_v4().to_string()
            )
            .await,
            Err(AppError::Forbidden(_))
        ));
    }
    f.db.collection::<Document>(KEYS)
        .update_one(doc! {"_id": &key.id}, doc! {"$set": {"purpose": "general"}})
        .await
        .unwrap();
    let request = Uuid::new_v4().to_string();
    let moved = owner_transfer(
        &f,
        (&f.owner, Some(&key.id)),
        ResourceKind::ChannelBot,
        &bot.id,
        &f.destination,
        &reviewed.version,
        &request,
    )
    .await
    .unwrap();
    assert_eq!(moved.actor_api_key_id.as_deref(), Some(key.id.as_str()));
    owner_transfer(
        &f,
        (&f.owner, Some(&key.id)),
        ResourceKind::ChannelBot,
        &bot.id,
        &f.destination,
        &reviewed.version,
        &request,
    )
    .await
    .unwrap();
    assert!(
        owner_transfer(
            &f,
            (&f.owner, Some(&other_key.id)),
            ResourceKind::ChannelBot,
            &bot.id,
            &f.destination,
            &reviewed.version,
            &request
        )
        .await
        .is_err()
    );
    let admin_key = management_key(&f, &f.admin, "admin").await;
    assert!(
        preview_with_agent(
            &f.db,
            &f.admin,
            Some(&admin_key.id),
            true,
            ResourceKind::Service,
            &f.service.id,
            &f.destination,
            5
        )
        .await
        .is_err()
    );
    let org_key = management_key(&f, &f.destination, "write").await;
    let ready = preview_with_agent(
        &f.db,
        &f.destination,
        Some(&org_key.id),
        true,
        ResourceKind::ChannelBot,
        &bot.id,
        &f.owner,
        5,
    )
    .await
    .unwrap();
    let returned = owner_transfer(
        &f,
        (&f.destination, Some(&org_key.id)),
        ResourceKind::ChannelBot,
        &bot.id,
        &f.owner,
        &ready.version,
        &Uuid::new_v4().to_string(),
    )
    .await
    .unwrap();
    assert_eq!(returned.previous_owner_user_id, f.destination);
    assert_eq!(returned.new_owner_user_id, f.owner);
}

#[tokio::test]
async fn owner_destination_search_does_not_expose_platform_directory() {
    use crate::services::ownership_transfer_access as access;
    let f = fixture("ownership_destination_privacy").await;
    let (known, _) =
        access::destination_candidates(&f.db, &f.owner, &f.owner, false, "person", "", 0)
            .await
            .unwrap();
    assert_eq!(known.len(), 1);
    assert_eq!(known[0].get_str("_id").unwrap(), f.owner);
    let (exact, _) =
        access::destination_candidates(&f.db, &f.owner, &f.owner, false, "person", &f.admin, 0)
            .await
            .unwrap();
    assert_eq!(exact.len(), 1);
    let admin_email = exact[0].get_str("email").unwrap();
    for email in [admin_email, "unknown-user@example.invalid"] {
        let (rows, total) =
            access::destination_candidates(&f.db, &f.owner, &f.owner, false, "person", email, 0)
                .await
                .unwrap();
        assert!(rows.is_empty());
        assert_eq!(total, 0);
    }
    let (all, _) = access::destination_candidates(&f.db, &f.admin, &f.owner, true, "person", "", 0)
        .await
        .unwrap();
    assert_eq!(all.len(), 2);
}

#[tokio::test]
async fn agent_can_propose_a_transfer_and_recipient_acceptance_records_the_key() {
    use axum::{
        body::{Body, to_bytes},
        http::{Request, StatusCode},
    };
    use tower::ServiceExt;
    let f = fixture("ownership_agent_router").await;
    let key = management_key(&f, &f.owner, "write").await;
    let read_key = management_key(&f, &f.owner, "proxy").await;
    let state = test_utils::test_app_state(f.db.clone());
    let (_, router) = crate::routes::build_router_with_state(state.clone());
    let app = router.with_state(state.clone());
    let base = format!("/api/v1/ownership/service/{}", f.service.id);
    let body = serde_json::json!({"new_owner_user_id": f.destination});
    let call = |path: String, token: &str, body: serde_json::Value| {
        Request::builder()
            .method("POST")
            .uri(path)
            .header("x-api-key", token)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let rejected = app
        .clone()
        .oneshot(call(
            format!("{base}/preview"),
            &read_key.full_key,
            body.clone(),
        ))
        .await
        .unwrap();
    assert_eq!(rejected.status(), StatusCode::FORBIDDEN);
    let response = app
        .clone()
        .oneshot(call(format!("{base}/preview"), &key.full_key, body))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let reviewed: serde_json::Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 100_000).await.unwrap()).unwrap();
    let proposed = app.oneshot(call(format!("{base}/transfer"), &key.full_key, serde_json::json!({
        "new_owner_user_id": f.destination, "expected_version": reviewed["version"], "request_id": Uuid::new_v4().to_string()
    }))).await.unwrap();
    assert_eq!(proposed.status(), StatusCode::ACCEPTED);
    let offers =
        f.db.collection::<crate::models::ownership_transfer::PendingTransfer>(
            crate::models::ownership_transfer::PENDING_COLLECTION_NAME,
        );
    let offer = offers
        .find_one(doc! {"resource_id": &f.service.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(offer.actor_api_key_id.as_deref(), Some(key.id.as_str()));
    assert_eq!(
        f.db.collection::<Document>(TRANSFERS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    f.db.collection::<crate::models::org_membership::OrgMembership>(
        crate::models::org_membership::COLLECTION_NAME,
    )
    .insert_one(test_utils::test_membership(
        &f.destination,
        &f.admin,
        OrgRole::Admin,
        None,
    ))
    .await
    .unwrap();
    let axum::Json(receipt) = Box::pin(crate::handlers::admin_ownership::accept(
        axum::extract::State(state),
        test_utils::test_auth_user(&f.admin),
        axum::extract::Path(offer.invitation_id),
        None,
    ))
    .await
    .unwrap();
    assert!(!receipt.pending);
    let audit =
        f.db.collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
            .find_one(doc! {"event_type": "admin_ownership_transferred", "api_key_id": &key.id})
            .await
            .unwrap();
    assert!(audit.is_some());
}

#[path = "ownership_transfer_service/automation_tests.rs"]
mod automations;

mod specialists {
    use super::*;
    use crate::handlers::admin_ownership as api;
    use crate::models::assistant_agent::{AssistantAgent, COLLECTION_NAME as AGENTS};
    use crate::models::nyxbot_channel::COLLECTION_NAME as CHANNELS;
    use crate::models::ownership_transfer::{PENDING_COLLECTION_NAME, PendingTransfer};
    use crate::services::{assistant_team_service as team, feature_flag_service as flags};
    use axum::{
        Json,
        extract::{Path, State},
    };

    async fn enable(f: &Fixture, key: &str) {
        flags::set_platform_override(&f.db, key, &flags::FlagTarget::Global, true, &f.admin)
            .await
            .unwrap();
    }

    async fn agent(f: &Fixture) -> AssistantAgent {
        let state = test_utils::test_app_state(f.db.clone());
        let (agent, _) = Box::pin(team::create_specialist(
            &f.db,
            &state.encryption_keys,
            &f.owner,
            team::CreateRequest {
                machines: None,
                logins: None,
                name: "research".into(),
                description: "Research assistant".into(),
                display_name: None,
                persona: None,
                voice_instructions: None,
                targets: Default::default(),
                account_read: false,
                specialty: None,
                created_by: "user",
            },
        ))
        .await
        .unwrap()
        .unwrap();
        f.db.collection::<Document>(AGENTS).update_one(doc!{"_id":&agent.id},doc!{"$set":{
            "grants.account_read":true,
            "memory":[{"id":Uuid::new_v4().to_string(),"text":"Offering note","created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()}]
        }}).await.unwrap();
        agent
    }

    async fn review(
        f: &Fixture,
        id: &str,
        dest: &str,
        memory: bool,
    ) -> crate::errors::AppResult<TransferPreview> {
        Box::pin(preview_with_platform(
            &f.db,
            None,
            &f.owner,
            None,
            true,
            ResourceKind::Specialist,
            id,
            dest,
            10,
            crate::services::ownership_transfer_access::OwnershipPlatformAccess::Absent,
            &specialist::Options {
                memory: Some(memory),
                ..Default::default()
            },
        ))
        .await
    }

    async fn propose(f: &Fixture, preview: &TransferPreview, memory: bool) -> PendingTransfer {
        let request_id = Uuid::new_v4().to_string();
        let mut auth = test_utils::test_auth_user(&f.owner);
        auth.ip_address = Some("192.0.2.1".into());
        auth.user_agent = Some("giver-client".into());
        let _ = Box::pin(api::transfer(
            State(test_utils::test_app_state(f.db.clone())),
            auth,
            Path((ResourceKind::Specialist, preview.resource_id.clone())),
            Json(api::TransferRequest {
                new_owner_user_id: preview.new_owner_user_id.clone(),
                include_memory: Some(memory),
                expected_version: preview.version.clone(),
                request_id: request_id.clone(),
            }),
        ))
        .await
        .unwrap();
        f.db.collection::<PendingTransfer>(PENDING_COLLECTION_NAME)
            .find_one(doc! {"_id":request_id})
            .await
            .unwrap()
            .unwrap()
    }

    async fn accept(
        f: &Fixture,
        row: &PendingTransfer,
        actor: &str,
        mapping: Option<(&str, &str)>,
    ) -> crate::errors::AppResult<Json<api::TransferResponse>> {
        let mut state = test_utils::test_app_state(f.db.clone());
        state.encryption_keys = std::sync::Arc::new(fixtures::staged_keys());
        let mut auth = test_utils::test_auth_user(actor);
        auth.ip_address = Some("192.0.2.2".into());
        auth.user_agent = Some("recipient-client".into());
        Box::pin(api::accept(
            State(state),
            auth,
            Path(row.invitation_id.clone()),
            Some(Json(api::AcceptRequest {
                grant_mappings: mapping
                    .into_iter()
                    .map(|(a, b)| (a.into(), b.into()))
                    .collect(),
            })),
        ))
        .await
    }

    async fn inbox(f: &Fixture) -> Vec<serde_json::Value> {
        let Json(rows) = Box::pin(api::incoming(
            State(test_utils::test_app_state(f.db.clone())),
            test_utils::test_auth_user(&f.admin),
        ))
        .await
        .unwrap();
        rows.iter()
            .map(|row| serde_json::to_value(row).unwrap())
            .collect()
    }

    #[tokio::test]
    async fn external_channel_blocks_and_retirement_releases_other_chat_overrides() {
        use crate::models::nyxbot_channel::THREADS_COLLECTION_NAME as THREADS;
        let f = fixture("transfer_external_bot").await;
        ready(&f).await;
        members(&f).await;
        let a = agent(&f).await;
        let bot = insert_bot(&f).await;
        f.db.collection::<Document>(BOTS)
            .update_one(doc! {"_id":&bot.id}, doc! {"$set":{"platform":"slack"}})
            .await
            .unwrap();
        let state = test_utils::test_app_state(f.db.clone());
        let (link, _) = Box::pin(crate::handlers::nyxbot::connect(
            &state, &f.owner, None, &bot.id, &a,
        ))
        .await
        .unwrap();
        f.db.collection::<Document>(BOTS)
            .update_one(
                doc! {"_id":&bot.id},
                doc! {"$set":{"user_id":&f.destination}},
            )
            .await
            .unwrap();
        let channels = f.db.collection::<Document>(CHANNELS);
        channels
            .update_one(
                doc! {"_id":&link.id},
                doc! {"$set":{"bot_owner_id":&f.destination}},
            )
            .await
            .unwrap();
        let preview = review(&f, &a.id, &f.admin, true).await.unwrap();
        assert!(
            preview
                .blockers
                .iter()
                .any(|reason| reason.contains("Unlink"))
        );
        channels
            .update_one(
                doc! {"_id":&link.id},
                doc! {"$set":{"status":"disconnected"}},
            )
            .await
            .unwrap();
        let threads = f.db.collection::<Document>(THREADS);
        let id = Uuid::new_v4().to_string();
        threads.insert_one(doc!{"_id":&id,"channel_id":Uuid::new_v4().to_string(),"user_id":&f.owner,
            "partition":"group","agent_id":&a.id,"conversation_id":"overridden","created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now()}).await.unwrap();
        let offer = propose(&f, &review(&f, &a.id, &f.admin, true).await.unwrap(), true).await;
        let _ = accept(&f, &offer, &f.admin, None).await.unwrap();
        let thread = threads.find_one(doc! {"_id":id}).await.unwrap().unwrap();
        assert!(!thread.contains_key("agent_id"));
        assert_eq!(thread.get("conversation_id"), Some(&bson::Bson::Null));
    }

    #[tokio::test]
    async fn recipient_inventory_is_private_and_late_mapping_does_not_stale_consent() {
        let f = fixture("transfer_destination_changes").await;
        ready(&f).await;
        let a = agent(&f).await;
        let source = Uuid::new_v4().to_string();
        let target = Uuid::new_v4().to_string();
        let services = f.db.collection::<UserService>(USER_SERVICES);
        let agents = f.db.collection::<Document>(AGENTS);
        services
            .insert_one(test_utils::test_user_service(
                &source, &f.owner, "mail", "one", None, None,
            ))
            .await
            .unwrap();
        agents
            .update_one(
                doc! {"_id":&a.id},
                doc! {"$set":{"grants.service_ids":[&source]}},
            )
            .await
            .unwrap();
        let before = review(&f, &a.id, &f.admin, true).await.unwrap();
        let offer = propose(&f, &before, true).await;
        let manifest = serde_json::to_value(&before.specialist).unwrap();
        assert_eq!(manifest["grants"][0]["outcome"], "recipient");
        assert!(manifest.get("model_fallback").is_none());
        services
            .insert_one(test_utils::test_user_service(
                &target, &f.admin, "mail", "two", None, None,
            ))
            .await
            .unwrap();
        services
            .update_one(
                doc! {"_id":&target},
                doc! {"$set":{"updated_at":bson::DateTime::now()}},
            )
            .await
            .unwrap();
        agents.update_one(doc!{"_id":&a.id},doc!{"$set":{"guest_model_notices.default":bson::DateTime::now(),"updated_at":bson::DateTime::now()}}).await.unwrap();
        let after = review(&f, &a.id, &f.admin, true).await.unwrap();
        assert_eq!(after.version, before.version);
        assert_eq!(serde_json::to_value(after.specialist).unwrap(), manifest);
        let rows = inbox(&f).await;
        assert_eq!(rows[0]["sender_email"], format!("{}@example.com", f.owner));
        assert_eq!(rows[0]["sender_display_name"], "Test User");
        assert_eq!(
            rows[0]["specialist"]["grants"][0]["targets"][0]["id"],
            target
        );
        let _ = accept(&f, &offer, &f.admin, Some((&source, &target)))
            .await
            .unwrap();
        assert_eq!(
            team::live_specialist(&f.db, &f.admin, &a.name)
                .await
                .unwrap()
                .grants
                .service_ids,
            vec![target]
        );
    }

    #[tokio::test]
    async fn stale_or_unavailable_specialist_preserves_other_incoming_offers() {
        let f = fixture("transfer_inbox_isolation").await;
        ready(&f).await;
        let a = agent(&f).await;
        let offer = propose(&f, &review(&f, &a.id, &f.admin, true).await.unwrap(), true).await;
        let mut other = offer.clone();
        other.request_id = Uuid::new_v4().to_string();
        other.invitation_id = Uuid::new_v4().to_string();
        other.resource_kind = "service".into();
        other.resource_id = f.service.id.clone();
        other.include_memory = None;
        f.db.collection::<PendingTransfer>(PENDING_COLLECTION_NAME)
            .insert_one(other)
            .await
            .unwrap();
        f.db.collection::<Document>(AGENTS)
            .update_one(
                doc! {"_id":&a.id},
                doc! {"$set":{"persona":"a later private edit"}},
            )
            .await
            .unwrap();
        for unavailable in [false, true] {
            if unavailable {
                use crate::services::security_readiness_service as readiness;
                let replica = readiness::overlapping_test_replica(&f.db).await;
                readiness::remove_test_replica_capability(
                    &f.db,
                    &replica,
                    flags::SPECIALIST_TRANSFER,
                )
                .await;
                let Json(probe) = Box::pin(api::authorization(
                    State(test_utils::test_app_state(f.db.clone())),
                    test_utils::test_auth_user(&f.owner),
                    Path((ResourceKind::Specialist, a.id.clone())),
                ))
                .await
                .unwrap();
                assert!(!probe.can_transfer && probe.resource.is_none());
                assert!(matches!(
                    specialist::gate(&f.db, &f.owner).await,
                    Err(AppError::SecurityReadinessUnavailable)
                ));
            }
            let rows = inbox(&f).await;
            assert_eq!(rows.len(), 2);
            let blocked = rows
                .iter()
                .find(|r| r["resource_kind"] == "specialist")
                .unwrap();
            assert!(blocked.get("specialist").is_none());
            assert!(!blocked["blockers"].as_array().unwrap().is_empty());
            if unavailable {
                assert!(
                    blocked["blockers"][0]
                        .as_str()
                        .unwrap()
                        .contains("temporarily unavailable")
                );
            }
            assert!(
                rows.iter()
                    .any(|r| r["resource_kind"] == "service"
                        && r["blockers"] == serde_json::json!([]))
            );
        }
    }

    #[tokio::test]
    async fn destination_capacity_is_private_and_serialized() {
        use crate::models::assistant_settings::{AssistantSettings, COLLECTION_NAME as SETTINGS};
        let f = fixture("transfer_serial_capacity").await;
        ready(&f).await;
        let a = agent(&f).await;
        let mut b = a.clone();
        b.id = Uuid::new_v4().to_string();
        b.name = "second".into();
        b.home_conversation_id = None;
        f.db.collection::<AssistantAgent>(AGENTS)
            .insert_one(&b)
            .await
            .unwrap();
        let mut settings = AssistantSettings::defaults(&f.admin);
        settings.max_live_subagents = 1;
        f.db.collection::<AssistantSettings>(SETTINGS)
            .insert_one(settings)
            .await
            .unwrap();
        let first = propose(&f, &review(&f, &a.id, &f.admin, true).await.unwrap(), true).await;
        let second = propose(&f, &review(&f, &b.id, &f.admin, true).await.unwrap(), true).await;
        let (one, two) = tokio::join!(
            Box::pin(accept(&f, &first, &f.admin, None)),
            Box::pin(accept(&f, &second, &f.admin, None))
        );
        assert_ne!(one.is_ok(), two.is_ok());
        let remaining = if one.is_ok() { &b } else { &a };
        assert!(
            review(&f, &remaining.id, &f.admin, true)
                .await
                .unwrap()
                .blockers
                .is_empty()
        );
        assert!(
            !inbox(&f).await[0]["blockers"]
                .as_array()
                .unwrap()
                .is_empty()
        );
    }

    async fn ready(f: &Fixture) {
        crate::services::security_readiness_service::ready_test_replica(&f.db).await;
        enable(f, flags::SPECIALIST_TRANSFER).await;
    }

    #[tokio::test]
    async fn specialist_closures_with_flag_off_block_both_invitations_after_reactivation() {
        let f = fixture("consent_specialist").await;
        ready(&f).await;
        let a = agent(&f).await;
        let review = review(&f, &a.id, &f.admin, true).await.unwrap();
        let first = propose(&f, &review, true).await;
        let second = propose(&f, &review, true).await;
        flags::set_platform_override(
            &f.db,
            flags::SPECIALIST_TRANSFER,
            &flags::FlagTarget::Global,
            false,
            &f.admin,
        )
        .await
        .unwrap();
        let state = || State(test_utils::test_app_state(f.db.clone()));
        assert!(
            api::decline(
                state(),
                test_utils::test_auth_user(&f.admin),
                Path(first.invitation_id.clone())
            )
            .await
            .is_ok()
        );
        assert!(
            api::withdraw(
                state(),
                test_utils::test_auth_user(&f.owner),
                Path(second.invitation_id.clone())
            )
            .await
            .is_ok()
        );
        assert!(consent::incoming(&f.db, &f.admin).await.unwrap().is_empty());
        enable(&f, flags::SPECIALIST_TRANSFER).await;
        for (row, outcome) in [(&first, "declined"), (&second, "withdrawn")] {
            let stored = f
                .db
                .collection::<Document>(crate::models::ownership_transfer::PENDING_COLLECTION_NAME)
                .find_one(doc! {"invitation_id":&row.invitation_id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                stored
                    .get_document("closed")
                    .unwrap()
                    .get_str("outcome")
                    .unwrap(),
                outcome
            );
            assert!(!stored.contains_key("accepted_at"));
            assert!(matches!(
                accept(&f, row, &f.admin, None).await,
                Err(AppError::Conflict(_))
            ));
        }
        let fresh = propose(&f, &review, true).await;
        assert!(accept(&f, &fresh, &f.admin, None).await.is_ok());
    }

    #[tokio::test]
    async fn owner_only_live_personal_specialist_and_private_pin_blocker() {
        let f = fixture("specialist_transfer_gate").await;
        let a = agent(&f).await;
        assert!(review(&f, &a.id, &f.admin, true).await.is_err());
        let probe = || {
            api::authorization(
                State(test_utils::test_app_state(f.db.clone())),
                test_utils::test_auth_user(&f.owner),
                Path((ResourceKind::Specialist, a.id.clone())),
            )
        };
        let Json(disabled) = Box::pin(probe()).await.unwrap();
        assert!(!disabled.can_transfer && disabled.resource.is_none());
        ready(&f).await;
        assert!(Box::pin(probe()).await.unwrap().0.can_transfer);
        for (actor, key, human) in [
            (f.admin.as_str(), None, true),
            (&f.owner, Some("key"), true),
            (&f.owner, None, false),
        ] {
            assert!(
                Box::pin(preview_with_agent(
                    &f.db,
                    actor,
                    key,
                    human,
                    ResourceKind::Specialist,
                    &a.id,
                    &f.admin,
                    10
                ))
                .await
                .is_err()
            );
        }
        let agents = f.db.collection::<Document>(AGENTS);
        let filter = doc! {"_id":&a.id};
        agents.update_one(filter.clone(),doc!{"$set":{"skills":[{"source":"ornn","skill_id":Uuid::new_v4().to_string(),"name":"private","version":"1","sha256":"a".repeat(64)}]}}).await.unwrap();
        let sender = review(&f, &a.id, &f.admin, true).await.unwrap();
        assert!(sender.blockers.is_empty());
        assert!(
            serde_json::to_value(&sender.specialist).unwrap()["skills"][0]
                .get("visible")
                .is_none()
        );
        let offer = propose(&f, &sender, true).await;
        let rows = inbox(&f).await;
        assert!(!rows[0]["blockers"].as_array().unwrap().is_empty());
        assert!(accept(&f, &offer, &f.admin, None).await.is_err());
        for set in [
            doc! {"kind":"nyxbot"},
            doc! {"kind":"specialist","destroyed_at":bson::DateTime::now()},
            doc! {"destroyed_at":null,"user_id":&f.destination},
        ] {
            agents
                .update_one(filter.clone(), doc! {"$set":set})
                .await
                .unwrap();
            assert!(review(&f, &a.id, &f.admin, true).await.is_err());
        }
    }

    #[tokio::test]
    async fn person_accepts_once_and_retains_readable_source_history() {
        let f = fixture("specialist_transfer_person").await;
        ready(&f).await;
        let a = agent(&f).await;
        let preview = review(&f, &a.id, &f.admin, true).await.unwrap();
        assert_ne!(
            preview.version,
            review(&f, &a.id, &f.admin, false).await.unwrap().version
        );
        let row = propose(&f, &preview, true).await;
        assert!(accept(&f, &row, &f.owner, None).await.is_err());
        let (one, two) = tokio::join!(
            Box::pin(accept(&f, &row, &f.admin, None)),
            Box::pin(accept(&f, &row, &f.admin, None))
        );
        assert!(one.is_ok() || two.is_ok());
        let _ = accept(&f, &row, &f.admin, None).await.unwrap();
        assert_eq!(
            f.db.collection::<Document>(TRANSFERS)
                .count_documents(doc! {"resource_id":&a.id})
                .await
                .unwrap(),
            1
        );
        assert!(team::live_specialist(&f.db, &f.owner, &a.id).await.is_err());
        assert!(!team::threads(&f.db, &a, 10).await.unwrap().is_empty());
        let new = team::live_specialist(&f.db, &f.admin, &a.name)
            .await
            .unwrap();
        assert_ne!(a.id, new.id);
        assert_eq!(new.memory.len(), 1);
        f.db.collection::<Document>(PENDING_COLLECTION_NAME)
            .delete_one(doc! {"_id":&row.request_id})
            .await
            .unwrap();
        flags::set_platform_override(
            &f.db,
            flags::SPECIALIST_TRANSFER,
            &flags::FlagTarget::Global,
            false,
            &f.admin,
        )
        .await
        .unwrap();
        let Json(replayed) = accept(&f, &row, &f.admin, None).await.unwrap();
        assert_eq!(replayed.transfer_id, row.request_id);
        assert!(accept(&f, &row, &f.owner, None).await.is_err());
        assert!(
            accept(&f, &row, &f.admin, Some(("unexpected", "mapping")))
                .await
                .is_err()
        );
        assert!(!new.grants.account_read);
        assert!(new.home_conversation_id.is_none());
    }

    #[tokio::test]
    async fn stale_manifest_conflicts_without_retiring_source() {
        let f = fixture("specialist_transfer_stale").await;
        ready(&f).await;
        let a = agent(&f).await;
        let row = propose(&f, &review(&f, &a.id, &f.admin, true).await.unwrap(), true).await;
        f.db.collection::<Document>(AGENTS)
            .update_one(doc! {"_id":&a.id}, doc! {"$set":{"description":"Changed"}})
            .await
            .unwrap();
        assert!(matches!(
            accept(&f, &row, &f.admin, None).await,
            Err(AppError::Conflict(_))
        ));
        assert!(team::live_specialist(&f.db, &f.owner, &a.id).await.is_ok());
    }

    async fn members(f: &Fixture) {
        for (person, role) in [(&f.admin, OrgRole::Admin), (&f.owner, OrgRole::Member)] {
            f.db.collection::<crate::models::org_membership::OrgMembership>(
                crate::models::org_membership::COLLECTION_NAME,
            )
            .insert_one(test_utils::test_membership(
                &f.destination,
                person,
                role,
                None,
            ))
            .await
            .unwrap();
        }
        enable(f, "assistant:org-agents").await;
    }

    #[tokio::test]
    async fn admin_can_accept_after_pin_publication_and_cancels_before_retirement() {
        use crate::services::ownership_transfer_access::OwnershipPlatformAccess;
        use std::sync::atomic::{AtomicUsize, Ordering};
        static READS: AtomicUsize = AtomicUsize::new(0);
        static CANCELS: AtomicUsize = AtomicUsize::new(0);
        let f = fixture("transfer_org_pin_review").await;
        ready(&f).await;
        members(&f).await;
        let a = agent(&f).await;
        f.db.collection::<Document>(AGENTS).update_one(doc!{"_id":&a.id},doc!{"$set":{
            "skills":[{"source":"ornn","skill_id":Uuid::new_v4().to_string(),"name":"research","version":"1","sha256":"a".repeat(64)}]
        }}).await.unwrap();
        let preview = review(&f, &a.id, &f.destination, true).await.unwrap();
        assert!(preview.blockers.is_empty());
        let offer = propose(&f, &preview, true).await;
        assert!(
            !inbox(&f).await[0]["blockers"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        let options = specialist::Options {
            state: Some(std::sync::Arc::new(test_utils::test_app_state(
                f.db.clone(),
            ))),
            pin_check: Some(|_, candidate, reader| {
                Box::pin(async move {
                    assert_ne!(candidate.user_id, reader);
                    assert_eq!(
                        candidate.org_maintainer_user_ids.as_deref(),
                        Some([reader.to_owned()].as_slice())
                    );
                    READS.fetch_add(1, Ordering::SeqCst);
                    vec![specialist::Pin {
                        name: candidate.skills[0].name.clone(),
                        version: candidate.skills[0].version.clone(),
                        visible: Some(true),
                    }]
                })
            }),
            cancel: Some(|state, owner, id| {
                Box::pin(async move {
                    assert!(team::live_specialist(&state.db, owner, id).await.is_ok());
                    CANCELS.fetch_add(1, Ordering::SeqCst);
                })
            }),
            ..Default::default()
        };
        let visible = Box::pin(specialist::recipient_review(
            &f.db, &offer, &f.admin, &options, 10,
        ))
        .await
        .unwrap();
        assert_eq!(visible.version, preview.version);
        assert!(visible.blockers.is_empty());
        let run = || {
            Box::pin(transfer_with_platform(
                &f.db,
                None,
                TransferCommand {
                    actor: &f.owner,
                    api_key_id: None,
                    first_party_human: true,
                    kind: ResourceKind::Specialist,
                    resource_id: &a.id,
                    destination: &f.destination,
                    request_id: &offer.request_id,
                    expected_version: &offer.preview_version,
                    capacity: 10,
                },
                OwnershipPlatformAccess::Absent,
                TransferDecision::Accept {
                    recipient_session: None,
                    invitation_id: offer.invitation_id.clone(),
                    recipient: crate::services::audit_service::AuditActor::from_auth_user(
                        &test_utils::test_auth_user(&f.admin),
                    ),
                    enforce_admin_mfa: false,
                },
                options.clone(),
            ))
        };
        let held = specialist::acquire_leases(&f.db, ResourceKind::Specialist, &a.id, &f.owner)
            .await
            .unwrap();
        assert!(matches!(run().await, Err(AppError::Conflict(_))));
        assert_eq!(CANCELS.load(Ordering::SeqCst), 0);
        for token in held {
            crate::services::coordination_service::LeaseStore::release(&f.db, &token)
                .await
                .unwrap();
        }
        let outcome = run().await.unwrap();
        assert!(matches!(outcome, TransferOutcome::Completed(_)));
        assert_eq!(READS.load(Ordering::SeqCst), 3);
        assert_eq!(CANCELS.load(Ordering::SeqCst), 1);
        assert!(team::live_specialist(&f.db, &f.owner, &a.id).await.is_err());
    }

    #[tokio::test]
    async fn admin_maps_owned_services_keeps_restrictions_and_excludes_memory() {
        let f = fixture("specialist_transfer_org").await;
        ready(&f).await;
        members(&f).await;
        let a = agent(&f).await;
        let [source, target, keep, drop] = std::array::from_fn(|_| Uuid::new_v4().to_string());
        let services = f.db.collection::<UserService>(USER_SERVICES);
        for (id, owner, slug) in [
            (&source, &f.owner, "mail"),
            (&target, &f.destination, "mail"),
            (&keep, &f.destination, "work"),
            (&drop, &f.owner, "other"),
        ] {
            services
                .insert_one(test_utils::test_user_service(
                    id,
                    owner,
                    slug,
                    &Uuid::new_v4().to_string(),
                    None,
                    None,
                ))
                .await
                .unwrap();
        }
        let mut set = doc! {"grants.service_ids":[&source,&keep,&drop]};
        set.insert(format!("guest_access.{source}"), "read");
        for field in ["operation_scopes", "guest_operation_scopes"] {
            set.insert(
                format!("{field}.{source}"),
                doc! {"revision":9_i64,"operations":[]},
            );
        }
        f.db.collection::<Document>(AGENTS)
            .update_one(doc! {"_id":&a.id}, doc! {"$set":set})
            .await
            .unwrap();
        let row = propose(
            &f,
            &review(&f, &a.id, &f.destination, false).await.unwrap(),
            false,
        )
        .await;
        assert!(accept(&f, &row, &f.owner, None).await.is_err());
        assert!(
            accept(&f, &row, &f.admin, Some((&source, &keep)))
                .await
                .is_err()
        );
        let _ = accept(&f, &row, &f.admin, Some((&source, &target)))
            .await
            .unwrap();
        let new = team::live_specialist(&f.db, &f.destination, &a.name)
            .await
            .unwrap();
        assert!(new.memory.is_empty());
        assert_eq!(new.grants.service_ids, vec![target.clone(), keep]);
        assert_eq!(new.guest_access[&target].as_str(), "read");
        assert_eq!(new.operation_scopes[&target].revision, 0);
        assert!(new.guest_operation_scopes[&target].operations.is_empty());
        assert_eq!(new.org_user_ids, Some(vec![f.admin.clone()]));
        let audits =
            f.db.collection::<Document>(crate::models::audit_log::COLLECTION_NAME);
        for (owner, human, ip, client) in [
            (&f.owner, &f.owner, "192.0.2.1", "giver-client"),
            (&f.destination, &f.admin, "192.0.2.2", "recipient-client"),
        ] {
            assert_eq!(audits.count_documents(doc!{
                "event_type":"admin_ownership_transferred", "event_data.owner_user_id":owner,
                "event_data.accepted_by":&f.admin, "user_id":human, "ip_address":ip, "user_agent":client
            }).await.unwrap(), 1);
        }
    }

    #[tokio::test]
    async fn admin_scope_replaces_excluded_keep_with_map_or_drop() {
        let f = fixture("transfer_scoped_keep").await;
        ready(&f).await;
        members(&f).await;
        let a = agent(&f).await;
        let [excluded, alternative, unrelated] =
            std::array::from_fn(|_| Uuid::new_v4().to_string());
        for (id, slug) in [
            (&excluded, "mail"),
            (&alternative, "mail"),
            (&unrelated, "other"),
        ] {
            f.db.collection::<UserService>(USER_SERVICES)
                .insert_one(test_utils::test_user_service(
                    id,
                    &f.destination,
                    slug,
                    &Uuid::new_v4().to_string(),
                    None,
                    None,
                ))
                .await
                .unwrap();
        }
        f.db.collection::<Document>(AGENTS)
            .update_one(
                doc! {"_id":&a.id},
                doc! {"$set":{"grants.service_ids":[&excluded,&unrelated]}},
            )
            .await
            .unwrap();
        f.db.collection::<Document>(crate::models::org_membership::COLLECTION_NAME)
            .update_one(
                doc! {"member_user_id":&f.admin},
                doc! {"$set":{"allowed_service_ids":[&alternative],"scope_source":"override"}},
            )
            .await
            .unwrap();
        let row = propose(
            &f,
            &review(&f, &a.id, &f.destination, true).await.unwrap(),
            true,
        )
        .await;
        let offers = inbox(&f).await;
        let grants = &offers[0]["specialist"]["grants"];
        assert_eq!(grants[0]["outcome"], "map");
        assert_eq!(grants[1]["outcome"], "drop");
        let _ = accept(&f, &row, &f.admin, Some((&excluded, &alternative)))
            .await
            .unwrap();
        assert_eq!(
            team::live_specialist(&f.db, &f.destination, &a.name)
                .await
                .unwrap()
                .grants
                .service_ids,
            vec![alternative]
        );
    }

    #[tokio::test]
    async fn two_admins_have_one_winner_and_one_conflict() {
        let f = fixture("transfer_admin_race").await;
        ready(&f).await;
        members(&f).await;
        let other = Uuid::new_v4().to_string();
        f.db.collection::<User>(USERS)
            .insert_one(test_utils::test_user(&other, UserType::Person))
            .await
            .unwrap();
        f.db.collection::<crate::models::org_membership::OrgMembership>(
            crate::models::org_membership::COLLECTION_NAME,
        )
        .insert_one(test_utils::test_membership(
            &f.destination,
            &other,
            OrgRole::Admin,
            None,
        ))
        .await
        .unwrap();
        let a = agent(&f).await;
        let offer = propose(
            &f,
            &review(&f, &a.id, &f.destination, true).await.unwrap(),
            true,
        )
        .await;
        let (one, two) = tokio::join!(
            Box::pin(accept(&f, &offer, &f.admin, None)),
            Box::pin(accept(&f, &offer, &other, None))
        );
        assert!(matches!(
            (one, two),
            (Ok(_), Err(AppError::Conflict(_))) | (Err(AppError::Conflict(_)), Ok(_))
        ));
    }

    #[tokio::test]
    async fn ordinary_relink_fences_a_retired_personal_specialist() {
        let f = fixture("transfer_relink_revision").await;
        ready(&f).await;
        let first = agent(&f).await;
        let mut second = first.clone();
        second.id = Uuid::new_v4().to_string();
        second.name = "next".into();
        second.home_conversation_id = None;
        let agents = f.db.collection::<AssistantAgent>(AGENTS);
        agents.insert_one(&second).await.unwrap();
        let bot = insert_bot(&f).await;
        f.db.collection::<Document>(BOTS)
            .update_one(doc! {"_id":&bot.id}, doc! {"$set":{"platform":"slack"}})
            .await
            .unwrap();
        let state = test_utils::test_app_state(f.db.clone());
        let (link, _) = Box::pin(crate::handlers::nyxbot::connect(
            &state, &f.owner, None, &bot.id, &first,
        ))
        .await
        .unwrap();
        Box::pin(crate::services::nyxbot_channel_setup_service::link(
            &state, &f.owner, &link.id, &second,
        ))
        .await
        .unwrap();
        assert_eq!(
            agents
                .find_one(doc! {"_id":&second.id})
                .await
                .unwrap()
                .unwrap()
                .channel_link_revision,
            1
        );
        let offer = propose(
            &f,
            &review(&f, &first.id, &f.admin, true).await.unwrap(),
            true,
        )
        .await;
        let _ = accept(&f, &offer, &f.admin, None).await.unwrap();
        assert!(
            Box::pin(crate::services::nyxbot_channel_setup_service::link(
                &state, &f.owner, &link.id, &first
            ))
            .await
            .is_err()
        );
    }

    async fn move_bot(organization: bool, stale_gateway: bool) {
        let f = fixture("specialist_transfer_bot").await;
        ready(&f).await;
        if organization {
            members(&f).await;
        }
        let a = agent(&f).await;
        let bot = insert_bot(&f).await;
        // Telegram always needs CMA. Exercise the direct relay without external IO.
        f.db.collection::<Document>(BOTS)
            .update_one(doc! {"_id":&bot.id}, doc! {"$set":{"platform":"slack"}})
            .await
            .unwrap();
        let mut state = test_utils::test_app_state(f.db.clone());
        state.encryption_keys = std::sync::Arc::new(fixtures::staged_keys());
        let (link, _) = Box::pin(crate::handlers::nyxbot::connect(
            &state, &f.owner, None, &bot.id, &a,
        ))
        .await
        .unwrap();
        let destination = if organization {
            &f.destination
        } else {
            &f.admin
        };
        if organization {
            let preview = review(&f, &a.id, destination, true).await.unwrap();
            assert!(preview.blockers.is_empty());
            let offer = propose(&f, &preview, true).await;
            assert!(
                !inbox(&f).await[0]["blockers"]
                    .as_array()
                    .unwrap()
                    .is_empty()
            );
            assert!(accept(&f, &offer, &f.admin, None).await.is_err());
            enable(&f, crate::services::org_channel_service::FLAG).await;
            flags::set_platform_override(
                &f.db,
                crate::services::org_channel_service::FLAG,
                &flags::FlagTarget::User(f.owner.clone()),
                false,
                &f.admin,
            )
            .await
            .unwrap();
            let rows = inbox(&f).await;
            assert_eq!(rows[0]["blockers"], serde_json::json!([]));
            assert_eq!(rows[0]["invitation_id"], offer.invitation_id);
        }
        if stale_gateway {
            f.db.collection::<Document>(CHANNELS)
                .update_one(doc! {"_id":&link.id}, doc! {"$set":{"transport":"gateway"}})
                .await
                .unwrap();
        }
        let preview = review(&f, &a.id, destination, true).await.unwrap();
        assert!(preview.routes_to_retire > 0);
        let row = propose(&f, &preview, true).await;
        if stale_gateway {
            let mut session = f.db.client().start_session().await.unwrap();
            session.start_transaction().await.unwrap();
            let mut transferred = a.clone();
            transferred.id = Uuid::new_v4().to_string();
            transferred.user_id = destination.clone();
            f.db.collection::<AssistantAgent>(AGENTS)
                .insert_one(&transferred)
                .session(&mut session)
                .await
                .unwrap();
            f.db.collection::<Document>(BOTS)
                .update_one(
                    doc! {"_id":&bot.id},
                    doc! {"$set":{"user_id":destination,"ownership_version":1_i64}},
                )
                .session(&mut session)
                .await
                .unwrap();
            let mut gateway = link.clone();
            gateway.transport = "gateway".into();
            Box::pin(
                crate::services::nyxbot_channel_connection_service::stage_transfer(
                    &state,
                    &mut session,
                    &gateway,
                    destination,
                    &transferred,
                    None,
                    true,
                ),
            )
            .await
            .unwrap();
            session.commit_transaction().await.unwrap();
            f.db.collection::<Document>(BOTS)
                .update_one(
                    doc! {"_id":&bot.id},
                    doc! {"$inc":{"ownership_version":2_i64}},
                )
                .await
                .unwrap();
            let staged = f.db.collection::<Document>(CHANNELS);
            let mut broken = staged
                .find_one(doc! {"agent_id":&transferred.id})
                .await
                .unwrap()
                .unwrap();
            broken.insert("_id", "broken-proof");
            broken.remove("transfer_releases");
            broken.insert("transfer_retry_at", bson::DateTime::from_millis(0));
            staged.insert_one(&broken).await.unwrap();
            Box::pin(
                crate::services::nyxbot_channel_connection_service::retry_transfers(
                    &state,
                    &crate::handlers::nyxbot::GatewayConnection,
                ),
            )
            .await
            .unwrap();
            for code in ["invalid_release_proof", "ownership_changed"] {
                assert_eq!(
                    staged
                        .count_documents(doc! {"agent_id":&transferred.id,"transfer_failure":code,
                        "transfer_retry_at":{"$exists":false},"transfer_claim":{"$exists":false}})
                        .await
                        .unwrap(),
                    1
                );
            }
            staged
                .delete_one(doc! {"_id":"broken-proof"})
                .await
                .unwrap();
            let paused = Box::pin(
                crate::services::nyxbot_channel_connection_service::resume_transfer(
                    &state,
                    &transferred.id,
                    destination,
                    &crate::handlers::nyxbot::GatewayConnection,
                ),
            )
            .await
            .unwrap();
            assert!(paused);
            assert_eq!(f.db.collection::<Document>(CHANNELS).count_documents(doc!{"agent_id":&transferred.id,"status":"failed","last_error":"transfer_relink_pending","transport":"gateway"}).await.unwrap(),1);
            return;
        }
        let live =
            f.db.collection::<ChannelBot>(BOTS)
                .find_one(doc! {"_id":&bot.id})
                .await
                .unwrap()
                .unwrap();
        crate::services::channel_bot_service::record_inbound_success(
            &f.db,
            &live,
            crate::services::channel_inbound_service::InboundSource::Webhook,
        )
        .await;
        crate::services::channel_bot_service::record_outbound_outcome(&f.db, &bot.id, None).await;
        assert_eq!(f.db.collection::<Document>(BOTS).count_documents(doc!{"_id":&bot.id,
            "diagnostics.last_inbound_at":{"$type":"date"},"diagnostics.last_outbound_at":{"$type":"date"}}).await.unwrap(),1);
        assert_eq!(
            review(&f, &a.id, destination, true).await.unwrap().version,
            row.preview_version
        );
        if organization {
            let Json(accepted) = accept(&f, &row, &f.admin, None).await.unwrap();
            assert!(!accepted.channels_paused);
        } else {
            // Simulate response loss immediately after commit and before inline setup.
            let options = specialist::Options {
                state: Some(std::sync::Arc::new(state.clone())),
                cancel: Some(|_, _, _| Box::pin(async {})),
                ..Default::default()
            };
            let outcome = Box::pin(transfer_with_platform(
                &f.db,
                Some(&state.encryption_keys),
                TransferCommand {
                    actor: &f.owner,
                    api_key_id: None,
                    first_party_human: true,
                    kind: ResourceKind::Specialist,
                    resource_id: &a.id,
                    destination,
                    request_id: &row.request_id,
                    expected_version: &row.preview_version,
                    capacity: 10,
                },
                crate::services::ownership_transfer_access::OwnershipPlatformAccess::Absent,
                TransferDecision::Accept {
                    recipient_session: None,
                    invitation_id: row.invitation_id.clone(),
                    recipient: crate::services::audit_service::AuditActor::from_auth_user(
                        &test_utils::test_auth_user(&f.admin),
                    ),
                    enforce_admin_mfa: false,
                },
                options,
            ))
            .await
            .unwrap();
            assert!(matches!(outcome, TransferOutcome::Completed(_)));
            let links = f.db.collection::<Document>(CHANNELS);
            assert_eq!(
                links
                    .count_documents(
                        doc! {"last_error":"transfer_relink_pending","status":"failed"}
                    )
                    .await
                    .unwrap(),
                1
            );
            f.db.collection::<Document>(PENDING_COLLECTION_NAME)
                .delete_one(doc! {"_id":&row.request_id})
                .await
                .unwrap();
            flags::set_platform_override(
                &f.db,
                flags::SPECIALIST_TRANSFER,
                &flags::FlagTarget::Global,
                false,
                &f.admin,
            )
            .await
            .unwrap();
            let (worker, one, two) = tokio::join!(
                Box::pin(
                    crate::services::nyxbot_channel_connection_service::retry_transfers(
                        &state,
                        &crate::handlers::nyxbot::GatewayConnection
                    )
                ),
                Box::pin(accept(&f, &row, &f.admin, None)),
                Box::pin(accept(&f, &row, &f.admin, None))
            );
            worker.unwrap();
            for result in [one, two] {
                assert!(!result.unwrap().0.channels_paused);
            }
            assert_eq!(
                links
                    .count_documents(doc! {"channel_bot_id":&bot.id,"status":"active"})
                    .await
                    .unwrap(),
                1
            );
        }
        let new = team::live_specialist(&f.db, destination, &a.name)
            .await
            .unwrap();
        let current =
            f.db.collection::<Document>(CHANNELS)
                .find_one(doc! {"channel_bot_id":&bot.id,"agent_id":&new.id,"status":"active"})
                .await
                .unwrap()
                .unwrap();
        assert_eq!(current.get_i64("bot_ownership_version"), Ok(1));
        assert_eq!(current.get_document("org_specialist").is_ok(), organization);
        assert!(current.get_array("owner_sender_ids").unwrap().is_empty());
        assert!(
            f.db.collection::<Document>(CONVERSATIONS)
                .find_one(doc! {"_id":&link.route_id,"retired_by_transfer":true})
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn moves_personal_bot() {
        Box::pin(move_bot(false, false)).await;
    }
    #[tokio::test]
    async fn gateway_relink_stays_paused_after_round_trip() {
        Box::pin(move_bot(false, true)).await;
    }
    #[tokio::test]
    async fn moves_org_bot_with_channel_gate() {
        Box::pin(move_bot(true, false)).await;
    }
}

struct Fixture {
    db: Database,
    admin: String,
    owner: String,
    destination: String,
    service: DownstreamService,
}

async fn fixture(label: &str) -> Fixture {
    test_utils::init_test_audit_chain_hmac_key();
    let db = test_utils::connect_transaction_test_database(label).await;
    role_service::seed_system_roles(&db).await.unwrap();
    let roles = role_service::get_platform_role_ids(&db).await.unwrap();
    let admin = Uuid::new_v4().to_string();
    let owner = Uuid::new_v4().to_string();
    let destination = Uuid::new_v4().to_string();
    let mut user = test_utils::test_user(&admin, UserType::Person);
    user.role_ids.push(roles.admin);
    db.collection::<User>(USERS)
        .insert_many([
            user,
            test_utils::test_user(&owner, UserType::Person),
            test_utils::test_user(&destination, UserType::Org),
        ])
        .await
        .unwrap();
    let mut service = crate::models::downstream_service::test_helpers::dummy_service();
    service.id = Uuid::new_v4().to_string();
    service.slug = format!("transfer-{}", service.id);
    service.created_by = owner.clone();
    service.visibility = "private".into();
    service.service_category = "connection".into();
    service.requires_user_credential = true;
    db.collection::<DownstreamService>(SERVICES)
        .insert_one(&service)
        .await
        .unwrap();
    Fixture {
        db,
        admin,
        owner,
        destination,
        service,
    }
}

async fn move_resource(
    f: &Fixture,
    kind: ResourceKind,
    id: &str,
    destination: &str,
    version: &str,
    request: &str,
) -> crate::errors::AppResult<crate::models::ownership_transfer::OwnershipTransfer> {
    let keys = test_utils::test_encryption_keys();
    transfer_with_keys(
        &f.db,
        Some(&keys),
        TransferCommand {
            actor: &f.admin,
            api_key_id: None,
            first_party_human: true,
            kind,
            resource_id: id,
            destination,
            request_id: request,
            expected_version: version,
            capacity: 5,
        },
    )
    .await
}

async fn insert_bot(f: &Fixture) -> ChannelBot {
    let id = Uuid::new_v4().to_string();
    let doc = doc! { "_id": &id, "user_id": &f.owner, "platform": "telegram", "label": "Team bot",
    "credential_source": "user", "bot_token_encrypted": bson::Binary { subtype: bson::spec::BinarySubtype::Generic, bytes: super::channel_bot_record::encrypt(&fixtures::staged_keys(), &id, &f.owner, "bot_token_encrypted", "transfer-token").await.unwrap() },
    "platform_bot_id": "remote-bot", "platform_bot_username": "team_bot", "webhook_registered": true,
    "webhook_secret_hash": "original-secret-hash", "status": "active", "is_active": true,
    "created_at": bson::DateTime::now(), "updated_at": bson::DateTime::now() };
    f.db.collection::<Document>(BOTS)
        .insert_one(&doc)
        .await
        .unwrap();
    bson::from_document(doc).unwrap()
}

async fn insert_x_bot(f: &Fixture) -> (ChannelBot, UserApiKey) {
    insert_x_bot_for(&f.db, &f.owner, &f.admin).await
}

pub(super) async fn insert_x_bot_for(
    db: &mongodb::Database,
    owner: &str,
    admin: &str,
) -> (ChannelBot, UserApiKey) {
    let provider_id = Uuid::new_v4().to_string();
    let mut provider: ProviderConfig = bson::from_document(doc! {
        "_id": &provider_id,
        "slug": "twitter",
        "name": "X",
        "provider_type": "oauth2",
        "is_active": true,
        "authorization_url": "https://x.com/i/oauth2/authorize",
        "token_url": "https://api.x.com/2/oauth2/token",
        "supports_pkce": true,
        "credential_mode": "user",
        "default_scopes": X_REQUIRED_SCOPES,
        "created_by": admin,
        "created_at": bson::DateTime::now(),
        "updated_at": bson::DateTime::now(),
    })
    .unwrap();
    provider.client_id_encrypted =
        Some(fixtures::provider(&provider.id, "client_id_encrypted", b"platform-client").await);
    provider.client_secret_encrypted =
        Some(fixtures::provider(&provider.id, "client_secret_encrypted", b"platform-secret").await);
    db.collection(PROVIDERS).insert_one(provider).await.unwrap();

    let internal_connection_id = Uuid::new_v4().to_string();
    let key_id = Uuid::new_v4().to_string();
    let mut key: UserApiKey = bson::from_document(doc! {
        "_id": &key_id,
        "user_id": owner,
        "label": "X account",
        "credential_type": "oauth2",
        "credential_source": "platform",
        "provider_config_id": &provider_id,
        "connection_id": &internal_connection_id,
        "source": "channel_onboarding",
        "source_id": &internal_connection_id,
        "status": "active",
        "token_scopes": X_REQUIRED_SCOPES.join(" "),
        "created_at": bson::DateTime::now(),
        "updated_at": bson::DateTime::now(),
    })
    .unwrap();
    key.access_token_encrypted = Some(
        fixtures::key(
            &key.id,
            &key.user_id,
            "access_token_encrypted",
            b"live-x-access-token",
        )
        .await,
    );
    key.refresh_token_encrypted = Some(
        fixtures::key(
            &key.id,
            &key.user_id,
            "refresh_token_encrypted",
            b"rotating-x-refresh-token",
        )
        .await,
    );
    db.collection::<UserApiKey>(USER_API_KEYS)
        .insert_one(&key)
        .await
        .unwrap();

    let bot: ChannelBot = bson::from_document(doc! {
        "_id": Uuid::new_v4().to_string(),
        "user_id": owner,
        "platform": "x",
        "label": "Support on X",
        "credential_source": "connection",
        "connection_id": &key.id,
        "poll_cursor": "100",
        "bot_token_encrypted": bson::Binary {
            subtype: bson::spec::BinarySubtype::Generic,
            bytes: vec![],
        },
        "platform_bot_id": "10",
        "platform_bot_username": "support",
        "webhook_registered": false,
        "webhook_secret_hash": "",
        "status": "active",
        "is_active": true,
        "created_at": bson::DateTime::now(),
        "updated_at": bson::DateTime::now(),
    })
    .unwrap();
    db.collection::<ChannelBot>(BOTS)
        .insert_one(&bot)
        .await
        .unwrap();
    (bot, key)
}

#[tokio::test]
async fn x_channel_onboarding_transfer_moves_one_live_credential_and_rotates_callback_handle() {
    let f = fixture("ownership_x_oauth").await;
    f.db.collection::<Document>(USERS)
        .update_one(
            doc! { "_id": &f.owner },
            doc! { "$set": { "user_type": "org" } },
        )
        .await
        .unwrap();
    f.db.collection::<Document>(USERS)
        .update_one(
            doc! { "_id": &f.destination },
            doc! { "$set": { "user_type": "person" } },
        )
        .await
        .unwrap();
    let (bot, key) = insert_x_bot(&f).await;
    let state = test_utils::test_app_state(f.db.clone());
    let preview = preview(
        &f.db,
        &f.admin,
        ResourceKind::ChannelBot,
        &bot.id,
        &f.destination,
        5,
    )
    .await
    .unwrap();
    assert!(preview.blockers.is_empty(), "{:?}", preview.blockers);
    assert!(preview.moves_oauth_credential);
    assert_eq!(preview.destination_type, "person");

    let axum::Json(http_preview) = crate::handlers::admin_ownership::preview(
        axum::extract::State(state.clone()),
        test_utils::test_auth_user(&f.admin),
        axum::extract::Path((ResourceKind::ChannelBot, bot.id.clone())),
        axum::Json(crate::handlers::admin_ownership::PreviewRequest {
            include_memory: None,
            new_owner_user_id: f.destination.clone(),
        }),
    )
    .await
    .unwrap();
    assert!(http_preview.effects.iter().any(|effect| {
        effect
            == "The bot's dedicated X connection moves to the new owner. The connected X account and existing token copies are unchanged."
    }));

    let request_id = Uuid::new_v4().to_string();
    move_resource(
        &f,
        ResourceKind::ChannelBot,
        &bot.id,
        &f.destination,
        &preview.version,
        &request_id,
    )
    .await
    .unwrap();

    let moved_bot =
        f.db.collection::<ChannelBot>(BOTS)
            .find_one(doc! { "_id": &bot.id })
            .await
            .unwrap()
            .unwrap();
    let moved_key =
        f.db.collection::<UserApiKey>(USER_API_KEYS)
            .find_one(doc! { "_id": &key.id })
            .await
            .unwrap()
            .unwrap();
    assert_eq!(moved_bot.user_id, f.destination);
    assert_eq!(moved_bot.connection_id.as_deref(), Some(key.id.as_str()));
    assert_eq!(moved_key.id, key.id);
    assert_eq!(moved_key.user_id, f.destination);
    let rebound = super::credential_record_service::CredentialRecord::key(&moved_key);
    let old_context = super::credential_record_service::CredentialRecord::captured_key(
        &moved_key.id,
        &f.owner,
        &moved_key.secret_context_versions,
    );
    for (field, encrypted, expected) in [
        (
            "access_token_encrypted",
            moved_key.access_token_encrypted.as_deref().unwrap(),
            "live-x-access-token",
        ),
        (
            "refresh_token_encrypted",
            moved_key.refresh_token_encrypted.as_deref().unwrap(),
            "rotating-x-refresh-token",
        ),
    ] {
        assert_eq!(moved_key.secret_context_versions.get(field), Some(&3));
        assert_eq!(
            rebound
                .text(&state.encryption_keys, field, encrypted)
                .await
                .unwrap()
                .as_str(),
            expected,
        );
        assert!(
            old_context
                .decrypt(&state.encryption_keys, field, encrypted)
                .await
                .is_err()
        );
    }
    assert_ne!(moved_key.connection_id, key.connection_id);
    assert_eq!(moved_key.connection_id, moved_key.source_id);
    assert_eq!(moved_key.credential_epoch, key.credential_epoch);

    let token = channel_credentials::connection_token(
        &f.db,
        &state.encryption_keys,
        &f.destination,
        &key.id,
        "twitter",
        X_REQUIRED_SCOPES,
    )
    .await
    .unwrap();
    assert_eq!(token.as_str(), "live-x-access-token");
    assert!(
        channel_credentials::connection_token(
            &f.db,
            &state.encryption_keys,
            &f.owner,
            &key.id,
            "twitter",
            X_REQUIRED_SCOPES,
        )
        .await
        .is_err()
    );

    assert!(
        crate::services::user_api_key_service::write_oauth_tokens_to_key(
            &f.db,
            &state.encryption_keys,
            key.connection_id.as_deref().unwrap(),
            "stale-callback-access",
            Some("stale-callback-refresh"),
            Some(&X_REQUIRED_SCOPES.join(" ")),
            None,
            None,
        )
        .await
        .is_err()
    );
    let stale_refresh = crate::services::user_token_service::refresh_user_api_key_in_place(
        &f.db,
        &state.encryption_keys,
        &key,
        None,
    )
    .await
    .unwrap();
    assert_eq!(stale_refresh.user_id, f.destination);
    let current = super::credential_record_service::CredentialRecord::key(&stale_refresh);
    let old = super::credential_record_service::CredentialRecord::captured_key(
        &stale_refresh.id,
        &f.owner,
        &stale_refresh.secret_context_versions,
    );
    let encrypted = stale_refresh.refresh_token_encrypted.as_deref().unwrap();
    assert_eq!(
        current
            .text(&state.encryption_keys, "refresh_token_encrypted", encrypted)
            .await
            .unwrap()
            .as_str(),
        "rotating-x-refresh-token"
    );
    assert!(
        old.text(&state.encryption_keys, "refresh_token_encrypted", encrypted)
            .await
            .is_err()
    );

    let oauth = wiremock::MockServer::start().await;
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/token"))
        .respond_with(
            wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "access_token": "destination-access-token",
                "refresh_token": "destination-refresh-token",
                "token_type": "Bearer",
                "expires_in": 3600,
            })),
        )
        .expect(1)
        .mount(&oauth)
        .await;
    f.db.collection::<Document>(PROVIDERS)
        .update_one(
            doc! {"_id": &key.provider_config_id},
            doc! {"$set": {"token_url": format!("{}/token", oauth.uri())}},
        )
        .await
        .unwrap();
    let refreshed = crate::services::user_token_service::refresh_user_api_key_in_place(
        &f.db,
        &state.encryption_keys,
        &moved_key,
        None,
    )
    .await
    .unwrap();
    assert_eq!(refreshed.user_id, f.destination);
    assert_eq!(refreshed.credential_epoch, key.credential_epoch);
    assert_eq!(refreshed.connection_id, moved_key.connection_id);
    assert_eq!(
        channel_credentials::connection_token(
            &f.db,
            &state.encryption_keys,
            &f.destination,
            &key.id,
            "twitter",
            X_REQUIRED_SCOPES
        )
        .await
        .unwrap()
        .as_str(),
        "destination-access-token"
    );
    assert_eq!(
        f.db.collection::<Document>(USER_API_KEYS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );

    let replay = move_resource(
        &f,
        ResourceKind::ChannelBot,
        &bot.id,
        &f.destination,
        &preview.version,
        &request_id,
    )
    .await
    .unwrap();
    assert_eq!(replay.id, request_id);
    let replayed_key =
        f.db.collection::<UserApiKey>(USER_API_KEYS)
            .find_one(doc! { "_id": &key.id })
            .await
            .unwrap()
            .unwrap();
    assert_eq!(replayed_key.connection_id, moved_key.connection_id);
}

async fn assert_x_transfer_blocked(f: &Fixture, bot: &ChannelBot, reason: &str) {
    let reviewed = preview(
        &f.db,
        &f.admin,
        ResourceKind::ChannelBot,
        &bot.id,
        &f.destination,
        5,
    )
    .await
    .unwrap();
    assert!(
        reviewed
            .blockers
            .iter()
            .any(|blocker| blocker.contains(reason)),
        "expected {reason}: {:?}",
        reviewed.blockers
    );
    assert!(matches!(
        move_resource(
            f,
            ResourceKind::ChannelBot,
            &bot.id,
            &f.destination,
            &reviewed.version,
            &Uuid::new_v4().to_string()
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    let current =
        f.db.collection::<ChannelBot>(BOTS)
            .find_one(doc! {"_id": &bot.id})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(current.user_id, bot.user_id);
    assert_eq!(
        f.db.collection::<Document>(TRANSFERS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn x_transfer_rejects_invalid_or_pending_credentials_without_partial_moves() {
    let f = fixture("ownership_x_invalid").await;
    let (bot, key) = insert_x_bot(&f).await;
    let original =
        f.db.collection::<Document>(USER_API_KEYS)
            .find_one(doc! {"_id": &key.id})
            .await
            .unwrap()
            .unwrap();
    for (change, reason) in [
        (doc! {"status": "pending_auth"}, "not active"),
        (doc! {"user_id": &f.destination}, "different owner"),
        (doc! {"source": "provider_token"}, "dedicated credential"),
        (doc! {"credential_source": "byo"}, "not a NyxID-managed"),
        (doc! {"refresh_token_encrypted": null}, "refresh access"),
        (
            doc! {"token_scopes": "users.read"},
            "required channel permissions",
        ),
        (
            doc! {"provider_config_id": Uuid::new_v4().to_string()},
            "provider is missing",
        ),
        (
            doc! {"source_id": Uuid::new_v4().to_string()},
            "inconsistent onboarding",
        ),
    ] {
        f.db.collection::<Document>(USER_API_KEYS)
            .update_one(doc! {"_id": &key.id}, doc! {"$set": change})
            .await
            .unwrap();
        let changed =
            f.db.collection::<Document>(USER_API_KEYS)
                .find_one(doc! {"_id": &key.id})
                .await
                .unwrap()
                .unwrap();
        assert_x_transfer_blocked(&f, &bot, reason).await;
        assert_eq!(
            f.db.collection::<Document>(USER_API_KEYS)
                .find_one(doc! {"_id": &key.id})
                .await
                .unwrap()
                .unwrap(),
            changed
        );
        f.db.collection::<Document>(USER_API_KEYS)
            .replace_one(doc! {"_id": &key.id}, &original)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn x_public_event_transfer_requires_public_scopes_and_preserves_selected_events() {
    use crate::models::channel_bot::XChannelEvent;
    use crate::services::channel_adapters::x::PUBLIC_SCOPES;

    let f = fixture("ownership_x_public_events").await;
    let (bot, key) = insert_x_bot(&f).await;
    f.db.collection::<Document>(BOTS)
        .update_one(
            doc! { "_id": &bot.id },
            doc! { "$set": { "x_events": ["dm", "mentions", "replies"] } },
        )
        .await
        .unwrap();
    assert_x_transfer_blocked(&f, &bot, "required channel permissions").await;
    f.db.collection::<Document>(USER_API_KEYS)
        .update_one(
            doc! { "_id": &key.id },
            doc! { "$set": { "token_scopes": PUBLIC_SCOPES.join(" ") } },
        )
        .await
        .unwrap();
    let reviewed = preview(
        &f.db,
        &f.admin,
        ResourceKind::ChannelBot,
        &bot.id,
        &f.destination,
        5,
    )
    .await
    .unwrap();
    assert!(reviewed.blockers.is_empty(), "{:?}", reviewed.blockers);
    f.db.collection::<Document>(USER_API_KEYS)
        .update_one(
            doc! { "_id": &key.id },
            doc! { "$set": { "token_scopes": PUBLIC_SCOPES.join(" ").replace("media.write", "media") } },
        )
        .await
        .unwrap();
    move_resource(
        &f,
        ResourceKind::ChannelBot,
        &bot.id,
        &f.destination,
        &reviewed.version,
        &Uuid::new_v4().to_string(),
    )
    .await
    .unwrap();
    let moved =
        f.db.collection::<ChannelBot>(BOTS)
            .find_one(doc! { "_id": &bot.id })
            .await
            .unwrap()
            .unwrap();
    assert_eq!(moved.user_id, f.destination);
    assert_eq!(
        moved.x_events,
        Some(vec![
            XChannelEvent::Dm,
            XChannelEvent::Mentions,
            XChannelEvent::Replies
        ])
    );
}

#[tokio::test]
async fn x_transfer_versions_shared_and_inflight_dependencies_including_inactive_consumers() {
    let f = fixture("ownership_x_dependencies").await;
    let (bot, key) = insert_x_bot(&f).await;
    let clean = preview(
        &f.db,
        &f.admin,
        ResourceKind::ChannelBot,
        &bot.id,
        &f.destination,
        5,
    )
    .await
    .unwrap();
    for (collection, mut dependency, reason) in [
        (
            USER_SERVICES,
            doc! {"api_key_id": &key.id, "is_active": false},
            "AI service",
        ),
        (
            AGENT_BINDINGS,
            doc! {"user_api_key_id": &key.id},
            "agent service binding",
        ),
        (
            BOTS,
            doc! {"connection_id": &key.id, "is_active": false},
            "another channel bot",
        ),
        (
            USER_PROVIDER_TOKENS,
            doc! {"connection_id": &key.connection_id},
            "legacy provider connection",
        ),
        (
            OAUTH_STATES,
            doc! {"connection_id": &key.connection_id, "consumed": false,
            "expires_at": bson::DateTime::from_chrono(Utc::now() + chrono::Duration::minutes(10))},
            "authorization is still",
        ),
        (
            OAUTH_STATES,
            doc! {"connection_id": &key.connection_id, "consumed": true,
            "expires_at": bson::DateTime::from_chrono(Utc::now() + chrono::Duration::minutes(10))},
            "authorization is still",
        ),
    ] {
        let id = Uuid::new_v4().to_string();
        dependency.insert("_id", &id);
        dependency.insert("user_id", &f.owner);
        f.db.collection::<Document>(collection)
            .insert_one(dependency)
            .await
            .unwrap();
        let changed = preview(
            &f.db,
            &f.admin,
            ResourceKind::ChannelBot,
            &bot.id,
            &f.destination,
            5,
        )
        .await
        .unwrap();
        assert_ne!(clean.version, changed.version);
        assert!(matches!(
            move_resource(
                &f,
                ResourceKind::ChannelBot,
                &bot.id,
                &f.destination,
                &clean.version,
                &Uuid::new_v4().to_string()
            )
            .await,
            Err(AppError::Conflict(_))
        ));
        assert_x_transfer_blocked(&f, &bot, reason).await;
        f.db.collection::<Document>(collection)
            .delete_one(doc! {"_id": id})
            .await
            .unwrap();
    }
    let runtime = crate::services::coordination_service::cluster_lease_runtime();
    let lease = runtime
        .acquire(
            &f.db,
            &crate::services::user_token_service::user_api_key_refresh_lease_name(&key.id),
        )
        .await
        .unwrap()
        .unwrap();
    assert_x_transfer_blocked(&f, &bot, "refreshing").await;
    crate::services::coordination_service::LeaseStore::release(&f.db, &lease)
        .await
        .unwrap();
    let ready = preview(
        &f.db,
        &f.admin,
        ResourceKind::ChannelBot,
        &bot.id,
        &f.destination,
        5,
    )
    .await
    .unwrap();
    assert!(ready.blockers.is_empty());
    move_resource(
        &f,
        ResourceKind::ChannelBot,
        &bot.id,
        &f.destination,
        &ready.version,
        &Uuid::new_v4().to_string(),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn x_transfer_rejects_stale_owner_service_references_and_preserves_missing_legacy_backing() {
    let f = fixture("ownership_x_stale_reference").await;
    let (bot, key) = insert_x_bot(&f).await;
    let reviewed = preview(
        &f.db,
        &f.admin,
        ResourceKind::ChannelBot,
        &bot.id,
        &f.destination,
        5,
    )
    .await
    .unwrap();
    move_resource(
        &f,
        ResourceKind::ChannelBot,
        &bot.id,
        &f.destination,
        &reviewed.version,
        &Uuid::new_v4().to_string(),
    )
    .await
    .unwrap();
    let mut service = test_utils::test_user_service(
        &Uuid::new_v4().to_string(),
        &f.owner,
        "stale-owner",
        &Uuid::new_v4().to_string(),
        None,
        None,
    );
    service.api_key_id = Some(key.id.clone());
    let result = crate::services::service_history::collection::<UserService>(&f.db, USER_SERVICES)
        .insert_one(&service)
        .await;
    assert!(result.is_err());
    assert!(
        f.db.collection::<Document>(USER_SERVICES)
            .find_one(doc! {"_id": &service.id})
            .await
            .unwrap()
            .is_none()
    );
    service.api_key_id = Some(Uuid::new_v4().to_string());
    crate::services::service_history::collection::<UserService>(&f.db, USER_SERVICES)
        .insert_one(&service)
        .await
        .unwrap();
}

#[tokio::test]
async fn x_transfer_and_new_bot_reference_cannot_both_commit() {
    let f = fixture("ownership_x_concurrent_reference").await;
    let (bot, _) = insert_x_bot(&f).await;
    let reviewed = preview(
        &f.db,
        &f.admin,
        ResourceKind::ChannelBot,
        &bot.id,
        &f.destination,
        5,
    )
    .await
    .unwrap();
    let mut other = bot.clone();
    other.id = Uuid::new_v4().to_string();
    other.platform_bot_id = "another-account".into();
    let request = Uuid::new_v4().to_string();
    let (moved, attached) = tokio::join!(
        move_resource(
            &f,
            ResourceKind::ChannelBot,
            &bot.id,
            &f.destination,
            &reviewed.version,
            &request
        ),
        crate::services::channel_bot_service::insert_registered_bot(&f.db, &other, 5, None),
    );
    assert_ne!(
        moved.is_ok(),
        attached.is_ok(),
        "move={moved:?}; attach={attached:?}"
    );
    let dangling =
        f.db.collection::<Document>(BOTS)
            .find_one(doc! {"_id": &other.id})
            .await
            .unwrap();
    assert_eq!(dangling.is_some(), attached.is_ok());
}

#[tokio::test]
async fn owner_can_preview_but_admin_override_requires_live_platform_role() {
    let f = fixture("ownership_admin_only").await;
    f.db.collection::<crate::models::org_membership::OrgMembership>(
        crate::models::org_membership::COLLECTION_NAME,
    )
    .insert_one(test_utils::test_membership(
        &f.destination,
        &f.owner,
        OrgRole::Admin,
        None,
    ))
    .await
    .unwrap();
    preview(
        &f.db,
        &f.owner,
        ResourceKind::Service,
        &f.service.id,
        &f.destination,
        5,
    )
    .await
    .unwrap();
    for actor in [&f.destination] {
        assert!(matches!(
            preview(
                &f.db,
                actor,
                ResourceKind::Service,
                &f.service.id,
                &f.destination,
                5
            )
            .await,
            Err(crate::errors::AppError::Forbidden(_))
        ));
    }
    let operator = role_service::get_platform_role_ids(&f.db)
        .await
        .unwrap()
        .operator;
    f.db.collection::<Document>(USERS)
        .update_one(
            doc! { "_id": &f.owner },
            doc! { "$set": { "role_ids": [operator] } },
        )
        .await
        .unwrap();
    assert!(require_platform_admin(&f.db, &f.owner).await.is_err());
    let p = preview(
        &f.db,
        &f.admin,
        ResourceKind::Service,
        &f.service.id,
        &f.destination,
        5,
    )
    .await
    .unwrap();
    f.db.collection::<Document>(USERS)
        .update_one(
            doc! { "_id": &f.admin },
            doc! { "$set": { "role_ids": [] } },
        )
        .await
        .unwrap();
    assert!(
        move_resource(
            &f,
            ResourceKind::Service,
            &f.service.id,
            &f.destination,
            &p.version,
            &Uuid::new_v4().to_string()
        )
        .await
        .is_err()
    );
    assert_eq!(
        f.db.collection::<DownstreamService>(SERVICES)
            .find_one(doc! { "_id": &f.service.id })
            .await
            .unwrap()
            .unwrap()
            .owner_user_id,
        None
    );
}

#[tokio::test]
async fn catalog_transfer_preserves_creator_consumers_and_configuration_and_updates_access() {
    let f = fixture("ownership_catalog").await;
    let before =
        f.db.collection::<Document>(SERVICES)
            .find_one(doc! { "_id": &f.service.id })
            .await
            .unwrap()
            .unwrap();
    let connection = doc! { "_id": Uuid::new_v4().to_string(), "user_id": &f.owner, "catalog_service_id": &f.service.id, "is_active": false };
    f.db.collection::<Document>("user_services")
        .insert_one(&connection)
        .await
        .unwrap();
    let p = preview(
        &f.db,
        &f.admin,
        ResourceKind::Service,
        &f.service.id,
        &f.destination,
        5,
    )
    .await
    .unwrap();
    assert!(p.blockers.is_empty(), "{:?}", p.blockers);
    let request = Uuid::new_v4().to_string();
    let receipt = move_resource(
        &f,
        ResourceKind::Service,
        &f.service.id,
        &f.destination,
        &p.version,
        &request,
    )
    .await
    .unwrap();
    assert_eq!(receipt.previous_owner_user_id, f.owner);
    let mut after =
        f.db.collection::<Document>(SERVICES)
            .find_one(doc! { "_id": &f.service.id })
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        after.remove("owner_user_id").unwrap().as_str(),
        Some(f.destination.as_str())
    );
    after.insert("updated_at", before.get("updated_at").unwrap().clone());
    assert_eq!(before, after);
    assert_eq!(
        f.db.collection::<Document>("user_services")
            .find_one(doc! { "_id": connection.get_str("_id").unwrap() })
            .await
            .unwrap()
            .unwrap(),
        connection
    );
    assert!(
        catalog_service::get_downstream_service_by_slug(&f.db, &f.service.slug, &f.owner)
            .await
            .is_err()
    );
    assert!(
        catalog_service::get_downstream_service_by_slug(&f.db, &f.service.slug, &f.destination)
            .await
            .is_ok()
    );
    let saved =
        f.db.collection::<DownstreamService>(SERVICES)
            .find_one(doc! { "_id": &f.service.id })
            .await
            .unwrap()
            .unwrap();
    let state = test_utils::test_app_state(f.db.clone());
    assert!(
        crate::handlers::services_helpers::require_admin_or_creator(
            &state,
            &test_utils::test_auth_user(&f.owner),
            &saved
        )
        .await
        .is_err()
    );
    assert!(
        crate::handlers::services_helpers::require_admin_or_creator(
            &state,
            &test_utils::test_auth_user(&f.admin),
            &saved
        )
        .await
        .is_ok()
    );
    let replay = move_resource(
        &f,
        ResourceKind::Service,
        &f.service.id,
        &f.destination,
        &p.version,
        &request,
    )
    .await
    .unwrap();
    assert_eq!(receipt.id, replay.id);
    assert_eq!(
        f.db.collection::<Document>(TRANSFERS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn stale_preview_and_inactive_destination_leave_every_record_unchanged() {
    let f = fixture("ownership_conflicts").await;
    let p = preview(
        &f.db,
        &f.admin,
        ResourceKind::Service,
        &f.service.id,
        &f.destination,
        5,
    )
    .await
    .unwrap();
    f.db.collection::<Document>(SERVICES)
        .update_one(
            doc! { "_id": &f.service.id },
            doc! { "$set": { "name": "Edited concurrently" } },
        )
        .await
        .unwrap();
    assert!(matches!(
        move_resource(
            &f,
            ResourceKind::Service,
            &f.service.id,
            &f.destination,
            &p.version,
            &Uuid::new_v4().to_string()
        )
        .await,
        Err(crate::errors::AppError::Conflict(_))
    ));
    let p = preview(
        &f.db,
        &f.admin,
        ResourceKind::Service,
        &f.service.id,
        &f.destination,
        5,
    )
    .await
    .unwrap();
    f.db.collection::<Document>(USERS)
        .update_one(
            doc! { "_id": &f.destination },
            doc! { "$set": { "is_active": false } },
        )
        .await
        .unwrap();
    assert!(
        move_resource(
            &f,
            ResourceKind::Service,
            &f.service.id,
            &f.destination,
            &p.version,
            &Uuid::new_v4().to_string()
        )
        .await
        .is_err()
    );
    assert_eq!(
        f.db.collection::<Document>(TRANSFERS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        f.db.collection::<DownstreamService>(SERVICES)
            .find_one(doc! { "_id": &f.service.id })
            .await
            .unwrap()
            .unwrap()
            .owner_user_id,
        None
    );
}

#[tokio::test]
async fn bot_transfer_retires_routes_without_moving_history_or_agent_keys() {
    let f = fixture("ownership_bot").await;
    let bot = insert_bot(&f).await;
    f.db.collection::<Document>(BOTS).update_one(doc! { "_id": &bot.id },
        doc! { "$set": { "updated_at": bson::DateTime::from_millis(bot.updated_at.timestamp_millis() + 1), "status": "active" } })
        .await.unwrap();
    f.db.collection::<Document>(BOTS)
        .update_one(doc! {"_id":&bot.id}, doc! {"$set":{
            "guest_access_v1":true,"guest_access_v1_revision":1_i64,"channel_guest_data_present":true,
        }})
        .await.unwrap();
    let records =
        f.db.collection::<Document>(crate::models::channel_guest_personal_record::COLLECTION_NAME);
    records
        .insert_one(doc! {"_id":"retiring-record","bot_id":&bot.id,"bot_ownership_version":0_i64})
        .await
        .unwrap();
    assert!(require_current_bot(&f.db, &bot).await.is_ok());
    let conversation = Uuid::new_v4().to_string();
    let agent = Uuid::new_v4().to_string();
    let now = bson::DateTime::now();
    f.db.collection::<Document>(CONVERSATIONS).insert_one(doc! { "_id": &conversation, "channel_bot_id": &bot.id,
        "user_id": &f.owner, "platform": "telegram", "platform_conversation_id": "chat", "platform_conversation_type": "private",
        "agent_api_key_id": &agent, "is_active": true, "default_agent": true, "allow_agent_initiated": true, "created_at": now, "updated_at": now }).await.unwrap();
    let message = doc! { "_id": Uuid::new_v4().to_string(), "user_id": &f.owner, "conversation_id": &conversation, "channel_bot_id": &bot.id };
    f.db.collection::<Document>("channel_messages")
        .insert_one(&message)
        .await
        .unwrap();
    let p = preview(
        &f.db,
        &f.admin,
        ResourceKind::ChannelBot,
        &bot.id,
        &f.destination,
        5,
    )
    .await
    .unwrap();
    assert_eq!(p.routes_to_retire, 1);
    let receipt = move_resource(
        &f,
        ResourceKind::ChannelBot,
        &bot.id,
        &f.destination,
        &p.version,
        &Uuid::new_v4().to_string(),
    )
    .await
    .unwrap();
    assert_eq!(receipt.retired_routes, 1);
    let saved =
        f.db.collection::<ChannelBot>(BOTS)
            .find_one(doc! { "_id": &bot.id })
            .await
            .unwrap()
            .unwrap();
    assert_eq!(saved.user_id, f.destination);
    assert_eq!(saved.ownership_version, 1);
    assert!(saved.guest_access_v1);
    assert_eq!(saved.guest_access_v1_revision, 2);
    records
        .insert_one(doc! {"_id":"current-record","bot_id":&bot.id,"bot_ownership_version":1_i64})
        .await
        .unwrap();
    super::channel_bot_service::sweep_guest_retirement(&f.db)
        .await
        .unwrap();
    assert!(
        records
            .find_one(doc! {"_id":"retiring-record"})
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        records
            .find_one(doc! {"_id":"current-record"})
            .await
            .unwrap()
            .is_some()
    );
    assert_ne!(saved.bot_token_encrypted, bot.bot_token_encrypted);
    let keys = test_utils::test_encryption_keys();
    assert_eq!(
        &**super::channel_registration::open_secret(&keys, &saved, "bot_token_encrypted")
            .await
            .unwrap()
            .unwrap(),
        b"transfer-token"
    );
    assert_eq!(saved.webhook_secret_hash, bot.webhook_secret_hash);
    assert!(require_current_bot(&f.db, &bot).await.is_err());
    assert!(
        channel_routing_service::resolve_agent(&f.db, &bot.id, "chat", None, &f.destination)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        channel_routing_service::update_conversation(
            &f.db,
            &conversation,
            &f.owner,
            None,
            None,
            Some(true),
            None
        )
        .await
        .is_err()
    );
    let route =
        f.db.collection::<Document>(CONVERSATIONS)
            .find_one(doc! { "_id": &conversation })
            .await
            .unwrap()
            .unwrap();
    assert_eq!(route.get_str("user_id").unwrap(), f.owner);
    assert!(!route.get_bool("is_active").unwrap());
    assert_eq!(route.get_str("agent_api_key_id").unwrap(), agent);
    assert_eq!(
        f.db.collection::<Document>("channel_messages")
            .find_one(doc! { "conversation_id": &conversation })
            .await
            .unwrap()
            .unwrap(),
        message
    );
    let destination_agent = Uuid::new_v4().to_string();
    f.db.collection::<Document>("api_keys")
        .insert_one(doc! {
            "_id": &destination_agent, "user_id": &f.destination, "name": "Destination agent",
            "key_prefix": "nyxid_ag", "key_hash": "test", "scopes": "read write",
            "is_active": true, "created_at": now, "callback_url": "https://agent.example/callback",
        })
        .await
        .unwrap();
    let new_route = channel_routing_service::create_conversation(
        &f.db,
        &f.destination,
        Some(&bot.id),
        "telegram",
        "chat",
        "private",
        None,
        &destination_agent,
        false,
        false,
    )
    .await
    .unwrap();
    let resolved =
        channel_routing_service::resolve_agent(&f.db, &bot.id, "chat", None, &f.destination)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(resolved.conversation.id, new_route.id);
    assert_eq!(resolved.api_key_id, destination_agent);
    assert!(
        channel_routing_service::resolve_agent(&f.db, &bot.id, "chat", None, &f.owner)
            .await
            .unwrap()
            .is_none()
    );
    // Moving back cannot revive any retired route or old reply authorization.
    let p = preview(
        &f.db,
        &f.admin,
        ResourceKind::ChannelBot,
        &bot.id,
        &f.owner,
        5,
    )
    .await
    .unwrap();
    move_resource(
        &f,
        ResourceKind::ChannelBot,
        &bot.id,
        &f.owner,
        &p.version,
        &Uuid::new_v4().to_string(),
    )
    .await
    .unwrap();
    assert!(require_current_bot(&f.db, &bot).await.is_err());
    assert!(require_current_bot(&f.db, &saved).await.is_err());
    assert!(
        channel_routing_service::update_conversation(
            &f.db,
            &conversation,
            &f.owner,
            None,
            None,
            Some(true),
            None
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn unsupported_dependencies_and_capacity_block_before_mutation() {
    let f = fixture("ownership_blockers").await;
    let bot = insert_bot(&f).await;
    for set in [
        doc! { "connection_id": Uuid::new_v4().to_string() },
        doc! { "platform": "aurinko" },
        doc! { "platform": "telegram-new" },
    ] {
        f.db.collection::<Document>(BOTS)
            .update_one(doc! { "_id": &bot.id }, doc! { "$set": set })
            .await
            .unwrap();
        let p = preview(
            &f.db,
            &f.admin,
            ResourceKind::ChannelBot,
            &bot.id,
            &f.destination,
            5,
        )
        .await
        .unwrap();
        assert!(!p.blockers.is_empty());
        assert!(
            move_resource(
                &f,
                ResourceKind::ChannelBot,
                &bot.id,
                &f.destination,
                &p.version,
                &Uuid::new_v4().to_string()
            )
            .await
            .is_err()
        );
    }
    for set in [
        doc! { "created_by": "system" },
        doc! { "created_by": &f.owner, "oauth_client_id": "client" },
        doc! { "oauth_client_id": null, "service_type": "ssh" },
    ] {
        f.db.collection::<Document>(SERVICES)
            .update_one(doc! { "_id": &f.service.id }, doc! { "$set": set })
            .await
            .unwrap();
        let p = preview(
            &f.db,
            &f.admin,
            ResourceKind::Service,
            &f.service.id,
            &f.destination,
            5,
        )
        .await
        .unwrap();
        assert!(!p.blockers.is_empty());
        assert!(
            move_resource(
                &f,
                ResourceKind::Service,
                &f.service.id,
                &f.destination,
                &p.version,
                &Uuid::new_v4().to_string()
            )
            .await
            .is_err()
        );
    }
    let p = preview(
        &f.db,
        &f.admin,
        ResourceKind::ChannelBot,
        &bot.id,
        &f.destination,
        0,
    )
    .await
    .unwrap();
    assert!(p.blockers.iter().any(|b| b.contains("limit")));
    assert_eq!(
        f.db.collection::<Document>(TRANSFERS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn concurrent_transfers_have_one_winner_and_receipts_cannot_be_repurposed() {
    let f = fixture("ownership_concurrent").await;
    let p = preview(
        &f.db,
        &f.admin,
        ResourceKind::Service,
        &f.service.id,
        &f.destination,
        5,
    )
    .await
    .unwrap();
    let first = Uuid::new_v4().to_string();
    let second = Uuid::new_v4().to_string();
    let (a, b) = tokio::join!(
        move_resource(
            &f,
            ResourceKind::Service,
            &f.service.id,
            &f.destination,
            &p.version,
            &first
        ),
        move_resource(
            &f,
            ResourceKind::Service,
            &f.service.id,
            &f.destination,
            &p.version,
            &second
        )
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let winner = a.or(b).unwrap();
    assert!(
        move_resource(
            &f,
            ResourceKind::Service,
            &f.service.id,
            &f.owner,
            &p.version,
            &winner.id
        )
        .await
        .is_err()
    );
    assert_eq!(
        f.db.collection::<Document>(TRANSFERS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn private_catalog_discovery_follows_destination_org_membership() {
    let f = fixture("ownership_discovery").await;
    let member = Uuid::new_v4().to_string();
    f.db.collection::<User>(USERS)
        .insert_one(test_utils::test_user(&member, UserType::Person))
        .await
        .unwrap();
    let membership = test_utils::test_membership(&f.destination, &member, OrgRole::Viewer, None);
    f.db.collection::<crate::models::org_membership::OrgMembership>("org_memberships")
        .insert_one(&membership)
        .await
        .unwrap();
    let p = preview(
        &f.db,
        &f.admin,
        ResourceKind::Service,
        &f.service.id,
        &f.destination,
        5,
    )
    .await
    .unwrap();
    move_resource(
        &f,
        ResourceKind::Service,
        &f.service.id,
        &f.destination,
        &p.version,
        &Uuid::new_v4().to_string(),
    )
    .await
    .unwrap();
    let state = test_utils::test_app_state(f.db.clone());
    let entries = catalog_service::list_catalog_all(&f.db, &state.encryption_keys, &member)
        .await
        .unwrap();
    assert!(entries.iter().any(|e| e.slug == f.service.slug));
    assert!(
        catalog_service::get_downstream_service_by_slug(&f.db, &f.service.slug, &member)
            .await
            .is_ok()
    );
    f.db.collection::<Document>("org_memberships")
        .update_one(
            doc! { "_id": &membership.id },
            doc! { "$set": { "revoked_at": bson::DateTime::from_chrono(Utc::now()) } },
        )
        .await
        .unwrap();
    assert!(
        catalog_service::list_catalog_all(&f.db, &state.encryption_keys, &member)
            .await
            .unwrap()
            .iter()
            .all(|e| e.slug != f.service.slug)
    );
    assert!(
        catalog_service::get_downstream_service_by_slug(&f.db, &f.service.slug, &member)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn admin_handlers_preview_without_writes_and_never_serialize_credentials() {
    use crate::handlers::admin_ownership as handlers;
    use axum::{
        Json,
        extract::{Path, Query, State},
    };
    let f = fixture("ownership_handlers").await;
    let bot = insert_bot(&f).await;
    let state = test_utils::test_app_state(f.db.clone());
    let Json(authorization) = handlers::authorization(
        State(state.clone()),
        test_utils::test_auth_user(&f.owner),
        Path((ResourceKind::ChannelBot, bot.id.clone())),
    )
    .await
    .unwrap();
    assert!(authorization.can_transfer);
    let owner_metadata = serde_json::to_value(authorization).unwrap();
    assert_eq!(owner_metadata["resource"]["owner_user_id"], f.owner);
    assert!(!owner_metadata.to_string().contains("encrypted"));
    assert!(!owner_metadata.to_string().contains("secret"));
    let response = handlers::list_resources(
        State(state.clone()),
        test_utils::test_auth_user(&f.admin),
        Path(ResourceKind::ChannelBot),
        Query(handlers::ResourceQuery {
            owner_user_id: None,
            search: None,
            offset: 0,
        }),
    )
    .await
    .unwrap();
    let value = serde_json::to_value(response.0).unwrap();
    assert_eq!(value["items"][0]["id"], bot.id);
    assert_eq!(value["items"][0]["owner_name"], "Test User");
    assert_eq!(
        value["items"][0]["owner_email"],
        format!("{}@example.com", f.owner)
    );
    assert_eq!(value["items"][0]["owner_user_id"], f.owner);
    let serialized = value.to_string();
    assert!(!serialized.contains("encrypted"));
    assert!(!serialized.contains("secret"));
    let before =
        f.db.collection::<Document>(BOTS)
            .find_one(doc! { "_id": &bot.id })
            .await
            .unwrap()
            .unwrap();
    let Json(p) = handlers::preview(
        State(state.clone()),
        test_utils::test_auth_user(&f.admin),
        Path((ResourceKind::ChannelBot, bot.id.clone())),
        Json(handlers::PreviewRequest {
            include_memory: None,
            new_owner_user_id: f.destination.clone(),
        }),
    )
    .await
    .unwrap();
    assert_eq!(
        f.db.collection::<Document>(BOTS)
            .find_one(doc! { "_id": &bot.id })
            .await
            .unwrap()
            .unwrap(),
        before
    );
    assert_eq!(
        f.db.collection::<Document>(TRANSFERS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    let (status, Json(result)) = handlers::transfer(
        State(state.clone()),
        test_utils::test_auth_user(&f.admin),
        Path((ResourceKind::ChannelBot, bot.id.clone())),
        Json(handlers::TransferRequest {
            include_memory: None,
            new_owner_user_id: f.destination.clone(),
            request_id: Uuid::new_v4().to_string(),
            expected_version: p.version,
        }),
    )
    .await
    .unwrap();
    assert_eq!(status, axum::http::StatusCode::ACCEPTED);
    assert!(result.pending);
    assert_eq!(result.new_owner_user_id, f.destination);
    assert_eq!(
        f.db.collection::<Document>(BOTS)
            .find_one(doc! {"_id":&bot.id})
            .await
            .unwrap()
            .unwrap(),
        before
    );
    f.db.collection::<crate::models::org_membership::OrgMembership>(
        crate::models::org_membership::COLLECTION_NAME,
    )
    .insert_one(test_utils::test_membership(
        &f.destination,
        &f.owner,
        OrgRole::Admin,
        None,
    ))
    .await
    .unwrap();
    let Json(rows) = handlers::incoming(State(state.clone()), test_utils::test_auth_user(&f.owner))
        .await
        .unwrap();
    let id = serde_json::to_value(rows).unwrap()[0]["invitation_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        handlers::accept(
            State(state.clone()),
            test_utils::test_auth_user(&f.admin),
            Path(id.clone()),
            None,
        )
        .await
        .is_err()
    );
    let Json(result) = handlers::accept(
        State(state.clone()),
        test_utils::test_auth_user(&f.owner),
        Path(id),
        None,
    )
    .await
    .unwrap();
    assert!(!result.pending);
    let audit =
        f.db.collection::<Document>(crate::models::audit_log::COLLECTION_NAME)
            .find_one(doc! { "event_type": "admin_ownership_transferred" })
            .await
            .unwrap();
    assert!(audit.is_some());
    assert!(
        handlers::list_resources(
            State(state),
            test_utils::test_auth_user(&f.owner),
            Path(ResourceKind::ChannelBot),
            Query(handlers::ResourceQuery {
                owner_user_id: None,
                search: None,
                offset: 0
            })
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn personal_transfer_expires_and_only_the_named_person_can_accept() {
    use crate::handlers::admin_ownership as handlers;
    use crate::models::ownership_transfer::PENDING_COLLECTION_NAME;
    use axum::{
        Json,
        extract::{Path, State},
    };

    let f = fixture("personal_transfer_consent").await;
    let state = test_utils::test_app_state(f.db.clone());
    let path = || Path((ResourceKind::Service, f.service.id.clone()));
    let sender = || test_utils::test_auth_user(&f.owner);
    let recipient = || test_utils::test_auth_user(&f.admin);
    let Json(preview) = Box::pin(handlers::preview(
        State(state.clone()),
        sender(),
        path(),
        Json(handlers::PreviewRequest {
            include_memory: None,
            new_owner_user_id: f.admin.clone(),
        }),
    ))
    .await
    .unwrap();
    let proposals = f.db.collection::<Document>(PENDING_COLLECTION_NAME);
    for expire in [true, false] {
        let request_id = Uuid::new_v4().to_string();
        let (_, Json(proposal)) = Box::pin(handlers::transfer(
            State(state.clone()),
            sender(),
            path(),
            Json(handlers::TransferRequest {
                include_memory: None,
                new_owner_user_id: f.admin.clone(),
                request_id: request_id.clone(),
                expected_version: preview.version.clone(),
            }),
        ))
        .await
        .unwrap();
        assert!(proposal.pending);
        let row = proposals
            .find_one(doc! {"_id": &request_id})
            .await
            .unwrap()
            .unwrap();
        let invitation = row.get_str("invitation_id").unwrap().to_owned();
        assert!(
            Box::pin(handlers::accept(
                State(state.clone()),
                sender(),
                Path(invitation.clone()),
                None,
            ))
            .await
            .is_err()
        );
        if expire {
            proposals
                .update_one(
                    doc! {"_id": &request_id},
                    doc! {"$set": {"expires_at": bson::DateTime::from_millis(0)}},
                )
                .await
                .unwrap();
            assert!(
                Box::pin(handlers::accept(
                    State(state.clone()),
                    recipient(),
                    Path(invitation),
                    None,
                ))
                .await
                .is_err()
            );
            assert_eq!(
                f.db.collection::<Document>(TRANSFERS)
                    .count_documents(doc! {})
                    .await
                    .unwrap(),
                0
            );
        } else {
            let Json(receipt) = Box::pin(handlers::accept(
                State(state.clone()),
                recipient(),
                Path(invitation),
                None,
            ))
            .await
            .unwrap();
            assert!(!receipt.pending);
            assert_eq!(receipt.new_owner_user_id, f.admin);
        }
    }
}

#[tokio::test]
async fn missing_or_same_destination_and_invalid_requests_cannot_transfer() {
    let f = fixture("ownership_validation").await;
    assert!(
        preview(
            &f.db,
            &f.admin,
            ResourceKind::Service,
            &f.service.id,
            "invalid",
            5
        )
        .await
        .is_err()
    );
    assert!(
        preview(
            &f.db,
            &f.admin,
            ResourceKind::Service,
            &f.service.id,
            &Uuid::new_v4().to_string(),
            5
        )
        .await
        .is_err()
    );
    let p = preview(
        &f.db,
        &f.admin,
        ResourceKind::Service,
        &f.service.id,
        &f.owner,
        5,
    )
    .await
    .unwrap();
    assert!(p.blockers.iter().any(|b| b.contains("already belongs")));
    assert!(
        move_resource(
            &f,
            ResourceKind::Service,
            &f.service.id,
            &f.owner,
            &p.version,
            &Uuid::new_v4().to_string()
        )
        .await
        .is_err()
    );
    assert!(
        move_resource(
            &f,
            ResourceKind::Service,
            &f.service.id,
            &f.destination,
            "",
            &Uuid::new_v4().to_string()
        )
        .await
        .is_err()
    );
    assert!(serde_json::from_value::<crate::handlers::admin_ownership::TransferRequest>(serde_json::json!({
        "new_owner_user_id": f.destination, "request_id": Uuid::new_v4(), "expected_version": p.version,
        "force": true,
    })).is_err());
}

#[tokio::test]
async fn concurrent_registration_and_transfer_share_destination_capacity() {
    let f = fixture("ownership_capacity").await;
    let bot = insert_bot(&f).await;
    let mut registration = bot.clone();
    registration.id = Uuid::new_v4().to_string();
    registration.platform = "discord".into();
    registration.platform_bot_id = "new-remote-bot".into();
    registration.user_id = f.destination.clone();
    let p = preview(
        &f.db,
        &f.admin,
        ResourceKind::ChannelBot,
        &bot.id,
        &f.destination,
        1,
    )
    .await
    .unwrap();
    let request = Uuid::new_v4().to_string();
    let keys = test_utils::test_encryption_keys();
    let (moved, registered) = tokio::join!(
        transfer_with_keys(
            &f.db,
            Some(&keys),
            TransferCommand {
                actor: &f.admin,
                api_key_id: None,
                first_party_human: true,
                kind: ResourceKind::ChannelBot,
                resource_id: &bot.id,
                destination: &f.destination,
                request_id: &request,
                expected_version: &p.version,
                capacity: 1,
            }
        ),
        crate::services::channel_bot_service::insert_registered_bot(&f.db, &registration, 1, None),
    );
    assert_ne!(
        moved.is_ok(),
        registered.is_ok(),
        "exactly one operation should fit: {moved:?}, {registered:?}"
    );
    assert_eq!(
        f.db.collection::<Document>(BOTS)
            .count_documents(doc! {"user_id": &f.destination, "is_active": true})
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn org_deletion_follows_current_catalog_owner_and_preserves_transferred_rows() {
    let f = fixture("ownership_org_cleanup").await;
    f.db.collection::<Document>(USERS)
        .update_one(doc! {"_id": &f.owner}, doc! {"$set": {"user_type": "org"}})
        .await
        .unwrap();
    let p = preview(
        &f.db,
        &f.admin,
        ResourceKind::Service,
        &f.service.id,
        &f.destination,
        5,
    )
    .await
    .unwrap();
    move_resource(
        &f,
        ResourceKind::Service,
        &f.service.id,
        &f.destination,
        &p.version,
        &Uuid::new_v4().to_string(),
    )
    .await
    .unwrap();
    assert!(
        crate::services::org_service::delete_org_user(
            &f.db,
            &f.destination,
            &crate::services::org_service::audit::fixture_actor()
        )
        .await
        .is_err()
    );
    f.db.collection::<Document>(SERVICES)
        .update_one(
            doc! {"_id": &f.service.id},
            doc! {"$set": {"is_active": false}},
        )
        .await
        .unwrap();
    crate::services::org_service::delete_org_user(
        &f.db,
        &f.owner,
        &crate::services::org_service::audit::fixture_actor(),
    )
    .await
    .unwrap();
    assert!(
        f.db.collection::<Document>(SERVICES)
            .find_one(doc! {"_id": &f.service.id})
            .await
            .unwrap()
            .is_some()
    );
    crate::services::org_service::delete_org_user(
        &f.db,
        &f.destination,
        &crate::services::org_service::audit::fixture_actor(),
    )
    .await
    .unwrap();
    assert!(
        f.db.collection::<Document>(SERVICES)
            .find_one(doc! {"_id": &f.service.id})
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn route_creation_and_transfer_cannot_leave_an_active_previous_owner_route() {
    let f = fixture("ownership_route_race").await;
    let bot = insert_bot(&f).await;
    let agent = Uuid::new_v4().to_string();
    f.db.collection::<Document>("api_keys")
        .insert_one(doc! {
            "_id": &agent, "user_id": &f.owner, "name": "Source agent", "key_prefix": "nyxid_ag",
            "key_hash": "test", "scopes": "read write", "is_active": true,
            "created_at": bson::DateTime::now(), "callback_url": "https://agent.example/callback",
        })
        .await
        .unwrap();
    let p = preview(
        &f.db,
        &f.admin,
        ResourceKind::ChannelBot,
        &bot.id,
        &f.destination,
        5,
    )
    .await
    .unwrap();
    let request = Uuid::new_v4().to_string();
    let (moved, routed) = tokio::join!(
        move_resource(
            &f,
            ResourceKind::ChannelBot,
            &bot.id,
            &f.destination,
            &p.version,
            &request
        ),
        channel_routing_service::create_conversation(
            &f.db,
            &f.owner,
            Some(&bot.id),
            "telegram",
            "chat",
            "private",
            None,
            &agent,
            false,
            false
        ),
    );
    assert_ne!(
        moved.is_ok(),
        routed.is_ok(),
        "a new route must invalidate the preview: {moved:?}, {routed:?}"
    );
    if moved.is_err() {
        let p = preview(
            &f.db,
            &f.admin,
            ResourceKind::ChannelBot,
            &bot.id,
            &f.destination,
            5,
        )
        .await
        .unwrap();
        move_resource(
            &f,
            ResourceKind::ChannelBot,
            &bot.id,
            &f.destination,
            &p.version,
            &Uuid::new_v4().to_string(),
        )
        .await
        .unwrap();
    }
    assert_eq!(
        f.db.collection::<Document>(CONVERSATIONS)
            .count_documents(
                doc! {"channel_bot_id": &bot.id, "user_id": &f.owner, "is_active": true}
            )
            .await
            .unwrap(),
        0
    );
    assert!(
        channel_routing_service::create_conversation(
            &f.db,
            &f.owner,
            Some(&bot.id),
            "telegram",
            "late",
            "private",
            None,
            &agent,
            false,
            false
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn non_tool_receipt_replay_survives_inactive_and_deleted_resource() {
    let f = fixture("ownership_non_tool_replay_deleted").await;
    let reviewed = preview(
        &f.db,
        &f.admin,
        ResourceKind::Service,
        &f.service.id,
        &f.destination,
        5,
    )
    .await
    .unwrap();
    let request = Uuid::new_v4().to_string();
    let receipt = move_resource(
        &f,
        ResourceKind::Service,
        &f.service.id,
        &f.destination,
        &reviewed.version,
        &request,
    )
    .await
    .unwrap();
    assert!(!receipt.tool_transfer);
    f.db.collection::<Document>(SERVICES)
        .update_one(
            doc! {"_id":&f.service.id},
            doc! {"$set":{"is_active":false}},
        )
        .await
        .unwrap();
    assert_eq!(
        move_resource(
            &f,
            ResourceKind::Service,
            &f.service.id,
            &f.destination,
            &reviewed.version,
            &request
        )
        .await
        .unwrap()
        .id,
        receipt.id
    );
    f.db.collection::<Document>(SERVICES)
        .delete_one(doc! {"_id":&f.service.id})
        .await
        .unwrap();
    assert_eq!(
        move_resource(
            &f,
            ResourceKind::Service,
            &f.service.id,
            &f.destination,
            &reviewed.version,
            &request
        )
        .await
        .unwrap()
        .id,
        receipt.id
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn catalog_transfer_rebinds_sensitive_headers_without_changing_execution_authority() {
    use crate::models::default_request_header::DefaultRequestHeader;
    use crate::services::{default_header_service, execution_authority, proxy_service};
    let mut f = fixture("ownership_contextual_headers").await;
    let keys = test_utils::test_encryption_keys();
    f.service.auth_method = "none".into();
    f.service.requires_user_credential = false;
    f.service.visibility = "public".into();
    f.service.default_request_headers = default_header_service::encode(
        Some(&keys),
        SERVICES,
        &f.service.id,
        &f.owner,
        vec![DefaultRequestHeader {
            name: "X-Context-Secret".into(),
            value: "transfer-secret-9cf26".to_owned().into(),
            sensitive: true,
            overridable: false,
        }],
    )
    .await
    .unwrap();
    f.db.collection::<DownstreamService>(SERVICES)
        .replace_one(doc! {"_id":&f.service.id}, &f.service)
        .await
        .unwrap();
    let endpoint = test_utils::test_user_endpoint(
        &Uuid::new_v4().to_string(),
        &f.owner,
        "Transfer consumer",
        "https://upstream.example.test",
        None,
        Some(&f.service.id),
    );
    let consumer = test_utils::test_user_service(
        &Uuid::new_v4().to_string(),
        &f.owner,
        "transfer-consumer",
        &endpoint.id,
        Some(&f.service.id),
        None,
    );
    f.db.collection::<crate::models::user_endpoint::UserEndpoint>(
        crate::models::user_endpoint::COLLECTION_NAME,
    )
    .insert_one(&endpoint)
    .await
    .unwrap();
    f.db.collection::<crate::models::user_service::UserService>(USER_SERVICES)
        .insert_one(&consumer)
        .await
        .unwrap();
    let before = proxy_service::read_proxy_authority_snapshot_by_user_service_id(
        &f.db,
        &keys,
        &f.owner,
        &consumer.id,
        Some(&consumer.slug),
    )
    .await
    .unwrap()
    .unwrap();
    let before_projection = execution_authority::build_projection(&before, None, vec![]);
    let expected = (
        execution_authority::digest(&before_projection),
        execution_authority::legacy_digest(&before_projection),
    );
    let reviewed = preview(
        &f.db,
        &f.admin,
        ResourceKind::Service,
        &f.service.id,
        &f.destination,
        5,
    )
    .await
    .unwrap();
    transfer_with_keys(
        &f.db,
        Some(&keys),
        TransferCommand {
            actor: &f.admin,
            api_key_id: None,
            first_party_human: true,
            kind: ResourceKind::Service,
            resource_id: &f.service.id,
            destination: &f.destination,
            request_id: &Uuid::new_v4().to_string(),
            expected_version: &reviewed.version,
            capacity: 5,
        },
    )
    .await
    .unwrap();
    let saved =
        f.db.collection::<DownstreamService>(SERVICES)
            .find_one(doc! {"_id":&f.service.id})
            .await
            .unwrap()
            .unwrap();
    let decoded = default_header_service::catalog(Some(&keys), &saved)
        .await
        .unwrap();
    assert_eq!(decoded[0].value.as_str(), "transfer-secret-9cf26");
    assert!(
        default_header_service::decode(
            Some(&keys),
            SERVICES,
            &saved.id,
            &f.owner,
            saved.default_request_headers.as_deref()
        )
        .await
        .is_err()
    );
    assert_ne!(
        f.service.default_request_headers.as_ref().unwrap()[0].value_encrypted,
        saved.default_request_headers.as_ref().unwrap()[0].value_encrypted
    );
    let after = proxy_service::read_proxy_authority_snapshot_by_user_service_id(
        &f.db,
        &keys,
        &f.owner,
        &consumer.id,
        Some(&consumer.slug),
    )
    .await
    .unwrap()
    .unwrap();
    let projection = execution_authority::build_projection(&after, None, vec![]);
    assert_eq!(
        expected,
        (
            execution_authority::digest(&projection),
            execution_authority::legacy_digest(&projection)
        )
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn catalog_master_transfer_rebinds_staged_and_strict_material() {
    use crate::services::{catalog_credential_record_service as records, proxy_service};
    for contextual in [false, true] {
        let mut f = fixture(if contextual {
            "transfer_master_strict"
        } else {
            "transfer_master_staged"
        })
        .await;
        let mut keys = test_utils::test_encryption_keys();
        keys.set_contextual_record_writes(contextual);
        keys.set_allow_legacy_record_reads(!contextual);
        f.service.auth_method = "bearer".into();
        f.service.requires_user_credential = false;
        f.service.service_category = "internal".into();
        f.service.visibility = "public".into();
        f.service.credential_encrypted = records::encrypt(
            &keys,
            &f.service.id,
            &f.owner,
            b"catalog-transfer-guarded-secret",
        )
        .await
        .unwrap();
        f.service.secret_context_versions = records::initial_versions(&keys, true);
        f.db.collection::<DownstreamService>(SERVICES)
            .replace_one(doc! {"_id":&f.service.id}, &f.service)
            .await
            .unwrap();
        let reviewed = preview(
            &f.db,
            &f.admin,
            ResourceKind::Service,
            &f.service.id,
            &f.destination,
            5,
        )
        .await
        .unwrap();
        assert!(reviewed.blockers.is_empty(), "{:?}", reviewed.blockers);
        transfer_with_keys(
            &f.db,
            Some(&keys),
            TransferCommand {
                actor: &f.admin,
                api_key_id: None,
                first_party_human: true,
                kind: ResourceKind::Service,
                resource_id: &f.service.id,
                destination: &f.destination,
                request_id: &Uuid::new_v4().to_string(),
                expected_version: &reviewed.version,
                capacity: 5,
            },
        )
        .await
        .unwrap();
        let saved =
            f.db.collection::<DownstreamService>(SERVICES)
                .find_one(doc! {"_id":&f.service.id})
                .await
                .unwrap()
                .unwrap();
        assert_eq!(saved.created_by, f.owner);
        assert_eq!(saved.owner_user_id.as_deref(), Some(f.destination.as_str()));
        let target = proxy_service::resolve_admin_proxy_target(&f.db, &keys, &saved.id)
            .await
            .unwrap();
        assert_eq!(
            target.credential.as_str(),
            "catalog-transfer-guarded-secret"
        );
        assert_eq!(
            saved.secret_context_versions.get(records::FIELD),
            contextual.then_some(&3)
        );
        if contextual {
            let mut wrong_owner = saved.clone();
            wrong_owner.owner_user_id = Some(f.owner.clone());
            assert!(records::bytes(&keys, &wrong_owner).await.is_err());
        }
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn meta_transfer_fences_admitted_authority_and_requires_the_new_owner_to_reauthorize() {
    for platform in ["messenger", "instagram"] {
        let f = fixture("ownership_meta_fence").await;
        let bot = insert_bot(&f).await;
        f.db.collection::<Document>(BOTS)
            .update_one(
                doc! {"_id":&bot.id},
                doc! {"$set": {
                    "platform":platform, "app_id":"111", "meta_binding": {
                        "grant_id":Uuid::new_v4().to_string(), "generation":7_i64,
                        "token_fingerprint":"fingerprint", "grant_actor_id":&f.owner,
                        "grant_subject_id":"900", "app_id":"111", "exclusive_routing_verified":true,
                        "subscription":"active", "provider_revoked":false,
                    },
                }},
            )
            .await
            .unwrap();
        let admitted = crate::services::channel_bot_service::get_bot(&f.db, &bot.id)
            .await
            .unwrap();
        let reviewed = preview(
            &f.db,
            &f.owner,
            ResourceKind::ChannelBot,
            &bot.id,
            &f.destination,
            5,
        )
        .await
        .unwrap();
        owner_transfer(
            &f,
            (&f.owner, None),
            ResourceKind::ChannelBot,
            &bot.id,
            &f.destination,
            &reviewed.version,
            &Uuid::new_v4().to_string(),
        )
        .await
        .unwrap();
        let live = crate::services::channel_bot_service::get_bot(&f.db, &bot.id)
            .await
            .unwrap();
        assert_eq!(live.user_id, f.destination);
        assert_eq!(live.meta_binding.as_ref().unwrap().generation, 8);
        assert_eq!(
            live.meta_binding.as_ref().unwrap().subscription,
            "reconnect_required"
        );
        assert!(
            !live
                .meta_binding
                .as_ref()
                .unwrap()
                .exclusive_routing_verified
        );
        assert!(!live.webhook_registered);
        let state = crate::test_utils::test_app_state(f.db.clone());
        assert!(matches!(
            crate::services::channel_meta_service::MetaService::from(&state).verify(&live).await,
            Err(AppError::ChannelConversationNotReachable(reason)) if reason == "meta:reconnect_required"
        ));
        assert!(require_current_bot(&f.db, &admitted).await.is_err());
        assert!(
            crate::services::channel_adapters::meta::require_ingress(&f.db, &admitted, "old-chat")
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn marked_channel_transfer_rebinds_credentials_in_staged_and_strict_modes_before_meta_cleanup()
 {
    use crate::services::{
        channel_bot_service as bots, channel_meta_service, channel_registration,
    };
    use sha2::Digest;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{header, method, path},
    };

    for contextual in [false, true] {
        for platform in ["messenger", "instagram"] {
            let f = fixture("marked_meta_transfer").await;
            let mut keys = test_utils::test_encryption_keys();
            keys.set_contextual_record_writes(true);
            keys.set_allow_legacy_record_reads(!contextual);
            let bot = insert_bot(&f).await;
            let fields = [
                "bot_token_encrypted",
                "app_secret_encrypted",
                "registration_pin_encrypted",
                "webhook_secret_encrypted",
                "lark_verification_token_encrypted",
                "lark_encrypt_key_encrypted",
            ];
            let mut set = doc! {"platform": platform, "platform_bot_id": "222", "app_id": "111",
            "webhook_secret_hash":hex::encode(sha2::Sha256::digest(b"transfer-secret")),
            "meta_binding": {"grant_id": Uuid::new_v4().to_string(), "generation": 7_i64,
                "token_fingerprint": crate::services::channel_adapters::meta::token_fingerprint("transfer-token"),
                "grant_actor_id": &f.owner, "grant_subject_id": "900", "app_id": "111",
                "exclusive_routing_verified": true, "subscription": "active"}};
            for field in fields {
                let path = [field];
                let context =
                    crate::crypto::record_field::RecordContext::new(BOTS, &bot.id, &f.owner, &path)
                        .unwrap();
                let plaintext: &[u8] = if field == "bot_token_encrypted" {
                    b"transfer-token"
                } else {
                    b"transfer-secret"
                };
                set.insert(
                    field,
                    bson::Binary {
                        subtype: bson::spec::BinarySubtype::Generic,
                        bytes: keys.encrypt_record(plaintext, &context).await.unwrap(),
                    },
                );
                set.insert(format!("secret_context_versions.{field}"), 3);
            }
            f.db.collection::<Document>(BOTS)
                .update_one(doc! {"_id": &bot.id}, doc! {"$set": set})
                .await
                .unwrap();
            keys.set_contextual_record_writes(contextual);
            let reviewed = preview(
                &f.db,
                &f.admin,
                ResourceKind::ChannelBot,
                &bot.id,
                &f.destination,
                5,
            )
            .await
            .unwrap();
            let request = Uuid::new_v4().to_string();
            let command = || TransferCommand {
                actor: &f.admin,
                api_key_id: None,
                first_party_human: true,
                kind: ResourceKind::ChannelBot,
                resource_id: &bot.id,
                destination: &f.destination,
                request_id: &request,
                expected_version: &reviewed.version,
                capacity: 5,
            };
            assert!(matches!(
                transfer_with_keys(&f.db, None, command()).await,
                Err(AppError::Conflict(_))
            ));
            assert_eq!(
                bots::get_bot(&f.db, &bot.id).await.unwrap().user_id,
                f.owner
            );
            transfer_with_keys(&f.db, Some(&keys), command())
                .await
                .unwrap();
            let moved = bots::get_bot(&f.db, &bot.id).await.unwrap();
            assert_eq!(moved.user_id, f.destination);
            assert_eq!(moved.meta_binding.as_ref().unwrap().generation, 8);
            assert!(
                moved
                    .meta_binding
                    .as_ref()
                    .unwrap()
                    .grant_reconnect_required
            );
            assert_eq!(
                moved.meta_binding.as_ref().unwrap().subscription,
                "reconnect_required"
            );
            assert!(
                !moved
                    .meta_binding
                    .as_ref()
                    .unwrap()
                    .exclusive_routing_verified
            );
            for field in fields {
                assert_eq!(
                    moved.secret_context_versions.get(field),
                    contextual.then_some(&3)
                );
                let opened = channel_registration::open_secret(&keys, &moved, field)
                    .await
                    .unwrap()
                    .unwrap();
                let expected: &[u8] = if field == "bot_token_encrypted" {
                    b"transfer-token"
                } else {
                    b"transfer-secret"
                };
                assert_eq!(opened.as_slice(), expected);
            }
            if contextual {
                let mut wrong_owner = moved.clone();
                wrong_owner.user_id = f.owner.clone();
                assert!(bots::decrypt_bot_token(&keys, &wrong_owner).await.is_err());
            }
            let http = MockServer::start().await;
            Mock::given(method("DELETE"))
                .and(path("/v25.0/222/subscribed_apps"))
                .and(header("authorization", "Bearer transfer-token"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(serde_json::json!({"success": true})),
                )
                .expect(1)
                .mount(&http)
                .await;
            let mut state = test_utils::test_app_state(f.db.clone());
            state.encryption_keys = std::sync::Arc::new(keys);
            let mut service = channel_meta_service::MetaService::from(&state);
            service.endpoints = channel_meta_service::MetaEndpoints {
                facebook_graph: http.uri(),
                instagram_graph: http.uri(),
                instagram_oauth: http.uri(),
            };
            assert!(matches!(service.verify(&moved).await,
                Err(AppError::ChannelConversationNotReachable(reason)) if reason == "meta:reconnect_required"));
            let current = bots::get_bot(&f.db, &bot.id).await.unwrap();
            assert_eq!(current.meta_binding.as_ref().unwrap().generation, 8);
            assert_eq!(current.error, moved.error);
            assert_eq!(current.status, moved.status);
            // A refused Verify preserves the transfer's management snapshot,
            // so cleanup can still use its correctly rebound credentials.
            service.disconnect(&moved).await.unwrap();
            let retired = bots::get_bot(&f.db, &bot.id).await.unwrap();
            assert!(!retired.is_active);
            assert_eq!(
                retired.meta_binding.as_ref().unwrap().subscription,
                "removed"
            );
            assert!(
                !retired
                    .secret_context_versions
                    .contains_key("bot_token_encrypted")
            );
            http.verify().await;
        }
    }
}

#[tokio::test]
async fn unmarked_channel_transfer_fences_a_first_marker_even_when_the_transaction_has_a_current_preview()
 {
    let f = fixture("channel_transfer_first_marker").await;
    let keys = test_utils::test_encryption_keys();
    let bot = insert_bot(&f).await;
    let rows = f.db.collection::<Document>(BOTS);
    rows.update_one(doc! {"_id":&bot.id},doc! {"$set":{"bot_token_encrypted":bson::Binary {
        subtype:bson::spec::BinarySubtype::Generic,bytes:fixtures::historical::first_marker_token()}}}).await.unwrap();
    let unmarked = rows.find_one(doc! {"_id":&bot.id}).await.unwrap().unwrap();
    crate::services::channel_registration::bind_fixture_fields(
        &f.db,
        &keys,
        &bot.id,
        &["bot_token_encrypted"],
    )
    .await;
    let marked = rows.find_one(doc! {"_id":&bot.id}).await.unwrap().unwrap();
    let reviewed = preview(
        &f.db,
        &f.admin,
        ResourceKind::ChannelBot,
        &bot.id,
        &f.destination,
        5,
    )
    .await
    .unwrap();
    rows.replace_one(doc! {"_id":&bot.id}, &unmarked)
        .await
        .unwrap();
    let request = Uuid::new_v4().to_string();
    let command = || TransferCommand {
        actor: &f.admin,
        api_key_id: None,
        first_party_human: true,
        kind: ResourceKind::ChannelBot,
        resource_id: &bot.id,
        destination: &f.destination,
        request_id: &request,
        expected_version: &reviewed.version,
        capacity: 5,
    };
    // The approved marked source is installed before transaction admission.
    // Rebinding now reads that same current raw snapshot inside the transaction;
    // no pre-transaction unmarked envelope can overwrite it.
    crate::services::durable_wake_tests::resume_after(
        "channel_transfer_after_secret_snapshot",
        async {
            transfer_with_keys(&f.db, Some(&keys), command())
                .await
                .unwrap();
        },
        async {
            rows.replace_one(doc! {"_id":&bot.id}, &marked)
                .await
                .unwrap();
        },
    )
    .await;
    let moved = crate::services::channel_bot_service::get_bot(&f.db, &bot.id)
        .await
        .unwrap();
    assert_eq!(moved.user_id, f.destination);
    assert_eq!(moved.ownership_version, 1);
    assert_eq!(
        moved.secret_context_versions.get("bot_token_encrypted"),
        Some(&3)
    );
    assert_eq!(
        crate::services::channel_bot_service::decrypt_bot_token(&keys, &moved)
            .await
            .unwrap()
            .as_str(),
        "first-marker-token"
    );
    let before = rows.find_one(doc! {"_id":&bot.id}).await.unwrap().unwrap();
    transfer_with_keys(&f.db, Some(&keys), command())
        .await
        .unwrap();
    assert_eq!(
        rows.find_one(doc! {"_id":&bot.id}).await.unwrap().unwrap(),
        before
    );
}

#[tokio::test]
async fn channel_transfer_rebinds_all_fields_and_aborts_route_retirement_on_a_damaged_secret() {
    use sha2::{Digest, Sha256};
    let f = fixture("bot_transfer_fields").await;
    let bot = insert_bot(&f).await;
    let keys = test_utils::test_encryption_keys();
    let rows = f.db.collection::<Document>(BOTS);
    let lookup = doc! {"_id":&bot.id};
    let mut set =
        doc! {"webhook_secret_hash":hex::encode(Sha256::digest(b"webhook_secret_encrypted"))};
    for &field in super::channel_bot_record::FIELDS {
        set.insert(
            field,
            bson::to_bson(
                &super::channel_bot_record::encrypt(
                    &fixtures::staged_keys(),
                    &bot.id,
                    &bot.user_id,
                    field,
                    field,
                )
                .await
                .unwrap(),
            )
            .unwrap(),
        );
    }
    rows.update_one(lookup.clone(), doc! {"$set":set})
        .await
        .unwrap();
    let route = Uuid::new_v4().to_string();
    let now = bson::DateTime::now();
    let routes = f.db.collection::<Document>(CONVERSATIONS);
    routes.insert_one(doc! {"_id":&route,"channel_bot_id":&bot.id,"user_id":&f.owner,"platform":"telegram","platform_conversation_id":"chat","platform_conversation_type":"private","is_active":true,"created_at":now,"updated_at":now}).await.unwrap();
    let canonical = rows.find_one(lookup.clone()).await.unwrap().unwrap();
    rows.update_one(
        lookup.clone(),
        doc! {"$set":{"lark_encrypt_key_encrypted":[7]}},
    )
    .await
    .unwrap();
    let broken = rows.find_one(lookup.clone()).await.unwrap().unwrap();
    let kind = ResourceKind::ChannelBot;
    let reviewed = preview(&f.db, &f.admin, kind, &bot.id, &f.destination, 5)
        .await
        .unwrap();
    assert!(
        move_resource(
            &f,
            kind,
            &bot.id,
            &f.destination,
            &reviewed.version,
            &Uuid::new_v4().to_string()
        )
        .await
        .is_err()
    );
    assert!(rows.find_one(lookup.clone()).await.unwrap().unwrap() == broken);
    assert!(
        routes
            .find_one(doc! {"_id":&route,"is_active":true})
            .await
            .unwrap()
            .is_some()
    );
    rows.replace_one(lookup.clone(), &canonical).await.unwrap();
    for destination in [&f.destination, &f.owner] {
        let before = rows.find_one(lookup.clone()).await.unwrap().unwrap();
        let review = preview(&f.db, &f.admin, kind, &bot.id, destination, 5)
            .await
            .unwrap();
        move_resource(
            &f,
            kind,
            &bot.id,
            destination,
            &review.version,
            &Uuid::new_v4().to_string(),
        )
        .await
        .unwrap();
        let after = rows.find_one(lookup.clone()).await.unwrap().unwrap();
        super::channel_bot_record::verify(&keys, &after)
            .await
            .unwrap();
        let source = super::channel_bot_record::decode(&before).unwrap();
        let restored = super::channel_bot_record::decode(&after).unwrap();
        assert_eq!(&restored.user_id, destination);
        assert!(require_current_bot(&f.db, &source).await.is_err());
        for &field in super::channel_bot_record::FIELDS {
            assert_eq!(restored.secret_context_versions.get(field), Some(&3));
            assert_eq!(
                &**super::channel_registration::open_secret(&keys, &restored, field)
                    .await
                    .unwrap()
                    .unwrap(),
                field.as_bytes()
            );
            let ciphertext = super::channel_registration::stored_secret(&restored, field)
                .unwrap()
                .unwrap();
            assert!(
                crate::crypto::record_field::decrypt(
                    &keys,
                    BOTS,
                    &source.id,
                    &source.user_id,
                    field,
                    Some(3),
                    ciphertext
                )
                .await
                .is_err()
            );
            if field == "forward_url_encrypted" {
                // A destination is re-encrypted on transfer but never authenticates the bot.
                assert!(
                    !restored
                        .credential_continuity
                        .as_ref()
                        .unwrap()
                        .generations
                        .contains_key(field)
                );
            } else if let Some(previous) = &source.credential_continuity {
                assert_ne!(
                    restored.credential_continuity.as_ref().unwrap().generations[field],
                    previous.generations[field]
                );
            }
        }
        assert!(
            !super::channel_bot_record::migrate(&f.db, &keys, &before)
                .await
                .unwrap()
        );
        assert!(rows.find_one(lookup.clone()).await.unwrap().unwrap() == after);
    }
}

#[tokio::test]
async fn whatsapp_transfer_retains_the_enrollment_token_under_its_original_generation() {
    use super::whatsapp_native as wa;
    let f = fixture("wa_transfer_token").await;
    let mut bot = insert_bot(&f).await;
    let keys = test_utils::test_encryption_keys();
    bot.platform = "whatsapp".into();
    bot.platform_bot_id = "333".into();
    bot.app_secret_encrypted = Some(
        super::channel_bot_record::encrypt(
            &fixtures::staged_keys(),
            &bot.id,
            &bot.user_id,
            "app_secret_encrypted",
            "fixture-app-secret",
        )
        .await
        .unwrap(),
    );
    let id = doc! {"_id":&bot.id};
    let parents = f.db.collection::<ChannelBot>(BOTS);
    parents.replace_one(id.clone(), &bot).await.unwrap();
    let empty = wa::configure(&f.db, &bot, "111", "222", true, 0)
        .await
        .unwrap();
    let mut legacy = test_utils::test_app_config();
    legacy.contextual_record_writes = false;
    let legacy = crate::crypto::aes::EncryptionKeys::from_config(&legacy);
    wa::native_verify_token(&f.db, &legacy, &empty)
        .await
        .unwrap();
    let populated = wa::load(&f.db, &bot).await.unwrap().unwrap();
    let kind = ResourceKind::ChannelBot;
    let review = preview(&f.db, &f.admin, kind, &bot.id, &f.destination, 5)
        .await
        .unwrap();
    move_resource(
        &f,
        kind,
        &bot.id,
        &f.destination,
        &review.version,
        &Uuid::new_v4().to_string(),
    )
    .await
    .unwrap();
    let rows =
        f.db.collection::<Document>(crate::models::channel_whatsapp_native::COLLECTION_NAME);
    assert!(
        wa::configure(&f.db, &bot, "111", "222", true, populated.revision)
            .await
            .is_err()
    );
    let retained = rows.find_one(id.clone()).await.unwrap().unwrap();
    assert!(
        wa::token_record::migrate(&f.db, &keys, &retained)
            .await
            .unwrap()
    );
    let current = rows.find_one(id.clone()).await.unwrap().unwrap();
    wa::token_record::verify(&keys, &current).await.unwrap();
    for stale in [&empty, &populated] {
        assert!(wa::native_verify_token(&f.db, &keys, stale).await.is_err());
    }
    let destination = parents.find_one(id.clone()).await.unwrap().unwrap();
    assert!(wa::load(&f.db, &destination).await.unwrap().is_none());
    assert!(rows.find_one(id).await.unwrap().unwrap() == current);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn enforce_admin_mfa_gates_cross_owner_access_and_preserves_own_transfers() {
    use crate::handlers::admin_ownership::{self, PreviewRequest, ResourceQuery, TransferRequest};
    use axum::{
        Json,
        extract::{Path, Query, State},
    };

    let f = fixture("ownership_mfa_session").await;
    let mut state = test_utils::test_app_state(f.db.clone());
    state.config.admin_mfa_enforcement = crate::config::AdminMfaEnforcement::Enforce;
    f.db.collection::<Document>(USERS)
        .update_one(
            doc! { "_id": &f.admin },
            doc! { "$set": { "mfa_enabled": true } },
        )
        .await
        .unwrap();

    let path = || Path((ResourceKind::Service, f.service.id.clone()));
    let query = || {
        Query(ResourceQuery {
            owner_user_id: None,
            search: None,
            offset: 0,
        })
    };
    let destination = || {
        Json(PreviewRequest {
            include_memory: None,
            new_owner_user_id: f.destination.clone(),
        })
    };
    let mut admin = test_utils::test_auth_user(&f.admin);
    admin.session_id = Some(Uuid::new_v4());
    admin.mfa_enabled = Some(true);
    assert!(matches!(
        admin_ownership::list_resources(
            State(state.clone()),
            admin.clone(),
            Path(ResourceKind::Service),
            query()
        )
        .await,
        Err(AppError::MfaStepUpRequired)
    ));
    assert!(matches!(
        Box::pin(admin_ownership::preview(
            State(state.clone()),
            admin.clone(),
            path(),
            destination()
        ))
        .await,
        Err(AppError::MfaStepUpRequired)
    ));
    let request = |version| {
        Json(TransferRequest {
            include_memory: None,
            new_owner_user_id: f.destination.clone(),
            request_id: Uuid::new_v4().to_string(),
            expected_version: version,
        })
    };
    let owner = test_utils::test_auth_user(&f.owner);
    let Json(review) = Box::pin(admin_ownership::preview(
        State(state.clone()),
        owner.clone(),
        path(),
        destination(),
    ))
    .await
    .unwrap();
    assert!(matches!(
        Box::pin(admin_ownership::transfer(
            State(state.clone()),
            admin.clone(),
            path(),
            request(review.version.clone()),
        ))
        .await,
        Err(AppError::MfaStepUpRequired)
    ));
    admin.mfa_assured = true;
    let Json(resources) = admin_ownership::list_resources(
        State(state.clone()),
        admin.clone(),
        Path(ResourceKind::Service),
        query(),
    )
    .await
    .unwrap();
    assert!(resources.items.iter().any(|item| item.id == f.service.id));
    let Json(admin_review) = Box::pin(admin_ownership::preview(
        State(state.clone()),
        admin,
        path(),
        destination(),
    ))
    .await
    .unwrap();
    assert_eq!(admin_review.previous_owner_user_id, f.owner);
    let (_, Json(moved)) = Box::pin(admin_ownership::transfer(
        State(state),
        owner,
        path(),
        request(review.version),
    ))
    .await
    .unwrap();
    assert_eq!(moved.new_owner_user_id, f.destination);
}
