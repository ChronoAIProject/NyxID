use super::*;
use crate::models::{session::Session, user::UserType};
use crate::test_utils::{connect_test_database, test_app_state, test_user};
use mongodb::bson::doc;
use serde_json::{Value, json};

async fn exercise(keep: bool, mfa: bool, app: bool) {
    exercise_with_recovery(keep, mfa, app, false).await;
}

async fn exercise_with_recovery(keep: bool, mfa: bool, app: bool, recovery: bool) {
    exercise_identity(keep, mfa, app, recovery, false, false).await;
}

async fn exercise_identity(
    keep: bool,
    mfa: bool,
    app: bool,
    recovery: bool,
    social: bool,
    restricted: bool,
) {
    use crate::services::billing::schedules::eligibility::tests::{
        assert_login_credits, login_test_schedule,
    };
    crate::test_utils::init_test_audit_chain_hmac_key();
    let Some(db) = connect_test_database("request_only_identity").await else {
        return;
    };
    let state = test_app_state(db.clone());
    crate::services::role_service::seed_system_roles(&db)
        .await
        .unwrap();
    let actor_id = uuid::Uuid::new_v4().to_string();
    let mut actor = test_user(&actor_id, UserType::Person);
    actor.profile_config.security.skip_mfa_for_approved_sign_ins = false;
    let password = format!("Test-1!{}", uuid::Uuid::new_v4());
    actor.password_hash = Some(crate::crypto::password::hash_password(&password).unwrap());
    let email = actor.email.clone();
    db.collection::<User>(crate::models::user::COLLECTION_NAME)
        .insert_one(actor)
        .await
        .unwrap();
    let mut recovery_code = None;
    let totp = if mfa {
        let setup = mfa_service::setup_totp(&db, &state.encryption_keys, &actor_id, &email)
            .await
            .unwrap();
        let totp = totp_rs::Totp::from_url(setup.qr_code_url).unwrap();
        let codes = mfa_service::verify_totp_setup(
            &db,
            &state.encryption_keys,
            &setup.factor_id,
            &actor_id,
            &totp.generate_current().to_string(),
            None,
            None,
        )
        .await
        .unwrap();
        recovery_code = codes.first().cloned();
        db.collection::<User>(crate::models::user::COLLECTION_NAME)
            .update_one(
                doc! {"_id": &actor_id},
                doc! {"$set": {"mfa_enabled": true}},
            )
            .await
            .unwrap();
        Some(totp)
    } else {
        None
    };
    let schedule = login_test_schedule(&db).await;
    let request = device::initiate_v2(
        &db,
        state.auth_device_hmac_key.as_slice(),
        Default::default(),
        true,
    )
    .await
    .unwrap();
    let origin = state.config.frontend_url.clone();
    let (_, router) = crate::routes::build_router();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
    let handler_state = state.clone();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            router
                .with_state(handler_state)
                .into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    let client = reqwest::Client::new();
    let begun = client
        .post(format!("{base}/auth/approval"))
        .header("Origin", &origin)
        .json(&json!({"flow":"device", "user_code":request.user_code, "keep_signed_in":keep}))
        .send()
        .await
        .unwrap();
    assert_eq!(begun.status(), StatusCode::OK);
    let cookie = begun.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let begun: Value = begun.json().await.unwrap();
    let id = begun["id"].as_str().unwrap();
    let approval = format!("{base}/auth/approval/{id}");
    let premature = client
        .post(format!("{approval}/approve"))
        .header("Origin", &origin)
        .header("Cookie", &cookie)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(premature.status(), StatusCode::UNAUTHORIZED);
    let wrong_cookie = client.get(&approval).send().await.unwrap();
    assert_eq!(wrong_cookie.status(), StatusCode::UNAUTHORIZED);
    let cross_site = client
        .post(format!("{approval}/password"))
        .header("Origin", "https://untrusted.example")
        .header("Cookie", &cookie)
        .json(&json!({"email":email, "password":password}))
        .send()
        .await
        .unwrap();
    assert_eq!(cross_site.status(), StatusCode::FORBIDDEN);
    let mut signed = if app {
        crate::test_utils::ensure_rate_window_headroom(
            std::time::Duration::from_secs(60),
            std::time::Duration::from_secs(20),
        )
        .await;
        let app_request = client
            .post(format!("{approval}/app"))
            .header("Origin", &origin)
            .header("Cookie", &cookie)
            .json(&json!({"client_label": "NyxID app identity verification"}))
            .send()
            .await
            .unwrap();
        assert_eq!(app_request.status(), StatusCode::OK);
        let app_request: Value = app_request.json().await.unwrap();
        assert_eq!(
            device::normalize_user_code(app_request["user_code"].as_str().unwrap())
                .unwrap()
                .len(),
            8
        );
        let app_poll = format!("{approval}/app/poll");
        let wrong_request = client
            .post(&app_poll)
            .header("Origin", &origin)
            .header("Cookie", &cookie)
            .json(&json!({"device_code": request.device_code}))
            .send()
            .await
            .unwrap();
        assert_eq!(wrong_request.status(), StatusCode::NOT_FOUND);
        for _ in 0..12 {
            let pending = client
                .post(&app_poll)
                .header("Origin", &origin)
                .header("Cookie", &cookie)
                .json(&json!({"device_code": app_request["device_code"]}))
                .send()
                .await
                .unwrap();
            assert_eq!(pending.status(), StatusCode::BAD_REQUEST);
            let pending: Value = pending.json().await.unwrap();
            assert_eq!(pending["error_code"], 11202);
        }
        let proof = client
            .post(&app_poll)
            .header("Origin", &origin)
            .json(&json!({"device_code": app_request["device_code"]}))
            .send()
            .await
            .unwrap();
        assert_eq!(proof.status(), StatusCode::UNAUTHORIZED);
        let state = test_app_state(db.clone());
        assert!(matches!(
            device::approve(
                &db,
                &state.config,
                &state.jwt_keys,
                &state.encryption_keys,
                state.auth_device_hmac_key.as_slice(),
                device::ApproveInput {
                    user_id: actor_id.clone(),
                    user_code: app_request["user_code"].as_str().unwrap().into(),
                    approver_ip: None,
                    approver_user_agent: None,
                },
                crate::services::session_authority::DerivedMfaAuthority::new(mfa, false),
            )
            .await,
            Err(AppError::MfaStepUpRequired)
        ));
        device::approve(
            &db,
            &state.config,
            &state.jwt_keys,
            &state.encryption_keys,
            state.auth_device_hmac_key.as_slice(),
            device::ApproveInput {
                user_id: actor_id.clone(),
                user_code: app_request["user_code"].as_str().unwrap().into(),
                approver_ip: None,
                approver_user_agent: None,
            },
            crate::services::session_authority::DerivedMfaAuthority::new(mfa, true),
        )
        .await
        .unwrap();
        let app_filter = doc! {"device_code_hmac": device::hmac_hex(
        state.auth_device_hmac_key.as_slice(),
        app_request["device_code"].as_str().unwrap().as_bytes())};
        let app_codes = db.collection::<crate::models::auth_device_code::AuthDeviceCode>(
            crate::models::auth_device_code::COLLECTION_NAME,
        );
        app_codes
            .update_one(
                app_filter.clone(),
                doc! {"$set": {"approved_session_id": "legacy-session"}},
            )
            .await
            .unwrap();
        let old_delivery = client
            .post(&app_poll)
            .header("Origin", &origin)
            .header("Cookie", &cookie)
            .json(&json!({"device_code": app_request["device_code"]}))
            .send()
            .await
            .unwrap();
        assert_eq!(old_delivery.status(), StatusCode::UNAUTHORIZED);
        let unchanged = app_codes
            .find_one(app_filter.clone())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            unchanged.status,
            crate::models::auth_device_code::AuthDeviceCodeStatus::Approved
        );
        app_codes
            .update_one(
                app_filter.clone(),
                doc! {"$unset": {"approved_session_id": "", "mfa_assured": ""}},
            )
            .await
            .unwrap();
        let unassured_delivery = client
            .post(&app_poll)
            .header("Origin", &origin)
            .header("Cookie", &cookie)
            .json(&json!({"device_code": app_request["device_code"]}))
            .send()
            .await
            .unwrap();
        assert_eq!(unassured_delivery.status(), StatusCode::UNAUTHORIZED);
        app_codes
            .update_one(app_filter, doc! {"$set": {"mfa_assured": true}})
            .await
            .unwrap();
        let another_id = uuid::Uuid::new_v4().to_string();
        db.collection::<User>(crate::models::user::COLLECTION_NAME)
            .insert_one(test_user(&another_id, UserType::Person))
            .await
            .unwrap();
        let approvals = db.collection::<crate::models::login_approval::LoginApproval>(
            crate::models::login_approval::COLLECTION_NAME,
        );
        approvals
            .update_one(doc! {"_id": id}, doc! {"$set": {"user_id": &another_id}})
            .await
            .unwrap();
        let cross_account = client
            .post(&app_poll)
            .header("Origin", &origin)
            .header("Cookie", &cookie)
            .json(&json!({"device_code": app_request["device_code"]}))
            .send()
            .await
            .unwrap();
        assert_eq!(cross_account.status(), StatusCode::UNAUTHORIZED);
        approvals
            .update_one(doc! {"_id": id}, doc! {"$set": {"user_id": null}})
            .await
            .unwrap();
        assert_eq!(
            db.collection::<Session>("sessions")
                .count_documents(doc! {"user_id": &actor_id})
                .await
                .unwrap(),
            0
        );
        assert!(matches!(
            device::poll_and_claim(
                &db,
                state.auth_device_hmac_key.as_slice(),
                app_request["device_code"].as_str().unwrap()
            )
            .await,
            Err(AppError::AuthDeviceCodeNotFound)
        ));
        client
            .post(&app_poll)
            .header("Origin", &origin)
            .header("Cookie", &cookie)
            .json(&json!({"device_code": app_request["device_code"]}))
            .send()
            .await
            .unwrap()
    } else if social {
        let secret = cookie.split_once('=').unwrap().1;
        let row = service::load(&db, state.auth_device_hmac_key.as_slice(), id, secret)
            .await
            .unwrap();
        let csrf = format!("approval:{id}:social-state");
        service::bind_social(&db, &row, &csrf).await.unwrap();
        let actor = db
            .collection::<User>(crate::models::user::COLLECTION_NAME)
            .find_one(doc! {"_id": &actor_id})
            .await
            .unwrap()
            .unwrap();
        let (_, headers, _) = social_complete(
            &state,
            &csrf,
            &actor,
            &HeaderMap::new(),
            "127.0.0.1:1234".parse().unwrap(),
        )
        .await
        .unwrap();
        assert!(!headers.contains_key(header::SET_COOKIE));
        client
            .get(&approval)
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap()
    } else {
        client
            .post(format!("{approval}/password"))
            .header("Origin", &origin)
            .header("Cookie", &cookie)
            .json(&json!({"email":email, "password":password, "client":"token"}))
            .send()
            .await
            .unwrap()
    };
    assert_eq!(signed.status(), StatusCode::OK);
    if !app && let Some(totp) = totp {
        assert!(signed.headers().get(header::SET_COOKIE).is_none());
        let pending: Value = signed.json().await.unwrap();
        assert_eq!(pending["verified"], false);
        assert_eq!(pending["mfa_required"], true);
        assert_eq!(
            db.collection::<Session>("sessions")
                .count_documents(doc! {"user_id": &actor_id})
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            client
                .get(format!("{approval}/inventory"))
                .header("Cookie", &cookie)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let invalid = client
            .post(format!("{approval}/mfa"))
            .header("Origin", &origin)
            .header("Cookie", &cookie)
            .json(&json!({"code":"invalid"}))
            .send()
            .await
            .unwrap();
        assert_eq!(invalid.status(), StatusCode::UNAUTHORIZED);
        signed = client
            .post(format!("{approval}/mfa"))
            .header("Origin", &origin)
            .header("Cookie", &cookie)
            .json(&json!({"code": if recovery { recovery_code.clone().unwrap() } else { totp.generate((chrono::Utc::now().timestamp() as u64 / 30 + 1) * 30).to_string() }}))
            .send()
            .await
            .unwrap();
        assert_eq!(signed.status(), StatusCode::OK);
    }
    let session_cookie = signed
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with("nyx_session="))
        .map(|v| v.split(';').next().unwrap().to_string());
    assert_eq!(session_cookie.is_some(), keep);
    assert_login_credits(&db, &schedule, &actor_id, keep).await;
    let signed: Value = signed.json().await.unwrap();
    assert_eq!(signed["verified"], true);
    assert_eq!(signed["mfa_required"], false);
    assert!(signed.get("access_token").is_none());
    let expected_method = if app {
        "app"
    } else if mfa {
        "password_mfa"
    } else if social {
        "social"
    } else {
        "password"
    };
    let mut audit = None;
    for _ in 0..100 {
        audit = db
            .collection::<crate::models::audit_log::AuditLog>(
                crate::models::audit_log::COLLECTION_NAME,
            )
            .find_one(doc! {"event_type": "login_request_identity_verified", "user_id": &actor_id})
            .await
            .unwrap();
        if audit.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let metadata = audit
        .expect("identity verification audit")
        .event_data
        .unwrap();
    assert_eq!(metadata["method"], expected_method);
    assert_eq!(metadata["mfa_verified"], app || mfa);
    assert_eq!(
        db.collection::<Session>("sessions")
            .count_documents(doc! {"user_id": &actor_id})
            .await
            .unwrap(),
        u64::from(keep)
    );
    let cookie = session_cookie.map_or(cookie.clone(), |s| format!("{cookie}; {s}"));
    let account = client
        .get(format!("{base}/users/me"))
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(
        account.status(),
        if keep {
            StatusCode::OK
        } else {
            StatusCode::UNAUTHORIZED
        }
    );
    if social || restricted {
        let approved = client
            .post(format!("{approval}/approve"))
            .header("Origin", &origin)
            .header("Cookie", &cookie)
            .json(&if restricted {
                json!({"selection": {"kind": "new", "name": "MFA proof key", "scopes": "proxy"}})
            } else {
                json!({})
            })
            .send()
            .await
            .unwrap();
        assert_eq!(approved.status(), StatusCode::OK);
        assert!(
            approved
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .any(|value| {
                    let value = value.to_str().unwrap();
                    value.starts_with(&format!("{}=;", cookie_name(id)))
                        && value.contains("Max-Age=0")
                })
        );
        let delivered = client
            .post(format!("{base}/auth/device/v2/poll"))
            .json(&json!({"device_code": request.device_code}))
            .send()
            .await
            .unwrap();
        assert_eq!(delivered.status(), StatusCode::OK);
        let tokens: Value = delivered.json().await.unwrap();
        if restricted {
            assert_eq!(tokens["auth_kind"], "agent_key");
            assert!(tokens.get("access_token").is_none());
            assert_eq!(
                db.collection::<bson::Document>(
                    crate::models::auth_device_code::V2_COLLECTION_NAME
                )
                .count_documents(
                    doc! {"approved_user_id": &actor_id, "mfa_assured": true, "status": "delivered"}
                )
                .await
                .unwrap(),
                1
            );
            assert_eq!(
                db.collection::<Session>("sessions")
                    .count_documents(doc! {"user_id": &actor_id})
                    .await
                    .unwrap(),
                u64::from(keep)
            );
            server.abort();
            return;
        }
        let account = client
            .get(format!("{base}/users/me"))
            .bearer_auth(tokens["access_token"].as_str().unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(account.status(), StatusCode::OK);
        assert_eq!(
            db.collection::<Session>("sessions")
                .count_documents(doc! {"user_id": &actor_id, "mfa_assured": true})
                .await
                .unwrap(),
            1 + u64::from(keep)
        );
        server.abort();
        return;
    }
    let denied = client
        .post(format!("{approval}/deny"))
        .header("Origin", &origin)
        .header("Cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(denied.status(), StatusCode::OK);
    assert!(
        denied
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .any(|value| {
                let value = value.to_str().unwrap();
                value.starts_with(&format!("{}=;", cookie_name(id))) && value.contains("Max-Age=0")
            })
    );
    assert_eq!(
        client
            .get(&approval)
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let replay = client
        .post(format!("{approval}/approve"))
        .header("Origin", &origin)
        .header("Cookie", &cookie)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        client
            .get(format!("{base}/users/me"))
            .header("Cookie", &cookie)
            .send()
            .await
            .unwrap()
            .status(),
        if keep {
            StatusCode::OK
        } else {
            StatusCode::UNAUTHORIZED
        }
    );
    server.abort();
}

#[tokio::test]
async fn request_only_proof_never_becomes_an_account_session() {
    exercise(false, false, false).await;
}

#[tokio::test]
async fn persistent_choice_keeps_browser_signed_in_after_decision() {
    exercise(true, false, false).await;
}

#[tokio::test]
async fn request_only_mfa_is_required_before_authorization() {
    exercise(false, true, false).await;
}

#[tokio::test]
async fn persistent_mfa_creates_session_only_after_second_factor() {
    exercise(true, true, false).await;
}

#[tokio::test]
async fn app_identity_creates_no_session_or_extra_mfa_challenge_for_request_only_verification() {
    exercise(false, true, true).await;
}

#[tokio::test]
async fn app_identity_creates_a_browser_session_only_for_the_persistent_choice() {
    exercise(true, true, true).await;
}

#[tokio::test]
async fn social_completion_is_request_bound_and_cannot_replay_or_revive_cancelled_context() {
    let Some(db) = connect_test_database("approval_social").await else {
        return;
    };
    let state = test_app_state(db.clone());
    let mut actor = test_user(&uuid::Uuid::new_v4().to_string(), UserType::Person);
    actor.mfa_enabled = true;
    db.collection::<User>(crate::models::user::COLLECTION_NAME)
        .insert_one(&actor)
        .await
        .unwrap();
    let request = device::initiate_v2(
        &db,
        state.auth_device_hmac_key.as_slice(),
        Default::default(),
        true,
    )
    .await
    .unwrap();
    let (row, secret) = service::begin(
        &db,
        state.auth_device_hmac_key.as_slice(),
        LoginFlow::Device,
        &request.user_code,
        false,
    )
    .await
    .unwrap();
    let csrf = format!("approval:{}:random-state", row.id);
    service::bind_social(&db, &row, &csrf).await.unwrap();
    let result = social_complete(
        &state,
        &csrf,
        &actor,
        &HeaderMap::new(),
        "127.0.0.1:1234".parse().unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(result.0, StatusCode::FOUND);
    assert!(result.1.get(header::SET_COOKIE).is_none());
    let target = url::Url::parse(result.1[header::LOCATION].to_str().unwrap()).unwrap();
    assert_eq!(target.path(), "/login/device");
    assert_eq!(target.query_pairs().count(), 1);
    assert_eq!(
        db.collection::<Session>("sessions")
            .count_documents(doc! {"user_id": &actor.id})
            .await
            .unwrap(),
        0
    );
    let verified = service::load(&db, state.auth_device_hmac_key.as_slice(), &row.id, &secret)
        .await
        .unwrap();
    assert!(!verified.verified);
    assert!(!verified.mfa_verified);
    assert!(response(&state, &verified).await.unwrap().mfa_required);
    assert!(
        social_complete(
            &state,
            &csrf,
            &actor,
            &HeaderMap::new(),
            "127.0.0.1:1234".parse().unwrap()
        )
        .await
        .is_err()
    );
    let (other, _) = service::begin(
        &db,
        state.auth_device_hmac_key.as_slice(),
        LoginFlow::Device,
        &request.user_code,
        false,
    )
    .await
    .unwrap();
    assert!(
        service::load(
            &db,
            state.auth_device_hmac_key.as_slice(),
            &other.id,
            &secret
        )
        .await
        .is_err()
    );
    let csrf = format!("approval:{}:cancelled-state", other.id);
    service::bind_social(&db, &other, &csrf).await.unwrap();
    service::close(&db, &other).await.unwrap();
    assert!(
        social_complete(
            &state,
            &csrf,
            &actor,
            &HeaderMap::new(),
            "127.0.0.1:1234".parse().unwrap()
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn recovery_continues_request_only_browser_approval() {
    exercise_with_recovery(false, true, false, true).await;
}
#[tokio::test]
async fn recovery_continues_persistent_browser_approval() {
    exercise_with_recovery(true, true, false, true).await;
}

#[tokio::test]
async fn social_mfa_request_only_requires_second_factor_then_explicit_approval() {
    exercise_identity(false, true, false, true, true, false).await;
}

#[tokio::test]
async fn social_mfa_keep_signed_in_assures_browser_and_approved_session() {
    exercise_identity(true, true, false, true, true, false).await;
}

#[tokio::test]
async fn request_only_mfa_proof_authorizes_selected_device_agent_key() {
    Box::pin(exercise_identity(false, true, false, true, false, true)).await;
}

#[tokio::test]
async fn persistent_mfa_proof_authorizes_selected_device_agent_key() {
    Box::pin(exercise_identity(true, true, false, true, false, true)).await;
}
