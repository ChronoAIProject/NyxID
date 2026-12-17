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
    // Reuse the same server for execution/observation parity at the policy boundaries.
    let service_before = db
        .collection::<Document>("user_services")
        .find_one(doc! {"_id":&connection})
        .await
        .unwrap()
        .unwrap();
    let key_before = db
        .collection::<Document>("api_keys")
        .find_one(doc! {"_id":&key.id})
        .await
        .unwrap()
        .unwrap();
    let mut scoped = Document::new();
    scoped.insert(
        &connection,
        mongodb::bson::to_bson(&crate::models::agent_operation_scope::AgentOperationScope {
            revision: 1,
            catalog_service_id: Some(catalog.id.clone()),
            operations: vec![crate::models::agent_operation_scope::ScopedOperation {
                rule: crate::models::downstream_service::ProxyOperationRule {
                    method: "GET".into(),
                    path_template: "/models".into(),
                    ..Default::default()
                },
                ..Default::default()
            }],
        })
        .unwrap(),
    );
    db.collection::<Document>("api_keys")
        .update_one(
            doc! {"_id":&key.id},
            doc! {"$set":{"assistant_operation_scopes":scoped}},
        )
        .await
        .unwrap();
    assert_eq!(
        key_observation(&client, &url, &key.full_key, &query)
            .await
            .1["status"],
        "allow"
    );
    assert_eq!(upstream.received_requests().await.unwrap().len(), 0);
    upstream.reset().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&upstream)
        .await;
    let scoped_live = client
        .get(&proxy_url)
        .bearer_auth(&key.full_key)
        .send()
        .await
        .unwrap();
    assert_eq!(
        scoped_live.status(),
        503,
        "{}",
        scoped_live.text().await.unwrap()
    );
    assert_eq!(upstream.received_requests().await.unwrap().len(), 1);
    upstream.reset().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(ResponseTemplate::new(503))
        .expect(0)
        .mount(&upstream)
        .await;
    for (collection, record, owner) in [
        ("user_services", connection.as_str(), actor.as_str()),
        (
            "downstream_services",
            catalog.id.as_str(),
            crate::services::ownership_transfer_service::catalog_owner(&catalog),
        ),
    ] {
        let headers = crate::services::default_header_service::encode(
            Some(&state.encryption_keys),
            collection,
            record,
            owner,
            vec![
                crate::models::default_request_header::DefaultRequestHeader {
                    name: "X-HTTP-Method-Override".into(),
                    value: "DELETE".to_owned().into(),
                    overridable: false,
                    sensitive: true,
                },
            ],
        )
        .await
        .unwrap();
        db.collection::<Document>(collection)
            .update_one(
                doc! {"_id":record},
                doc! {"$set":{"default_request_headers":mongodb::bson::to_bson(&headers).unwrap()}},
            )
            .await
            .unwrap();
        // Use the same owner namespace and decoder as live proxy header materialization.
        crate::services::default_header_service::decode(
            Some(&state.encryption_keys),
            collection,
            record,
            owner,
            headers.as_deref(),
        )
        .await
        .expect("A valid encrypted header fixture must decode before proxy comparison");
        let authority_before = db
            .collection::<Document>(collection)
            .find_one(doc! {"_id":record})
            .await
            .unwrap();
        let observed = key_observation(&client, &url, &key.full_key, &query).await;
        assert_eq!(observed.1["status"], "deny");
        assert_eq!(observed.1["reason"], "operation_denied");
        assert_eq!(
            db.collection::<Document>(collection)
                .find_one(doc! {"_id":record})
                .await
                .unwrap(),
            authority_before
        );
        let refused = client
            .get(&proxy_url)
            .bearer_auth(&key.full_key)
            .send()
            .await
            .unwrap();
        assert_eq!(refused.status(), 403, "{}", refused.text().await.unwrap());
        // The observation needs names only, even if the encrypted value cannot decode.
        db.collection::<Document>(collection)
            .update_one(
                doc! {"_id":record},
                doc! {"$set":{"default_request_headers.0.value_encrypted":mongodb::bson::Binary {
                    subtype: mongodb::bson::spec::BinarySubtype::Generic, bytes: vec![0],
                }}},
            )
            .await
            .unwrap();
        assert_eq!(
            key_observation(&client, &url, &key.full_key, &query)
                .await
                .1["reason"],
            "operation_denied"
        );
        if collection == "user_services" {
            db.collection::<Document>(collection)
                .replace_one(doc! {"_id":record}, service_before.clone())
                .await
                .unwrap();
        } else {
            db.collection::<DownstreamService>(collection)
                .replace_one(doc! {"_id":record}, &catalog)
                .await
                .unwrap();
        }
    }
    // A query credential named _method is the same injected-verb risk.
    let credential_id = Uuid::new_v4().to_string();
    let mut versions = std::collections::BTreeMap::new();
    crate::services::credential_record_service::mark_version(
        &mut versions,
        &state.encryption_keys,
        "credential_encrypted",
    );
    let encrypted = crate::services::credential_record_service::encrypt(
        &state.encryption_keys,
        "user_api_keys",
        &credential_id,
        &actor,
        "credential_encrypted",
        b"fixture-downstream",
    )
    .await
    .unwrap();
    let credential: crate::models::user_api_key::UserApiKey = mongodb::bson::from_document(doc! {
        "_id":&credential_id,"user_id":&actor,"label":"Query fixture","credential_type":"api_key","status":"active",
        "secret_context_versions":mongodb::bson::to_bson(&versions).unwrap(),
        "credential_encrypted":mongodb::bson::Binary{subtype:mongodb::bson::spec::BinarySubtype::Generic,bytes:encrypted},
        "created_at":mongodb::bson::DateTime::now(),"updated_at":mongodb::bson::DateTime::now(),
    }).unwrap();
    db.collection::<crate::models::user_api_key::UserApiKey>("user_api_keys")
        .insert_one(&credential)
        .await
        .unwrap();
    db.collection::<Document>("user_services").update_one(doc! {"_id":&connection},doc! {"$set":{"api_key_id":&credential_id,"auth_method":"query","auth_key_name":"_method"}}).await.unwrap();
    let credential_before = db
        .collection::<Document>("user_api_keys")
        .find_one(doc! {"_id":&credential_id})
        .await
        .unwrap();
    assert_eq!(
        key_observation(&client, &url, &key.full_key, &query)
            .await
            .1["reason"],
        "operation_denied"
    );
    assert_eq!(
        db.collection::<Document>("user_api_keys")
            .find_one(doc! {"_id":&credential_id})
            .await
            .unwrap(),
        credential_before
    );
    let refused = client
        .get(&proxy_url)
        .bearer_auth(&key.full_key)
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 403, "{}", refused.text().await.unwrap());
    db.collection::<Document>("user_services")
        .replace_one(doc! {"_id":&connection}, service_before.clone())
        .await
        .unwrap();
    db.collection::<Document>("api_keys")
        .replace_one(doc! {"_id":&key.id}, key_before)
        .await
        .unwrap();
    db.collection::<Document>("user_api_keys")
        .delete_one(doc! {"_id":&credential_id})
        .await
        .unwrap();
    // A named destination is unsupported even before execution populates target_id.
    db.collection::<Document>("downstream_services").update_one(doc! {"_id":&catalog.id},doc! {"$set":{
        "destination_targets":{"named":"https://models.example.com"},
        "proxy_operation_policy":{"rules":[{"method":"GET","path_template":"/models","target_id":"named"}]},
    }}).await.unwrap();
    let named = key_observation(&client, &url, &key.full_key, &query).await;
    assert_eq!(named.0, 503);
    assert_eq!(named.1["status"], "unknown");
    assert_eq!(named.1["reason"], "route_unsupported");
    db.collection::<DownstreamService>("downstream_services")
        .replace_one(doc! {"_id":&catalog.id}, &catalog)
        .await
        .unwrap();

    // Sessions bypass a required prompt, while an explicit Deny still wins.
    let approval_id = Uuid::new_v4().to_string();
    db.collection::<Document>("service_approval_configs")
        .insert_one(doc! {
            "_id":&approval_id,"user_id":&actor,"service_id":&catalog.id,"service_name":"Models",
            "approval_required":true,"default_effect":"require_approval",
            "created_at":mongodb::bson::DateTime::now(),"updated_at":mongodb::bson::DateTime::now(),
        })
        .await
        .unwrap();
    assert_eq!(
        key_observation(&client, &url, &key.full_key, &query)
            .await
            .1["reason"],
        "approval_required"
    );
    let session = crate::services::token_service::create_session(&db, &actor, None, None)
        .await
        .unwrap();
    let cookie = format!("nyx_session={}", session.session_token);
    let origin = url::Url::parse(&state.config.frontend_url)
        .unwrap()
        .origin()
        .ascii_serialization();
    let session_before = db
        .collection::<Document>("sessions")
        .find_one(doc! {"_id":&session.session_id})
        .await
        .unwrap();
    let observed = client
        .post(&url)
        .header("cookie", &cookie)
        .header("origin", &origin)
        .json(&query)
        .send()
        .await
        .unwrap();
    assert_eq!(observed.status(), 200);
    let observed: Value = observed.json().await.unwrap();
    assert_eq!(observed["status"], "allow");
    assert_eq!(observed["credential_kind"], "session");
    assert_eq!(observed["credential_id"], session.session_id);
    assert_eq!(
        db.collection::<Document>("sessions")
            .find_one(doc! {"_id":&session.session_id})
            .await
            .unwrap(),
        session_before
    );
    assert_eq!(upstream.received_requests().await.unwrap().len(), 0);
    upstream.reset().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&upstream)
        .await;
    let live = client
        .get(&proxy_url)
        .header("cookie", &cookie)
        .header("origin", &origin)
        .send()
        .await
        .unwrap();
    assert_eq!(live.status(), 503, "{}", live.text().await.unwrap());
    assert_eq!(upstream.received_requests().await.unwrap().len(), 1);
    upstream.reset().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(ResponseTemplate::new(503))
        .expect(0)
        .mount(&upstream)
        .await;
    db.collection::<Document>("service_approval_configs")
        .update_one(
            doc! {"_id":&approval_id},
            doc! {"$set":{"default_effect":"deny"}},
        )
        .await
        .unwrap();
    let denied = client
        .post(&url)
        .header("cookie", &cookie)
        .header("origin", &origin)
        .json(&query)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.json::<Value>().await.unwrap()["status"], "deny");
    assert_eq!(upstream.received_requests().await.unwrap().len(), 0);
    server.abort();
    db.drop().await.unwrap();
}

async fn key_observation(
    client: &reqwest::Client,
    url: &str,
    key: &str,
    query: &Value,
) -> (u16, Value) {
    let response = client
        .post(url)
        .bearer_auth(key)
        .json(query)
        .send()
        .await
        .unwrap();
    assert_eq!(response.headers()["cache-control"], "private, no-store");
    (response.status().as_u16(), response.json().await.unwrap())
}
