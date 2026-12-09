use std::net::SocketAddr;

use axum::{
    Json,
    extract::{ConnectInfo, State},
    http::HeaderMap,
};
use serde::{Deserialize, Serialize};
use validator::Validate;

use crate::{
    AppState,
    errors::{AppError, AppResult},
    services::{email_verification_service, registration_email},
};

#[derive(Deserialize, Validate)]
pub(crate) struct ResendRequest {
    #[validate(email, length(max = 254))]
    pub email: String,
    #[serde(default)]
    pub from_mobile: bool,
}

#[derive(Serialize)]
pub(crate) struct ResendResponse {
    pub message: &'static str,
}

pub(crate) async fn resend(
    State(state): State<AppState>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(mut body): Json<ResendRequest>,
) -> AppResult<Json<ResendResponse>> {
    body.email = email_verification_service::normalize_email(&body.email);
    body.validate()
        .map_err(|error| AppError::ValidationError(error.to_string()))?;
    let ip = super::login_client_context::resolve_client_ip(&headers, peer, &state)?;
    let token = email_verification_service::prepare_resend(
        &state.db,
        &body.email,
        &ip.to_string(),
        registration_email::enabled(&state.config),
    )
    .await?;
    if let Some(token) = token {
        registration_email::dispatch(
            &state.shutdown,
            &state.config,
            body.email,
            token,
            body.from_mobile,
        );
    }
    Ok(Json(ResendResponse {
        message: "If this account needs verification, a new link will be sent. Check your inbox.",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        models::user::{COLLECTION_NAME, User, UserType},
        test_utils::{
            connect_test_database, test_app_config, test_app_state_with_config, test_user,
        },
    };
    use axum::{
        Router,
        body::{Body, to_bytes},
        http::{Request, StatusCode},
        routing::post,
    };
    use mongodb::bson::doc;
    use tower::ServiceExt;

    #[tokio::test]
    async fn responses_and_throttles_do_not_disclose_account_state() {
        let db = connect_test_database("email_resend_http").await.unwrap();
        let mut unverified = test_user(&uuid::Uuid::new_v4().to_string(), UserType::Person);
        unverified.email_verified = false;
        unverified.password_hash = Some(crate::crypto::token::generate_random_token());
        let verified = test_user(&uuid::Uuid::new_v4().to_string(), UserType::Person);
        db.collection::<User>(COLLECTION_NAME)
            .insert_many([&unverified, &verified])
            .await
            .unwrap();
        let mut config = test_app_config();
        config.email_auth_enabled = false;
        config.auto_verify_email = false;
        config.smtp_host = Some("localhost".into());
        // Fail message construction without a network send; the public result
        // must still match unknown and already-verified addresses.
        config.smtp_from_address = Some("invalid mailbox".into());
        let app = Router::new()
            .route("/resend", post(resend))
            .layer(axum::Extension(ConnectInfo(
                "127.0.0.1:34000".parse::<SocketAddr>().unwrap(),
            )))
            .with_state(test_app_state_with_config(db.clone(), config));
        let mut responses = Vec::new();
        for email in [&unverified.email, &verified.email, "unknown@example.test"] {
            let request = || {
                Request::post("/resend")
                    .header("Content-Type", "application/json")
                    .body(Body::from(serde_json::json!({"email": email}).to_string()))
                    .unwrap()
            };
            let response = app.clone().oneshot(request()).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            responses.push(to_bytes(response.into_body(), 4096).await.unwrap());
            let limited = app.clone().oneshot(request()).await.unwrap();
            assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
            assert!(limited.headers().get("retry-after").is_some());
        }
        assert!(responses.windows(2).all(|pair| pair[0] == pair[1]));
        let response = app
            .oneshot(
                Request::post("/resend")
                    .header("Content-Type", "application/json")
                    .body(Body::from(r#"{"email":"invalid"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(
            db.collection::<User>(COLLECTION_NAME)
                .find_one(doc! {"_id":unverified.id})
                .await
                .unwrap()
                .unwrap()
                .email_verification_token
                .is_some()
        );
    }
}
