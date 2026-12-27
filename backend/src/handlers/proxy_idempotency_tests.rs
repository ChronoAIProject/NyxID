#[tokio::test]
async fn proxy_idempotency_key_direct_and_real_node_http() {
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::any};

    let db = crate::test_utils::connect_transaction_test_database("proxy_idempotency").await;
    let state = test_app_state(db.clone());
    let owner = Uuid::new_v4().to_string();
    db.collection::<crate::models::user::User>(USERS)
        .insert_one(test_user(&owner, UserType::Person))
        .await
        .unwrap();
    crate::test_utils::set_test_approval_preference(&db, &owner, false).await;
    let downstream = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&downstream)
        .await;
    let key = format!("{}:AbC, part-2", Uuid::new_v4());
    let other = key.to_lowercase();
    const BODY: &str = r#"{"upload": 42}"#;
    for via_node in [false, true] {
        for via_uuid in [false, true] {
            let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
            catalog.id = Uuid::new_v4().to_string();
            catalog.slug = format!("uploads-{}", Uuid::new_v4());
            catalog.base_url = downstream.uri();
            db.collection::<crate::models::downstream_service::DownstreamService>(
                "downstream_services",
            )
            .insert_one(&catalog)
            .await
            .unwrap();
            let service = insert_user_service(
                &db,
                &owner,
                &format!("submit-{}", Uuid::new_v4()),
                &downstream.uri(),
                via_uuid.then_some(catalog.id.as_str()),
            )
            .await;
            let executor = if via_node {
                let node = insert_online_node(&state, &owner, "uploads-node").await;
                db.collection::<UserService>(USER_SERVICES)
                    .update_one(doc! {"_id":&service.id}, doc! {"$set":{"node_id":&node.id}})
                    .await
                    .unwrap();
                let credentials =
                    nyxid_node_proxy_test::no_auth_credentials(&service.slug, &downstream.uri())
                        .unwrap();
                Some(
                    start_node_executor_with_credentials(
                        state.clone(),
                        &node,
                        credentials,
                        4,
                        None,
                    )
                    .await,
                )
            } else {
                None
            };
            let route = if via_uuid {
                catalog.id.clone()
            } else {
                format!("s/{}", service.slug)
            };
            let uri = format!("/api/v1/proxy/{route}/uploads/start?strict=true");
            for (names, conflict) in [
                (vec!["Idempotency-Key"], false),
                (vec!["iDeMpOTenCY-kEy"], false),
                (vec!["idempotency-key", "Idempotency-Key"], false),
                (vec!["Idempotency-Key", "idempotency-key"], true),
                (vec![], false),
            ] {
                let before = downstream.received_requests().await.unwrap().len();
                let mut request = proxy_json_request(&uri, BODY);
                request.headers_mut().remove("idempotency-key");
                for (index, name) in names.iter().enumerate() {
                    let value = if conflict && index == 1 { &other } else { &key };
                    request.headers_mut().append(
                        HeaderName::from_bytes(name.as_bytes()).unwrap(),
                        HeaderValue::from_str(value).unwrap(),
                    );
                }
                let auth = access_token_auth(&owner);
                let result = if via_uuid {
                    Box::pin(proxy_request_inner(
                        &state,
                        &auth,
                        &catalog.id,
                        "uploads/start",
                        request,
                        &mut String::new(),
                    ))
                    .await
                } else {
                    Box::pin(proxy_request_by_slug_inner(
                        &state,
                        &auth,
                        &service.slug,
                        "uploads/start",
                        request,
                        &mut String::new(),
                    ))
                    .await
                };
                let received = downstream.received_requests().await.unwrap();
                if conflict {
                    let Err(error) = result else {
                        panic!("conflicting keys must be rejected");
                    };
                    assert_eq!(error.status_code(), StatusCode::BAD_REQUEST);
                    assert!(matches!(error, AppError::ValidationError(_)));
                    assert!(!error.to_string().contains(&key));
                    assert!(!error.to_string().contains(&other));
                    assert_eq!(received.len(), before);
                    continue;
                }
                let response = result.unwrap();
                assert_eq!(response.status(), StatusCode::OK);
                to_bytes(response.into_body(), 1024).await.unwrap();
                assert_eq!(received.len(), before + 1);
                let call = &received[before];
                assert_eq!(call.method, Method::POST);
                assert_eq!(call.url.path(), "/uploads/start");
                assert_eq!(call.url.query(), Some("strict=true"));
                assert_eq!(call.body, BODY.as_bytes());
                let values = call.headers.get_all("idempotency-key");
                assert_eq!(values.iter().count(), usize::from(!names.is_empty()));
                assert!(
                    values
                        .iter()
                        .all(|value| value.as_bytes() == key.as_bytes())
                );
            }
            if let Some((executor, server)) = executor {
                executor.await.unwrap();
                server.abort();
            }
        }
    }
}

#[tokio::test]
async fn proxy_idempotency_key_survives_node_failover() {
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::any};

    let db = crate::test_utils::connect_transaction_test_database("proxy_key_failover").await;
    let state = test_app_state(db.clone());
    let owner = Uuid::new_v4().to_string();
    db.collection::<crate::models::user::User>(USERS)
        .insert_one(test_user(&owner, UserType::Person))
        .await
        .unwrap();
    crate::test_utils::set_test_approval_preference(&db, &owner, false).await;
    let downstream = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&downstream)
        .await;
    let primary = insert_online_node(&state, &owner, "primary").await;
    let fallback = insert_online_node(&state, &owner, "fallback").await;
    let service = insert_user_service(&db, &owner, "upload", &downstream.uri(), None).await;
    db.collection::<UserService>(USER_SERVICES)
        .update_one(
            doc! {"_id": &service.id},
            doc! {"$set": {"node_id": &primary.id}},
        )
        .await
        .unwrap();
    crate::services::node_service::create_binding(&db, &owner, &fallback.id, &service.id)
        .await
        .unwrap();
    let (tx, mut rx) = mpsc::channel(8);
    crate::test_utils::register_test_node_connection(&state, &primary.id, tx).await;
    let (executor, server) =
        start_node_executor(state.clone(), &fallback, &service.slug, &downstream.uri()).await;
    let manager = state.node_ws_manager.clone();
    let key = Uuid::new_v4().to_string();
    let expected = key.clone();
    let first = tokio::spawn(async move {
        let NodeOutboundMessage::Text(message) = rx.recv().await.unwrap() else {
            panic!("expected a proxy request");
        };
        let frame: serde_json::Value = serde_json::from_str(&message).unwrap();
        assert!(frame["headers"]["idempotency-key"].as_str() == Some(expected.as_str()));
        manager.deliver_proxy_error(
            &primary.id,
            frame["request_id"].as_str().unwrap(),
            "credential missing",
            502,
            true,
            Some("credential_missing"),
        );
    });
    let mut request = proxy_json_request("/api/v1/proxy/s/upload/start", "{}");
    request
        .headers_mut()
        .insert("idempotency-key", key.parse().unwrap());
    let response = Box::pin(proxy_request_by_slug_inner(
        &state,
        &access_token_auth(&owner),
        &service.slug,
        "start",
        request,
        &mut String::new(),
    ))
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    to_bytes(response.into_body(), 1024).await.unwrap();
    first.await.unwrap();
    executor.await.unwrap();
    server.abort();
    let calls = downstream.received_requests().await.unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, Method::POST);
    assert_eq!(calls[0].url.path(), "/start");
    assert_eq!(calls[0].body, b"{}");
    let values = calls[0].headers.get_all("idempotency-key");
    assert_eq!(values.iter().count(), 1);
    assert!(
        values
            .iter()
            .all(|value| value.as_bytes() == key.as_bytes())
    );
}
