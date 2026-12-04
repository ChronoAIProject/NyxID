//! CASA 3.1.4: catalog sub-resource and documentation reads follow the
//! catalog read policy, so private rows are not readable by ID.
use crate::{
    AppState,
    crypto::jwt,
    models::{
        downstream_service::{
            COLLECTION_NAME as CATALOG, DownstreamService, PlatformKeyConfig, PlatformKeyPurpose,
        },
        user::{COLLECTION_NAME as USERS, User, UserType},
    },
    services::api_docs_service::{SpecCacheTestGuard, cache_test_spec},
    test_utils::{
        connect_test_database, test_app_state, test_auto_connected_catalog_service, test_user,
    },
};
use axum::{
    body::{Body, to_bytes},
    extract::ConnectInfo,
    http::{Request, StatusCode},
};
use std::net::SocketAddr;
use tower::ServiceExt;
use uuid::Uuid;

async fn person(state: &AppState) -> (String, String) {
    let id = Uuid::new_v4();
    state
        .db
        .collection::<User>(USERS)
        .insert_one(test_user(&id.to_string(), UserType::Person))
        .await
        .unwrap();
    // Both principals pass the proxy scope gate, so spec-route denials below
    // come from the catalog read policy, not from token scope.
    let token = jwt::generate_access_token(
        &state.jwt_keys,
        &state.config,
        &id,
        "openid profile email proxy",
        None,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    (id.to_string(), token)
}

async fn get(state: &AppState, token: &str, path: &str) -> (StatusCode, String) {
    let (_, router) = crate::routes::build_router_with_state(state.clone());
    let mut request = Request::builder()
        .uri(path)
        .header("Authorization", format!("Bearer {token}"))
        .header("Origin", &state.config.frontend_url)
        .body(Body::empty())
        .unwrap();
    request.extensions_mut().insert(ConnectInfo(
        "127.0.0.1:41000".parse::<SocketAddr>().unwrap(),
    ));
    let response = router
        .with_state(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let body = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&body).into_owned())
}

#[tokio::test]
async fn private_catalog_requirements_endpoints_and_specs_follow_read_policy() {
    let _cache = SpecCacheTestGuard::acquire();
    let db = connect_test_database("casa_private_catalog_reads")
        .await
        .expect("CASA 3.1.4 regression requires MongoDB");
    crate::services::role_service::seed_system_roles(&db)
        .await
        .unwrap();
    let state = test_app_state(db);
    let (owner, owner_token) = person(&state).await;
    let (_, stranger_token) = person(&state).await;

    for private in [true, false] {
        let mut service = test_auto_connected_catalog_service();
        service.slug = format!("casa-read-{}", if private { "private" } else { "public" });
        service.visibility = if private { "private" } else { "public" }.to_string();
        service.created_by = owner.clone();
        service.openapi_spec_url = Some(format!("https://example.com/{}/openapi.json", service.id));
        service.asyncapi_spec_url =
            Some(format!("https://example.com/{}/asyncapi.json", service.id));
        state
            .db
            .collection::<DownstreamService>(CATALOG)
            .insert_one(&service)
            .await
            .unwrap();
        cache_test_spec(
            service.openapi_spec_url.as_ref().unwrap(),
            None,
            serde_json::from_str(include_str!("../../specs/catalog/github.openapi.json")).unwrap(),
        );
        cache_test_spec(
            service.asyncapi_spec_url.as_ref().unwrap(),
            None,
            serde_json::json!({"asyncapi":"2.6.0","info":{"title":"Test","version":"1"},"channels":{}}),
        );
        let id = &service.id;
        for path in [
            format!("/api/v1/services/{id}/requirements"),
            format!("/api/v1/services/{id}/endpoints"),
            format!("/api/v1/proxy/services/{id}/openapi.json"),
            format!("/api/v1/proxy/services/{id}/asyncapi.json"),
            format!("/api/v1/proxy/services/{id}/docs"),
        ] {
            let (status, body) = get(&state, &owner_token, &path).await;
            assert_eq!(status, StatusCode::OK, "owner {path}: {body}");
            let (status, body) = get(&state, &stranger_token, &path).await;
            if private {
                // Same shape as an unknown ID, so private rows are not enumerable.
                assert_eq!(status, StatusCode::NOT_FOUND, "stranger {path}: {body}");
                assert!(
                    body.contains("Service not found"),
                    "stranger {path}: {body}"
                );
            } else {
                assert_eq!(status, StatusCode::OK, "stranger {path}: {body}");
            }
        }
    }
    let (status, body) = get(
        &state,
        &stranger_token,
        &format!("/api/v1/services/{}/requirements", Uuid::new_v4()),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(body.contains("Service not found"), "{body}");

    // Type checks run after authorization: an unreadable non-HTTP private row
    // is an ordinary 404, and only a reader sees the type-specific 400.
    let mut non_http = test_auto_connected_catalog_service();
    non_http.slug = "casa-read-private-ssh".into();
    non_http.visibility = "private".into();
    non_http.service_type = "ssh".into();
    non_http.created_by = owner.clone();
    state
        .db
        .collection::<DownstreamService>(CATALOG)
        .insert_one(&non_http)
        .await
        .unwrap();
    let path = format!("/api/v1/services/{}/endpoints", non_http.id);
    let (status, body) = get(&state, &stranger_token, &path).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "stranger {path}: {body}");
    let (status, body) = get(&state, &owner_token, &path).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "owner {path}: {body}");

    // Model-only rows stay on their dedicated surface, even for their creator.
    let mut model_only = test_auto_connected_catalog_service();
    model_only.slug = "casa-read-model-only".into();
    model_only.created_by = owner.clone();
    model_only.platform_key = Some(PlatformKeyConfig {
        purpose: PlatformKeyPurpose::ModelRoute,
        enabled: true,
        ..Default::default()
    });
    state
        .db
        .collection::<DownstreamService>(CATALOG)
        .insert_one(&model_only)
        .await
        .unwrap();
    for suffix in ["requirements", "endpoints"] {
        let path = format!("/api/v1/services/{}/{suffix}", model_only.id);
        let (status, body) = get(&state, &owner_token, &path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "owner {path}: {body}");
    }
}

#[tokio::test]
async fn discovery_counts_and_pages_only_readable_catalog_rows() {
    use crate::models::org_membership::{COLLECTION_NAME as MEMBERS, OrgMembership, OrgRole};
    use mongodb::bson::doc;
    let db = connect_test_database("casa_catalog_discovery")
        .await
        .expect("MongoDB required");
    crate::services::role_service::seed_system_roles(&db)
        .await
        .unwrap();
    let state = test_app_state(db);
    let (owner, owner_token) = person(&state).await;
    let (stranger, stranger_token) = person(&state).await;
    let mut public = test_auto_connected_catalog_service();
    public.created_by = owner.clone();
    public.visibility = "public".into();
    public.name = "A public".into();
    public.slug = "casa-public".into();
    let mut private = public.clone();
    private.id = Uuid::new_v4().to_string();
    private.slug = "casa-private".into();
    private.visibility = "private".into();
    private.name = "B private".into();
    let mut model = public.clone();
    model.id = Uuid::new_v4().to_string();
    model.slug = "casa-model".into();
    model.platform_key = Some(PlatformKeyConfig {
        purpose: PlatformKeyPurpose::ModelRoute,
        enabled: true,
        ..Default::default()
    });
    state
        .db
        .collection::<DownstreamService>(CATALOG)
        .insert_many([&public, &private, &model])
        .await
        .unwrap();
    for (token, total) in [(&owner_token, 2), (&stranger_token, 1)] {
        let (status, body) = get(&state, token, "/api/v1/proxy/services?per_page=1").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let page: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(page["total"], total);
        assert_eq!(page["services"].as_array().unwrap().len(), 1);
        assert_eq!(page["services"][0]["id"], public.id);
    }
    let (status, body) = get(
        &state,
        &stranger_token,
        "/api/v1/proxy/services?page=2&per_page=1",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        serde_json::from_str::<serde_json::Value>(&body).unwrap()["services"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let org = Uuid::new_v4().to_string();
    state
        .db
        .collection::<User>(USERS)
        .insert_one(test_user(&org, UserType::Org))
        .await
        .unwrap();
    state
        .db
        .collection::<DownstreamService>(CATALOG)
        .update_one(
            doc! {"_id":&private.id},
            doc! {"$set":{"owner_user_id":&org}},
        )
        .await
        .unwrap();
    state
        .db
        .collection::<OrgMembership>(MEMBERS)
        .insert_one(crate::test_utils::test_membership(
            &org,
            &stranger,
            OrgRole::Member,
            None,
        ))
        .await
        .unwrap();
    let (status, body) = get(&state, &stranger_token, "/api/v1/proxy/services").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let page: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(page["total"], 2);
    assert!(
        page["services"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == private.id)
    );
}
