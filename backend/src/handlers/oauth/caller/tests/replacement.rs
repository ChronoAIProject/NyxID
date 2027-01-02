//! Exercise real credentials on both sides of the browser's Allow only these.
use super::*;
use crate::services::oauth_token_authority_service;

impl Case {
    async fn unrestricted(&self) -> consent::Consent {
        consent_service::grant_consent_with_services(
            &self.f.db,
            &self.f.user,
            &self.f.client.id,
            caller::SCOPE,
            None,
        )
        .await
        .unwrap()
    }

    async fn replace_all(&self) -> String {
        let f = &self.f;
        let next = Uuid::new_v4().to_string();
        f.db.collection::<UserService>(USER_SERVICES)
            .insert_one(crate::test_utils::test_user_service(
                &next,
                &f.user,
                "replacement",
                "other",
                None,
                None,
            ))
            .await
            .unwrap();
        let login = token_service::create_session(&f.db, &f.user, None, None)
            .await
            .unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(
            header::COOKIE,
            format!("nyx_session={}", login.session_token)
                .parse()
                .unwrap(),
        );
        let origin = url::Url::parse(&self.state.config.frontend_url)
            .unwrap()
            .origin()
            .ascii_serialization();
        headers.insert(header::ORIGIN, origin.parse().unwrap());
        let review = read(
            self.send(
                "POST",
                "/api/v1/users/me/app-consent/prepare",
                headers.clone(),
                json!({"client_id":f.client.id,"service_ids":["demo","replacement"]}),
            )
            .await,
            200,
        )
        .await;
        assert_eq!(review["replaces_all"], true);
        let res = self
            .send(
                "POST",
                "/api/v1/users/me/app-consent/allow",
                headers,
                json!({"review":review["review"],"service_ids":[next]}),
            )
            .await;
        assert_eq!(res.status(), StatusCode::NO_CONTENT);
        next
    }

    async fn refresh_record(&self, grant: &consent::Consent, bound: bool) -> (String, String) {
        let user = self.f.user.parse().unwrap();
        let (token, jti) =
            jwt::generate_refresh_token(&self.state.jwt_keys, &self.state.config, &user).unwrap();
        let now = Utc::now();
        self.f
            .db
            .collection::<refresh_token::RefreshToken>(refresh_token::COLLECTION_NAME)
            .insert_one(refresh_token::RefreshToken {
                id: Uuid::new_v4().to_string(),
                jti: jti.clone(),
                user_id: self.f.user.clone(),
                client_id: self.f.client.id.clone(),
                protected_consent: bound
                    .then(|| consent_service::protected_reference(grant).unwrap()),
                session_id: None,
                scope: Some("openid".into()),
                resource_uris: vec![],
                allow_all_services: true,
                allowed_service_ids: vec![],
                revoked: false,
                revoked_at: None,
                replaced_by: None,
                created_at: now,
                expires_at: now + chrono::Duration::days(1),
            })
            .await
            .unwrap();
        (token, jti)
    }

    async fn refresh(&self, token: &str) -> AppResult<token_service::IssuedTokens> {
        token_service::refresh_tokens_for_client(
            &self.f.db,
            &self.state.config,
            &self.state.jwt_keys,
            token,
            None,
            None,
            token_service::RefreshClient::Identified(&self.f.client.id, Some(&self.f.secret)),
        )
        .await
    }
}

#[tokio::test]
async fn replacement_ends_the_existing_access_token() {
    let t = Box::pin(Case::new()).await;
    let grant = t.unrestricted().await;
    let reference = consent_service::protected_reference(&grant).unwrap();
    let token = jwt::generate_oauth_access_token_with_consent(
        &t.state.jwt_keys,
        &t.state.config,
        &t.f.user.parse().unwrap(),
        caller::SCOPE,
        None,
        None,
        None,
        None,
        None,
        &t.f.client.id,
        Some(&reference),
    )
    .unwrap();
    let claims = jwt::verify_token(&t.state.jwt_keys, &t.state.config, &token).unwrap();
    oauth_token_authority_service::validate_claims(&t.f.db, &claims)
        .await
        .unwrap();
    t.replace_all().await;
    assert!(matches!(
        oauth_token_authority_service::validate_claims(&t.f.db, &claims).await,
        Err(AppError::Unauthorized(_))
    ));
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn replacement_ends_refresh_bound_to_the_previous_revision() {
    let t = Box::pin(Case::new()).await;
    let grant = t.unrestricted().await;
    let (token, _) = t.refresh_record(&grant, true).await;
    t.replace_all().await;
    assert!(matches!(
        t.refresh(&token).await,
        Err(AppError::Conflict(_))
    ));
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn replacement_blocks_a_legacy_refresh_that_was_old_enough_to_upgrade_before_the_press() {
    let t = Box::pin(Case::new()).await;
    let grant = t.unrestricted().await;
    // Legacy upgrade requires an issuance time more than 60s after the grant.
    let earlier = bson::DateTime::from_chrono(Utc::now() - chrono::Duration::minutes(5));
    t.f.db
        .collection::<Document>(consent::COLLECTION_NAME)
        .update_one(doc! {"_id":&grant.id}, doc! {"$set":{"granted_at":earlier}})
        .await
        .unwrap();
    let (control, _) = t.refresh_record(&grant, false).await;
    let (token, _) = t.refresh_record(&grant, false).await;
    t.refresh(&control).await.unwrap();
    t.replace_all().await;
    assert!(matches!(
        t.refresh(&token).await,
        Err(AppError::Conflict(_))
    ));
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn replacement_ends_a_broker_handle_bound_to_the_previous_revision() {
    let t = Box::pin(Case::new()).await;
    let grant = t.unrestricted().await;
    let (token, jti) = t.refresh_record(&grant, true).await;
    let (handle, _) = oauth_broker_service::create_binding(
        &t.f.db,
        &t.state.encryption_keys,
        &t.f.client.id,
        &t.f.user,
        &token,
        &jti,
        &["openid".into()],
        None,
        None,
        false,
    )
    .await
    .unwrap();
    t.replace_all().await;
    let result = oauth_broker_service::exchange_via_binding(
        &t.f.db,
        t.state.encryption_keys.clone(),
        &t.state.http_client,
        &t.state.jwt_keys,
        &t.state.config,
        false,
        &t.f.client.id,
        &handle,
        Some("openid"),
        None,
        None,
    )
    .await;
    assert!(matches!(result, Err(AppError::Conflict(_))));
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn replacement_ends_an_earlier_caller_handle_and_a_new_exchange_gets_only_the_new_list() {
    let t = Box::pin(Case::new()).await;
    // Caller handles can predate a later broadening to all services.
    let first = t.create().await;
    t.check(&first, std::slice::from_ref(&t.f.service));
    t.unrestricted().await;
    let next = t.replace_all().await;
    let raw = first["binding_id"].as_str().unwrap();
    assert_eq!(
        read(t.rotate(raw, Some(&t.key)).await, 400).await["error"],
        "invalid_grant"
    );
    let fresh = t.create().await;
    assert_eq!(fresh["services"], json!([next]));
    t.check_named(&fresh, &[next], "replacement");
    t.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn replacement_keeps_the_apps_existing_key_and_its_original_service() {
    let t = Box::pin(Case::new()).await;
    let first = t.create().await;
    let token = first["access_token"].as_str().unwrap();
    let plan = read(
        t.bearer(
            token,
            "/api/v1/api-keys/scope-plan",
            json!({"selected_service_ids":[t.f.service]}),
        )
        .await,
        200,
    )
    .await;
    let made = read(
        t.bearer(
            token,
            "/api/v1/api-keys",
            json!({
                "name":"Running Sandbox","scopes":"proxy read","allowed_service_ids":[t.f.service],
                "allow_all_services":false,"allow_all_nodes":false,"allowed_node_ids":[],
                "scope_plan_digest":plan["normalized_grant_digest"]
            }),
        )
        .await,
        200,
    )
    .await;
    let secret = made["full_key"].as_str().unwrap();
    let (_, before, _) = key_service::validate_api_key(&t.f.db, secret)
        .await
        .unwrap();
    assert_eq!(before.client_ownership.unwrap().client_id, t.f.client.id);
    t.unrestricted().await;
    let next = t.replace_all().await;
    let (_, after, _) = key_service::validate_api_key(&t.f.db, secret)
        .await
        .unwrap();
    assert_eq!(after.id, before.id);
    assert!(!after.allow_all_services);
    assert_eq!(
        after.allowed_service_ids,
        std::slice::from_ref(&t.f.service)
    );
    assert!(!after.allowed_service_ids.contains(&next));
    key_service::delete_api_key(&t.f.db, &t.f.user, &after.id)
        .await
        .unwrap();
    assert!(
        key_service::validate_api_key(&t.f.db, secret)
            .await
            .is_err()
    );
    t.f.db.drop().await.unwrap();
}
