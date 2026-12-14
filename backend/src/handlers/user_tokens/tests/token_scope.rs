use super::*;
use serde_json::{Value, json};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{body_string_contains, method, path},
};

#[tokio::test]
async fn token_scope_running_http_preserves_selection_and_refuses_expanded_grants() {
    for scenario in ["selected", "expanded", "legacy_state", "disabled"] {
        let db = connect_test_database("token_scope_http").await.unwrap();
        let state = test_app_state(db.clone());
        let actor = Uuid::new_v4().to_string();
        db.collection::<crate::models::user::User>("users")
            .insert_one(test_user(&actor, crate::models::user::UserType::Person))
            .await
            .unwrap();
        let token = crate::crypto::jwt::generate_access_token(
            &state.jwt_keys,
            &state.config,
            &Uuid::parse_str(&actor).unwrap(),
            "proxy",
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let upstream = MockServer::start().await;
        let id = Uuid::new_v4().to_string();
        let mut provider = test_provider_config(&id);
        provider.slug = "scope-fixture".into();
        provider.token_url = Some(format!("{}/token", upstream.uri()));
        provider.authorization_url = Some(format!("{}/authorize", upstream.uri()));
        provider.default_scopes = Some(vec!["default:read".into()]);
        provider.token_scope_required = scenario != "disabled";
        provider.token_endpoint_auth_method = "client_secret_basic".into();
        set_provider_client(
            &state.encryption_keys,
            &mut provider,
            "client",
            Some("secret"),
        )
        .await;
        db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .insert_one(&provider)
            .await
            .unwrap();
        let (_, private) = crate::routes::build_router_with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = private.with_state(state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let start = client
            .get(format!(
                "http://{address}/api/v1/providers/{id}/connect/oauth"
            ))
            .bearer_auth(&token)
            .query(&[("scope_override", "GET/user")])
            .send()
            .await
            .unwrap();
        assert_eq!(start.status(), 200);
        let cookie = start.headers()[reqwest::header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let body: Value = start.json().await.unwrap();
        let authorization = url::Url::parse(body["authorization_url"].as_str().unwrap()).unwrap();
        let params: std::collections::HashMap<_, _> =
            authorization.query_pairs().into_owned().collect();
        assert_eq!(params["scope"], "GET/user");
        let state_id = &params["state"];
        let saved = db
            .collection::<OAuthState>(OAUTH_STATES)
            .find_one(doc! {"_id":state_id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            saved.selected_token_scope.as_deref(),
            (scenario != "disabled").then_some("GET/user")
        );
        db.collection::<mongodb::bson::Document>(PROVIDER_CONFIGS)
            .update_one(doc! {"_id":&id}, doc! {"$set":{"default_scopes":["*"]}})
            .await
            .unwrap();
        if scenario == "legacy_state" {
            db.collection::<mongodb::bson::Document>(OAUTH_STATES)
                .update_one(
                    doc! {"_id":state_id},
                    doc! {"$unset":{"selected_token_scope":""}},
                )
                .await
                .unwrap();
        }
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "access_token":"fixture-access", "refresh_token":"fixture-refresh",
                "scope":if scenario == "expanded" {"*"} else {"GET/user"}, "expires_in":3600
            })))
            .expect(if scenario == "legacy_state" { 0 } else { 1 })
            .mount(&upstream)
            .await;
        let callback = client
            .get(format!("http://{address}/api/v1/providers/callback"))
            .bearer_auth(&token)
            .header(reqwest::header::COOKIE, cookie)
            .query(&[("state", state_id.as_str()), ("code", "fixture-code")])
            .send()
            .await
            .unwrap();
        assert!(callback.status().is_success() || callback.status().is_redirection());
        let captured = upstream.received_requests().await.unwrap();
        if let Some(request) = captured.first() {
            let form: std::collections::HashMap<_, _> = url::form_urlencoded::parse(&request.body)
                .into_owned()
                .collect();
            assert_eq!(form["grant_type"], "authorization_code");
            assert_eq!(
                form.get("scope").map(String::as_str),
                (scenario != "disabled").then_some("GET/user")
            );
            assert!(!form.contains_key("client_secret"));
            assert!(request.headers.contains_key("authorization"));
        }
        let stored = db
            .collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
            .find_one(doc! {"user_id":&actor,"provider_config_id":&id,"status":"active"})
            .await
            .unwrap();
        if matches!(scenario, "expanded" | "legacy_state") {
            assert!(stored.is_none());
        } else {
            let stored = stored.unwrap();
            assert_eq!(stored.token_scopes.as_deref(), Some("GET/user"));
            upstream.reset().await;
            Mock::given(method("POST"))
                .and(path("/token"))
                .and(body_string_contains("grant_type=refresh_token"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(
                        json!({"access_token":"refreshed-access","scope":"GET/user"}),
                    ),
                )
                .expect(1)
                .mount(&upstream)
                .await;
            // Manual refresh reuses a still-valid token; expire it to exercise provider refresh.
            db.collection::<mongodb::bson::Document>(USER_PROVIDER_TOKENS)
                .update_one(
                    doc! {"_id": &stored.id},
                    doc! {"$set":{"expires_at":mongodb::bson::DateTime::from_chrono(chrono::Utc::now()-chrono::Duration::minutes(2))}},
                )
                .await
                .unwrap();
            let refreshed = client
                .post(format!("http://{address}/api/v1/providers/{id}/refresh"))
                .bearer_auth(&token)
                .send()
                .await
                .unwrap();
            assert_eq!(refreshed.status(), 200);
            let requests = upstream.received_requests().await.unwrap();
            assert_eq!(
                requests.len(),
                1,
                "Expired credential must reach provider refresh"
            );
            let form: std::collections::HashMap<_, _> =
                url::form_urlencoded::parse(&requests[0].body)
                    .into_owned()
                    .collect();
            assert_eq!(
                form.get("scope").map(String::as_str),
                (scenario != "disabled").then_some("GET/user")
            );
        }
        server.abort();
        db.drop().await.unwrap();
    }
}
