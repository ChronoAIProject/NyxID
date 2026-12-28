use axum::{
    Json,
    extract::{Path, State},
    http::header,
    response::{Html, IntoResponse, Response},
};
use utoipa::OpenApi;

use crate::AppState;
use crate::errors::AppError;
use crate::errors::AppResult;
use crate::handlers::services_helpers::{ResolvedService, resolve_service_or_user_service};
use crate::mw::auth::AuthUser;
use crate::services::api_docs_service;

#[utoipa::path(
    get,
    path = "/api/v1/docs",
    responses(
        (status = 200, description = "Scalar API reference for NyxID", content_type = "text/html")
    ),
    tag = "Docs"
)]
pub async fn docs_ui(State(state): State<AppState>, _auth_user: AuthUser) -> impl IntoResponse {
    let spec_url = format!(
        "{}/api/v1/docs/openapi.json",
        state.config.base_url.trim_end_matches('/')
    );
    html_response_with_csp(
        api_docs_service::render_scalar_html("NyxID API Docs", &spec_url),
        &api_docs_service::scalar_docs_csp(),
    )
}

#[utoipa::path(
    get,
    path = "/api/v1/docs/catalog",
    responses(
        (status = 200, description = "NyxID unified API catalog", content_type = "text/html")
    ),
    tag = "Docs"
)]
pub async fn catalog_ui(_state: State<AppState>, _auth_user: AuthUser) -> impl IntoResponse {
    html_response_with_csp(
        api_docs_service::render_catalog_html().to_string(),
        api_docs_service::catalog_csp(),
    )
}

#[utoipa::path(
    get,
    path = "/api/v1/docs/openapi.json",
    responses(
        (status = 200, description = "NyxID OpenAPI 3.1 specification", content_type = "application/json")
    ),
    tag = "Docs"
)]
pub async fn openapi_json(
    State(state): State<AppState>,
    _auth_user: AuthUser,
) -> AppResult<Json<serde_json::Value>> {
    let mut openapi = crate::api_docs::ApiDoc::openapi();
    openapi.openapi = utoipa::openapi::OpenApiVersion::Version31;
    openapi.servers = Some(vec![utoipa::openapi::Server::new(
        state.config.base_url.trim_end_matches('/'),
    )]);

    let mut value = serde_json::to_value(openapi).map_err(|e| {
        crate::errors::AppError::Internal(format!("Failed to serialize OpenAPI document: {e}"))
    })?;
    if let Some(namespace) = &state.config.browser_sso.cookie_namespace {
        value["components"]["securitySchemes"]["session_cookie"]["name"] =
            crate::mw::browser_cookies::namespace::session_name(
                namespace,
                state.config.browser_sso.isolated_cookies,
            )
            .into();
    }
    Ok(Json(value))
}

#[utoipa::path(
    get,
    path = "/api/v1/docs/asyncapi.json",
    responses(
        (status = 200, description = "NyxID AsyncAPI 3.0 specification", content_type = "application/json")
    ),
    tag = "Docs"
)]
pub async fn asyncapi_json(
    State(state): State<AppState>,
    _auth_user: AuthUser,
) -> AppResult<Json<serde_json::Value>> {
    Ok(Json(api_docs_service::build_asyncapi_document(
        &state.config.base_url,
    )))
}

#[utoipa::path(
    get,
    path = "/api/v1/catalog-specs/{spec_key}/openapi.json",
    params(
        ("spec_key" = String, Path, description = "Hosted catalog spec key or mapped service slug, e.g. firecrawl or api-firecrawl")
    ),
    responses(
        (status = 200, description = "NyxID-hosted OpenAPI overlay with Aevatar tool annotations", content_type = "application/json"),
        (status = 404, description = "Unknown catalog spec", body = crate::errors::ErrorResponse)
    ),
    tag = "Catalog"
)]
pub async fn catalog_spec_json(Path(spec_key): Path<String>) -> AppResult<Json<serde_json::Value>> {
    // Accept both the documented hosted overlay key (for example `firecrawl`)
    // and the corresponding catalog service slug (for example
    // `api-firecrawl`). The registry is static, so this compatibility alias
    // cannot expose arbitrary service or user-service data.
    let spec = crate::services::catalog_spec_registry::spec_for_key_or_slug(&spec_key)
        .ok_or_else(|| AppError::NotFound("Catalog spec not found".to_string()))?;
    Ok(Json(spec.as_ref().clone()))
}

#[utoipa::path(
    get,
    path = "/api/v1/proxy/services/{service_id}/docs",
    params(
        ("service_id" = String, Path, description = "Downstream service ID")
    ),
    responses(
        (status = 200, description = "Scalar API reference for the downstream service", content_type = "text/html"),
        (status = 404, description = "Service or documentation not found", body = crate::errors::ErrorResponse)
    ),
    tag = "Proxy Docs"
)]
pub async fn service_docs_ui(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(service_id): Path<String>,
) -> AppResult<Response> {
    auth_user.ensure_rest_proxy_access()?;

    let base = state.config.base_url.trim_end_matches('/');
    let caller_user_id = auth_user.user_id.to_string();

    match resolve_service_or_user_service(&state, &service_id, &caller_user_id).await? {
        ResolvedService::Catalog(service) => {
            let spec_url = if service.openapi_spec_url.is_some() {
                format!("{base}/api/v1/proxy/services/{service_id}/openapi.json")
            } else if service.asyncapi_spec_url.is_some() {
                format!("{base}/api/v1/proxy/services/{service_id}/asyncapi.json")
            } else {
                return Err(AppError::NotFound(
                    "Service has no documentation spec configured".to_string(),
                ));
            };

            Ok(html_response_with_csp(
                api_docs_service::render_scalar_html(
                    &format!("{} API Docs", service.name),
                    &spec_url,
                ),
                &api_docs_service::scalar_docs_csp(),
            ))
        }
        ResolvedService::Owned {
            user_service,
            user_endpoint,
            ..
        } => {
            if user_endpoint.openapi_spec_url.is_none() {
                return Err(AppError::NotFound(
                    "Service has no documentation spec configured".to_string(),
                ));
            }

            let title = if user_endpoint.label.trim().is_empty() {
                user_service.slug.as_str()
            } else {
                user_endpoint.label.as_str()
            };
            let spec_url = format!("{base}/api/v1/proxy/services/{service_id}/openapi.json");
            Ok(html_response_with_csp(
                api_docs_service::render_scalar_html(&format!("{title} API Docs"), &spec_url),
                &api_docs_service::scalar_docs_csp(),
            ))
        }
    }
}

#[utoipa::path(
    get,
    path = "/api/v1/proxy/services/{service_id}/openapi.json",
    params(
        ("service_id" = String, Path, description = "Downstream service ID")
    ),
    responses(
        (status = 200, description = "Proxied OpenAPI document for a downstream service", content_type = "application/json"),
        (status = 404, description = "Service or spec not found", body = crate::errors::ErrorResponse)
    ),
    tag = "Proxy Docs"
)]
pub async fn service_openapi_json(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(service_id): Path<String>,
) -> AppResult<Response> {
    auth_user.ensure_rest_proxy_access()?;

    let caller_user_id = auth_user.user_id.to_string();

    match resolve_service_or_user_service(&state, &service_id, &caller_user_id).await? {
        ResolvedService::Catalog(service) => {
            let spec =
                api_docs_service::fetch_downstream_openapi_spec(&service, &state.config.base_url)
                    .await?;
            Ok(Json(spec).into_response())
        }
        ResolvedService::Owned {
            user_endpoint,
            owner_id,
            ..
        } => {
            let Some(spec_url) = user_endpoint.openapi_spec_url.as_deref() else {
                return Err(AppError::NotFound(
                    "Service has no documentation spec configured".to_string(),
                ));
            };

            let cached = api_docs_service::fetch_spec_json_scoped(spec_url, &owner_id).await?;
            let mut spec = std::sync::Arc::unwrap_or_clone(cached);
            api_docs_service::rewrite_openapi_servers(
                &mut spec,
                &format!(
                    "{}/api/v1/proxy/{service_id}/",
                    state.config.base_url.trim_end_matches('/')
                ),
            );
            let body = serde_json::to_vec(&spec)
                .map_err(|err| AppError::Internal(format!("serialize openapi spec: {err}")))?;
            Ok(([(header::CONTENT_TYPE, "application/json")], body).into_response())
        }
    }
}

#[utoipa::path(
    get,
    path = "/api/v1/proxy/services/{service_id}/asyncapi.json",
    params(
        ("service_id" = String, Path, description = "Downstream service ID")
    ),
    responses(
        (status = 200, description = "Proxied AsyncAPI document for a downstream service", content_type = "application/json"),
        (status = 404, description = "Service or spec not found", body = crate::errors::ErrorResponse)
    ),
    tag = "Proxy Docs"
)]
pub async fn service_asyncapi_json(
    State(state): State<AppState>,
    auth_user: AuthUser,
    Path(service_id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    auth_user.ensure_rest_proxy_access()?;

    let caller_user_id = auth_user.user_id.to_string();

    match resolve_service_or_user_service(&state, &service_id, &caller_user_id).await? {
        ResolvedService::Catalog(service) => Ok(Json(
            api_docs_service::fetch_downstream_asyncapi_spec(&service, &state.config.base_url)
                .await?,
        )),
        ResolvedService::Owned { .. } => Err(AppError::NotFound(
            "Service has no AsyncAPI spec configured".to_string(),
        )),
    }
}

fn html_response_with_csp(html: String, csp: &str) -> Response {
    let mut response = Html(html).into_response();
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        csp.parse().expect("valid docs CSP header"),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::{catalog_spec_json, catalog_ui, docs_ui, openapi_json, service_openapi_json};
    use crate::errors::AppError;
    use crate::models::user::COLLECTION_NAME as USERS;
    use crate::models::user::UserType;
    use crate::models::user_endpoint::{COLLECTION_NAME as USER_ENDPOINTS, UserEndpoint};
    use crate::models::user_service::{COLLECTION_NAME as USER_SERVICES, UserService};
    use crate::services::api_docs_service::{SpecCacheTestGuard, cache_test_spec};
    use crate::test_utils::{
        connect_test_database, test_app_state, test_auth_user, test_user, test_user_endpoint,
        test_user_service,
    };
    use axum::{
        body::to_bytes,
        extract::{Path, State},
        http::header,
        response::IntoResponse,
    };
    use uuid::Uuid;

    const SPEC_URL: &str = "https://example.com/service-openapi.json";

    fn openapi_spec() -> serde_json::Value {
        serde_json::json!({
            "openapi": "3.1.0",
            "info": { "title": "Custom API", "version": "1.0.0" },
            "paths": {
                "/ping": {
                    "get": {
                        "responses": {
                            "200": { "description": "ok" }
                        }
                    }
                }
            }
        })
    }

    async fn body_string(response: axum::response::Response) -> String {
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn docs_ui_renders_scalar_html_with_csp_and_trimmed_spec_url() {
        let mut state = crate::test_utils::test_app_state_no_db().await;
        state.config.base_url = "https://api.example.test/".to_string();
        let auth = test_auth_user(&Uuid::new_v4().to_string());

        let response = docs_ui(State(state), auth).await.into_response();

        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("text/html; charset=utf-8")
        );
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_SECURITY_POLICY)
                .and_then(|value| value.to_str().ok()),
            Some(crate::services::api_docs_service::scalar_docs_csp().as_str())
        );

        let body = body_string(response).await;
        assert!(body.contains("<title>NyxID API Docs</title>"));
        assert!(body.contains(r#"data-url="https://api.example.test/api/v1/docs/openapi.json""#));
        assert!(body.contains(r#"id="api-reference""#));
    }

    #[tokio::test]
    async fn catalog_ui_renders_catalog_html_with_csp() {
        let state = crate::test_utils::test_app_state_no_db().await;
        let auth = test_auth_user(&Uuid::new_v4().to_string());

        let response = catalog_ui(State(state), auth).await.into_response();

        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
            Some("text/html; charset=utf-8")
        );
        assert_eq!(
            response
                .headers()
                .get(header::CONTENT_SECURITY_POLICY)
                .and_then(|value| value.to_str().ok()),
            Some(
                "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src 'self' data: https:; font-src 'self' data: https:; connect-src 'self'; frame-ancestors 'none'"
            )
        );

        let body = body_string(response).await;
        assert!(body.contains("<title>NyxID API Catalog</title>"));
        assert!(body.contains("<h1>NyxID API Catalog</h1>"));
        assert!(body.contains("Discover NyxID proxy services"));
    }

    #[tokio::test]
    async fn openapi_json_names_the_deployed_cookie() {
        let mut state = crate::test_utils::test_app_state_no_db().await;
        state.config.browser_sso.cookie_namespace = Some("preview".into());
        state.config.browser_sso.isolated_cookies = true;
        let auth = test_auth_user(&Uuid::new_v4().to_string());
        let axum::Json(value) = openapi_json(State(state), auth).await.unwrap();
        assert_eq!(
            value["components"]["securitySchemes"]["session_cookie"]["name"],
            "__Host-preview_nyx_session"
        );
    }

    #[tokio::test]
    async fn openapi_json_returns_31_document_with_trimmed_server_url() {
        let mut state = crate::test_utils::test_app_state_no_db().await;
        state.config.base_url = "https://api.example.test/".to_string();
        let auth = test_auth_user(&Uuid::new_v4().to_string());

        let axum::Json(value) = openapi_json(State(state), auth).await.unwrap();

        assert_eq!(value["openapi"], "3.1.0");
        assert_eq!(value["servers"][0]["url"], "https://api.example.test");
        assert_eq!(value["info"]["title"], "nyxid");
        assert_eq!(value["info"]["version"], env!("CARGO_PKG_VERSION"));
        assert!(value["paths"]["/api/v1/demo"].is_object());
        assert!(value["paths"]["/api/v1/api-keys/scope-plan"]["post"].is_object());
        assert_eq!(
            value["paths"]["/api/v1/api-keys/scope-plan"]["post"]["security"][0]["bearer_auth"],
            serde_json::json!([])
        );
        assert!(value["components"]["schemas"].is_object());
        assert!(value["components"]["schemas"]["ApiKeyScopePlanRequest"].is_object());
        assert!(value["components"]["schemas"]["EffectiveScopePlan"].is_object());
        assert_eq!(
            value["paths"]["/api/v1/keys/{key_id}"]["get"]["responses"]["200"]["content"]["application/json"]
                ["schema"]["$ref"],
            "#/components/schemas/KeyReadResponse"
        );
        for schema in ["KeyReadResponse", "KeyResponse", "KeyMetadataResponse"] {
            assert!(
                value["components"]["schemas"][schema].is_object(),
                "{schema}"
            );
        }
        let update = &value["paths"]["/api/v1/keys/{key_id}"]["put"];
        assert_eq!(update["operationId"], "update_key");
        assert_eq!(
            update["requestBody"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/KeyUpdateRequest"
        );
        assert_eq!(
            update["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
            "#/components/schemas/KeyReadResponse"
        );
        assert_eq!(
            value["components"]["schemas"]["KeyUpdateRequest"]["anyOf"],
            serde_json::json!([
                {"$ref":"#/components/schemas/UpdateKeyRequest"},
                {"$ref":"#/components/schemas/CatalogSkillRefsUpdateRequest"}
            ])
        );
        let refs_update = &value["components"]["schemas"]["CatalogSkillRefsUpdateRequest"];
        assert_eq!(refs_update["additionalProperties"], false);
        assert_eq!(
            refs_update["required"],
            serde_json::json!(["recommended_skill_refs"])
        );
        assert_eq!(refs_update["properties"].as_object().unwrap().len(), 1);
        assert_eq!(
            refs_update["properties"]["recommended_skill_refs"]["type"],
            "array"
        );
        assert!(value["components"]["schemas"]["SkillReference"].is_object());
        assert!(value["components"]["schemas"]["SkillPin"].is_object());
        assert_eq!(
            value["components"]["schemas"]["KeyMetadataResponse"]["additionalProperties"], false,
            "The metadata branch must reject the extra fields of an ordinary key response"
        );
        assert_eq!(
            value["components"]["schemas"]["KeyReadResponse"]["oneOf"],
            serde_json::json!([
                {"$ref": "#/components/schemas/KeyResponse"},
                {"$ref": "#/components/schemas/KeyMetadataResponse"}
            ])
        );
        assert_eq!(
            value["components"]["securitySchemes"]["bearer_auth"]["scheme"],
            "bearer"
        );
    }

    #[tokio::test]
    async fn catalog_spec_json_returns_firecrawl_overlay_with_aevatar_annotations() {
        let axum::Json(value) = catalog_spec_json(Path("firecrawl".to_string()))
            .await
            .expect("firecrawl overlay registered");

        assert_eq!(value["info"]["title"], "Firecrawl API");
        assert_eq!(
            value["paths"]["/v2/scrape"]["post"]["operationId"],
            "scrape"
        );
        assert_eq!(
            value["paths"]["/v2/scrape"]["post"]["x-aevatar-tool"]["name"],
            "scrape"
        );
        assert_eq!(
            value["paths"]["/v2/search"]["post"]["x-aevatar-tool"]["name"],
            "search"
        );
    }

    #[tokio::test]
    async fn catalog_spec_json_accepts_catalog_slug_alias() {
        let axum::Json(value) = catalog_spec_json(Path("api-firecrawl".to_string()))
            .await
            .expect("catalog slug maps to hosted overlay");

        assert_eq!(value["info"]["title"], "Firecrawl API");
    }

    #[tokio::test]
    async fn catalog_spec_json_returns_lark_bot_overlay() {
        let axum::Json(value) = catalog_spec_json(Path("lark-bot".to_string()))
            .await
            .expect("lark-bot overlay registered");

        assert_eq!(
            value["paths"]["/open-apis/im/v1/messages"]["post"]["operationId"],
            "im_message_create"
        );
        assert_eq!(
            value["paths"]["/open-apis/bitable/v1/apps/{app_token}/tables/{table_id}/records/search"]
                ["post"]["operationId"],
            "bitable_records_search"
        );
    }

    #[tokio::test]
    async fn catalog_spec_json_rejects_unknown_spec_key() {
        let err = catalog_spec_json(Path("does-not-exist".to_string()))
            .await
            .expect_err("unknown spec key should 404");
        assert!(matches!(err, AppError::NotFound(_)));
    }

    #[tokio::test]
    async fn service_openapi_json_returns_owned_user_service_spec() {
        let Some(db) = connect_test_database("docs_openapi_owned").await else {
            eprintln!("skipping docs integration test: no local MongoDB available");
            return;
        };
        let _cache_guard = SpecCacheTestGuard::acquire();

        let caller_id = Uuid::new_v4().to_string();
        let endpoint = test_user_endpoint(
            &Uuid::new_v4().to_string(),
            &caller_id,
            "Custom API",
            "https://custom.example.com",
            Some(SPEC_URL),
            None,
        );
        let user_service = test_user_service(
            &Uuid::new_v4().to_string(),
            &caller_id,
            "custom-api",
            &endpoint.id,
            None,
            None,
        );

        db.collection::<crate::models::user::User>(USERS)
            .insert_one(test_user(&caller_id, UserType::Person))
            .await
            .unwrap();
        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_one(endpoint)
            .await
            .unwrap();
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(user_service.clone())
            .await
            .unwrap();
        let mut instance_spec = openapi_spec();
        let outside = serde_json::json!([{"url":"https://outside.test"}]);
        instance_spec["paths"]["/ping"]["servers"] = outside.clone();
        instance_spec["paths"]["/ping"]["get"]["servers"] = outside;
        cache_test_spec(SPEC_URL, Some(&caller_id), instance_spec);

        let state = test_app_state(db);
        let expected_proxy = format!(
            "{}/api/v1/proxy/{}/",
            state.config.base_url.trim_end_matches('/'),
            user_service.id
        );
        let response = service_openapi_json(
            State(state),
            test_auth_user(&caller_id),
            Path(user_service.id),
        )
        .await
        .unwrap();

        assert_eq!(
            response
                .headers()
                .get(axum::http::header::CONTENT_TYPE)
                .map(|v| v.to_str().unwrap()),
            Some("application/json"),
        );
        let body_bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let spec: serde_json::Value = serde_json::from_slice(&body_bytes).unwrap();

        assert_eq!(spec["openapi"], "3.1.0");
        assert!(spec["paths"]["/ping"]["get"].is_object());
        assert_eq!(spec["servers"][0]["url"], expected_proxy);
        assert!(spec["paths"]["/ping"].get("servers").is_none());
        assert!(spec["paths"]["/ping"]["get"].get("servers").is_none());
        assert!(!spec.to_string().contains("outside.test"));
    }

    #[tokio::test]
    async fn service_openapi_json_returns_not_found_when_custom_service_has_no_spec() {
        let Some(db) = connect_test_database("docs_openapi_no_spec").await else {
            eprintln!("skipping docs integration test: no local MongoDB available");
            return;
        };

        let caller_id = Uuid::new_v4().to_string();
        let endpoint = test_user_endpoint(
            &Uuid::new_v4().to_string(),
            &caller_id,
            "Custom API",
            "https://custom.example.com",
            None,
            None,
        );
        let user_service = test_user_service(
            &Uuid::new_v4().to_string(),
            &caller_id,
            "custom-api",
            &endpoint.id,
            None,
            None,
        );

        db.collection::<crate::models::user::User>(USERS)
            .insert_one(test_user(&caller_id, UserType::Person))
            .await
            .unwrap();
        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_one(endpoint)
            .await
            .unwrap();
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(user_service.clone())
            .await
            .unwrap();

        let state = test_app_state(db);
        let err = service_openapi_json(
            State(state),
            test_auth_user(&caller_id),
            Path(user_service.id),
        )
        .await
        .expect_err("missing custom spec should 404");

        assert!(matches!(
            err,
            AppError::NotFound(message)
                if message == "Service has no documentation spec configured"
        ));
    }

    #[tokio::test]
    async fn service_openapi_json_hides_cross_user_custom_services() {
        let Some(db) = connect_test_database("docs_openapi_cross_user").await else {
            eprintln!("skipping docs integration test: no local MongoDB available");
            return;
        };

        let caller_id = Uuid::new_v4().to_string();
        let owner_id = Uuid::new_v4().to_string();
        let endpoint = test_user_endpoint(
            &Uuid::new_v4().to_string(),
            &owner_id,
            "Other API",
            "https://other.example.com",
            Some(SPEC_URL),
            None,
        );
        let user_service = test_user_service(
            &Uuid::new_v4().to_string(),
            &owner_id,
            "other-api",
            &endpoint.id,
            None,
            None,
        );

        db.collection::<crate::models::user::User>(USERS)
            .insert_many([
                test_user(&caller_id, UserType::Person),
                test_user(&owner_id, UserType::Person),
            ])
            .await
            .unwrap();
        db.collection::<UserEndpoint>(USER_ENDPOINTS)
            .insert_one(endpoint)
            .await
            .unwrap();
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(user_service.clone())
            .await
            .unwrap();

        let state = test_app_state(db);
        let err = service_openapi_json(
            State(state),
            test_auth_user(&caller_id),
            Path(user_service.id),
        )
        .await
        .expect_err("cross-user service should be hidden");

        assert!(matches!(err, AppError::NotFound(message) if message == "Service not found"));
    }
}
