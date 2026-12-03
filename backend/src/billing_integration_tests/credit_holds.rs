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
