use super::*;
use crate::{
    billing_integration_tests::{FakeLago, billing_service, create_usage_index, rate},
    handlers::{
        assistant_platform_models::tests as bridge, proxy::nyxbot_readiness_tests as proxy,
    },
    models::{
        downstream_service::DownstreamService,
        service_billing::{BillingMetric, ServiceBilling},
    },
    services::{
        assistant_agent_credential_service as credentials, billing, feature_flag_service as flags,
        platform_model_execution as execution, security_readiness_service as readiness,
    },
    test_utils::test_auth_user,
};
use tower::ServiceExt;

async fn bill(state: &mut AppState, org: &str, balance: i64) {
    let db = &state.db.clone();
    state.billing = Arc::new(billing_service(db, Arc::new(FakeLago::default()), 0));
    create_usage_index(db).await;
    billing::workspace_wallet(db, org, balance).await;
    for metric in [BillingMetric::Requests, BillingMetric::Tokens] {
        db.collection("billing_rate_cache")
            .insert_one(rate(
                billing::meter::platform_metric_code(metric),
                Utc::now(),
            ))
            .await
            .unwrap();
    }
}

async fn price(db: &Database, slug: &str) {
    let price = ServiceBilling {
        platform_billable: true,
        platform_charge_nyxid_credentials_only: false,
        ..Default::default()
    };
    db.collection::<Document>("downstream_services")
        .update_one(
            doc! {"slug":slug},
            doc! {"$set":{"billing":bson::to_document(&price).unwrap()}},
        )
        .await
        .unwrap();
}

pub(in crate::services::guild) async fn publish(
    state: &AppState,
    actor: &str,
    agent: &str,
) -> AppResult<()> {
    publish_with_mode(state, actor, agent, "ask_every_time").await
}

async fn publish_with_mode(
    state: &AppState,
    actor: &str,
    agent: &str,
    mode: &str,
) -> AppResult<()> {
    let runtime = &state.guild.as_ref().unwrap().runtime_id;
    guild::organization::configure(runtime);
    let auth = test_auth_user(actor);
    let policy = registration::get(&state.db, &auth, agent)
        .await?
        .organization
        .unwrap();
    let choice=serde_json::from_value(json!({"workspace_id":id("wsp"),"generation":1,"access":"workspace","organization":{
        "version":policy.version,"mode":mode,"confirm_publication":true,"confirm_restricted_chat":true
    }})).unwrap();
    registration::update(state, &auth, agent, Some(choice)).await?;
    assert!(guild::sync::one(state, runtime).await?);
    Ok(())
}

async fn install_platform(state: &AppState, org: &str) -> String {
    use crate::models::platform_model::*;
    let (mut plan, _) =
        execution::tests::install(state, execution::adapters::Native::Responses, false).await;
    use crate::models::{
        billing_rate_cache::BillingRateCache,
        platform_model_tariff::{COLLECTION_NAME as TARIFFS, ModelTariff},
    };
    let mut tariff = state
        .db
        .collection::<ModelTariff>(TARIFFS)
        .find_one(doc! {"model_id":&plan.model.id})
        .await
        .unwrap()
        .unwrap();
    for component in &mut tariff.components {
        component.explicit_free = false;
        component.credits_per_unit = "0.001000001".into();
        let code = &component.lago_metric_code;
        state
            .db
            .collection::<BillingRateCache>("billing_rate_cache")
            .insert_one(BillingRateCache {
                id: BillingRateCache::cache_id(code, None),
                lago_metric_code: code.clone(),
                model: None,
                credits_per_unit_micros: 1000,
                credits_per_unit_pico: Some(1_000_001_000),
                retired_at: None,
                synced_at: Utc::now(),
            })
            .await
            .unwrap();
    }
    billing::model_tariffs::validate(&mut tariff, &plan.offering.slug).unwrap();
    state
        .db
        .collection::<ModelTariff>(TARIFFS)
        .replace_one(doc! {"_id":&tariff.id}, tariff)
        .await
        .unwrap();
    let routes = RoutingRevision {
        id: Uuid::new_v4().to_string(),
        model_id: plan.model.id.clone(),
        model_revision: 1,
        routes: plan.test_routes(),
        created_at: Utc::now(),
    };
    plan.model.routing_revision_id = Some(routes.id.clone());
    plan.model.entitlements = Entitlements {
        all_people: false,
        rules: vec![EntitlementRule {
            subject_kind: SubjectKind::Org,
            subject_id: org.to_owned(),
            effect: Effect::Allow,
        }],
    };
    let db = &state.db;
    db.collection(ROUTING_COLLECTION)
        .insert_one(routes)
        .await
        .unwrap();
    db.collection::<PlatformModel>(COLLECTION_NAME)
        .insert_one(&plan.model)
        .await
        .unwrap();
    db.collection::<Document>("feature_flag_overrides").insert_one(doc!{"_id":"models","flag_key":crate::services::platform_model_service::FLAG,"target_kind":"global","enabled":true,"created_at":DateTime::now(),"updated_at":DateTime::now(),"updated_by":"test"}).await.unwrap();
    db.collection::<Document>("assistant_agents").update_one(doc!{"user_id":org},doc!{"$set":{"model":&plan.model.public_id,"model_choice":&plan.model.public_id,"grants.platform_service_ids":[&plan.offering.id]}}).await.unwrap();
    assert!(
        crate::services::platform_model_service::authorized_model(db, org, &plan.model.public_id)
            .await
            .is_err()
    );
    plan.offering.id
}

#[derive(Clone, Copy)]
enum Route {
    Default,
    Compact,
    AutoConnected,
    Connection,
    Platform,
}

async fn finish(state: &AppState, row: &Run, thread: &AssistantConversation) {
    let db = &state.db;
    let result = engine::TurnResult {
        text: "Done".into(),
        session_id: None,
        response_id: None,
        error: None,
    };
    Box::pin(engine::finish_turn(
        db,
        thread,
        &thread.credential_api_key_id,
        &Uuid::new_v4().to_string(),
        &result,
    ))
    .await
    .unwrap();
    let row = store::owned(db, row).await.unwrap();
    assert_eq!(row.phase, "settled");
    Box::pin(remote::settle(state, db, &row, None))
        .await
        .unwrap();
}

async fn execute(route: Route, permissions: bool) {
    Box::pin(execute_turn(route, permissions, None)).await
}

async fn execute_turn(route: Route, permissions: bool, late: Option<bool>) {
    let (mut state, org, stub, server) = organization::fixture().await;
    let db = state.db.clone();
    let agent = stub.agent.lock().unwrap().clone();
    let admin = guild::sync::tests::reviewer(&db, &stub, &org, "admin").await;
    if permissions {
        Box::pin(
            crate::services::execution_permission_dispatch::phase_b_tests::enroll(&db, &admin),
        )
        .await;
        let person = db
            .collection::<crate::models::user::User>("users")
            .find_one(doc! {"_id":&admin})
            .await
            .unwrap()
            .unwrap();
        assert!(
            crate::services::execution_permission_enrollment::snapshot::candidate(
                &db,
                &person,
                &[],
            )
        );
        assert!(
            flags::personal_flag_enabled(&db, &admin, flags::EXECUTION_PERMISSIONS_FLAG_KEY)
                .await
                .unwrap()
        );
    } else {
        readiness::ready_test_replica(&db).await;
    }
    bill(
        &mut state,
        &org,
        if late == Some(false) { 0 } else { 1_000_000 },
    )
    .await;
    let slug = crate::services::assistant_direct::DIRECT_LLM_SLUG;
    let mut upstream = None;
    let service = match route {
        Route::Platform => install_platform(&state, &org).await,
        Route::Default | Route::Compact | Route::AutoConnected | Route::Connection => {
            db.collection::<Document>("downstream_services")
                .delete_many(doc! {"slug":slug})
                .await
                .unwrap();
            let (sent, task) = proxy::model_service(&state, &org).await;
            upstream = Some((sent, task));
            let conns = db.collection::<Document>("user_services");
            let conn = conns
                .find_one(doc! {"user_id":&org,"slug":slug})
                .await
                .unwrap()
                .unwrap();
            if matches!(route, Route::Connection) {
                use crate::services::user_api_key_service::{CreateApiKeyParams, create_api_key};
                let key = create_api_key(
                    &db,
                    &state.encryption_keys,
                    &org,
                    CreateApiKeyParams {
                        label: "Organization model",
                        credential_type: "bearer",
                        credential: &Uuid::new_v4().to_string(),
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
                conns.update_one(doc!{"_id":conn.get_str("_id").unwrap()},doc!{"$set":{"auth_method":"bearer","api_key_id":&key.id,"credential_binding":"user"}}).await.unwrap();

                db.collection::<Document>("assistant_agents")
                    .update_one(
                        doc! {"_id":&agent},
                        doc! {"$addToSet":{"grants.service_ids":conn.get_str("_id").unwrap()}},
                    )
                    .await
                    .unwrap();
            } else if matches!(route, Route::AutoConnected) {
                conns
                    .update_one(
                        doc! {"_id":conn.get_str("_id").unwrap()},
                        doc! {"$set":{"source":crate::models::user_service::AUTO_PROVISION_SOURCE,"credential_binding":"platform","auth_method":"bearer"}},
                    )
                    .await
                    .unwrap();
            } else {
                conns
                    .delete_one(doc! {"_id":conn.get_str("_id").unwrap()})
                    .await
                    .unwrap();
            }
            price(&db, slug).await;
            conn.get_str("catalog_service_id").unwrap().to_owned()
        }
    };
    // Creating the child that reports back requires standing permission.
    Box::pin(publish_with_mode(&state, &admin, &agent, "nyxmode"))
        .await
        .unwrap();
    if matches!(route, Route::AutoConnected) {
        let services = db.collection::<DownstreamService>("downstream_services");
        let mut current = services
            .find_one(doc! {"_id":&service})
            .await
            .unwrap()
            .unwrap();
        crate::handlers::credential_record_fixtures::set_catalog_credential(
            &state.encryption_keys,
            &mut current,
            Uuid::new_v4().to_string().as_bytes(),
        )
        .await;
        services
            .replace_one(doc! {"_id":&service}, current)
            .await
            .unwrap();
        let share = registration::current(&db, &org, &agent, &id("wsp"))
            .await
            .unwrap()
            .unwrap();
        assert!(guild::organization::eligible(&db, &share).await.unwrap());
    }
    if late.is_some() {
        db.collection::<Document>(guild_share::COLLECTION_NAME)
            .update_one(
                doc! {"agent_id":&agent},
                doc! {"$set":{"tools":"read_and_create"}},
            )
            .await
            .unwrap();
    }
    if matches!(route, Route::Platform) {
        let overrides = db.collection::<Document>("feature_flag_overrides");
        overrides
            .update_one(doc! {"_id":"models"}, doc! {"$set":{"enabled":false}})
            .await
            .unwrap();
        let share = registration::current(&db, &org, &agent, &id("wsp"))
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            Box::pin(guild::organization::publication(&db, &share))
                .await
                .unwrap(),
            guild::organization::Publication::Deferred
        ));
        overrides
            .update_one(doc! {"_id":"models"}, doc! {"$set":{"enabled":true}})
            .await
            .unwrap();
    }
    let (held, session) = ready(&state).await;
    let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
    response(&db, &thread).await;
    let (row, thread) = if late.is_some() {
        Box::pin(late_result(&state, &stub, &row, &thread)).await
    } else {
        (row, thread)
    };
    let key = credentials::load_for_conversation(&db, &state.encryption_keys, &org, &thread.id)
        .await
        .unwrap()
        .unwrap();
    let (_, api, child) = crate::services::key_service::validate_api_key(&db, &key.raw_key)
        .await
        .unwrap();
    let auth = Box::pin(crate::mw::auth::api_key_auth_user(
        &db, &api, child, None, None,
    ))
    .await
    .unwrap();
    if permissions {
        // The administrator is enrolled. The worker keeps its own authority
        // even at the two additional dispatch checks.
        assert!(!auth.execution_enrolled);
        let chat = auth.assistant_chat.as_ref().unwrap();
        for step in ["execution_permission.drain", "execution_permission.egress"] {
            Box::pin(chat.ensure_live_turn(&db, None, None, step))
                .await
                .unwrap();
        }
    }
    if let Some((sent, task)) = upstream {
        let mut body = json!({"model":"gpt-6.1-sol","input":[{"role":"user","content":"Hello"}]});
        let path = if matches!(route, Route::Compact) {
            "responses/compact"
        } else {
            body["store"] = json!(false);
            body["stream"] = json!(false);
            body["max_output_tokens"] = json!(128);
            "responses"
        };
        let reply = Box::pin(proxy::model_post(&state, &auth, body.to_string(), path))
            .await
            .unwrap();
        assert!(
            reply.status().is_success(),
            "model response {}",
            reply.status()
        );
        axum::body::to_bytes(reply.into_body(), 65536)
            .await
            .unwrap();
        assert_eq!(sent.lock().unwrap().len(), 1);
        task.abort();
    } else {
        let provider = bridge::provider(if late == Some(false) { 0 } else { 1 }).await;
        crate::services::assistant_platform_model::activate_bridge(
            &db,
            &thread,
            &bridge::capabilities(),
        )
        .await
        .unwrap();
        let app = bridge::router(
            state.clone(),
            Arc::new(execution::Runtime::mocked(&provider.uri())),
        );
        let reply = Box::pin(app.oneshot(bridge::request(
            &key,
            &thread,
            &thread.model,
            &Uuid::new_v4().to_string(),
        )))
        .await
        .unwrap();
        let status = reply.status();
        let body = axum::body::to_bytes(reply.into_body(), 65536)
            .await
            .unwrap();
        if late == Some(false) {
            assert!(!status.is_success());
            provider.verify().await;
            server.abort();
            let parked = store::owned(&db, &row).await.unwrap();
            assert!(parked.credit_wait);
            assert_eq!(parked.user_id, org);
            assert_eq!(parked.round, 1);
            readiness::stop_test_replica(&db).await;
            db.drop().await.unwrap();
            return;
        }
        assert!(
            status.is_success(),
            "{status} {}",
            String::from_utf8_lossy(&body)
        );
        provider.verify().await;
    }
    Box::pin(finish(&state, &row, &thread)).await;
    if late.is_some() {
        assert_eq!(
            db.collection::<Document>(crate::models::async_service_operation::COLLECTION_NAME)
                .count_documents(doc! {"_id":"parent","state":"cancelling"})
                .await
                .unwrap(),
            1
        );
    }
    assert_eq!(
        stub.finishes.lock().unwrap()[0].1["result"]["summary"],
        "Done"
    );
    let meter = db.collection::<Document>("usage_meter");
    // The platform tariff creates a separate meter for each component.
    let components = if matches!(route, Route::Platform) {
        4
    } else {
        1
    };
    assert_eq!(
        meter
            .count_documents(doc! {"service_id":&service})
            .await
            .unwrap(),
        components
    );
    assert_eq!(meter.count_documents(doc!{"service_id":&service,"billing_owner_id":&org,"actor_user_id":&org,"workspace_execution.receipt":&row.id,"workspace_execution.thread":&thread.id}).await.unwrap(),components);
    server.abort();
    readiness::stop_test_replica(&db).await;
    db.drop().await.unwrap();
}

#[tokio::test]
async fn workspace_default_model_settles_for_organization() {
    registration::TEST_READY
        .scope((), Box::pin(execute(Route::Default, false)))
        .await
}
#[tokio::test]
async fn workspace_auto_connected_model_needs_no_tool_grant() {
    registration::TEST_READY
        .scope((), Box::pin(execute(Route::AutoConnected, false)))
        .await;
}
#[tokio::test]
async fn workspace_connection_model_settles_for_organization() {
    registration::TEST_READY
        .scope((), Box::pin(execute(Route::Connection, false)))
        .await
}
#[tokio::test]
async fn workspace_platform_model_settles_for_organization() {
    registration::TEST_READY
        .scope((), Box::pin(execute(Route::Platform, false)))
        .await
}
#[tokio::test]
async fn workspace_models_with_execution_permissions() {
    for route in [Route::Default, Route::Connection, Route::Platform] {
        registration::TEST_READY
            .scope((), Box::pin(execute(route, true)))
            .await;
    }
}

#[tokio::test]
async fn workspace_cannot_publish_without_model_transport() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, org, stub, server) = organization::fixture().await;
                let admin = guild::sync::tests::reviewer(&state.db, &stub, &org, "admin").await;
                let agent = stub.agent.lock().unwrap().clone();
                state
                    .db
                    .collection::<Document>("downstream_services")
                    .delete_many(doc! {})
                    .await
                    .unwrap();
                assert!(Box::pin(publish(&state, &admin, &agent)).await.is_err());
                server.abort();
                state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn workspace_priced_engine_http_waits_for_funding() {
    use crate::services::platform_manager_contract::*;
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (mut state, org, _, server) = organization::fixture().await;
                bill(&mut state, &org, 0).await;
                let db = &state.db.clone();
                let mut service = crate::models::downstream_service::test_helpers::dummy_service();
                service.id = Uuid::new_v4().to_string();
                service.slug = engine::SERVICE_SLUG.into();
                service.service_category = "internal".into();
                service.auth_method = "none".into();
                service.requires_user_credential = false;
                service.credential_encrypted.clear();
                service.forward_access_token = true;
                service.inject_delegation_token = false;
                service.base_url = "http://127.0.0.1:1".into();
                db.collection::<DownstreamService>("downstream_services")
                    .insert_one(service)
                    .await
                    .unwrap();
                price(db, engine::SERVICE_SLUG).await;
                let (held, session) = ready(&state).await;
                let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
                let key = credentials::load_for_conversation(
                    db,
                    &state.encryption_keys,
                    &org,
                    &thread.id,
                )
                .await
                .unwrap()
                .unwrap();
                let key = RuntimeCredential {
                    api_key_id: key.api_key_id,
                    raw_key: key.raw_key,
                };
                let turn = TurnRef {
                    conversation_id: thread.id.clone(),
                    turn_id: row.turn_id.clone().unwrap(),
                };
                let adapter = crate::handlers::assistant_nyxagent::turn_http_egress(
                    &thread,
                    state.clone(),
                    crate::handlers::assistant_team::owner_auth(&org).unwrap(),
                );
                let request = NyxAgentRequest {
                    method: http::Method::POST,
                    relative_path: "v1/responses".into(),
                    body: Some(
                        json!({"model":thread.model,"input":"Hello","max_output_tokens":128}),
                    ),
                    idempotency_key: turn.turn_id.clone(),
                    destination: None,
                    billing_policy: Some(billing::route_inventory::BillingRoutePolicy::Metered(
                        billing::BillingIngress::Proxy,
                    )),
                };
                let context = NyxAgentExecutionContext::Owner {
                    user_id: org.clone(),
                    turn,
                    platform_origin: None,
                    attempt: None,
                };
                let result = adapter.request(&context, &key, request).await;
                let current = store::owned(db, &row).await.unwrap();
                assert!(
                    current.credit_wait,
                    "missing funding wait, response {:?}",
                    result.as_ref().map(|r| r.status())
                );
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn workspace_provider_outage_during_run_is_a_delay() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (mut state, _, _, server) = organization::fixture().await;
                let db = &state.db.clone();
                let (held, session) = ready(&state).await;
                let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
                response(db, &thread).await;
                let ctx = organization::priced(db, &thread, 1_000_000).await;
                state.billing = Arc::new(billing_service(
                    db,
                    Arc::new(FakeLago::offline_for(Duration::from_secs(3))),
                    0,
                ));
                let result = Box::pin(state.billing.open(&ctx)).await;
                assert!(
                    matches!(result, Err(AppError::BillingProviderUnavailable(_))),
                    "provider errors must remain transient: {:?}",
                    result.err()
                );
                let work = store::owned(db, &row).await.unwrap();
                assert!(work.credit_wait);
                assert_eq!(work.credit_reason.as_deref(), Some("provider_retry"));
                Box::pin(remote::settle(&state, db, &work, Some(authorization::WAIT)))
                    .await
                    .unwrap();
                state.billing = Arc::new(billing_service(db,Arc::new(FakeLago::default()),0));
                let rates=db.collection::<Document>("billing_rate_cache");
                rates.update_many(doc!{},doc!{"$set":{"synced_at":DateTime::from_chrono(Utc::now()-chrono::Duration::hours(1))}}).await.unwrap();
                jobs(db).update_one(doc!{"_id":&row.id},doc!{"$currentDate":{"due_at":true}}).await.unwrap();
                Box::pin(authorization::resume(&state,db,&acquire(&state).await)).await.unwrap();
                let still=jobs(db).find_one(doc!{"_id":&row.id}).await.unwrap().unwrap();
                assert!(!still.resume_sent);
                assert_eq!(still.credit_reason.as_deref(),Some("provider_retry"));
                assert_eq!(db.collection::<Document>(crate::services::assistant_service_execution::COLLECTION)
                    .count_documents(doc!{"reason":{"$in":["billing_setup","needs_confirmation"]}}).await.unwrap(),0);
                rates.update_many(doc!{},doc!{"$currentDate":{"synced_at":true}}).await.unwrap();
                jobs(db)
                    .update_one(doc! {"_id":&row.id}, doc! {"$currentDate":{"due_at":true}})
                    .await
                    .unwrap();
                Box::pin(authorization::resume(&state, db, &acquire(&state).await))
                    .await
                    .unwrap();
                assert!(
                    jobs(db)
                        .find_one(doc! {"_id":&row.id,"resume_sent":true})
                        .await
                        .unwrap()
                        .is_some()
                );
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await
}

#[tokio::test]
async fn workspace_wait_survives_readiness_loss() {
    let (state, org, stub, server, row) = registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, org, stub, server) = organization::fixture().await;
                let db = &state.db.clone();
                let (held, session) = ready(&state).await;
                let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
                response(db, &thread).await;
                let ctx = organization::priced(db, &thread, 0).await;
                assert!(matches!(
                    billing::workspace_reserve(db, &ctx).await,
                    Err(AppError::InsufficientCredits)
                ));
                let row = store::owned(db, &row).await.unwrap();
                Box::pin(remote::settle(&state, db, &row, Some(authorization::WAIT)))
                    .await
                    .unwrap();
                (state, org, stub, server, row)
            }),
        )
        .await;
    let db = &state.db;
    db.collection::<Document>("billing_wallet").update_one(doc!{"owner_id":&org},doc!{"$set":{"balance_credits":crate::models::credits::Credits::from_whole(1_000_000)}}).await.unwrap();
    jobs(db)
        .update_one(doc! {"_id":&row.id}, doc! {"$currentDate":{"due_at":true}})
        .await
        .unwrap();
    Box::pin(authorization::resume(&state, db, &acquire(&state).await))
        .await
        .unwrap();
    assert!(
        jobs(db)
            .find_one(doc! {"_id":&row.id,"phase":"waiting","revoked":{"$ne":true}})
            .await
            .unwrap()
            .is_some()
    );
    jobs(db)
        .update_one(doc! {"_id":&row.id}, doc! {"$currentDate":{"due_at":true}})
        .await
        .unwrap();
    registration::TEST_READY
        .scope(
            (),
            Box::pin(authorization::resume(&state, db, &acquire(&state).await)),
        )
        .await
        .unwrap();
    assert_eq!(stub.resumes.lock().unwrap().len(), 1);
    server.abort();
    db.drop().await.unwrap();
}

#[derive(Clone, Copy)]
enum Pause {
    Pending(bool),
    Changed,
    Operation,
    Notices,
    Partial,
    Delete,
}

pub(super) async fn install_service(db: &Database, owner: &str, address: &str) {
    let mut service = crate::models::downstream_service::test_helpers::dummy_service();
    service.id = "catalog".into();
    service.slug = "service".into();
    service.base_url = address.to_owned();
    service.auth_method = "none".into();
    service.requires_user_credential = false;
    service.forward_access_token = false;
    service.inject_delegation_token = false;
    service.credential_encrypted.clear();
    db.collection::<DownstreamService>("downstream_services")
        .insert_one(service)
        .await
        .unwrap();
    db.collection("user_endpoints")
        .insert_one(crate::test_utils::test_user_endpoint(
            "endpoint",
            owner,
            "service",
            address,
            None,
            Some("catalog"),
        ))
        .await
        .unwrap();
}

async fn remote_operations(
    state: &AppState,
    owner: &str,
    thread: &AssistantConversation,
) -> wiremock::MockServer {
    use crate::services::{
        assistant_service_execution as execution, async_service_operation as watches,
        mcp_service as mcp, proxy_service,
    };
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };
    let provider = MockServer::start().await;
    let db = &state.db;
    for (id, status) in [("yes", 202), ("no", 403)] {
        Mock::given(method("POST"))
            .and(path(format!("/jobs/{id}/cancel")))
            .respond_with(ResponseTemplate::new(status))
            .expect(1)
            .mount(&provider)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/jobs/yes"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status":"cancelled"})))
        .expect(1)
        .mount(&provider)
        .await;
    install_service(db, owner, &provider.uri()).await;
    price(db, "service").await;
    for (name, verb, path) in [
        ("submit_job", "POST", "/jobs"),
        ("job_status", "GET", "/jobs/{id}"),
        ("job_result", "GET", "/jobs/{id}/result"),
        ("cancel_job", "POST", "/jobs/{id}/cancel"),
    ] {
        let mut e = crate::test_utils::test_service_endpoint("catalog", name, verb, path);
        if name == "submit_job" {
            e.async_operation=Some(serde_json::from_value(json!({"status_operation":"job_status","result_operation":"job_result",
                "cancel_operation":"cancel_job","id_field":"/id","id_parameter":"id","status_field":"/status",
                "success_states":["done"],"failure_states":["cancelled"]})).unwrap());
        } else {
            e.parameters =
                Some(json!([{"name":"id","in":"path","required":true,"schema":{"type":"string"}}]));
        }
        db.collection("service_endpoints")
            .insert_one(e)
            .await
            .unwrap();
    }
    let catalog = mcp::load_operation_catalog(
        db,
        &state.node_ws_manager,
        owner,
        mcp::NodeScope::Allowed(&[]),
        mcp::ServiceScope::Allowed(&["first".to_string()]),
    )
    .await
    .unwrap();
    let service = catalog
        .services
        .iter()
        .find(|s| s.service_id == "first")
        .unwrap();
    let submit = service
        .endpoints
        .iter()
        .find(|e| e.name == "submit_job")
        .unwrap();
    let chat = acks::chat_for_conversation(db, thread)
        .await
        .unwrap()
        .unwrap();
    let route = proxy_service::read_connection_authority(db, owner, "first")
        .await
        .unwrap()
        .unwrap();
    let binding = execution::workspace_control(owner, &route, &route.target).unwrap();
    let contract = execution::async_contract_binding(service, submit).unwrap();
    for id in ["yes", "no"] {
        let watch = watches::reserve(db, &chat, service, submit).await.unwrap();
        db.collection::<Document>(crate::models::async_service_operation::COLLECTION_NAME)
            .update_one(doc!{"_id":&watch.id},doc!{"$set":{"operation_id":id,"state":"waiting","workspace_control":&binding,"contract_binding":&contract}}).await.unwrap();
    }
    provider
}

async fn review(pause: Pause) {
    use authorization::reviews;
    let (mut state, org, stub, server) = organization::fixture().await;
    if matches!(pause, Pause::Operation) {
        bill(&mut state, &org, 0).await;
        readiness::ready_test_replica(&state.db).await;
    }
    let db = &state.db.clone();
    let admin = test_auth_user(&guild::sync::tests::reviewer(db, &stub, &org, "admin").await);
    let editor = guild::sync::tests::reviewer(db, &stub, &org, "member").await;
    let outside = guild::sync::tests::reviewer(db, &stub, &org, "viewer").await;
    let (held, session) = ready(&state).await;
    let (held, session) = if matches!(pause, Pause::Delete) {
        let (completed, thread) = start(&state, &Driver::default(), &held, &session).await;
        response(db, &thread).await;
        Box::pin(finish(&state, &completed, &thread)).await;
        scenarios::reoffer(&state, &stub, 2, 2).await;
        let reserved = store::reserve(db, &acquire(&state).await)
            .await
            .unwrap()
            .unwrap();
        let directory = Directory::connect(&state).await.ok().unwrap();
        let row = remote::claim(&state, db, &reserved, &directory)
            .await
            .unwrap()
            .unwrap();
        let session = remote::Session::resume(&state, db, &row)
            .await
            .unwrap()
            .unwrap();
        (row, session)
    } else {
        (held, session)
    };
    let (run, thread) = start(&state, &Driver::default(), &held, &session).await;
    response(db, &thread).await;
    let operations =
        db.collection::<Document>(crate::models::async_service_operation::COLLECTION_NAME);
    let provider = if matches!(pause, Pause::Operation) {
        let provider = Box::pin(remote_operations(&state, &org, &thread)).await;
        db.collection::<Document>("billing_wallet")
            .update_one(doc! {"owner_id":&org}, doc! {"$set":{"suspended":true}})
            .await
            .unwrap();
        Some(provider)
    } else {
        None
    };
    let card = if matches!(pause, Pause::Pending(_)) {
        install_service(db, &org, "https://example.invalid").await;
        Box::pin(modes::ask_connection(&state, &thread)).await
    } else {
        Box::pin(modes::ask_for(&state, &thread, "first")).await
    };
    if matches!(pause, Pause::Operation) {
        // The engine may finish normally before settlement requests a stop.
        Box::pin(engine::finish_turn(
            db,
            &thread,
            &thread.credential_api_key_id,
            &Uuid::new_v4().to_string(),
            &engine::TurnResult {
                text: "Review".into(),
                session_id: Some("fixture".into()),
                response_id: Some("fixture".into()),
                error: None,
            },
        ))
        .await
        .unwrap();
    }
    let row = store::owned(db, &run).await.unwrap();
    Box::pin(remote::settle(&state, db, &row, Some(authorization::WAIT)))
        .await
        .unwrap();
    let queue = db.collection::<Document>(crate::services::assistant_service_execution::COLLECTION);
    match pause {
        Pause::Operation => {
            assert_eq!(
                operations
                    .count_documents(doc! {"state":"cancelling"})
                    .await
                    .unwrap(),
                2
            );
            use crate::handlers::mcp_transport::async_operations::sweep;
            let billing = state.billing.clone();
            state.billing = Arc::new(billing_service(
                db,
                Arc::new(FakeLago::offline_for(Duration::from_secs(60))),
                0,
            ));
            for delay in [5, 10] {
                let offset = chrono::Duration::seconds(delay);
                let before = database_time(db).await.to_chrono() + offset;
                Box::pin(sweep(&state)).await.unwrap();
                let after = database_time(db).await.to_chrono() + offset;
                assert_eq!(operations.count_documents(doc!{"state":"cancelling","workspace_control_retry":"cancel",
                    "cancel_meter":null,"verification_meter":null,
                    "poll_at":{"$gte":DateTime::from_chrono(before),"$lte":DateTime::from_chrono(after)}}).await.unwrap(),2);
                assert!(
                    crate::services::async_service_operation::claim_cancel(db, &org, &thread.id)
                        .await
                        .unwrap()
                        .is_none()
                );
                operations
                    .update_many(doc! {}, doc! {"$set":{"poll_at":DateTime::from_millis(0)}})
                    .await
                    .unwrap();
            }
            assert!(
                provider
                    .as_ref()
                    .unwrap()
                    .received_requests()
                    .await
                    .unwrap()
                    .is_empty()
            );
            // The cancel succeeds, then billing hangs before verification.
            // Neither a second POST nor a second charge is safe.
            operations.update_one(doc!{"operation_id":"no"},doc!{"$set":{"poll_at":DateTime::from_chrono(Utc::now()+chrono::Duration::minutes(1))}}).await.unwrap();
            state.billing = Arc::new(billing_service(
                db,
                Arc::new(FakeLago::silent_after_one_read()),
                0,
            ));
            Box::pin(sweep(&state)).await.unwrap();
            assert_eq!(operations.count_documents(doc!{"state":"cancelling","operation_id":"yes","workspace_control_retry":"verify",
                "cancel_meter":{"$type":"string"},"verification_meter":null}).await.unwrap(),1);
            operations
                .update_many(doc! {}, doc! {"$set":{"poll_at":DateTime::from_millis(0)}})
                .await
                .unwrap();
            state.billing = billing;
            Box::pin(sweep(&state)).await.unwrap();
            for (operation, status) in [("yes", "cancelled"), ("no", "cancellation_review")] {
                let op = operations
                    .find_one(doc! {"operation_id":operation})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(op.get_str("state"), Ok(status));
                assert!(op.get_str("cancel_meter").is_ok());
                assert_eq!(op.get_str("verification_meter").is_ok(), operation == "yes");
            }
            provider.unwrap().verify().await;
            let meter = db.collection::<Document>(crate::models::usage_meter::COLLECTION_NAME);
            assert_eq!(
                meter
                    .count_documents(
                        doc! {"billing_owner_id":&org,"service_id":"catalog","actor_user_id":&org,
                            "forwarded":true,"wallet_id":{"$type":"string"},"reserved_credits":0,
                            "quantity":1,"funding.settled":true,"funding.wallet_charge_credits":{"$gt":0}}
                    )
                    .await
                    .unwrap(),
                3
            );
            readiness::stop_test_replica(db).await;
            let view = Box::pin(reviews::details(&state, &admin, &card.id))
                .await
                .unwrap();
            Box::pin(reviews::decide(
                &state,
                &admin,
                &card.id,
                reviews::Answer {
                    version: view.version,
                    allow: true,
                },
            ))
            .await
            .unwrap();
            Box::pin(authorization::resume(&state, db, &acquire(&state).await))
                .await
                .unwrap();
            scenarios::reoffer(&state, &stub, 2, 2).await;
            let next = store::reserve(db, &acquire(&state).await)
                .await
                .unwrap()
                .unwrap();
            let directory = Directory::connect(&state).await.ok().unwrap();
            let next = remote::claim(&state, db, &next, &directory)
                .await
                .unwrap()
                .unwrap();
            let next = recovery::prepare(db, &next).await.unwrap();
            let lease = remote::Session::resume(&state, db, &next)
                .await
                .unwrap()
                .unwrap();
            let (note, _) = authorization::context(&state, db, &next).await.unwrap();
            assert!(note.contains("may still be running"));
            let (_, continued) = start(&state, &Driver::default(), &next, &lease).await;
            assert_ne!(
                continued.credential_api_key_id,
                thread.credential_api_key_id
            );
        }
        Pause::Notices => {
            for (actor, n) in [(admin.user_id.to_string(), 1), (editor, 1), (outside, 0)] {
                assert_eq!(queue.count_documents(doc!{"user_id":actor,"review":&card.id,"pending":true,"arguments":null,"request":null}).await.unwrap(),n);
            }
        }
        Pause::Pending(keep) => {
            // Keep the same connection and operation. Change only the
            // permitted value of the body field in the saved request.
            let scope = doc! {
                "revision":1_i64, "catalog_service_id":"catalog",
                "operations":[{"endpoint_id":"set", "rule":{"method":"POST","path_template":"/settings"},
                    "inputs":{"body":{"type":"object","required":["enabled"],
                        "properties":{"enabled":{"type":"exact","value":!keep}}}}}]
            };
            db.collection::<Document>("assistant_agents")
                .update_one(
                    doc! {"_id":&row.agent_id},
                    doc! {"$set":{"model":"nyxagent/research","operation_scopes.first":scope}},
                )
                .await
                .unwrap();
            Box::pin(publish(&state, &admin.user_id.to_string(), &row.agent_id))
                .await
                .unwrap();
            let view = Box::pin(reviews::details(&state, &admin, &card.id)).await;
            let after = jobs(db)
                .find_one(doc! {"_id":&row.id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(after.generation, 2);
            assert_eq!(after.card.is_some(), keep);
            if keep {
                let view = view.unwrap();
                Box::pin(reviews::decide(
                    &state,
                    &admin,
                    &card.id,
                    reviews::Answer {
                        version: view.version,
                        allow: true,
                    },
                ))
                .await
                .unwrap();
            } else {
                assert!(view.is_err());
                assert!(after.pending_arguments.is_none() && after.approved_call.is_none());
                assert_eq!(after.credit_reason.as_deref(), Some("publication"));
                assert_eq!(
                    db.collection::<Document>(
                        crate::models::assistant_acknowledgement::COLLECTION_NAME
                    )
                    .count_documents(doc! {"_id":&card.id,"status":"expired"})
                    .await
                    .unwrap(),
                    1
                );
            }
            Box::pin(authorization::resume(&state, db, &acquire(&state).await))
                .await
                .unwrap();
            assert_eq!(stub.resumes.lock().unwrap().len(), 1);
        }
        Pause::Changed => {
            let view = Box::pin(reviews::details(&state, &admin, &card.id))
                .await
                .unwrap();
            Box::pin(reviews::decide(
                &state,
                &admin,
                &card.id,
                reviews::Answer {
                    version: view.version,
                    allow: true,
                },
            ))
            .await
            .unwrap();
            db.collection::<Document>("assistant_agents")
                .update_one(
                    doc! {"_id":&row.agent_id},
                    doc! {"$set":{"model":"nyxagent/research"}},
                )
                .await
                .unwrap();
            Box::pin(authorization::resume(&state, db, &acquire(&state).await))
                .await
                .unwrap();
            let waiting = db
                .collection::<Document>(COLLECTION_NAME)
                .find_one(doc! {"_id":&row.id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(waiting.get_str("phase").unwrap(), "waiting");
            assert_eq!(waiting.get_bool("needs_confirmation"), Ok(true));
            Box::pin(publish(&state, &admin.user_id.to_string(), &row.agent_id))
                .await
                .unwrap();
            let transferred = jobs(db)
                .find_one(doc! {"_id":&row.id,"generation":2_i64,"revoked":{"$ne":true}})
                .await
                .unwrap()
                .expect("same job after confirmation");
            assert!(
                !transferred.revoked
                    && transferred.answered
                    && transferred.pending_arguments.is_some()
            );
            Box::pin(authorization::resume(&state, db, &acquire(&state).await))
                .await
                .unwrap();
            assert_eq!(stub.resumes.lock().unwrap().len(), 1);
            scenarios::reoffer(&state, &stub, 2, 2).await;
            let next = store::reserve(db, &acquire(&state).await)
                .await
                .unwrap()
                .unwrap();
            let directory = Directory::connect(&state).await.ok().unwrap();
            let next = remote::claim(&state, db, &next, &directory)
                .await
                .unwrap()
                .unwrap();
            let next = recovery::prepare(db, &next).await.unwrap();
            let session = remote::Session::resume(&state, db, &next)
                .await
                .unwrap()
                .unwrap();
            let (next, continued) = start(&state, &Driver::default(), &next, &session).await;
            assert_eq!(continued.model, "nyxagent/research");
            assert!(next.approved_call.is_some());
            Box::pin(finish(&state, &next, &continued)).await;
            assert_eq!(
                stub.finishes
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(_, f)| f["result"]["summary"] == "Done")
                    .count(),
                1
            );
            assert_eq!(
                queue
                    .count_documents(
                        doc! {"reason":"needs_confirmation","user_id":admin.user_id.to_string()}
                    )
                    .await
                    .unwrap(),
                1
            );
        }
        Pause::Partial => {
            db.collection::<Document>("users")
                .update_one(doc! {"_id":&org}, doc! {"$set":{"display_name":"Studio"}})
                .await
                .unwrap();
            *stub.fail_read.lock().unwrap() = Some(("/connections".into(), 503));
            let page = Box::pin(reviews::list(&state, &admin, None)).await.unwrap();
            let page = serde_json::to_value(page).unwrap();
            assert_eq!(page["partial"], true);
            let page =
                serde_json::to_value(Box::pin(reviews::list(&state, &admin, None)).await.unwrap())
                    .unwrap();
            assert_eq!(page["items"][0]["workspace_name"], "Test");
            assert_eq!(page["items"][0]["item_title"], "Example");
            assert_eq!(page["items"][0]["belongs_to"], "Studio");
            let details = serde_json::to_value(
                Box::pin(reviews::details(&state, &admin, &card.id))
                    .await
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(details["belongs_to"], "Studio");
        }
        Pause::Delete => {
            let chats = db.collection::<Document>("assistant_conversations");
            assert_eq!(
                chats
                    .count_documents(doc! {"user_id":&org,"guild_run_id":{"$type":"string"}})
                    .await
                    .unwrap(),
                2
            );
            for phase in ["ended", "waiting"] {
                assert_eq!(
                    jobs(db)
                        .count_documents(doc! {"user_id":&org,"phase":phase})
                        .await
                        .unwrap(),
                    1
                );
            }
            db.collection::<Document>("user_services")
                .delete_many(doc! {"user_id":&org})
                .await
                .unwrap();
            // The test runtime was installed under this owner for the loopback service.
            db.collection::<Document>("service_accounts")
                .update_many(
                    doc! {"owner_user_id":&org},
                    doc! {"$set":{"is_active":false}},
                )
                .await
                .unwrap();
            let actor = crate::services::audit_service::AuditActor::from_auth_user(&admin);
            let keys = db.collection::<Document>(crate::models::api_key::COLLECTION_NAME);
            let bulk = Uuid::new_v4().to_string();
            keys.insert_one(doc! {"_id":&bulk,"user_id":&org,"is_active":true})
                .await
                .unwrap();
            assert!(
                matches!(Box::pin(crate::services::org_service::delete_org_user(db,&org,&actor)).await,
                Err(AppError::Conflict(blockers)) if blockers.contains("1 NyxID API keys") && !blockers.contains("2 NyxID API keys"))
            );
            keys.delete_one(doc! {"_id":&bulk}).await.unwrap();
            if let Err(error) = Box::pin(crate::services::org_service::delete_org_user(
                db, &org, &actor,
            ))
            .await
            {
                panic!("unexpected deletion blocker: {error}");
            }
            assert_eq!(
                jobs(db)
                    .count_documents(doc! {"user_id":&org,"phase":"ended"})
                    .await
                    .unwrap(),
                2
            );
            for collection in [
                "assistant_conversations",
                "assistant_messages",
                "guild_reviews",
                "assistant_acknowledgements",
            ] {
                assert_eq!(
                    db.collection::<Document>(collection)
                        .count_documents(doc! {"user_id":&org})
                        .await
                        .unwrap(),
                    0,
                    "{collection}"
                );
            }
        }
    }
    server.abort();
    db.drop().await.unwrap();
}
#[tokio::test]
async fn workspace_confirmation_rechecks_pending_request_against_narrower_grants() {
    for keep in [true, false] {
        registration::TEST_READY
            .scope((), Box::pin(review(Pause::Pending(keep))))
            .await;
    }
}

#[tokio::test]
async fn workspace_changed_agent_keeps_approval_waiting() {
    registration::TEST_READY
        .scope((), Box::pin(review(Pause::Changed)))
        .await
}
#[tokio::test]
async fn workspace_pause_cancels_async_operation() {
    registration::TEST_READY
        .scope((), Box::pin(review(Pause::Operation)))
        .await
}
#[tokio::test]
async fn workspace_review_notifies_current_reviewers_by_reference() {
    registration::TEST_READY
        .scope((), Box::pin(review(Pause::Notices)))
        .await
}
#[tokio::test]
async fn workspace_inaccessible_review_is_partial() {
    registration::TEST_READY
        .scope((), Box::pin(review(Pause::Partial)))
        .await
}
#[tokio::test]
async fn workspace_org_deletion_clears_finished_and_waiting_threads() {
    registration::TEST_READY
        .scope((), Box::pin(review(Pause::Delete)))
        .await
}

async fn late_result(
    state: &AppState,
    stub: &Remote,
    row: &Run,
    thread: &AssistantConversation,
) -> (Run, AssistantConversation) {
    let db = &state.db;
    let driver = Driver::default();
    stub.organization_target.store(true, SeqCst);
    stub.open_target.store(true, SeqCst);
    let child = Box::pin(requester::create::reserve(
        state,
        thread,
        requester::create::Request {
            part: None,
            reviewer: None,
            max_revisions: None,
            expected_values: vec![],
            workspace: None,
            operation: Uuid::new_v4(),
            target: format!("agt_{:026}", 2).try_into().unwrap(),
            title: "Compare".into(),
            goal: "Compare the proposals".into(),
            criteria: vec![],
            coordination: false,
        },
    ))
    .await
    .unwrap();
    let step = async || {
        let next = requester::acquire(db, &row.runtime_id)
            .await
            .unwrap()
            .unwrap();
        Box::pin(requester::drive(state, db, next, &driver)).await;
    };
    step().await;
    let link = db
        .collection::<crate::models::guild_link::Link>(crate::models::guild_link::COLLECTION_NAME)
        .find_one(doc! {"_id":child})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(link.phase, "linked");
    assert!(!link.owner_kind.is_person() && link.parent.is_some());
    let operations =
        db.collection::<Document>(crate::models::async_service_operation::COLLECTION_NAME);
    operations
        .insert_one(
            doc! {"_id":"parent","user_id":&row.user_id,"workspace_owner":&row.user_id,
            "agent_id":&row.agent_id,"api_key_id":&thread.credential_api_key_id,
            "turn_id":&row.turn_id,"deadline":DateTime::from_chrono(Utc::now()+chrono::Duration::hours(2)),"conversation_id":&thread.id,"state":"waiting"},
        )
        .await
        .unwrap();
    Box::pin(engine::finish_turn(
        db,
        thread,
        &thread.credential_api_key_id,
        &Uuid::new_v4().to_string(),
        &engine::TurnResult {
            text: "Draft".into(),
            session_id: None,
            response_id: None,
            error: None,
        },
    ))
    .await
    .unwrap();
    let draft = store::owned(db, row).await.unwrap();
    assert!(
        !Box::pin(requester::resume(state, db, &draft, &driver, None))
            .await
            .unwrap()
    );
    let mut w = work();
    w["id"] = json!(link.item);
    w["parent_id"] = json!(row.item);
    w["depth"] = json!(1);
    w["creator_ref"] = json!(link.creator_ref);
    w["created_by"] = party();
    w["assignee"] = json!({"type":"agent","id":link.target});
    w["status"] = json!("completed");
    w["revision"] = json!(3);
    w["result"] = json!({"summary":"Late comparison"});
    *stub.returned.lock().unwrap() = Some(w.clone());
    push(
        state,
        3,
        "work_item.moved",
        json!({"work_item":w,"from":"working","cause":"submit"}),
    )
    .await;
    step().await;
    let parked = operations
        .find_one(doc! {"_id":"parent"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(parked.get_str("workspace_parent"), Ok(row.id.as_str()));
    // A different run's watch in this thread still blocks the rotation.
    operations
        .update_one(
            doc! {"_id":"parent"},
            doc! {"$set":{"workspace_parent":"other"}},
        )
        .await
        .unwrap();
    assert!(matches!(
        Box::pin(requester::resume(state, db, &draft, &driver, None)).await,
        Err(AppError::Conflict(_))
    ));
    operations
        .update_one(
            doc! {"_id":"parent"},
            doc! {"$set":{"workspace_parent":&row.id}},
        )
        .await
        .unwrap();
    assert!(
        Box::pin(requester::resume(state, db, &draft, &driver, None))
            .await
            .unwrap()
    );
    assert!(
        driver
            .reports
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .contains("Its result will not be collected. Do not repeat it.")
    );
    let parent = operations
        .find_one(doc! {"_id":"parent"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(parent.get_str("state"), Ok("waiting"));
    assert_eq!(parent.get_str("workspace_parent"), Ok(row.id.as_str()));
    assert_eq!(
        parent.get_datetime("poll_at").unwrap(),
        parent.get_datetime("deadline").unwrap()
    );
    let active = engine::get(db, &row.user_id, &thread.id).await.unwrap();
    assert_ne!(active.credential_api_key_id, thread.credential_api_key_id);
    assert_eq!(
        parent.get_str("api_key_id"),
        Ok(thread.credential_api_key_id.as_str())
    );
    assert!(!requester::report_only(&active));
    let chat = acks::chat_for_conversation(db, &active)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(chat.user_id, row.user_id);
    assert!(matches!(&chat.guild,Some(guild::Authority::Worker(m))
        if m.round==1 && m.run_id==row.id && !m.owner_kind.is_person()));
    assert!(
        Box::pin(requester::goals::decision::capture(
            db, &chat, &active, None
        ))
        .await
        .is_none()
    );
    assert!(
        Box::pin(requester::goals::visible(db, &chat))
            .await
            .unwrap()
            .contains(&requester::goals::CREATE)
    );
    assert!(driver.reports.lock().unwrap()[0].contains("Late comparison"));
    response(db, &active).await;
    let resumed = store::owned(db, row).await.unwrap();
    assert_eq!(resumed.round, 1);
    (resumed, active)
}

#[tokio::test]
async fn organization_late_result_keeps_platform_and_connection_payer_and_waits_without_funding() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                for (route, funded) in [
                    (Route::Connection, true),
                    (Route::Platform, true),
                    (Route::Platform, false),
                ] {
                    Box::pin(execute_turn(route, false, Some(funded))).await;
                }
            }),
        )
        .await;
}

#[tokio::test]
async fn workspace_compaction_uses_the_same_model_and_organization_meter() {
    registration::TEST_READY
        .scope((), Box::pin(execute(Route::Compact, false)))
        .await;
}

#[tokio::test]
async fn workspace_catalog_metadata_and_price_sync_do_not_change_publication() {
    registration::TEST_READY.scope((),Box::pin(async {
        let (state,org,stub,server)=organization::fixture().await;
        let db=&state.db;
        let agent=stub.agent.lock().unwrap().clone();
        let share=registration::current(db,&org,&agent,&id("wsp")).await.unwrap().unwrap();
        let services=db.collection::<Document>("downstream_services");
        let filter=doc!{"slug":crate::services::assistant_direct::DIRECT_LLM_SLUG};
        services.update_one(filter.clone(),doc!{"$set":{"description":"Updated catalog","updated_at":DateTime::from_millis(1)}}).await.unwrap();
        price(db,crate::services::assistant_direct::DIRECT_LLM_SLUG).await;
        let service=services.find_one(filter.clone()).await.unwrap().unwrap();
        services.update_one(filter.clone(),doc!{"$set":{"billing.platform_pricing":{"lago_metric_code":"model","credits_per_unit":"1"}}}).await.unwrap();
        assert!(billing::pricing::set_sync_state(db,service.get_str("_id").unwrap(),"model","1",
            crate::models::service_billing::PricingSyncStatus::Synced,None).await.unwrap());
        assert!(guild::organization::eligible(db,&share).await.unwrap());
        services.update_one(filter,doc!{"$set":{"base_url":"https://changed.invalid"}}).await.unwrap();
        assert!(matches!(guild::organization::publication(db,&share).await.unwrap(),guild::organization::Publication::Confirmation));
        server.abort(); db.drop().await.unwrap();
    })).await;
}

#[tokio::test]
async fn workspace_channel_model_cannot_be_published() {
    registration::TEST_READY.scope((),Box::pin(async {
        let (state,org,stub,server)=organization::fixture().await;
        let db=&state.db;
        let agent=stub.agent.lock().unwrap().clone();
        let admin=guild::sync::tests::reviewer(db,&stub,&org,"admin").await;
        db.collection::<Document>("assistant_agents").update_one(doc!{"_id":&agent},doc!{"$set":{"model":"nyxagent/channel","model_choice":"nyxagent/channel"}}).await.unwrap();
        assert!(Box::pin(publish(&state,&admin,&agent)).await.is_err());
        readiness::ready_test_replica(db).await;
        db.collection::<Document>("assistant_agents").update_one(doc!{"_id":&agent},doc!{"$set":{"model":"nyxagent/chat","model_choice":"auto"}}).await.unwrap();
        db.collection::<Document>("feature_flag_overrides").insert_one(doc!{"_id":"policy","flag_key":crate::services::assistant_model_policy::FLAG,
            "target_kind":"global","enabled":true,"created_at":DateTime::now(),"updated_at":DateTime::now(),"updated_by":"test"}).await.unwrap();
        db.collection::<Document>("assistant_model_policies").insert_one(doc!{"_id":"global","routes":{"channel":"nyxagent/channel"},
            "revision":"policy","updated_by":"test","updated_at":DateTime::now()}).await.unwrap();
        let policy=registration::get(db,&test_auth_user(&admin),&agent).await.unwrap().organization.unwrap();
        assert!(policy.channel_model && !policy.available);
        assert!(Box::pin(publish(&state,&admin,&agent)).await.is_err());
        readiness::stop_test_replica(db).await;
        server.abort(); db.drop().await.unwrap();
    })).await;
}

#[tokio::test]
async fn workspace_platform_price_outage_delays_and_recovers_without_confirmation() {
    use guild::organization::{Publication, publication};
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, org, stub, server) = organization::fixture().await;
                let db = &state.db;
                let agent = stub.agent.lock().unwrap().clone();
                let admin = guild::sync::tests::reviewer(db, &stub, &org, "admin").await;
                readiness::ready_test_replica(db).await;
                install_platform(&state, &org).await;
                Box::pin(publish(&state, &admin, &agent)).await.unwrap();
                let share = registration::current(db, &org, &agent, &id("wsp"))
                    .await
                    .unwrap()
                    .unwrap();
                for (seconds, fresh) in [(-1800, false), (3, true), (0, true)] {
                    let at = DateTime::from_chrono(Utc::now() + chrono::Duration::seconds(seconds));
                    assert!(
                        db.collection::<Document>("billing_rate_cache")
                            .update_many(doc! {}, doc! {"$set":{"synced_at":at}})
                            .await
                            .unwrap()
                            .matched_count
                            > 0
                    );
                    if fresh {
                        assert!(matches!(
                            publication(db, &share).await.unwrap(),
                            Publication::Available(_)
                        ));
                    } else {
                        assert!(matches!(
                            publication(db, &share).await.unwrap(),
                            Publication::Deferred
                        ));
                        assert!(
                            guild::organization::pending(db, doc! {"_id":&share.id})
                                .await
                                .unwrap()
                        );
                    }
                    assert!(
                        !registration::current(db, &org, &agent, &id("wsp"))
                            .await
                            .unwrap()
                            .unwrap()
                            .organization
                            .unwrap()
                            .requires_confirmation
                    );
                }
                readiness::stop_test_replica(db).await;
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn workspace_stop_withdrawal_and_ended_run_cancel_only_the_bound_engine_window() {
    use crate::services::platform_manager_contract::*;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{method, path},
    };
    registration::TEST_READY.scope((),Box::pin(async{
        let (state,org,_,server)=organization::fixture().await;
        let db=&state.db;
        let upstream=MockServer::start().await;
        Mock::given(method("POST")).and(path("/v1/responses/cancel"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status":"cancelled"}))).expect(3).mount(&upstream).await;
        let mut service=crate::models::downstream_service::test_helpers::dummy_service();
        service.id=Uuid::new_v4().to_string();
        service.slug=engine::SERVICE_SLUG.into();
        service.service_category="internal".into();
        service.auth_method="none".into();
        service.requires_user_credential=false;
        service.credential_encrypted.clear();
        service.forward_access_token=true;
        service.inject_delegation_token=false;
        service.base_url=upstream.uri();
        let destination=NyxAgentDestination::for_service(&service.id,&service.base_url);
        db.collection::<DownstreamService>("downstream_services").insert_one(service).await.unwrap();
        let (held,session)=ready(&state).await;
        let (row,thread)=start(&state,&Driver::default(),&held,&session).await;
        let key=credentials::load_for_conversation(db,&state.encryption_keys,&org,&thread.id).await.unwrap().unwrap();
        let key=RuntimeCredential{api_key_id:key.api_key_id,raw_key:key.raw_key};
        let turn=TurnRef{conversation_id:thread.id.clone(),turn_id:row.turn_id.clone().unwrap()};
        let adapter=crate::handlers::assistant_nyxagent::turn_http_egress(&thread,state.clone(),crate::handlers::assistant_team::owner_auth(&org).unwrap());
        let request=|window:&str|NyxAgentRequest{method:http::Method::POST,relative_path:"v1/responses/cancel".into(),
            body:None,idempotency_key:window.into(),destination:Some(destination.clone()),billing_policy:Some(billing::route_inventory::BillingRoutePolicy::Metered(billing::BillingIngress::Proxy))};
        let context=NyxAgentExecutionContext::Owner{user_id:org.clone(),turn,platform_origin:None,attempt:None};
        let threads=db.collection::<Document>("assistant_conversations");
        threads.update_one(doc!{"_id":&thread.id},doc!{"$set":{"active_turn.stop_requested":true,
            "active_turn.restart_admission":{"credential_id":&key.api_key_id,"window":{"key":"exact"},"reattach":{"destination_hash":&destination.0}}}}).await.unwrap();
        assert!(adapter.request(&context,&key,request("wrong")).await.is_err());
        for phase in 0..3{
            if phase==1{
                db.collection::<Document>(guild_share::COLLECTION_NAME).update_one(doc!{"agent_id":&row.agent_id},doc!{"$set":{"desired":false}}).await.unwrap();
            }
            if phase==2{
                jobs(db).update_one(doc!{"_id":&row.id},doc!{"$set":{"phase":"ended","active":false}}).await.unwrap();
                threads.update_one(doc!{"_id":&thread.id},doc!{"$set":{"active_turn":null,
                    "stopped_window":{"turn_id":&row.turn_id,"credential_id":&key.api_key_id,"window_key":"exact","destination_hash":&destination.0}}}).await.unwrap();
            }
            let result=adapter.request(&context,&key,request("exact")).await.unwrap();
            assert_eq!(result.status(),StatusCode::OK);
        }
        upstream.verify().await;
        db.drop().await.unwrap();server.abort();
    })).await;
}

#[tokio::test]
async fn workspace_republishing_a_running_agent_fences_the_turn_and_continues_once() {
    republish_interrupted(Action::Finished).await;
    republish_interrupted(Action::None).await;
}

#[tokio::test]
async fn workspace_republishing_an_interrupted_action_requires_human_resume() {
    republish_interrupted(Action::Running).await;
}

#[tokio::test]
async fn workspace_republishing_an_unknown_outcome_requires_human_resume() {
    republish_interrupted(Action::Unknown).await;
    republish_interrupted(Action::UnknownDuringRead).await;
}

#[tokio::test]
async fn workspace_republishing_after_failed_native_read_continues() {
    republish_interrupted(Action::NativeRead).await;
}

#[tokio::test]
async fn workspace_republishing_during_a_read_continues() {
    republish_interrupted(Action::RunningRead).await;
    republish_interrupted(Action::ProxyRead).await;
}

#[tokio::test]
async fn workspace_republishing_after_failed_service_reads_continues() {
    republish_interrupted(Action::Read("GET", 404)).await;
    republish_interrupted(Action::Read("POST", 502)).await;
}

#[tokio::test]
async fn workspace_republishing_after_native_input_rejection_continues() {
    republish_interrupted(Action::MissingFields).await;
    republish_interrupted(Action::MalformedWrapper).await;
}

#[tokio::test]
async fn workspace_republishing_after_refused_changes_continues() {
    republish_interrupted(Action::ProxyRefused).await;
    for status in [409, 422] {
        republish_interrupted(Action::Change(status)).await;
    }
}

#[tokio::test]
async fn workspace_republishing_after_unconfirmed_changes_requires_human_resume() {
    republish_interrupted(Action::ProxyDropped).await;
    for status in [408, 502] {
        republish_interrupted(Action::Change(status)).await;
    }
}

#[tokio::test]
async fn workspace_republishing_needs_a_successful_receipt_after_a_redirected_change() {
    for status in [404, 403, 502, 200] {
        republish_interrupted(Action::Redirect(status)).await;
    }
    republish_interrupted(Action::ProxyRedirect).await;
}

#[derive(Clone, Copy, PartialEq)]
enum Action {
    None,
    Running,
    Finished,
    Unknown,
    UnknownDuringRead,
    NativeRead,
    MissingFields,
    MalformedWrapper,
    RunningRead,
    ProxyRead,
    ProxyRefused,
    ProxyDropped,
    ProxyRedirect,
    Redirect(u16),
    Read(&'static str, u16),
    Change(u16),
}

// Exercise the universal wrapper and the real activity writes. The same
// operation name can describe either a read or a change.
async fn interrupted_call(state: &AppState, thread: &AssistantConversation, action: Action) {
    use crate::handlers::mcp_transport::chat_tool_for_test as tool;
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};
    let db = &state.db;
    let key = crate::services::key_service::get_api_key(
        db,
        &thread.user_id,
        &thread.credential_api_key_id,
    )
    .await
    .unwrap();
    let auth = Box::pin(crate::mw::auth::api_key_auth_user(
        db, &key, None, None, None,
    ))
    .await
    .unwrap();
    if matches!(
        action,
        Action::NativeRead | Action::MissingFields | Action::MalformedWrapper
    ) {
        let (name, arguments_json) = match action {
            Action::NativeRead => ("nyxid__guild_get_work", "{}"),
            Action::MissingFields => ("nyxid__guild_create_work", "{}"),
            Action::MalformedWrapper => ("nyxid__guild_create_work", "{"),
            _ => unreachable!(),
        };
        let reply = crate::handlers::mcp_transport::chat_tool_json_for_test(
            state,
            &auth,
            name,
            arguments_json,
        )
        .await;
        assert_eq!(reply["result"]["isError"], true, "{reply}");
        let active = engine::get(db, &thread.user_id, &thread.id)
            .await
            .unwrap()
            .active_turn
            .unwrap();
        let call = active.activities.last().expect("recorded native call");
        assert_eq!(call.status, "error", "{reply}");
        // The recorded reason must still let the interrupted work continue.
        let outcome = call.service_outcome.as_ref().expect("recorded reason");
        assert_eq!(outcome.stage, "invalid_request", "{reply}");
        return;
    }
    if matches!(
        action,
        Action::ProxyRead | Action::ProxyRefused | Action::ProxyDropped | Action::ProxyRedirect
    ) {
        use crate::services::{
            assistant_activity_decision as activity, assistant_service_execution, proxy_service,
        };
        install_service(db, &thread.user_id, "https://example.invalid").await;
        let connection = proxy_service::read_connection_authority(db, &thread.user_id, "first")
            .await
            .unwrap()
            .unwrap();
        let id = Uuid::new_v4().to_string();
        let proxy = activity::ProxyActivity::new(id.clone());
        let used = proxy.used.clone();
        activity::PROXY_ACTIVITY
            .scope(proxy, async {
                assistant_service_execution::check_http(
                    state,
                    &auth,
                    None,
                    None,
                    &connection.target,
                    if action == Action::ProxyRead {
                        "HEAD"
                    } else {
                        "POST"
                    },
                    "operation",
                    None,
                    &[],
                    None,
                    None,
                    &Default::default(),
                )
                .await
                .unwrap();
                activity::approval(db, auth.assistant_chat.as_ref().unwrap(), "decision", false)
                    .await
                    .unwrap();
            })
            .await;
        assert!(used.load(SeqCst));
        if action != Action::ProxyRead {
            let chat = auth.assistant_chat.as_ref().unwrap();
            let mut builder = axum::response::Response::builder().status(409);
            if action == Action::ProxyRedirect {
                builder = builder.extension(proxy_service::RedirectedFailure);
            }
            let response = builder.body(axum::body::Body::from("conflict")).unwrap();
            let response = activity::proxy_response(
                db,
                chat,
                chat.turn_id.as_deref().unwrap(),
                &id,
                false,
                Ok(response),
            )
            .await
            .unwrap();
            if action != Action::ProxyDropped {
                axum::body::to_bytes(response.into_body(), 64)
                    .await
                    .unwrap();
            }
        }
        return;
    }
    let (verb, status) = match action {
        Action::RunningRead => ("GET", 200),
        Action::Read(verb, status) => (verb, status),
        Action::Change(status) | Action::Redirect(status) => ("POST", status),
        _ => unreachable!(),
    };
    let provider = MockServer::start().await;
    install_service(db, &thread.user_id, &provider.uri()).await;
    // Give the fixture a single connection for this catalog.
    db.collection::<Document>("user_services")
        .update_one(
            doc! {"_id":"second"},
            doc! {"$set":{"slug":"other","catalog_service_id":"other"}},
        )
        .await
        .unwrap();
    let mut endpoint =
        crate::test_utils::test_service_endpoint("catalog", "operation", verb, "/operation");
    if matches!(action, Action::Read("POST", _)) {
        endpoint.risk = Some(crate::models::service_endpoint::EndpointRisk::Read);
    }
    db.collection("service_endpoints")
        .insert_one(endpoint)
        .await
        .unwrap();
    let sent = Arc::new(tokio::sync::Notify::new());
    let signal = sent.clone();
    let final_method = if matches!(action, Action::Redirect(_)) {
        Mock::given(method("POST"))
            .and(wiremock::matchers::path("/operation"))
            .respond_with(ResponseTemplate::new(303).insert_header("Location", "/receipt"))
            .expect(1)
            .mount(&provider)
            .await;
        "GET"
    } else {
        verb
    };
    Mock::given(method(final_method))
        .respond_with(move |_: &wiremock::Request| {
            signal.notify_one();
            let response = ResponseTemplate::new(status).set_body_json(json!({}));
            if action == Action::RunningRead {
                response.set_delay(Duration::from_secs(60))
            } else {
                response
            }
        })
        .mount(&provider)
        .await;
    let call = Box::pin(tool(state, &auth, "service__operation", json!({})));
    if action == Action::RunningRead {
        tokio::select! {
            () = sent.notified() => {},
            reply = call => panic!("expected a running read, got {reply}"),
        }
        let active = engine::get(db, &thread.user_id, &thread.id)
            .await
            .unwrap()
            .active_turn
            .unwrap();
        assert_eq!(active.activities.last().unwrap().status, "running");
    } else {
        let reply = call.await;
        let outcome = &reply["result"]["structuredContent"]["nyxid_service_outcome"];
        assert_eq!(outcome["downstream_status"], status, "{reply}");
        if matches!(action, Action::Redirect(403 | 404 | 502)) {
            assert_eq!(outcome["stage"], "response_body");
            assert_eq!(outcome["error_code"], "response_validation_failed");
        } else {
            assert_eq!(outcome["stage"], "downstream");
        }
    }
}

pub(super) async fn read_action(
    db: &Database,
    thread: &AssistantConversation,
    finished: bool,
) -> String {
    let turn = &thread.active_turn.as_ref().unwrap().turn_id;
    let read = engine::activity_started_for_turn(db, &thread.user_id, &thread.id, turn, "read")
        .await
        .unwrap()
        .unwrap();
    // Keep the decision correct even when the first call left the display.
    for _ in 0..engine::MAX_TURN_ACTIVITIES {
        let next = engine::activity_started_for_turn(
            db,
            &thread.user_id,
            &thread.id,
            turn,
            "another_read",
        )
        .await
        .unwrap()
        .unwrap();
        engine::activity_finished_for_turn(
            db,
            &thread.user_id,
            &thread.id,
            turn,
            &next,
            true,
            None,
        )
        .await
        .unwrap();
    }
    if finished {
        engine::activity_finished_for_turn(
            db,
            &thread.user_id,
            &thread.id,
            turn,
            &read,
            true,
            None,
        )
        .await
        .unwrap();
    }
    read
}

async fn republish_interrupted(action: Action) {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (mut state, org, stub, server) = organization::fixture().await;
                let db = &state.db.clone();
                let admin = guild::sync::tests::reviewer(db, &stub, &org, "admin").await;
                if matches!(
                    action,
                    Action::Read(..)
                        | Action::RunningRead
                        | Action::UnknownDuringRead
                        | Action::Change(_)
                        | Action::MissingFields
                        | Action::MalformedWrapper
                        | Action::Redirect(_)
                ) {
                    bill(&mut state, &org, 1_000_000).await;
                    readiness::ready_test_replica(db).await;
                    db.collection::<Document>(guild_share::COLLECTION_NAME)
                        .update_one(
                            doc! {"user_id":&org},
                            doc! {"$set":{"organization.mode":"autopilot"}},
                        )
                        .await
                        .unwrap();
                }
                let (held, session) = ready(&state).await;
                let driver = Driver::default();
                let (original, thread) = start(&state, &driver, &held, &session).await;
                response(db, &thread).await;
                if action == Action::UnknownDuringRead {
                    let turn = original.turn_id.as_deref().unwrap();
                    // A turn from before tracking still has an unclassified call.
                    engine::activity_started_for_turn(db, &org, &thread.id, turn, "read")
                        .await
                        .unwrap()
                        .unwrap();
                    db.collection::<Document>(
                        crate::models::assistant_conversation::COLLECTION_NAME,
                    )
                    .update_one(
                        doc! {"_id":&thread.id},
                        doc! {"$unset":{"active_turn.workspace_actions":""}},
                    )
                    .await
                    .unwrap();
                    Box::pin(interrupted_call(&state, &thread, Action::RunningRead)).await;
                } else if matches!(action, Action::Running | Action::Finished | Action::Unknown) {
                    let first = read_action(db, &thread, action == Action::Finished).await;
                    if action == Action::Unknown {
                        use crate::services::service_tool_outcome as outcome;
                        let lost = outcome::build(
                            outcome::ServiceToolStage::TransportUnknown,
                            None,
                            Some("provider_outcome_unknown"),
                            None,
                            None,
                        );
                        engine::activity_finished_for_turn_with_outcome(
                            db,
                            &org,
                            &thread.id,
                            original.turn_id.as_ref().unwrap(),
                            &first,
                            engine::ActivityResult::Tool {
                                action_class: None,
                                ok: false,
                                outcome: Some(&lost),
                            },
                            None,
                        )
                        .await
                        .unwrap();
                    }
                } else if action != Action::None {
                    Box::pin(interrupted_call(&state, &thread, action)).await;
                }
                db.collection::<Document>("assistant_agents")
                    .update_one(
                        doc! {"_id":&original.agent_id},
                        doc! {"$set":{"model":"nyxagent/research"}},
                    )
                    .await
                    .unwrap();
                Box::pin(publish(&state, &admin, &original.agent_id))
                    .await
                    .unwrap();
                assert!(store::owned(db, &original).await.is_err());
                let current = acquire(&state).await;
                assert_eq!(current.id, original.id);
                assert_eq!(current.credit_reason.as_deref(), Some("publication"));
                Box::pin(remote::settle(
                    &state,
                    db,
                    &current,
                    Some(authorization::WAIT),
                ))
                .await
                .unwrap();
                let paused = jobs(db)
                    .find_one(doc! {"_id":&current.id})
                    .await
                    .unwrap()
                    .unwrap();
                if matches!(
                    action,
                    Action::Running
                        | Action::Unknown
                        | Action::UnknownDuringRead
                        | Action::ProxyDropped
                        | Action::ProxyRedirect
                        | Action::Redirect(403 | 404 | 502)
                        | Action::Change(408 | 502)
                ) {
                    assert_eq!(paused.reason.as_deref(), Some("restart_required"));
                    assert!(stub.resumes.lock().unwrap().is_empty());
                    server.abort();
                    db.drop().await.unwrap();
                    return;
                }
                assert_eq!(paused.phase, "waiting", "reason {:?}", paused.reason);
                Box::pin(continue_after_pause(
                    &state,
                    &stub,
                    &driver,
                    &thread,
                    "nyxagent/research",
                ))
                .await;
                server.abort();
                db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn workspace_settled_result_survives_readiness_loss_without_another_turn() {
    let (state, stub, server, row, session) = registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, stub, server) = organization::fixture().await;
                let db = &state.db;
                let (held, session) = ready(&state).await;
                let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
                response(db, &thread).await;
                Box::pin(engine::finish_turn(
                    db,
                    &thread,
                    &thread.credential_api_key_id,
                    &Uuid::new_v4().to_string(),
                    &engine::TurnResult {
                        text: "Paid result".into(),
                        session_id: None,
                        response_id: None,
                        error: None,
                    },
                ))
                .await
                .unwrap();
                let settled = store::owned(db, &row).await.unwrap();
                assert_eq!(settled.phase, "settled");
                (state, stub, server, settled, session)
            }),
        )
        .await;
    let db = &state.db;
    let driver = Driver::default();
    let (_tx, mut wake) = broadcast::channel(1);
    let (_lease, current) = tokio::sync::watch::channel(session);
    tokio::time::timeout(
        Duration::from_secs(3),
        Box::pin(super::super::execute(
            &state,
            db,
            row.clone(),
            &driver,
            &mut wake,
            current.clone(),
        )),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(stub.finishes.lock().unwrap().is_empty());
    assert!(store::owned(db, &row).await.is_err());
    let mut page = json!({"id":&row.item,"status":"working"});
    guild::capacity::annotate(
        &state,
        &row.workspace_id,
        None,
        guild::capacity::Surface::Item,
        &mut page,
    )
    .await
    .unwrap();
    assert_eq!(page["local_wait"]["reason"], "organization_wait");
    jobs(db)
        .update_one(
            doc! {"_id":&row.id,"phase":"settled","delivery_wait_at":{"$type":"date"}},
            doc! {"$currentDate":{"due_at":true}},
        )
        .await
        .unwrap();
    let row = acquire(&state).await;
    registration::TEST_READY
        .scope(
            (),
            Box::pin(super::super::execute(
                &state, db, row, &driver, &mut wake, current,
            )),
        )
        .await
        .unwrap();
    assert_eq!(driver.starts.load(SeqCst), 0);
    let sent = stub.finishes.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1["result"]["summary"], "Paid result");
    server.abort();
    db.drop().await.unwrap();
}

async fn settled_after_deadline(personal: bool, children: bool, minutes: i64) {
    let (state, stub, server, row, session) = registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, stub, server) = if personal {
                    guild::sync::tests::fixture().await
                } else {
                    organization::fixture().await
                };
                let db = &state.db;
                let (held, session) = ready(&state).await;
                let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
                response(db, &thread).await;
                Box::pin(engine::finish_turn(
                    db,
                    &thread,
                    &thread.credential_api_key_id,
                    &Uuid::new_v4().to_string(),
                    &engine::TurnResult {
                        text: "Paid result".into(),
                        session_id: None,
                        response_id: None,
                        error: None,
                    },
                ))
                .await
                .unwrap();
                let settled = store::owned(db, &row).await.unwrap();
                assert_eq!(settled.phase, "settled");
                (state, stub, server, settled, session)
            }),
        )
        .await;
    let db = &state.db;
    let old = DateTime::from_chrono(Utc::now() - chrono::Duration::minutes(minutes));
    let past = DateTime::from_chrono(Utc::now() + chrono::Duration::minutes(30 - minutes));
    let mut set = doc! {"sent_at":old,"deadline":past};
    let expired = !children && minutes > 1440;
    if expired {
        set.insert("delivery_wait_at", old);
    }
    if children {
        set.insert("has_children", true);
    }
    jobs(db)
        .update_one(doc! {"_id":&row.id}, doc! {"$set":set})
        .await
        .unwrap();
    let driver = Driver::default();
    let (_tx, mut wake) = broadcast::channel(1);
    let (_lease, current) = tokio::sync::watch::channel(session);
    let row = store::owned(db, &row).await.unwrap();
    if !personal && minutes == 31 {
        // Delivery never authorizes an extra tool or a stale claim.
        assert!(
            jobs(db)
                .find_one(store::live(&row.id, row.epoch, row.generation))
                .await
                .unwrap()
                .is_none()
        );
        let mut stale = row.clone();
        stale.epoch += 1;
        assert!(
            jobs(db)
                .find_one(store::delivery(&stale))
                .await
                .unwrap()
                .is_none()
        );
        stale.epoch = row.epoch;
        stale.generation += 1;
        assert!(
            jobs(db)
                .find_one(store::delivery(&stale))
                .await
                .unwrap()
                .is_none()
        );
        for (field, value) in [
            ("revoked", bson::Bson::Boolean(true)),
            ("lease_until", old.into()),
            ("remote_until", old.into()),
        ] {
            let before = jobs(db)
                .clone_with_type::<Document>()
                .find_one_and_update(doc! {"_id":&row.id}, doc! {"$set":{field:value}})
                .await
                .unwrap()
                .unwrap();
            assert!(
                jobs(db)
                    .find_one(store::delivery(&row))
                    .await
                    .unwrap()
                    .is_none()
            );
            jobs(db)
                .clone_with_type::<Document>()
                .replace_one(doc! {"_id":&row.id}, before)
                .await
                .unwrap();
        }
    }
    registration::TEST_READY
        .scope(
            (),
            Box::pin(tokio::time::timeout(
                Duration::from_secs(8),
                super::super::execute(&state, db, row.clone(), &driver, &mut wake, current),
            )),
        )
        .await
        .unwrap()
        .unwrap();
    let last = jobs(db)
        .find_one(doc! {"_id":&row.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(last.phase, "ended");
    let timeout = (personal || children) && minutes >= 30;
    assert_eq!(
        last.reason.as_deref(),
        Some(if expired {
            "delivery_timeout"
        } else if timeout {
            "timeout"
        } else {
            "submitted"
        })
    );
    let sent = stub.finishes.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    if expired {
        assert_eq!(sent[0].1["failure"]["code"], "delivery_timeout");
        assert!(
            sent[0].1["failure"]["message"]
                .as_str()
                .unwrap()
                .contains("24 hours")
        );
    } else if timeout {
        assert_eq!(sent[0].1["failure"]["code"], "timeout");
    } else {
        assert_eq!(sent[0].1["result"]["summary"], "Paid result");
    }
    assert_eq!(driver.starts.load(SeqCst), 0);
    server.abort();
    db.drop().await.unwrap();
}

#[tokio::test]
async fn settled_after_deadline_result_organization() {
    settled_after_deadline(false, false, 31).await;
    settled_after_deadline(false, false, 29).await;
    settled_after_deadline(false, false, 1441).await;
    settled_after_deadline(false, true, guild::limits::CHILD_WAIT.num_minutes() + 1).await;
}

#[tokio::test]
async fn settled_after_deadline_result_personal() {
    settled_after_deadline(true, false, 31).await;
    settled_after_deadline(true, false, 29).await;
}

#[tokio::test]
async fn settled_after_deadline_result_personal_with_children() {
    settled_after_deadline(true, true, guild::limits::CHILD_WAIT.num_minutes() + 1).await;
}

#[tokio::test]
async fn operator_changes_preserve_workspace_publication() {
    use guild::organization::{Publication, publication};
    let check = async {
        for case in [
            "model",
            "offering",
            "route_added",
            "route_credential",
            "none",
        ] {
            let (state, org, stub, server) = organization::fixture().await;
            let db = &state.db;
            let agent = stub.agent.lock().unwrap().clone();
            let admin = guild::sync::tests::reviewer(db, &stub, &org, "admin").await;
            readiness::ready_test_replica(db).await;
            let offering = install_platform(&state, &org).await;
            Box::pin(publish(&state, &admin, &agent)).await.unwrap();
            let share = registration::current(db, &org, &agent, &id("wsp"))
                .await
                .unwrap()
                .unwrap();
            assert!(matches!(
                publication(db, &share).await.unwrap(),
                Publication::Available(_)
            ));
            use crate::models::platform_model::*;
            let models = db.collection::<Document>(COLLECTION_NAME);
            let services = db.collection::<Document>("downstream_services");
            let routing = db.collection::<RoutingRevision>(ROUTING_COLLECTION);
            let model = models.find_one(doc! {}).await.unwrap().unwrap();
            let mut rev = routing.find_one(doc! {}).await.unwrap().unwrap();
            match case {
                "model" => {
                    models
                        .update_many(doc! {}, doc! {"$set":{"enabled":false}})
                        .await
                        .unwrap();
                }
                "offering" => {
                    services
                        .update_one(doc! {"_id":&offering}, doc! {"$set":{"is_active":false}})
                        .await
                        .unwrap();
                }
                "route_credential" => {
                    services
                        .update_one(
                            doc! {"_id":&rev.routes[0].credential_service_id},
                            doc! {"$set":{"is_active":false}},
                        )
                        .await
                        .unwrap();
                }
                "route_added" => {
                    // A second route to the same provider with its own credential.
                    let mut cred = services
                        .find_one(doc! {"_id":&rev.routes[0].credential_service_id})
                        .await
                        .unwrap()
                        .unwrap();
                    let new = Uuid::new_v4().to_string();
                    cred.insert("_id", &new);
                    cred.insert("slug", "second-route");
                    services.insert_one(cred).await.unwrap();
                    let mut route = rev.routes[0].clone();
                    route.id = Uuid::new_v4().to_string();
                    route.credential_service_id = new;
                    route.priority += 1;
                    rev.id = Uuid::new_v4().to_string();
                    rev.routes.push(route);
                    routing.insert_one(&rev).await.unwrap();
                    models
                        .update_many(doc! {}, doc! {"$set":{"routing_revision_id":&rev.id}})
                        .await
                        .unwrap();
                }
                _ => {}
            }
            let during = match publication(db, &share).await {
                Ok(Publication::Available(_)) => "available",
                Ok(Publication::Withdrawn) => "withdrawn",
                Ok(Publication::Deferred) => "deferred",
                Ok(Publication::Confirmation) => "confirmation",
                Err(_) => "error",
            };
            let pending = guild::organization::pending(db, doc! {"_id":&share.id}).await;
            // The operator turns it back on.
            match case {
                "model" => {
                    models
                        .update_many(
                            doc! {},
                            doc! {"$set":{"enabled":model.get("enabled").unwrap().clone()}},
                        )
                        .await
                        .unwrap();
                }
                "offering" | "route_credential" => {
                    services
                        .update_many(doc! {}, doc! {"$set":{"is_active":true}})
                        .await
                        .unwrap();
                }
                "route_added" => {
                    models
                                .update_many(
                                    doc! {},
                                    doc! {"$set":{"routing_revision_id":model.get("routing_revision_id").unwrap().clone()}},
                                )
                                .await
                                .unwrap();
                }
                _ => {}
            }
            let share = registration::current(db, &org, &agent, &id("wsp"))
                .await
                .unwrap()
                .unwrap();
            let after = match publication(db, &share).await {
                Ok(Publication::Available(_)) => "available",
                Ok(Publication::Withdrawn) => "withdrawn",
                Ok(Publication::Deferred) => "deferred",
                Ok(Publication::Confirmation) => "confirmation",
                Err(_) => "error",
            };
            let expected = if matches!(case, "model" | "offering" | "route_credential") {
                "deferred"
            } else {
                "available"
            };
            assert_eq!(during, expected, "{case}");
            assert_eq!(after, "available", "{case}");
            assert!(!share.organization.as_ref().unwrap().requires_confirmation);
            assert!(pending.unwrap());
            if case == "none" {
                models
                    .update_many(doc! {}, doc! {"$set":{"entitlements.rules":[]}})
                    .await
                    .unwrap();
                assert!(matches!(
                    publication(db, &share).await.unwrap(),
                    Publication::Confirmation
                ));
            }
            readiness::stop_test_replica(db).await;
            server.abort();
            db.drop().await.unwrap();
        }
    };
    registration::TEST_READY.scope((), Box::pin(check)).await;
}

async fn continue_after_pause(
    state: &AppState,
    stub: &Arc<Remote>,
    driver: &Driver,
    thread: &AssistantConversation,
    expected: &str,
) {
    let db = &state.db;
    Box::pin(authorization::resume(state, db, &acquire(state).await))
        .await
        .unwrap();
    assert_eq!(stub.resumes.lock().unwrap().len(), 1);
    scenarios::reoffer(state, stub, 2, 2).await;
    let next = store::reserve(db, &acquire(state).await)
        .await
        .unwrap()
        .unwrap();
    let directory = Directory::connect(state).await.ok().unwrap();
    let next = remote::claim(state, db, &next, &directory)
        .await
        .unwrap()
        .unwrap();
    let next = recovery::prepare(db, &next).await.unwrap();
    let session = remote::Session::resume(state, db, &next)
        .await
        .unwrap()
        .unwrap();
    let (next, continued) = start(state, driver, &next, &session).await;
    assert_eq!(continued.id, thread.id);
    assert_ne!(
        continued.credential_api_key_id,
        thread.credential_api_key_id
    );
    assert_eq!(continued.model, expected);
    response(db, &continued).await;
    Box::pin(finish(state, &next, &continued)).await;
    assert_eq!(driver.starts.load(SeqCst), 2);
    assert_eq!(
        stub.finishes
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, f)| f["result"]["summary"] == "Done")
            .count(),
        1
    );
}

#[tokio::test]
async fn workspace_finished_read_survives_service_or_readiness_pause() {
    for outage in [false, true] {
        let (state, stub, server, driver, held, session, thread) = registration::TEST_READY
            .scope(
                (),
                Box::pin(async {
                    let (state, _, stub, server) = organization::fixture().await;
                    let (held, session) = ready(&state).await;
                    let driver = Driver::default();
                    let (_, thread) = start(&state, &driver, &held, &session).await;
                    response(&state.db, &thread).await;
                    read_action(&state.db, &thread, true).await;
                    (state, stub, server, driver, held, session, thread)
                }),
            )
            .await;
        let db = &state.db;
        let services = db.collection::<Document>("downstream_services");
        let filter = doc! {"slug":crate::services::assistant_direct::DIRECT_LLM_SLUG};
        let (_tx, mut wake) = broadcast::channel(1);
        let (_lease, current) = tokio::sync::watch::channel(session);
        let run = Box::pin(super::super::execute(
            &state,
            db,
            held.clone(),
            &driver,
            &mut wake,
            current,
        ));
        if outage {
            assert!(store::share(db, &held).await.unwrap().is_none());
            run.await.unwrap();
        } else {
            services
                .update_one(filter.clone(), doc! {"$set":{"is_active":false}})
                .await
                .unwrap();
            registration::TEST_READY
                .scope((), async {
                    assert!(
                        watch(db, &thread, &thread.active_turn.as_ref().unwrap().turn_id)
                            .await
                            .is_err()
                    );
                    run.await.unwrap();
                })
                .await;
            services
                .update_one(filter, doc! {"$set":{"is_active":true}})
                .await
                .unwrap();
        }
        let paused = jobs(db)
            .find_one(doc! {"_id":&held.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(paused.phase, "waiting");
        assert_eq!(paused.credit_reason.as_deref(), Some("publication"));
        registration::TEST_READY
            .scope(
                (),
                Box::pin(continue_after_pause(
                    &state,
                    &stub,
                    &driver,
                    &thread,
                    &thread.model,
                )),
            )
            .await;
        db.drop().await.unwrap();
        server.abort();
    }
}

#[tokio::test]
async fn workspace_organization_default_changes_once_and_explicit_profile_stays_exact() {
    for explicit in [false, true] {
        registration::TEST_READY.scope((),Box::pin(async {
            let (state,org,stub,server)=organization::fixture().await;
            let db=&state.db;
            let agent=stub.agent.lock().unwrap().clone();
            let admin=guild::sync::tests::reviewer(db,&stub,&org,"admin").await;
            readiness::ready_test_replica(db).await;
            let choice=if explicit {engine::DEFAULT_MODEL} else {"auto"};
            db.collection::<Document>("assistant_agents").update_one(doc!{"_id":&agent},doc!{"$set":{"model":engine::DEFAULT_MODEL,"model_choice":choice}}).await.unwrap();
            db.collection::<Document>("feature_flag_overrides").insert_one(doc!{"_id":"policy","flag_key":crate::services::assistant_model_policy::FLAG,
                "target_kind":"global","enabled":true,"created_at":DateTime::now(),"updated_at":DateTime::now(),"updated_by":"test"}).await.unwrap();
            Box::pin(publish(&state,&admin,&agent)).await.unwrap();
            let before=registration::current(db,&org,&agent,&id("wsp")).await.unwrap().unwrap();
            let view=async || registration::get(db,&test_auth_user(&admin),&agent).await.unwrap();
            let version=view().await.organization.unwrap().version;
            db.collection::<Document>("assistant_model_policies").insert_one(doc!{"_id":"global","routes":{"channel":"nyxagent/research"},
                "revision":"policy","updated_by":"test","updated_at":DateTime::now()}).await.unwrap();
            let form=view().await;
            assert_eq!(form.single.requires_confirmation,Some(false));
            assert_eq!(version,form.organization.unwrap().version);
            let (held,session)=ready(&state).await;
            let (row,thread)=start(&state,&Driver::default(),&held,&session).await;
            let expected=if explicit {engine::DEFAULT_MODEL} else {"nyxagent/research"};
            assert_eq!(thread.model,expected);
            let after=store::share(db,&row).await.unwrap().unwrap();
            assert_eq!(after.generation,before.generation);
            let (prior,current)=(before.organization.unwrap(),after.organization.unwrap());
            assert_eq!(prior.publication_id,current.publication_id);
            assert!(prior.mode==current.mode);
            assert_eq!(current.model_route.unwrap().profile,expected);
            let grant=guild::organization::conversation(db,&thread).await.unwrap().unwrap();
            assert_eq!(grant.workspace().unwrap().route.profile,expected);
            assert_eq!(db.collection::<Document>("security_effect_intents").count_documents(doc!{
                "event.event_type":"assistant.workspace.default_model_changed","event.event_data.previous_profile":engine::DEFAULT_MODEL,
                "event.event_data.profile":"nyxagent/research","event.event_data.owner_id":&org}).await.unwrap(),u64::from(!explicit));
            response(db,&thread).await;
            Box::pin(finish(&state,&row,&thread)).await;
            readiness::stop_test_replica(db).await;
            server.abort();
            db.drop().await.unwrap();
        })).await;
    }
}

#[tokio::test]
async fn workspace_default_without_a_grant_uses_the_next_policy_route() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(default_change(false, true, Some("nyxagent/research"))),
        )
        .await;
}

#[tokio::test]
async fn workspace_default_without_organization_entitlement_uses_the_builtin() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(default_change(true, false, Some(engine::DEFAULT_MODEL))),
        )
        .await;
}

#[tokio::test]
async fn workspace_default_without_an_authorized_route_requests_confirmation_once() {
    registration::TEST_READY
        .scope((), Box::pin(default_change(false, true, None)))
        .await;
}

async fn default_change(granted: bool, entitled: bool, expected: Option<&str>) {
    use crate::models::platform_model::{COLLECTION_NAME as MODELS, PlatformModel};
    use guild::organization::{Publication, publication};
    let (state, org, stub, server) = organization::fixture().await;
    let db = &state.db;
    let agent = stub.agent.lock().unwrap().clone();
    let admin = guild::sync::tests::reviewer(db, &stub, &org, "admin").await;
    readiness::ready_test_replica(db).await;
    let offering = install_platform(&state, &org).await;
    let models = db.collection::<PlatformModel>(MODELS);
    let model = models.find_one(doc! {}).await.unwrap().unwrap();
    db.collection::<Document>("feature_flag_overrides").insert_one(doc!{"_id":"policy","flag_key":crate::services::assistant_model_policy::FLAG,
        "target_kind":"global","enabled":true,"created_at":DateTime::now(),"updated_at":DateTime::now(),"updated_by":"test"}).await.unwrap();
    let grants: Vec<_> = granted.then_some(offering).into_iter().collect();
    db.collection::<Document>("assistant_agents").update_one(doc!{"_id":&agent},
        doc!{"$set":{"model":engine::DEFAULT_MODEL,"model_choice":"auto","grants.platform_service_ids":grants}}).await.unwrap();
    Box::pin(publish(&state, &admin, &agent)).await.unwrap();
    let current = async || {
        registration::current(db, &org, &agent, &id("wsp"))
            .await
            .unwrap()
            .unwrap()
    };
    let before = current().await;
    let policies = db.collection::<Document>("assistant_model_policies");
    let policy = |scope: &str, profile: &str| {
        doc! {"_id":scope,"routes":{"channel":profile},
        "revision":"changed","updated_by":"test","updated_at":DateTime::now()}
    };
    policies
        .insert_one(policy(&format!("org:{org}"), &model.public_id))
        .await
        .unwrap();
    if !entitled {
        models
            .update_one(
                doc! {"_id":&model.id},
                doc! {"$set":{"entitlements.rules":[]}},
            )
            .await
            .unwrap();
    }
    if expected == Some("nyxagent/research") {
        policies
            .insert_one(policy("global", "nyxagent/research"))
            .await
            .unwrap();
    } else if expected.is_none() {
        // The built-in has lost its connection as well.
        db.collection::<Document>("downstream_services")
            .delete_one(doc! {"slug":crate::services::assistant_direct::DIRECT_LLM_SLUG})
            .await
            .unwrap();
    }
    let notices =
        db.collection::<Document>(crate::services::assistant_service_execution::COLLECTION);
    let confirmation = doc! {"reason":"needs_confirmation","organization":&org,"user_id":&admin,"share":&before.id};
    let runtime = &state.guild.as_ref().unwrap().runtime_id;
    for _ in 0..2 {
        let mut tx = db.client().start_session().await.unwrap();
        guild::sync::workspace_changed(db, &mut tx, runtime, &id("wsp"))
            .await
            .unwrap();
        assert!(Box::pin(guild::sync::one(&state, runtime)).await.unwrap());
        let share = current().await;
        assert_eq!(share.generation, before.generation);
        assert_eq!(
            share.organization.as_ref().unwrap().requires_confirmation,
            expected.is_none()
        );
        assert_eq!(
            notices.count_documents(confirmation.clone()).await.unwrap(),
            u64::from(expected.is_none())
        );
        let published = Box::pin(publication(db, &share)).await.unwrap();
        if expected.is_some() {
            assert!(matches!(published, Publication::Available(_)));
        } else {
            assert!(matches!(published, Publication::Confirmation));
        }
    }
    let form = registration::get(db, &test_auth_user(&admin), &agent)
        .await
        .unwrap();
    assert_eq!(form.organization.unwrap().available, expected.is_some());
    if let Some(profile) = expected {
        let (held, session) = ready(&state).await;
        let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
        assert_eq!(thread.model, profile);
        let access = guild::organization::conversation(db, &thread)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(access.workspace().unwrap().route.profile, profile);
        response(db, &thread).await;
        Box::pin(finish(&state, &row, &thread)).await;
    }
    readiness::stop_test_replica(db).await;
    server.abort();
    db.drop().await.unwrap();
}
