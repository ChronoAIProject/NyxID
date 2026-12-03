use super::*;
use futures::TryStreamExt;

#[tokio::test]
async fn credit_holds_mounted_llm_capacity_refusal_creates_zero_meter_rows() {
    let db = crate::test_utils::connect_transaction_test_database("credit_holds_llm_429").await;
    create_usage_index(&db).await;
    insert_fresh_rates(&db).await;
    let owner = insert_owner(&db).await;
    set_billing_fixture_approval_required(&db, &owner, false).await;
    let (base, downstream) = start_billing_downstream().await;
    let mut service = insert_llm_route_service(&db, &owner, &base).await;
    service.concurrency_policy = Some(
        crate::models::service_concurrency::ServiceConcurrencyPolicy {
            service_id: service.id.clone(),
            default_limit: Some(1),
            users: vec![],
            orgs: vec![],
        },
    );
    db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .replace_one(doc! {"_id":&service.id}, &service)
        .await
        .unwrap();
    crate::services::service_concurrency_service::ensure_indexes(&db)
        .await
        .unwrap();
    let lease = crate::services::service_concurrency_service::acquire(&db, &service, &owner)
        .await
        .unwrap();
    let state = billing_route_state(db.clone(), Arc::new(FakeLago::default()), 100);
    let token = route_access_token(&state, &owner);
    let (_, private) = crate::routes::build_router();
    let app = private.with_state(state);
    for path in [
        "/api/v1/llm/deepseek/v1/chat/completions",
        "/api/v1/llm/gateway/v1/chat/completions",
    ] {
        let request = route_request(
            Method::POST,
            path,
            &token,
            Body::from(
                r#"{"model":"deepseek-chat","messages":[{"role":"user","content":"hello"}],"max_tokens":64}"#,
            ),
        );
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS, "{path}");
        assert_eq!(
            db.collection::<UsageMeterRow>(USAGE_METER)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0,
            "capacity refusal must precede billing.open at {path}"
        );
    }
    drop(lease);
    downstream.abort();
    db.drop().await.unwrap();
}

#[tokio::test]
async fn credit_holds_mounted_llm_and_proxy_transport_failure_release_on_live_replica() {
    let db = crate::test_utils::connect_transaction_test_database("credit_holds_http_exit").await;
    create_usage_index(&db).await;
    db.collection::<bson::Document>(USAGE_METER)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"billing_request_id":1})
                .build(),
        )
        .await
        .unwrap();
    insert_fresh_rates(&db).await;
    let owner = insert_owner(&db).await;
    set_billing_fixture_approval_required(&db, &owner, false).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let mut catalog = insert_llm_route_service(&db, &owner, &base).await;
    catalog.billing = Some(ServiceBilling {
        platform_billable: true,
        platform_charge_nyxid_credentials_only: false,
        platform_metric: Some(BillingMetric::Tokens),
        ..Default::default()
    });
    db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .replace_one(doc! {"_id":&catalog.id}, &catalog)
        .await
        .unwrap();
    let state = billing_route_state(db.clone(), Arc::new(FakeLago::default()), 100);
    crate::services::security_readiness_service::ready_test_replica(&db).await;
    let token = route_access_token(&state, &owner);
    let (_, private) = crate::routes::build_router();
    let app = private.with_state(state);
    for (index, path) in [
        "/api/v1/llm/deepseek/v1/chat/completions",
        "/api/v1/llm/gateway/v1/chat/completions",
        "/api/v1/proxy/s/billing-llm-route/v1/chat/completions",
    ]
    .into_iter()
    .enumerate()
    {
        let response = app.clone().oneshot(route_request(Method::POST, path, &token,
            Body::from(r#"{"model":"deepseek-chat","messages":[{"role":"user","content":"hello"}],"max_tokens":64}"#))).await.unwrap();
        assert!(
            response.status().is_server_error(),
            "{path}: {}",
            response.status()
        );
        let _ = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let rows: Vec<UsageMeterRow> = db
                    .collection(USAGE_METER)
                    .find(doc! {})
                    .await
                    .unwrap()
                    .try_collect()
                    .await
                    .unwrap();
                if rows.len() == index + 1
                    && rows.iter().all(|r| r.released && r.quantity == Some(0))
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("mounted failed transport must finish its ordinary task hold");
        assert_eq!(db.collection::<bson::Document>("audit_log").count_documents(doc! {"event_type":"billing_unknown_request_ended", "event_data.exit_cause":"owner_task_exited"}).await.unwrap(), index as u64 + 1);
    }
    crate::services::security_readiness_service::stop_test_replica(&db).await;
    db.drop().await.unwrap();
}

#[tokio::test]
async fn credit_holds_mounted_proxy_requests_platform_bounds_token_resale() {
    use crate::models::credits::Credits;
    use crate::models::downstream_service::{PlatformKeyAudience, PlatformKeyConfig};
    use crate::models::usage_meter::BillingLayer;
    use crate::services::catalog_credential_record_service as credential_record;

    let db =
        crate::test_utils::connect_transaction_test_database("credit_holds_proxy_resale").await;
    create_usage_index(&db).await;
    insert_fresh_rates(&db).await;
    db.collection::<BillingRateCache>(BILLING_RATE_CACHE)
        .insert_one(rate("resale_tokens", Utc::now()))
        .await
        .unwrap();
    let owner = insert_owner(&db).await;
    set_billing_fixture_approval_required(&db, &owner, false).await;
    let mut config = test_app_config();
    config.billing_enabled = true;
    config.billing_resale_enabled = true;
    config.billing_default_overdraft_cap_credits = 0;
    let mut state = test_app_state_with_config(db.clone(), config.clone());
    state.billing = Arc::new(BillingService::new_with_lago(
        db.clone(),
        Arc::new(config),
        Arc::new(FakeLago::with_wallet_balance(Credits::from_whole(64))),
    ));
    let sends = Arc::new(AtomicUsize::new(0));
    let observed = sends.clone();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let upstream = Router::new().fallback(any(move |request: Request<Body>| {
        let observed = observed.clone();
        async move {
            observed.fetch_add(1, Ordering::SeqCst);
            assert_eq!(request.headers()["authorization"], "Bearer resale-fixture");
            Json(serde_json::json!({"choices":[],"usage":{"prompt_tokens":2,"completion_tokens":1,"total_tokens":3}}))
        }
    }));
    let downstream = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
    catalog.id = Uuid::new_v4().to_string();
    catalog.slug = "resale-bounded".into();
    catalog.base_url = base.clone();
    catalog.auth_method = "bearer".into();
    catalog.platform_key = Some(PlatformKeyConfig {
        enabled: true,
        audience: PlatformKeyAudience::Public,
        ..Default::default()
    });
    catalog.credential_encrypted = credential_record::encrypt(
        &state.encryption_keys,
        &catalog.id,
        &catalog.created_by,
        b"resale-fixture",
    )
    .await
    .unwrap();
    catalog.secret_context_versions =
        credential_record::initial_versions(&state.encryption_keys, true);
    catalog.billing = Some(ServiceBilling {
        platform_billable: true,
        platform_metric: Some(BillingMetric::Requests),
        resale_billable: true,
        resale_metric: BillingMetric::Tokens,
        lago_resale_metric_code: Some("resale_tokens".into()),
        ..Default::default()
    });
    db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .insert_one(&catalog)
        .await
        .unwrap();
    let connection =
        insert_route_service(&db, &owner, &catalog.slug, &base, Some(&catalog.id), None).await;
    db.collection::<UserService>(USER_SERVICES)
        .update_one(
            doc! {"_id":&connection.id},
            doc! {"$set":{"credential_binding":"platform"}},
        )
        .await
        .unwrap();
    let token = route_access_token(&state, &owner);
    let (_, private) = crate::routes::build_router();
    let app = private.with_state(state);
    let path = "/api/v1/proxy/s/resale-bounded/v1/chat/completions";
    let refused = app
        .clone()
        .oneshot(route_request(
            Method::POST,
            path,
            &token,
            Body::from(r#"{"model":"test","messages":[],"max_tokens":4096}"#),
        ))
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::PAYMENT_REQUIRED);
    let error: serde_json::Value =
        serde_json::from_slice(&to_bytes(refused.into_body(), usize::MAX).await.unwrap()).unwrap();
    assert_eq!(error["error"], "insufficient_credits");
    assert_eq!(sends.load(Ordering::SeqCst), 0);
    assert_eq!(
        db.collection::<UsageMeterRow>(USAGE_METER)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    assert_eq!(wallet(&db, &owner).await.reserved_credits, Credits::ZERO);

    let body = r#"{"model":"test","messages":[],"max_tokens":1}"#;
    let accepted = app
        .oneshot(route_request(Method::POST, path, &token, Body::from(body)))
        .await
        .unwrap();
    assert_eq!(accepted.status(), StatusCode::OK);
    let _ = to_bytes(accepted.into_body(), usize::MAX).await.unwrap();
    let rows = wait_for_charged_usage(&db, doc! {}, 2).await;
    assert_eq!(sends.load(Ordering::SeqCst), 1);
    let resale = rows
        .iter()
        .find(|row| row.layer == BillingLayer::Resale)
        .unwrap();
    assert_eq!(resale.credential_class, CredentialClass::NyxidManagedMaster);
    assert_eq!(resale.metric, BillingMetric::Tokens);
    assert_eq!(resale.quantity, Some(3));
    assert_eq!(
        resale.funding.as_ref().unwrap().reserved_quantity,
        Some((body.len() as i64 + 3) / 4 + 1)
    );
    let platform = rows
        .iter()
        .find(|row| row.layer == BillingLayer::Platform)
        .unwrap();
    assert_eq!(platform.metric, BillingMetric::Requests);
    assert_eq!(platform.quantity, Some(1));
    assert_eq!(
        platform.funding.as_ref().unwrap().reserved_quantity,
        Some(1)
    );
    downstream.abort();
    db.drop().await.unwrap();
}
