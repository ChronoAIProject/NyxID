use crate::{
    models::{
        downstream_service::{DownstreamService, InferenceWireProtocol, ServiceInference},
        user::{User, UserType},
        user_endpoint::UserEndpoint,
        user_service::UserService,
    },
    services::key_service,
    test_utils::{
        connect_test_database, test_app_state, test_user, test_user_endpoint, test_user_service,
    },
};
use mongodb::bson::{Document, doc};
use serde_json::{Value, json};
use uuid::Uuid;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

#[tokio::test]
async fn model_catalog_authorization_running_http_uses_live_grants_without_upstream_requests() {
    crate::services::audit_service::init_audit_chain_hmac_key(zeroize::Zeroizing::new([77; 32]));
    let db = connect_test_database("model_catalog_auth_http")
        .await
        .unwrap();
    let actor = Uuid::new_v4().to_string();
    db.collection::<User>("users")
        .insert_one(test_user(&actor, UserType::Person))
        .await
        .unwrap();
    let upstream = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(ResponseTemplate::new(503))
        .expect(0)
        .mount(&upstream)
        .await;
    let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
    catalog.id = Uuid::new_v4().to_string();
    catalog.slug = "model-auth-fixture".into();
    catalog.base_url = upstream.uri();
    catalog.approved_private_base_url = Some(upstream.uri());
    catalog.inference = Some(ServiceInference {
        wire_protocol: InferenceWireProtocol::OpenaiCompletions,
        model_list: true,
        realtime: false,
        voice: None,
    });
    db.collection::<DownstreamService>("downstream_services")
        .insert_one(&catalog)
        .await
        .unwrap();
    let endpoint = Uuid::new_v4().to_string();
    let connection = Uuid::new_v4().to_string();
    db.collection::<UserEndpoint>("user_endpoints")
        .insert_one(test_user_endpoint(
            &endpoint,
            &actor,
            "Models",
            &upstream.uri(),
            None,
            Some(&catalog.id),
        ))
        .await
        .unwrap();
    db.collection::<UserService>("user_services")
        .insert_one(test_user_service(
            &connection,
            &actor,
            "models",
            &endpoint,
            Some(&catalog.id),
            None,
        ))
        .await
        .unwrap();
    let key = key_service::create_api_key(
        &db,
        &actor,
        "CMA fixture",
        "proxy",
        None,
        None,
        Some(std::slice::from_ref(&connection)),
        Some(&[]),
        Some(false),
        Some(false),
        Some(false),
        None,
        None,
        Some("codex"),
        None,
    )
    .await
    .unwrap();
    let denied = key_service::create_api_key(
        &db,
        &actor,
        "No service grant",
        "proxy",
        None,
        None,
        Some(&[]),
        Some(&[]),
        Some(false),
        Some(false),
        Some(false),
        None,
        None,
        Some("codex"),
        None,
    )
    .await
    .unwrap();
    let state = test_app_state(db.clone());
    let (_, app) = crate::routes::build_router_with_state(state.clone());
    let app = app.with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();
    let url = format!("http://{address}/api/v1/llm/catalog-authorization");
    let query = json!({"version":1,"connection_id":connection});
    let before = db
        .collection::<Document>("user_services")
        .find_one(doc! {"_id":&connection})
        .await
        .unwrap();
    let credential_before = db
        .collection::<Document>("api_keys")
        .find_one(doc! {"_id":&key.id})
        .await
        .unwrap();
    for _ in 0..2 {
        let response = client
            .post(&url)
            .bearer_auth(&key.full_key)
            .json(&query)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["cache-control"], "private, no-store");
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["status"], "allow");
        assert_eq!(body["reason"], "authorized");
        assert_eq!(body["credential_id"], key.id);
        assert_eq!(body["subject"], actor);
        assert_eq!(body["service_id"], catalog.id);
        assert_eq!(body["connection_id"], connection);
        assert_eq!(body["operation"], "models:read");
        assert!(!body.to_string().contains(&key.full_key));
    }
    assert_eq!(
        db.collection::<Document>("api_keys")
            .find_one(doc! {"_id":&key.id})
            .await
            .unwrap(),
        credential_before
    );
    // A fresh observation sees live grant removal and expiry on the same key.
    db.collection::<Document>("api_keys")
        .update_one(
            doc! {"_id":&key.id},
            doc! {"$set":{"allowed_service_ids":[]}},
        )
        .await
        .unwrap();
    let revoked_grant = client
        .post(&url)
        .bearer_auth(&key.full_key)
        .json(&query)
        .send()
        .await
        .unwrap();
    assert_eq!(
        revoked_grant.json::<Value>().await.unwrap()["status"],
        "deny"
    );
    db.collection::<Document>("api_keys").update_one(doc! {"_id":&key.id},
        doc! {"$set":{"allowed_service_ids":[&connection],"expires_at":mongodb::bson::DateTime::from_chrono(chrono::Utc::now()-chrono::Duration::minutes(2))}}).await.unwrap();
    let expired = client
        .post(&url)
        .bearer_auth(&key.full_key)
        .json(&query)
        .send()
        .await
        .unwrap();
    assert!(expired.status().is_client_error());
    assert_eq!(expired.headers()["cache-control"], "private, no-store");
    db.collection::<Document>("api_keys")
        .update_one(doc! {"_id":&key.id}, doc! {"$unset":{"expires_at":""}})
        .await
        .unwrap();

    // Signed credentials still have to match this authority's issuer/audience and lifetime.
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
    let claims = crate::crypto::jwt::verify_token(&state.jwt_keys, &state.config, &token).unwrap();
    for field in ["iss", "aud", "exp"] {
        let mut claims = serde_json::to_value(&claims).unwrap();
        claims[field] = if field == "exp" {
            json!(chrono::Utc::now().timestamp() - 120)
        } else {
            json!("https://other-authority.example")
        };
        let mut header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
        header.kid = Some(state.jwt_keys.kid.clone());
        let invalid = jsonwebtoken::encode(&header, &claims, &state.jwt_keys.encoding).unwrap();
        let rejected = client
            .post(&url)
            .bearer_auth(invalid)
            .json(&query)
            .send()
            .await
            .unwrap();
        assert!(
            rejected.status().is_client_error(),
            "wrong {field} accepted"
        );
        assert_eq!(rejected.headers()["cache-control"], "private, no-store");
    }
    let stranger = Uuid::new_v4();
    db.collection::<User>("users")
        .insert_one(test_user(&stranger.to_string(), UserType::Person))
        .await
        .unwrap();
    let stranger_token = crate::crypto::jwt::generate_access_token(
        &state.jwt_keys,
        &state.config,
        &stranger,
        "proxy",
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let foreign = client
        .post(&url)
        .bearer_auth(stranger_token)
        .json(&query)
        .send()
        .await
        .unwrap();
    let foreign: Value = foreign.json().await.unwrap();
    assert_eq!(foreign["status"], "deny");
    assert!(foreign["service_id"].is_null());

    let response = client
        .post(&url)
        .bearer_auth(&denied.full_key)
        .json(&query)
        .send()
        .await
        .unwrap();
    assert_eq!(response.json::<Value>().await.unwrap()["status"], "deny");
    db.collection::<Document>("downstream_services")
        .update_one(doc! {"_id":&catalog.id}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    let response = client
        .post(&url)
        .bearer_auth(&key.full_key)
        .json(&query)
        .send()
        .await
        .unwrap();
    assert_eq!(response.json::<Value>().await.unwrap()["status"], "deny");
    db.collection::<Document>("downstream_services")
        .update_one(
            doc! {"_id":&catalog.id},
            doc! {"$set":{"is_active":true,"inference":"invalid-stored-contract"}},
        )
        .await
        .unwrap();
    let response = client
        .post(&url)
        .bearer_auth(&key.full_key)
        .json(&query)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 503);
    assert_eq!(response.json::<Value>().await.unwrap()["status"], "unknown");
    db.collection::<Document>("api_keys")
        .update_one(doc! {"_id":&key.id}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    let response = client
        .post(&url)
        .bearer_auth(&key.full_key)
        .json(&query)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_client_error());
    assert_eq!(upstream.received_requests().await.unwrap().len(), 0);
    assert_eq!(
        db.collection::<Document>("user_services")
            .find_one(doc! {"_id":&connection})
            .await
            .unwrap(),
        before
    );
    for name in [
        "usage_meter",
        "billing_wallet",
        "billing_ledger",
        "user_api_keys",
    ] {
        assert_eq!(
            db.collection::<Document>(name)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
    }
    db.collection::<Document>("api_keys")
        .update_one(doc! {"_id":&key.id}, doc! {"$set":{"is_active":true}})
        .await
        .unwrap();
    // Isolate a real proxy comparison from all zero-egress observations above.
    assert_eq!(upstream.received_requests().await.unwrap().len(), 0);
    upstream.reset().await;
    db.collection::<DownstreamService>("downstream_services")
        .replace_one(doc! {"_id":&catalog.id}, &catalog)
        .await
        .unwrap();
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&upstream)
        .await;
    let proxy_url = format!("http://{address}/api/v1/proxy/s/models/models");
    let proxied = client
        .get(&proxy_url)
        .bearer_auth(&key.full_key)
        .send()
        .await
        .unwrap();
    let proxy_status = proxied.status();
    assert_eq!(proxy_status, 503, "{}", proxied.text().await.unwrap());
    let denied_proxy = client
        .get(&proxy_url)
        .bearer_auth(&denied.full_key)
        .send()
        .await
        .unwrap();
    assert_eq!(denied_proxy.status(), 403);
    assert_eq!(upstream.received_requests().await.unwrap().len(), 1);
    upstream.reset().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(ResponseTemplate::new(503))
        .expect(0)
        .mount(&upstream)
        .await;
    let independent = client
        .post(&url)
        .bearer_auth(&key.full_key)
        .json(&query)
        .send()
        .await
        .unwrap();
    assert_eq!(
        independent.json::<Value>().await.unwrap()["status"],
        "allow"
    );

    assert_eq!(upstream.received_requests().await.unwrap().len(), 0);
    server.abort();
    db.drop().await.unwrap();
}
