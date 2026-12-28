use super::*;
use crate::{
    services::{feature_flag_service as flags, org_agent_tests::Fixture},
    test_utils::test_auth_user,
};
use mongodb::bson::{self, doc};

async fn fixture(name: &str) -> Fixture {
    let f = Fixture::new(name).await;
    f.create().await;
    f.state
        .db
        .collection::<bson::Document>(crate::models::assistant_settings::COLLECTION_NAME)
        .delete_one(doc! {"_id":&f.org})
        .await
        .unwrap();
    f
}
async fn put(
    f: &Fixture,
    actor: &str,
    org: &str,
    value: i32,
) -> AppResult<Json<OrganizationLimitResponse>> {
    update_organization_limit(
        State(f.state.clone()),
        test_auth_user(actor),
        Path(org.into()),
        Json(OrganizationLimitRequest {
            max_live_subagents: value,
        }),
    )
    .await
}
async fn get(f: &Fixture, actor: &str) -> AppResult<Json<OrganizationLimitsResponse>> {
    get_organization_limits(State(f.state.clone()), test_auth_user(actor)).await
}

#[tokio::test]
async fn organization_limits_permissions_validation_flags_and_human_auth() {
    let f = fixture("organization_limits_permissions").await;
    for (actor, edit) in [(&f.admin, true), (&f.member, false)] {
        let Json(response) = get(&f, actor).await.unwrap();
        assert_eq!(response.max_live_subagents_limit, 32);
        assert_eq!(response.organizations.len(), 1);
        let org = &response.organizations[0];
        assert_eq!(org.org_id, f.org);
        assert_eq!(org.name, "Agent Team");
        assert_eq!(org.can_edit, edit);
        assert_eq!(org.live_specialists, 1);
        assert_eq!(org.max_live_subagents, 8);
    }
    for actor in [&f.viewer, &f.outsider] {
        assert!(get(&f, actor).await.unwrap().0.organizations.is_empty());
        let error = put(&f, actor, &f.org, 12).await.err().unwrap();
        assert_eq!(error.status_code(), StatusCode::NOT_FOUND);
    }
    assert_eq!(
        put(&f, &f.member, &f.org, 12)
            .await
            .err()
            .unwrap()
            .status_code(),
        StatusCode::FORBIDDEN
    );
    for org in [
        uuid::Uuid::new_v4().to_string(),
        "org-agent-team".into(),
        "not-a-uuid".into(),
    ] {
        assert_eq!(
            put(&f, &f.admin, &org, 12)
                .await
                .err()
                .unwrap()
                .status_code(),
            StatusCode::NOT_FOUND
        );
    }
    for value in [-1, 33] {
        let org_error = put(&f, &f.admin, &f.org, value).await.err().unwrap();
        let personal_error = settings::update(
            &f.state.db,
            &f.admin,
            settings::Update {
                max_live_subagents: Some(value),
                ..Default::default()
            },
        )
        .await
        .err()
        .unwrap();
        assert_eq!(org_error.status_code(), StatusCode::BAD_REQUEST);
        assert_eq!(org_error.to_string(), personal_error.to_string());
    }
    assert!(
        serde_json::from_value::<OrganizationLimitRequest>(
            json!({"max_live_subagents":12,"access_mode":"autopilot"})
        )
        .is_err()
    );
    f.revoke(&f.member).await;
    assert!(get(&f, &f.member).await.unwrap().0.organizations.is_empty());
    assert_eq!(
        put(&f, &f.member, &f.org, 12)
            .await
            .err()
            .unwrap()
            .status_code(),
        StatusCode::NOT_FOUND
    );
    f.state
        .db
        .collection::<bson::Document>(crate::models::user::COLLECTION_NAME)
        .update_one(doc! {"_id":&f.org}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    assert_eq!(
        put(&f, &f.admin, &f.org, 12)
            .await
            .err()
            .unwrap()
            .status_code(),
        StatusCode::NOT_FOUND
    );
    for kind in [
        "third_party",
        "api_key",
        "delegated",
        "relay",
        "service_account",
    ] {
        let mut auth = test_auth_user(&f.admin);
        if kind == "api_key" {
            auth.auth_method = AuthMethod::ApiKey;
        } else if kind == "delegated" {
            auth.auth_method = AuthMethod::Delegated;
        } else if kind == "relay" {
            auth.auth_method = AuthMethod::Relay;
        } else if kind == "service_account" {
            auth.auth_method = AuthMethod::ServiceAccount;
        } else {
            auth.oauth_client_id = Some("external".into());
        }
        assert!(
            get_organization_limits(State(f.state.clone()), auth.clone())
                .await
                .is_err()
        );
        assert!(
            update_organization_limit(
                State(f.state.clone()),
                auth,
                Path(f.org.clone()),
                Json(OrganizationLimitRequest {
                    max_live_subagents: 12
                })
            )
            .await
            .is_err()
        );
    }
    flags::set_platform_override(
        &f.state.db,
        "assistant:org-agents",
        &flags::FlagTarget::Global,
        false,
        &f.admin,
    )
    .await
    .unwrap();
    assert_eq!(
        get(&f, &f.admin).await.err().unwrap().status_code(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        put(&f, &f.admin, &f.org, 12)
            .await
            .err()
            .unwrap()
            .status_code(),
        StatusCode::BAD_REQUEST
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn organization_limits_write_defaults_audit_creation_independence_and_deletion() {
    let f = fixture("organization_limits_creation").await;
    let Json(response) = put(&f, &f.admin, &f.org, 1).await.unwrap();
    assert_eq!(response.max_live_subagents, 1);
    let row = settings::get(&f.state.db, &f.org).await.unwrap();
    let mut actual = bson::to_document(&row).unwrap();
    let mut expected =
        bson::to_document(&crate::models::assistant_settings::AssistantSettings::defaults(&f.org))
            .unwrap();
    for value in [&mut actual, &mut expected] {
        value.remove("updated_at");
        value.remove("max_live_subagents");
    }
    assert_eq!(actual, expected);
    let audit_filter = doc! {"event_type":"assistant_org_settings_updated","user_id":&f.admin};
    let audit = f
        .state
        .db
        .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME);
    assert_eq!(
        audit.count_documents(audit_filter.clone()).await.unwrap(),
        1
    );
    let event = f
        .state
        .db
        .collection::<crate::models::audit_log::AuditLog>(crate::models::audit_log::COLLECTION_NAME)
        .find_one(audit_filter.clone())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        event.event_data,
        Some(json!({"org_id":f.org,"max_live_subagents":1,"previous_max_live_subagents":8}))
    );
    let Json(unchanged) = put(&f, &f.admin, &f.org, 1).await.unwrap();
    assert_eq!(unchanged.max_live_subagents, 1);
    assert_eq!(audit.count_documents(audit_filter).await.unwrap(), 1);
    let create = |name: &str, org: Option<&str>| {
        serde_json::from_value::<CreateAgentRequest>(
            json!({"name":name,"description":"A specialist","org":org}),
        )
        .unwrap()
    };
    let error = Box::pin(create_agent(
        State(f.state.clone()),
        test_auth_user(&f.admin),
        Json(create("blocked", Some(&f.org))),
    ))
    .await
    .err()
    .unwrap();
    assert_eq!(error.status_code(), StatusCode::CONFLICT);
    assert!(
        error
            .to_string()
            .contains("Agent Team has reached its limit of live specialists (1)")
    );
    let chat_row = crate::services::assistant_authority_tests::new_orchestrator(
        &f.state,
        &f.member,
        "Build a team",
    )
    .await;
    let chat = acks::for_key(
        &f.state.db,
        &f.member,
        Some(&chat_row.credential_api_key_id),
    )
    .await
    .unwrap()
    .unwrap();
    let (tool, error) = Box::pin(dispatch_specialists(
        &f.state,
        &chat,
        "spawn_subagent",
        &json!({"org":f.org,"name":"blocked-tool","description":"Help the team"}),
        false,
        &Default::default(),
    ))
    .await
    .unwrap();
    assert!(error);
    assert_eq!(tool["error"], "limit_reached");
    assert_eq!(tool["scope"], "organization");
    assert_eq!(tool["limit"], 1);
    assert_eq!(tool["live"], 1);
    assert_eq!(tool["can_change_limit"], false);
    let (payload, _) = limit_reached(&f.state, &f.member, &f.org, 1, 1)
        .await
        .unwrap();
    assert_eq!(payload["scope"], "organization");
    assert_eq!(payload["live"], 1);
    assert_eq!(
        payload["organization"],
        json!({"id":f.org,"name":"Agent Team"})
    );
    assert_eq!(payload["can_change_limit"], false);
    assert_eq!(
        payload["settings_url"],
        format!(
            "{}/assistant?panel=nyxbot&panelTab=tasks/organizations",
            f.state.config.frontend_url.trim_end_matches('/')
        )
    );
    assert_eq!(
        limit_reached(&f.state, &f.admin, &f.org, 1, 1)
            .await
            .unwrap()
            .0["can_change_limit"],
        true
    );
    settings::update(
        &f.state.db,
        &f.admin,
        settings::Update {
            max_live_subagents: Some(0),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let Json(raised) = put(&f, &f.admin, &f.org, 2).await.unwrap();
    assert_eq!((raised.live_specialists, raised.max_live_subagents), (1, 2));
    let (status, Json(next)) = Box::pin(create_agent(
        State(f.state.clone()),
        test_auth_user(&f.admin),
        Json(create("next", Some(&f.org))),
    ))
    .await
    .unwrap();
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(next["name"], "next");
    let personal = Box::pin(create_agent(
        State(f.state.clone()),
        test_auth_user(&f.admin),
        Json(create("personal", None)),
    ))
    .await
    .err()
    .unwrap();
    assert!(
        personal
            .to_string()
            .contains("You've reached your limit of live specialists (0).")
    );
    let personal_row = crate::services::assistant_authority_tests::new_orchestrator(
        &f.state,
        &f.admin,
        "Build my team",
    )
    .await;
    let personal_chat = acks::for_key(
        &f.state.db,
        &f.admin,
        Some(&personal_row.credential_api_key_id),
    )
    .await
    .unwrap()
    .unwrap();
    let (personal_tool, error) = Box::pin(dispatch_specialists(
        &f.state,
        &personal_chat,
        "spawn_subagent",
        &json!({"name":"blocked-personal-tool","description":"Help me"}),
        false,
        &Default::default(),
    ))
    .await
    .unwrap();
    assert!(error);
    assert_eq!(personal_tool["scope"], "personal");
    assert_eq!(personal_tool["live"], 0);
    assert!(
        personal_tool["settings_url"]
            .as_str()
            .unwrap()
            .ends_with("/assistant?panel=nyxbot")
    );
    let personal = limit_reached(&f.state, &f.admin, &f.admin, 0, 0)
        .await
        .unwrap()
        .0;
    assert_eq!(personal["scope"], "personal");
    assert_eq!(
        personal["settings_url"],
        format!(
            "{}/assistant?panel=nyxbot",
            f.state.config.frontend_url.trim_end_matches('/')
        )
    );
    assert!(personal.get("organization").is_none());
    let Json(lowered) = put(&f, &f.admin, &f.org, 0).await.unwrap();
    assert_eq!(
        (lowered.live_specialists, lowered.max_live_subagents),
        (2, 0)
    );
    settings::update(
        &f.state.db,
        &f.admin,
        settings::Update {
            max_live_subagents: Some(1),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let (status, Json(created)) = Box::pin(create_agent(
        State(f.state.clone()),
        test_auth_user(&f.admin),
        Json(create("personal", None)),
    ))
    .await
    .unwrap();
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(created["name"], "personal");
    assert!(
        Box::pin(create_agent(
            State(f.state.clone()),
            test_auth_user(&f.admin),
            Json(create("still-blocked", Some(&f.org)))
        ))
        .await
        .is_err()
    );
    assert_eq!(
        get(&f, &f.admin).await.unwrap().0.organizations[0].live_specialists,
        2
    );
    // Destroy the two org specialists before the existing deletion blocker allows erasure.
    let agents = f
        .state
        .db
        .collection::<bson::Document>(crate::models::assistant_agent::COLLECTION_NAME);
    use futures::TryStreamExt;
    let org_agents: Vec<bson::Document> = agents
        .find(team::live_specialists_filter(&f.org))
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    for agent in org_agents {
        team::destroy(&f.state.db, &f.admin, agent.get_str("_id").unwrap())
            .await
            .unwrap();
    }
    crate::services::org_service::delete_org_user(
        &f.state.db,
        &f.org,
        &crate::services::audit_service::AuditActor::from_auth_user(&test_auth_user(&f.admin)),
    )
    .await
    .unwrap();
    assert!(
        f.state
            .db
            .collection::<bson::Document>(crate::models::assistant_settings::COLLECTION_NAME)
            .find_one(doc! {"_id":&f.org})
            .await
            .unwrap()
            .is_none()
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn organization_limits_listing_sorts_names_and_counts_only_live_specialists() {
    let f = fixture("organization_limits_listing").await;
    for name in ["beta", "ALPHA", "alpha"] {
        let id = uuid::Uuid::new_v4().to_string();
        let mut org = crate::test_utils::test_user(&id, crate::models::user::UserType::Org);
        org.display_name = Some(name.into());
        org.slug = Some(format!("team-{id}"));
        f.state
            .db
            .collection(crate::models::user::COLLECTION_NAME)
            .insert_one(org)
            .await
            .unwrap();
        f.state
            .db
            .collection(crate::models::org_membership::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_membership(
                &id,
                &f.admin,
                crate::models::org_membership::OrgRole::Admin,
                None,
            ))
            .await
            .unwrap();
    }
    let collection = f
        .state
        .db
        .collection::<AssistantAgent>(crate::models::assistant_agent::COLLECTION_NAME);
    let mut extra = collection
        .find_one(team::live_specialists_filter(&f.org))
        .await
        .unwrap()
        .unwrap();
    extra.id = uuid::Uuid::new_v4().to_string();
    extra.name = "destroyed-helper".into();
    extra.destroyed_at = Some(Utc::now());
    collection.insert_one(&extra).await.unwrap();
    extra.id = uuid::Uuid::new_v4().to_string();
    extra.kind = crate::models::assistant_agent::AgentKind::Nyxbot;
    extra.name = "NyxBot".into();
    extra.destroyed_at = None;
    collection.insert_one(&extra).await.unwrap();
    let Json(response) = get(&f, &f.admin).await.unwrap();
    assert_eq!(response.organizations.len(), 4);
    assert!(response.organizations.windows(2).all(|pair| {
        (pair[0].name.to_lowercase(), &pair[0].org_id)
            <= (pair[1].name.to_lowercase(), &pair[1].org_id)
    }));
    assert_eq!(
        response
            .organizations
            .iter()
            .find(|o| o.org_id == f.org)
            .unwrap()
            .live_specialists,
        1
    );
    assert!(
        response
            .organizations
            .iter()
            .filter(|o| o.org_id != f.org)
            .all(|o| o.live_specialists == 0 && o.max_live_subagents == 8)
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn organization_limits_atomic_audit_rollback_exact_previous_and_concurrent_writes() {
    use crate::models::assistant_settings::{AssistantSettings, COLLECTION_NAME as SETTINGS};
    use crate::services::audit_service::{self, AuditActor};
    use futures::TryStreamExt;

    let f = fixture("organization_limits_atomic").await;
    let actor = AuditActor::from_auth_user(&test_auth_user(&f.admin));
    let seeded = AssistantSettings {
        max_live_subagents: 5,
        ..AssistantSettings::defaults(&f.org)
    };
    f.state
        .db
        .collection::<AssistantSettings>(SETTINGS)
        .insert_one(&seeded)
        .await
        .unwrap();
    audit_service::log_actor_event(
        f.state.db.clone(),
        &actor,
        "organization_limits_test_setup",
        None,
    )
    .await
    .unwrap();
    let audit = f
        .state
        .db
        .collection::<bson::Document>(crate::models::audit_log::COLLECTION_NAME);
    let filter = doc! {"event_type":"assistant_org_settings_updated","user_id":&f.admin};
    f.state.db.run_command(doc! {"collMod":crate::models::audit_log::COLLECTION_NAME,
        "validator":{"event_type":{"$ne":"assistant_org_settings_updated"}},"validationLevel":"strict"}).await.unwrap();
    assert!(put(&f, &f.admin, &f.org, 7).await.is_err());
    let after_failure = f
        .state
        .db
        .collection::<AssistantSettings>(SETTINGS)
        .find_one(doc! {"_id":&f.org})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        bson::to_document(&after_failure).unwrap(),
        bson::to_document(&seeded).unwrap()
    );
    assert_eq!(audit.count_documents(filter.clone()).await.unwrap(), 0);
    f.state
        .db
        .run_command(doc! {"collMod":crate::models::audit_log::COLLECTION_NAME,"validator":{}})
        .await
        .unwrap();
    let Json(saved) = put(&f, &f.admin, &f.org, 7).await.unwrap();
    assert_eq!(saved.max_live_subagents, 7);
    let event = audit.find_one(filter.clone()).await.unwrap().unwrap();
    assert_eq!(audit_cap_change(&event), (5, 7));
    let Json(unchanged) = put(&f, &f.admin, &f.org, 7).await.unwrap();
    assert_eq!(unchanged.max_live_subagents, 7);
    assert_eq!(audit.count_documents(filter.clone()).await.unwrap(), 1);
    let (first, second) = tokio::join!(put(&f, &f.admin, &f.org, 9), put(&f, &f.admin, &f.org, 11));
    assert_eq!(first.unwrap().0.max_live_subagents, 9);
    assert_eq!(second.unwrap().0.max_live_subagents, 11);
    let events: Vec<bson::Document> = audit
        .find(filter)
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    let mut edges: Vec<_> = events.iter().map(audit_cap_change).collect();
    edges.sort_unstable();
    assert!(
        edges == vec![(5, 7), (7, 9), (9, 11)] || edges == vec![(5, 7), (7, 11), (11, 9)],
        "{edges:?}"
    );
    f.state.db.drop().await.unwrap();
}

fn audit_cap_change(event: &bson::Document) -> (i64, i64) {
    let data: Value =
        bson::from_document(event.get_document("event_data").unwrap().clone()).unwrap();
    (
        data["previous_max_live_subagents"].as_i64().unwrap(),
        data["max_live_subagents"].as_i64().unwrap(),
    )
}

#[tokio::test]
async fn organization_limits_refusal_copy_handles_zero_one_and_many() {
    let f = fixture("organization_limits_plural_copy").await;
    for limit in [0, 1, 2] {
        let (personal, message) = limit_reached(&f.state, &f.admin, &f.admin, limit, 2)
            .await
            .unwrap();
        assert_eq!(
            message,
            format!(
                "You've reached your limit of live specialists ({limit}). Destroy a specialist, or raise your limit in NyxBot settings."
            )
        );
        assert_eq!(personal["limit"], limit);
        let (org, message) = limit_reached(&f.state, &f.member, &f.org, limit, 2)
            .await
            .unwrap();
        assert_eq!(
            message,
            format!(
                "Agent Team has reached its limit of live specialists ({limit}). An organization admin can raise it in NyxBot settings, or destroy a specialist."
            )
        );
        assert_eq!(org["limit"], limit);
        assert!(
            org["instructions"]
                .as_str()
                .unwrap()
                .contains("organization Admin")
        );
    }
    f.state.db.drop().await.unwrap();
}
