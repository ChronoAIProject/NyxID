use super::*;
use crate::{
    models::{downstream_service::DownstreamService, user_endpoint, user_service},
    services::{approval_service, user_api_key_service as keys},
    test_utils::{test_auto_connected_catalog_service, test_user_endpoint, test_user_service},
};

pub(super) struct Connection {
    pub(super) id: String,
    pub(super) marker: String,
}

pub(super) async fn catalog(state: &crate::AppState, url: &str) -> DownstreamService {
    let mut catalog = test_auto_connected_catalog_service();
    catalog.slug = "ornn-api".into();
    catalog.base_url = url.into();
    catalog.identity_propagation_mode = "jwt".into();
    catalog.requires_user_credential = true;
    state
        .db
        .collection::<DownstreamService>(crate::models::downstream_service::COLLECTION_NAME)
        .insert_one(&catalog)
        .await
        .unwrap();
    catalog
}

pub(super) async fn create(
    state: &crate::AppState,
    owner: &str,
    catalog: &DownstreamService,
    url: &str,
) -> Connection {
    let marker = Uuid::new_v4().to_string();
    let endpoint = Uuid::new_v4().to_string();
    let id = Uuid::new_v4().to_string();
    let key = keys::create_api_key(
        &state.db,
        &state.encryption_keys,
        owner,
        keys::CreateApiKeyParams {
            label: "Synthetic Ornn",
            credential_type: "api_key",
            credential: &marker,
            access_token: None,
            refresh_token: None,
            token_scopes: None,
            expires_at: None,
            provider_config_id: None,
            connection_id: None,
            oauth_client_id: None,
            oauth_client_secret: None,
            status: "active",
            source: None,
            source_id: None,
        },
    )
    .await
    .unwrap();
    state
        .db
        .collection::<user_endpoint::UserEndpoint>(user_endpoint::COLLECTION_NAME)
        .insert_one(test_user_endpoint(
            &endpoint,
            owner,
            "Ornn",
            url,
            None,
            Some(&catalog.id),
        ))
        .await
        .unwrap();
    let mut service = test_user_service(
        &id,
        owner,
        "ornn-runtime",
        &endpoint,
        Some(&catalog.id),
        None,
    );
    service.api_key_id = Some(key.id);
    service.auth_method = "header".into();
    service.auth_key_name = "X-Ornn-Credential".into();
    service.identity_propagation_mode = "jwt".into();
    state
        .db
        .collection::<user_service::UserService>(user_service::COLLECTION_NAME)
        .insert_one(service)
        .await
        .unwrap();
    Connection { id, marker }
}

pub(super) async fn allow_generic_approval(
    state: &crate::AppState,
    actor: &str,
    catalog: &DownstreamService,
) {
    approval_service::set_service_approval_config(
        &state.db,
        actor,
        &catalog.id,
        &catalog.name,
        Some(false),
        None,
        None,
        None,
    )
    .await
    .unwrap();
}
