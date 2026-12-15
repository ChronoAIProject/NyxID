use super::*;
use crate::{
    models::{
        assistant_agent, assistant_agent_credential, assistant_conversation, oauth_client,
        org_membership, session,
    },
    services::{
        assistant_agent_credential_service, assistant_team_service, consent_service,
        oauth_client_service, security_readiness_service, service_account_service,
    },
    test_utils::test_membership,
};

mod conversation_detail_reads;

async fn bind_conversation(
    f: &Fixture,
    parent: &str,
    agent: &assistant_agent::AssistantAgent,
) -> String {
    let id = format!("nyxa-{}", Uuid::new_v4().simple());
    let now = DateTime::now();
    f.db.collection::<Document>(assistant_conversation::COLLECTION_NAME)
        .insert_one(doc! {
            "_id": &id, "user_id": &f.owner.id, "model": "nyxagent/default",
            "title": "Identity fixture", "message_count": 0i64, "credential_api_key_id": parent,
            "agent_id": &agent.id, "agent_owner_id": &agent.user_id,
            "org_use_revision": agent.member_use(0).org_use_revision,
            "created_at": now, "updated_at": now,
            "active_turn": {"turn_id": Uuid::new_v4().to_string(), "started_at": now},
        })
        .await
        .unwrap();
    f.db.collection::<Document>(assistant_agent_credential::COLLECTION_NAME)
        .insert_one(
            doc! {"_id": Uuid::new_v4().to_string(), "user_id": &f.owner.id,
            "api_key_id": parent, "conversation_id": &id},
        )
        .await
        .unwrap();
    f.parent_update(
        parent,
        doc! {
            "platform": assistant_agent_credential_service::ASSISTANT_PLATFORM,
            "assistant_agent_owner_id": &agent.user_id,
        },
    )
    .await;
    id
}

#[tokio::test]
async fn me_identity_cma_conversation_get_is_admitted() {
    let f = Fixture::new().await;
    let agent = f.key("proxy", false).await;
    let nyxbot = assistant_team_service::ensure_nyxbot(&f.db, &f.owner.id)
        .await
        .unwrap();
    let id = bind_conversation(&f, &agent.id, &nyxbot).await;
    let expected = minimal(&f.owner.id, &agent.id, &["proxy"], false, &[]);
    let credentials = [
        Credential::Bearer(&agent.full_key),
        Credential::Header(&agent.full_key),
    ];
    for credential in credentials {
        f.assert_plain_identity_refused(credential).await;
        f.send(Method::GET, IDENTITY, credential)
            .await
            .identity(expected.clone());
    }

    let flag = feature_flag_service::ASSISTANT_LIVE_TURN_GATE_FLAG_KEY;
    security_readiness_service::ready_test_replica(&f.db).await;
    f.flag(flag, true).await;
    for credential in credentials {
        f.assert_plain_identity_refused(credential).await;
        f.send(Method::GET, IDENTITY, credential)
            .await
            .identity(expected.clone());
    }
    f.send(Method::HEAD, IDENTITY, Credential::Bearer(&agent.full_key))
        .await
        .refused(StatusCode::FORBIDDEN);
    f.flag(flag, false).await;
    f.db.collection::<Document>(assistant_conversation::COLLECTION_NAME)
        .update_one(
            doc! {"_id": id},
            doc! {"$set": {"invocation_controlled": true}},
        )
        .await
        .unwrap();
    f.send(Method::GET, IDENTITY, Credential::Header(&agent.full_key))
        .await
        .identity(expected);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn me_identity_preserves_live_authority_refusal() {
    let f = Fixture::new().await;
    let agent = f.key("proxy", false).await;
    let nyxbot = assistant_team_service::ensure_nyxbot(&f.db, &f.owner.id)
        .await
        .unwrap();
    let id = bind_conversation(&f, &agent.id, &nyxbot).await;
    let conversations =
        f.db.collection::<Document>(assistant_conversation::COLLECTION_NAME);
    security_readiness_service::ready_test_replica(&f.db).await;
    f.flag(
        feature_flag_service::ASSISTANT_LIVE_TURN_GATE_FLAG_KEY,
        true,
    )
    .await;
    assert_eq!(f.get(&agent.full_key).await.status, StatusCode::OK);
    for update in [
        doc! {"$set": {"active_turn.stop_requested": true}},
        doc! {"$unset": {"active_turn": ""}, "$set": {"invocation_controlled": true}},
    ] {
        conversations
            .update_one(doc! {"_id": &id}, update)
            .await
            .unwrap();
        let reply = f.get(&agent.full_key).await;
        reply.refused(StatusCode::CONFLICT);
        assert_eq!(reply.json()["error"], "assistant_turn_required");
        f.assert_plain_identity_refused(Credential::Bearer(&agent.full_key))
            .await;
    }

    let org = test_user(&Uuid::new_v4().to_string(), user::UserType::Org);
    f.db.collection::<user::User>(user::COLLECTION_NAME)
        .insert_one(&org)
        .await
        .unwrap();
    let membership = test_membership(&org.id, &f.owner.id, org_membership::OrgRole::Admin, None);
    let memberships =
        f.db.collection::<org_membership::OrgMembership>(org_membership::COLLECTION_NAME);
    memberships.insert_one(&membership).await.unwrap();
    let mut specialist = nyxbot;
    specialist.id = Uuid::new_v4().to_string();
    specialist.user_id = org.id;
    specialist.kind = assistant_agent::AgentKind::Specialist;
    f.db.collection::<assistant_agent::AssistantAgent>(assistant_agent::COLLECTION_NAME)
        .insert_one(&specialist)
        .await
        .unwrap();
    let org_agent = f.key("proxy", false).await;
    bind_conversation(&f, &org_agent.id, &specialist).await;
    f.get(&org_agent.full_key).await.identity(minimal(
        &f.owner.id,
        &org_agent.id,
        &["proxy"],
        false,
        &[],
    ));
    memberships
        .delete_one(doc! {"_id": membership.id})
        .await
        .unwrap();
    f.get(&org_agent.full_key)
        .await
        .refused(StatusCode::FORBIDDEN);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn me_identity_rejects_revoked_session_beside_gated_key() {
    let f = Fixture::new().await;
    let agent = f.key("proxy", false).await;
    let nyxbot = assistant_team_service::ensure_nyxbot(&f.db, &f.owner.id)
        .await
        .unwrap();
    bind_conversation(&f, &agent.id, &nyxbot).await;
    security_readiness_service::ready_test_replica(&f.db).await;
    f.flag(
        feature_flag_service::ASSISTANT_LIVE_TURN_GATE_FLAG_KEY,
        true,
    )
    .await;
    let (cookie, _) = f.assured_credentials().await;
    let revoked =
        f.db.collection::<Document>(session::COLLECTION_NAME)
            .update_one(
                doc! {"user_id": &f.owner.id, "revoked": false},
                doc! {"$set": {"revoked": true}},
            )
            .await
            .unwrap();
    assert_eq!(revoked.modified_count, 1);

    f.send(Method::GET, IDENTITY, Credential::Header(&agent.full_key))
        .await
        .identity(minimal(&f.owner.id, &agent.id, &["proxy"], false, &[]));
    for path in [ME, IDENTITY] {
        f.send(Method::GET, path, Credential::Cookie(&cookie))
            .await
            .refused(StatusCode::UNAUTHORIZED);
        f.send(
            Method::GET,
            path,
            Credential::CookieAndHeader(&cookie, &agent.full_key),
        )
        .await
        .agent_key_refused();
    }

    security_readiness_service::stop_test_replica(&f.db).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn me_identity_purpose_bound_keys_keep_existing_refusals() {
    let f = Fixture::new().await;
    for purpose in [
        "permission_bound",
        "scheduled_invocation",
        "public_nyxbot",
        "shared_entry_transport",
    ] {
        let agent = f.key("proxy", false).await;
        f.parent_update(&agent.id, doc! {"purpose": purpose}).await;
        f.get(&agent.full_key).await.refused(StatusCode::FORBIDDEN);
        f.send(Method::GET, IDENTITY, Credential::Header(&agent.full_key))
            .await
            .refused(StatusCode::FORBIDDEN);
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn me_identity_delegated_account_read_preserves_profile() {
    let f = Fixture::new().await;
    let owner = Uuid::parse_str(&f.owner.id).unwrap();
    let delegated = |scope| {
        jwt::generate_delegated_access_token(
            &f.state.jwt_keys,
            &f.state.config,
            &owner,
            scope,
            "identity-client",
            60,
            None,
        )
        .unwrap()
    };

    let account_read = delegated("account:read");
    let legacy = f.account_profile().await;
    let proxy_only = delegated("proxy");
    for path in [ME, IDENTITY, OTHER_VIEW] {
        let reply = f
            .send(Method::GET, path, Credential::Bearer(&account_read))
            .await;
        assert_eq!(reply.status, StatusCode::OK);
        assert_eq!(reply.headers, legacy.headers);
        assert_eq!(reply.bytes, legacy.bytes);
        let no_account_read = f
            .send(Method::GET, path, Credential::Bearer(&proxy_only))
            .await;
        no_account_read.refused(StatusCode::FORBIDDEN);
        assert_eq!(
            no_account_read.json()["details"]["reason"],
            "insufficient_scope"
        );
    }

    for method in [Method::PUT, Method::DELETE] {
        let reply = f.send(method, ME, Credential::Bearer(&account_read)).await;
        reply.refused(StatusCode::FORBIDDEN);
        assert_eq!(
            reply.json()["details"]["reason"],
            "credential_type_unsupported"
        );
        assert_eq!(reply.json()["details"]["credential_type"], "delegated");
    }
    let head = f
        .send(Method::HEAD, ME, Credential::Bearer(&account_read))
        .await;
    head.refused(StatusCode::FORBIDDEN);
    assert!(head.bytes.is_empty());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn me_identity_rejects_mixed_account_and_api_key_credentials() {
    let f = Fixture::new().await;
    let (session, bearer) = f.assured_credentials().await;
    let delegated = jwt::generate_delegated_access_token(
        &f.state.jwt_keys,
        &f.state.config,
        &Uuid::parse_str(&f.owner.id).unwrap(),
        "account:read",
        "identity-client",
        60,
        None,
    )
    .unwrap();
    let agent = f.key("proxy", false).await;
    let invalid = format!("nyxid_ag_{}", Uuid::new_v4().simple());
    let mixed = [agent.full_key.as_str(), invalid.as_str()]
        .into_iter()
        .flat_map(|key| {
            [
                Credential::CookieAndHeader(&session, key),
                Credential::BearerAndHeader(&bearer, key),
                Credential::BearerAndHeader(&delegated, key),
                Credential::BearerAndHeader(&agent.full_key, key),
            ]
        })
        .chain([Credential::BearerAndCookie(&agent.full_key, &session)]);
    for credential in mixed {
        f.assert_plain_identity_refused(credential).await;
        let reply = f.send(Method::GET, IDENTITY, credential).await;
        reply.refused(StatusCode::FORBIDDEN);
        let denial = reply.json();
        assert_eq!(
            denial["message"],
            "Forbidden: API keys cannot access this endpoint"
        );
        assert_eq!(denial["details"]["reason"], "credential_type_unsupported");
        assert_eq!(denial["details"]["credential_type"], "api_key");
    }
    f.send(Method::GET, IDENTITY, Credential::Header(&agent.full_key))
        .await
        .identity(minimal(&f.owner.id, &agent.id, &["proxy"], false, &[]));
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn me_identity_other_credential_types_remain_denied() {
    let f = Fixture::new().await;
    let owner = Uuid::parse_str(&f.owner.id).unwrap();
    let keys = &f.state.jwt_keys;
    let config = &f.state.config;
    let agent = f.key("proxy", false).await;
    let relay = jwt::generate_relay_access_token(
        keys,
        config,
        &owner,
        "proxy",
        None,
        &jwt::RelayAgentScope {
            api_key_id: agent.id,
            api_key_name: "Identity fixture".into(),
            allowed_service_ids: vec![],
            allowed_node_ids: vec![],
            allow_all_services: false,
            allow_all_nodes: false,
        },
    )
    .unwrap();
    let (service, credential) = service_account_service::create_service_account(
        &f.db,
        "Identity fixture",
        None,
        "account:read",
        &[],
        None,
        &f.owner.id,
    )
    .await
    .unwrap();
    let service_token = service_account_service::authenticate_client_credentials(
        &f.db,
        config,
        keys,
        &service.client_id,
        &credential,
        Some("account:read"),
    )
    .await
    .unwrap();
    for (credential, kind) in [
        (relay, "relay"),
        (service_token.access_token, "service_account"),
    ] {
        let denial = f.get(&credential).await;
        denial.refused(StatusCode::FORBIDDEN);
        assert_eq!(
            denial.json()["details"]["reason"],
            "credential_type_unsupported"
        );
        assert_eq!(denial.json()["details"]["credential_type"], kind);
    }

    let (oauth, _) = oauth_client_service::create_client(
        &f.db,
        "Identity fixture",
        &["https://example.test/callback".into()],
        "public",
        &f.owner.id,
        "",
        "account:read",
        oauth_client::ScopeProvenance::Explicit,
        false,
        None,
        None,
        &[],
    )
    .await
    .unwrap();
    let consent = consent_service::grant_consent(&f.db, &f.owner.id, &oauth.id, "account:read")
        .await
        .unwrap();
    let reference = consent_service::protected_reference(&consent).unwrap();
    let app = jwt::generate_oauth_access_token_with_consent(
        keys,
        config,
        &owner,
        "account:read",
        None,
        None,
        None,
        None,
        None,
        &oauth.id,
        Some(&reference),
    )
    .unwrap();
    let denied_flag = feature_flag_service::APP_TOKEN_MANAGEMENT_FLAG_KEY;
    f.flag(denied_flag, false).await;
    let admitted = f.get(&app).await;
    assert_eq!(admitted.status, StatusCode::OK, "{:?}", admitted.bytes);
    assert_eq!(admitted.json()["email"], f.owner.email);
    f.flag(denied_flag, true).await;
    let denied = f.get(&app).await;
    denied.refused(StatusCode::FORBIDDEN);
    assert_eq!(denied.json()["details"]["credential_type"], "oauth_client");
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn me_identity_does_not_open_profile_mutations_or_subroutes() {
    let f = Fixture::new().await;
    let agent = f.key("proxy", false).await;
    f.parent_update(&agent.id, doc! {"scopes": "proxy write admin"})
        .await;
    for (method, path) in [
        (Method::PUT, ME),
        (Method::DELETE, ME),
        (Method::GET, "/api/v1/users/me/authorization"),
        (Method::POST, "/api/v1/users/me/export"),
        (Method::PUT, "/api/v1/users/me/security"),
        (Method::GET, "/api/v1/users/me/preferences/analytics"),
        (Method::PUT, "/api/v1/users/me/preferences/services"),
    ] {
        let reply = f
            .send(method, path, Credential::Bearer(&agent.full_key))
            .await;
        reply.refused(StatusCode::FORBIDDEN);
        assert_eq!(reply.json()["details"]["credential_type"], "api_key");
    }
    let post = f
        .send(Method::POST, ME, Credential::Bearer(&agent.full_key))
        .await;
    assert!(matches!(
        post.status,
        StatusCode::METHOD_NOT_ALLOWED | StatusCode::FORBIDDEN
    ));
    f.db.drop().await.unwrap();
}
