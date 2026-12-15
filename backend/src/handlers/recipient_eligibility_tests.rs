use crate::{
    models::{
        service_account::ServiceAccount,
        user::{User, UserType},
    },
    services::{recipient_eligibility as eligibility, service_account_service as accounts},
    test_utils::{connect_test_database, test_app_config, test_app_state_with_config, test_user},
};
use mongodb::bson::{Document, doc};
use serde_json::{Value, json};
use uuid::Uuid;

#[tokio::test]
async fn recipient_eligibility_running_http_binds_subject_and_live_service_authority() {
    let db = connect_test_database("recipient_eligibility_http")
        .await
        .unwrap();
    let owner = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".to_owned();
    let creator = Uuid::new_v4().to_string();
    db.collection::<User>("users")
        .insert_one(test_user(&creator, UserType::Person))
        .await
        .unwrap();
    db.collection::<User>("users")
        .insert_one(test_user(&owner, UserType::Person))
        .await
        .unwrap();
    let scopes = format!("{} proxy", eligibility::READ_SCOPE);
    let (account, secret) = accounts::create_service_account(
        &db,
        "CMA eligibility",
        None,
        &scopes,
        &[],
        None,
        &creator,
    )
    .await
    .unwrap();
    let (stranger, other_secret) =
        accounts::create_service_account(&db, "Unenrolled", None, &scopes, &[], None, &creator)
            .await
            .unwrap();
    let mut config = test_app_config();
    config.recipient_eligibility_service_account_ids = vec![account.id.clone()];
    let state = test_app_state_with_config(db.clone(), config);
    let token = accounts::authenticate_client_credentials(
        &db,
        &state.config,
        &state.jwt_keys,
        &account.client_id,
        &secret,
        Some(eligibility::READ_SCOPE),
    )
    .await
    .unwrap()
    .access_token;
    let other_token = accounts::authenticate_client_credentials(
        &db,
        &state.config,
        &state.jwt_keys,
        &stranger.client_id,
        &other_secret,
        Some(eligibility::READ_SCOPE),
    )
    .await
    .unwrap()
    .access_token;
    let no_scope = accounts::authenticate_client_credentials(
        &db,
        &state.config,
        &state.jwt_keys,
        &account.client_id,
        &secret,
        Some("proxy"),
    )
    .await
    .unwrap()
    .access_token;
    let (_, router) = crate::routes::build_router_with_state(state.clone());
    let router = router.with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = reqwest::Client::new();
    let url = format!("http://{address}/api/v1{}", eligibility::ROUTE);
    let query = |subject: &str| {
        json!({"version":1, "issuer":state.config.jwt_issuer,
        "subject":subject, "purpose":"grant_recipient"})
    };
    let before = db
        .collection::<Document>("users")
        .find_one(doc! {"_id":&owner})
        .await
        .unwrap()
        .unwrap();
    let response = client
        .post(&url)
        .bearer_auth(&token)
        .json(&query(&owner))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["cache-control"], "private, no-store");
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["eligibility"], "eligible");
    assert_eq!(body["subject"], owner);
    assert_eq!(body["issuer"], state.config.jwt_issuer);
    assert_eq!(body.as_object().unwrap().len(), 7);
    assert!(
        chrono::DateTime::parse_from_rfc3339(body["valid_until"].as_str().unwrap()).unwrap()
            > chrono::DateTime::parse_from_rfc3339(body["observed_at"].as_str().unwrap()).unwrap()
    );
    assert_eq!(
        db.collection::<Document>("users")
            .find_one(doc! {"_id":&owner})
            .await
            .unwrap()
            .unwrap(),
        before
    );
    for subject in [
        Uuid::new_v4().to_string(),
        owner.to_uppercase(),
        account.id.clone(),
    ] {
        let response = client
            .post(&url)
            .bearer_auth(&token)
            .json(&query(&subject))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["eligibility"], "ineligible");
        assert_eq!(body["subject"], subject);
    }
    for change in [
        doc! {"is_active":false},
        doc! {"is_active":true,"platform_personal_deleting":true},
        doc! {"platform_personal_deleting":false,"user_type":"org"},
    ] {
        db.collection::<Document>("users")
            .update_one(doc! {"_id":&owner}, doc! {"$set":change})
            .await
            .unwrap();
        let response = client
            .post(&url)
            .bearer_auth(&token)
            .json(&query(&owner))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(
            response.json::<Value>().await.unwrap()["eligibility"],
            "ineligible"
        );
    }
    for credential in [&other_token, &no_scope] {
        let response = client
            .post(&url)
            .bearer_auth(credential)
            .json(&query(&owner))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403);
        assert!(
            response
                .json::<Value>()
                .await
                .unwrap()
                .get("eligibility")
                .is_none()
        );
    }
    let mut wrong_issuer = query(&owner);
    wrong_issuer["issuer"] = json!("https://other.example");
    assert_eq!(
        client
            .post(&url)
            .bearer_auth(&token)
            .json(&wrong_issuer)
            .send()
            .await
            .unwrap()
            .status(),
        400
    );
    // A malformed stored state cannot be asserted as definitively ineligible.
    db.collection::<Document>("users")
        .update_one(doc! {"_id":&owner}, doc! {"$set":{"is_active":"unknown"}})
        .await
        .unwrap();
    let response = client
        .post(&url)
        .bearer_auth(&token)
        .json(&query(&owner))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 503);
    assert_eq!(response.headers()["retry-after"], "1");
    let unavailable: Value = response.json().await.unwrap();
    assert_eq!(unavailable["error"], "recipient_eligibility_unavailable");
    assert_eq!(unavailable["error_code"], 13800);
    assert!(unavailable.get("eligibility").is_none());
    db.collection::<Document>("users")
        .update_one(
            doc! {"_id":&owner},
            doc! {"$set":{"is_active":true,"user_type":"person"}},
        )
        .await
        .unwrap();
    // Existing issued scope cannot survive removal from live account authority.
    db.collection::<ServiceAccount>("service_accounts")
        .update_one(
            doc! {"_id":&account.id},
            doc! {"$set":{"allowed_scopes":"proxy"}},
        )
        .await
        .unwrap();
    assert_eq!(
        client
            .post(&url)
            .bearer_auth(&token)
            .json(&query(&owner))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        db.collection::<Document>("consents")
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    server.abort();
    db.drop().await.unwrap();
}
