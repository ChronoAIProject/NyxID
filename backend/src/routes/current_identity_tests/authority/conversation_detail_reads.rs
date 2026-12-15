use super::{
    Credential, DateTime, Document, Duration, Fixture, Method, StatusCode, Utc, Uuid,
    bind_conversation, doc, feature_flag_service, jwt, security_readiness_service,
    service_account_service, test_user, token_service, user,
};
use crate::{
    models::{assistant_conversation, downstream_service, session, user_endpoint, user_service},
    services::{assistant_team_service, service_account_key_read_service},
    test_utils::{test_auto_connected_catalog_service, test_user_endpoint, test_user_service},
};

async fn connection(f: &Fixture, owner: &str, slug: &str, template: Option<&str>) -> String {
    let id = Uuid::new_v4().to_string();
    let endpoint = test_user_endpoint(
        &Uuid::new_v4().to_string(),
        owner,
        slug,
        "https://example.test/",
        None,
        template,
    );
    let service = test_user_service(&id, owner, slug, &endpoint.id, template, None);
    f.db.collection::<user_endpoint::UserEndpoint>(user_endpoint::COLLECTION_NAME)
        .insert_one(endpoint)
        .await
        .unwrap();
    f.db.collection::<user_service::UserService>(user_service::COLLECTION_NAME)
        .insert_one(service)
        .await
        .unwrap();
    id
}

async fn template(f: &Fixture, creator: &str, slug: &str, visibility: &str) -> String {
    let mut template = test_auto_connected_catalog_service();
    template.created_by = creator.to_owned();
    template.slug = slug.to_owned();
    template.visibility = visibility.to_owned();
    let id = template.id.clone();
    f.db.collection::<downstream_service::DownstreamService>(downstream_service::COLLECTION_NAME)
        .insert_one(template)
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn invocation_controlled_conversation_can_read_exact_details() {
    exercise_detail_reads(true).await;
}

#[tokio::test]
async fn owner_flag_conversation_can_read_exact_details() {
    exercise_detail_reads(false).await;
}

async fn exercise_detail_reads(invocation_controlled: bool) {
    let f = Fixture::new().await;
    let other = test_user(&Uuid::new_v4().to_string(), user::UserType::Person);
    f.db.collection::<user::User>(user::COLLECTION_NAME)
        .insert_one(&other)
        .await
        .unwrap();
    let visible = template(&f, &other.id, "visible-private", "private").await;
    let invisible = template(&f, &other.id, "invisible-private", "private").await;
    template(&f, &other.id, "public-template", "public").await;
    let granted = connection(&f, &f.owner.id, "granted", Some(&visible)).await;
    let ungranted = connection(&f, &f.owner.id, "ungranted", Some(&invisible)).await;
    let hidden = connection(&f, &other.id, "other-owner", None).await;
    let missing = Uuid::new_v4().to_string();

    let agent = f.key("proxy", false).await;
    f.parent_update(&agent.id, doc! {"allowed_service_ids": [&granted]})
        .await;
    let nyxbot = assistant_team_service::ensure_nyxbot(&f.db, &f.owner.id)
        .await
        .unwrap();
    let conversation_id = bind_conversation(&f, &agent.id, &nyxbot).await;
    let conversations =
        f.db.collection::<Document>(assistant_conversation::COLLECTION_NAME);
    if invocation_controlled {
        conversations
            .update_one(
                doc! {"_id": &conversation_id},
                doc! {"$set": {"invocation_controlled": true}},
            )
            .await
            .unwrap();
    } else {
        enable_owner_gate(&f).await;
    }

    let key_path = format!("/api/v1/keys/{granted}");
    let catalog_path = "/api/v1/catalog/visible-private";
    let public_path = "/api/v1/catalog/public-template";
    let read_key = || Credential::Header(&agent.full_key);
    let reply = f.send(Method::GET, &key_path, read_key()).await;
    assert_eq!(reply.status, StatusCode::OK);
    assert_eq!(reply.json()["id"], granted);
    let reply = f
        .send(
            Method::GET,
            &format!("/api/v1/keys/{ungranted}"),
            read_key(),
        )
        .await;
    reply.refused(StatusCode::FORBIDDEN);
    assert_eq!(reply.json()["error_code"], 9000);
    for id in [&missing, &hidden] {
        f.send(Method::GET, &format!("/api/v1/keys/{id}"), read_key())
            .await
            .refused(StatusCode::NOT_FOUND);
    }
    for (path, slug) in [
        (catalog_path, "visible-private"),
        (public_path, "public-template"),
    ] {
        let reply = f.send(Method::GET, path, read_key()).await;
        assert_eq!(reply.status, StatusCode::OK, "{path}");
        assert_eq!(reply.json()["slug"], slug);
    }
    f.send(Method::GET, "/api/v1/catalog/invisible-private", read_key())
        .await
        .refused(StatusCode::NOT_FOUND);

    for path in [
        format!("{key_path}/authorization"),
        format!("{catalog_path}/endpoints"),
        "/api/v1/catalog".to_owned(),
    ] {
        f.send(Method::GET, &path, read_key())
            .await
            .refused(StatusCode::FORBIDDEN);
    }
    for path in [&key_path[..], catalog_path] {
        f.send(Method::HEAD, path, read_key())
            .await
            .refused(StatusCode::FORBIDDEN);
        for method in [
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
            Method::OPTIONS,
            Method::TRACE,
            Method::CONNECT,
        ] {
            let reply = f.send(method.clone(), path, read_key()).await;
            assert!(
                matches!(
                    reply.status,
                    StatusCode::FORBIDDEN | StatusCode::METHOD_NOT_ALLOWED
                ),
                "{method} {path} returned {}",
                reply.status,
            );
        }
        for suffix in ["/", "/extra/deeper"] {
            let path = format!("{path}{suffix}");
            assert_eq!(
                f.send(Method::GET, &path, read_key()).await.status,
                StatusCode::NOT_FOUND,
                "{path}",
            );
        }
    }

    for encoded in [
        format!("{key_path}%2Fauthorization"),
        format!("{catalog_path}%2fendpoints"),
    ] {
        let reply = f.send(Method::GET, &encoded, read_key()).await;
        reply.refused(StatusCode::NOT_FOUND);
        assert_eq!(reply.json()["error"], "not_found", "{encoded}");
    }

    let live_lease = DateTime::from_chrono(Utc::now() + Duration::minutes(5));
    for (turn, update) in [
        (
            "expired",
            doc! {"$set": {"active_turn.lease_expires_at": DateTime::from_millis(0)}},
        ),
        (
            "stopped",
            doc! {"$set": {"active_turn.stop_requested": true, "active_turn.lease_expires_at": live_lease}},
        ),
        ("missing", doc! {"$unset": {"active_turn": ""}}),
    ] {
        conversations
            .update_one(doc! {"_id": &conversation_id}, update)
            .await
            .unwrap();
        for path in ["/api/v1/keys", &key_path, catalog_path] {
            let reply = f.send(Method::GET, path, read_key()).await;
            assert_eq!(reply.status, StatusCode::CONFLICT, "{turn} turn, {path}");
            assert_eq!(reply.json()["error"], "assistant_turn_required");
            assert_eq!(reply.json()["error_code"], 12102);
        }
    }

    security_readiness_service::stop_test_replica(&f.db).await;
    f.db.drop().await.unwrap();
}

async fn enable_owner_gate(f: &Fixture) {
    security_readiness_service::ready_test_replica(&f.db).await;
    feature_flag_service::set_platform_override(
        &f.db,
        feature_flag_service::ASSISTANT_LIVE_TURN_GATE_FLAG_KEY,
        &feature_flag_service::FlagTarget::User(f.owner.id.clone()),
        true,
        &f.owner.id,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn detail_reads_fall_back_to_gated_key_after_session_revocation() {
    let f = Fixture::new().await;
    enable_owner_gate(&f).await;
    let granted = connection(&f, &f.owner.id, "owned", None).await;
    template(&f, &f.owner.id, "public-template", "public").await;
    let key_path = format!("/api/v1/keys/{granted}");
    let paths = [key_path.as_str(), "/api/v1/catalog/public-template"];

    let agent = f.key("proxy", false).await;
    f.parent_update(&agent.id, doc! {"allowed_service_ids": [&granted]})
        .await;
    let nyxbot = assistant_team_service::ensure_nyxbot(&f.db, &f.owner.id)
        .await
        .unwrap();
    let conversation_id = bind_conversation(&f, &agent.id, &nyxbot).await;
    let (cookie, _) = f.assured_credentials().await;
    let mixed = || Credential::CookieAndHeader(&cookie, &agent.full_key);

    let revoked =
        f.db.collection::<Document>(session::COLLECTION_NAME)
            .update_one(
                doc! {"user_id": &f.owner.id, "revoked": false},
                doc! {"$set": {"revoked": true}},
            )
            .await
            .unwrap();
    assert_eq!(revoked.modified_count, 1);

    for path in paths {
        f.send(Method::GET, path, Credential::Cookie(&cookie))
            .await
            .refused(StatusCode::UNAUTHORIZED);
        assert_eq!(
            f.send(Method::GET, path, mixed()).await.status,
            StatusCode::OK
        );
    }
    f.db.collection::<Document>(assistant_conversation::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &conversation_id},
            doc! {"$set": {"active_turn.stop_requested": true}},
        )
        .await
        .unwrap();
    for path in paths {
        let reply = f.send(Method::GET, path, mixed()).await;
        reply.refused(StatusCode::CONFLICT);
        assert_eq!(reply.json()["error"], "assistant_turn_required");
        assert_eq!(reply.json()["error_code"], 12102);
    }

    security_readiness_service::stop_test_replica(&f.db).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn detail_reads_preserve_other_credential_authority() {
    let f = Fixture::new().await;
    enable_owner_gate(&f).await;
    let granted = connection(&f, &f.owner.id, "owned", None).await;
    template(&f, &f.owner.id, "public-template", "public").await;
    let key_path = format!("/api/v1/keys/{granted}");
    let catalog_path = "/api/v1/catalog/public-template";

    let ordinary = f.key("proxy", false).await;
    f.parent_update(&ordinary.id, doc! {"allowed_service_ids": [&granted]})
        .await;
    let session = token_service::create_session_with_transaction_and_assurance(
        &f.db,
        &f.owner.id,
        None,
        None,
        None,
        true,
    )
    .await
    .unwrap();
    let delegated = jwt::generate_delegated_access_token(
        &f.state.jwt_keys,
        &f.state.config,
        &Uuid::parse_str(&f.owner.id).unwrap(),
        "account:read",
        "detail-read-fixture",
        60,
        None,
    )
    .unwrap();
    for path in [&key_path[..], catalog_path] {
        for credential in [
            Credential::Header(&ordinary.full_key),
            Credential::Cookie(&session.session_token),
            Credential::Bearer(&delegated),
        ] {
            assert_eq!(
                f.send(Method::GET, path, credential).await.status,
                StatusCode::OK,
                "{path}"
            );
        }
    }

    let scope = service_account_key_read_service::READ_SCOPE;
    let (account, secret) = service_account_service::create_service_account(
        &f.db,
        "Detail read fixture",
        None,
        scope,
        &[],
        None,
        &f.owner.id,
    )
    .await
    .unwrap();
    let bearer = service_account_service::authenticate_client_credentials(
        &f.db,
        &f.state.config,
        &f.state.jwt_keys,
        &account.client_id,
        &secret,
        Some(scope),
    )
    .await
    .unwrap()
    .access_token;
    f.send(Method::GET, &key_path, Credential::Bearer(&bearer))
        .await
        .refused(StatusCode::FORBIDDEN);
    service_account_key_read_service::issue(
        &f.db,
        &account.id,
        &f.owner.id,
        &[granted],
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        f.send(Method::GET, &key_path, Credential::Bearer(&bearer))
            .await
            .status,
        StatusCode::OK,
    );
    f.send(Method::GET, catalog_path, Credential::Bearer(&bearer))
        .await
        .refused(StatusCode::FORBIDDEN);

    security_readiness_service::stop_test_replica(&f.db).await;
    f.db.drop().await.unwrap();
}
