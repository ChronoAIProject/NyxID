//! Actual HTTP/MCP managed paths retain final authority and exact funding proof.
use super::*;
use crate::models::{
    billing_wallet::BillingWallet,
    credits::Credits,
    downstream_service::{PlatformKeyAudience, PlatformKeyConfig},
    managed_execution::{ManagedExecution, ManagedExecutionState},
    service_billing::{
        BillingMetric, LanePriceComponent, LanePricing, ManagedExecutionContract,
        PricingSyncStatus, ServiceBilling,
    },
    usage_meter::UsageMeterRow,
};
use crate::services::{mcp_service, telnyx_platform_service as telnyx};
use std::sync::Arc;
use tokio::sync::Notify;

fn request() -> Value {
    json!({"model":"policy-managed-model","messages":[{"role":"user","content":"Hello"}],"max_tokens":20,"stream":false})
}
fn response(valid: bool) -> String {
    let mut body = json!({"id":"completion_policy_test","model":"policy-managed-model",
        "choices":[{"message":{"role":"assistant","content":"Hello"}}],
        "usage":{"prompt_tokens":50,"completion_tokens":5,"total_tokens":55,"prompt_tokens_details":{"cached_tokens":10}}});
    if !valid {
        body["usage"]
            .as_object_mut()
            .unwrap()
            .remove("prompt_tokens_details");
    }
    let body = body.to_string();
    format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}
fn billing() -> ServiceBilling {
    ServiceBilling {
        platform_billable: true,
        managed_execution: Some(ManagedExecutionContract {
            model: "policy-managed-model".into(),
            max_input_tokens: 100,
            max_output_tokens: 20,
            max_request_bytes: 4096,
            max_response_bytes: 4096,
            tariff_version: "policy-test-v1".into(),
            tariff_source: "https://developers.telnyx.com/docs/inference".into(),
            tariff_verified_at: Utc::now() - Duration::minutes(1),
        }),
        platform_key_pricing: Some(LanePricing {
            model_prices: Vec::new(),
            metric: BillingMetric::InputTokens,
            credits_per_unit: "0.000000000002".into(),
            lago_metric_code: "policy_managed_input".into(),
            sync_status: PricingSyncStatus::Synced,
            sync_error: None,
            operations: vec![],
            components: vec![
                LanePriceComponent {
                    metric: BillingMetric::OutputTokens,
                    credits_per_unit: "0.000000000003".into(),
                    lago_metric_code: "policy_managed_output".into(),
                    sync_status: PricingSyncStatus::Synced,
                    sync_error: None,
                },
                LanePriceComponent {
                    metric: BillingMetric::CacheReadTokens,
                    credits_per_unit: "0.000000000001".into(),
                    lago_metric_code: "policy_managed_cache".into(),
                    sync_status: PricingSyncStatus::Synced,
                    sync_error: None,
                },
            ],
        }),
        ..Default::default()
    }
}
async fn fixture(trailing: bool) -> (Fixture, String, String) {
    let mut f = orchestrator_fixture("managed_policy_routes").await;
    mode(&f, AccessMode::Autopilot).await;
    crate::db::ensure_indexes(&f.state.db).await.unwrap();
    crate::services::billing::ledger::init_billing_ledger_hmac_key(zeroize::Zeroizing::new(
        crate::services::billing::ledger::TEST_BILLING_LEDGER_HMAC_KEY,
    ));
    f.state.billing = Arc::new(crate::billing_integration_tests::billing_service(
        &f.state.db,
        Arc::new(crate::billing_integration_tests::FakeLago::default()),
        0,
    ));
    let now = bson::DateTime::now();
    f.state
        .db
        .collection::<Document>("billing_migrations")
        .update_one(doc! {"_id":"exact-v2"}, doc! {"$set":{"completed_at":now}})
        .upsert(true)
        .await
        .unwrap();
    let wallet: BillingWallet = bson::from_document(doc! {
        "_id":Uuid::new_v4().to_string(),"owner_id":&f.owner,"lago_customer_id":"customer","lago_subscription_id":"subscription","lago_wallet_id":"wallet",
        "plan_kind":"prepaid","balance_credits":Credits::from_pico(10000).unwrap(),"reserved_credits":Credits::ZERO,"collection_state":"good",
        "balance_synced_at":now,"created_at":now,"updated_at":now,
    }).unwrap();
    f.state
        .db
        .collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
        .insert_one(wallet)
        .await
        .unwrap();
    for (code, pico) in [
        ("policy_managed_input", 2),
        ("policy_managed_output", 3),
        ("policy_managed_cache", 1),
    ] {
        f.state
            .db
            .collection("billing_rate_cache")
            .insert_one(crate::models::billing_rate_cache::BillingRateCache {
                id: format!("{code}:*"),
                lago_metric_code: code.into(),
                model: None,
                credits_per_unit_micros: 0,
                credits_per_unit_pico: Some(pico),
                synced_at: Utc::now(),
                retired_at: None,
            })
            .await
            .unwrap();
    }
    let mut service = test_utils::test_auto_connected_catalog_service();
    service.slug = "managed-policy".into();
    service.base_url = if trailing {
        "https://api.telnyx.com/v2/"
    } else {
        "https://api.telnyx.com/v2"
    }
    .into();
    service.auth_method = "bearer".into();
    service.service_category = "internal".into();
    service.platform_key = Some(PlatformKeyConfig {
        purpose: Default::default(),
        enabled: true,
        audience: PlatformKeyAudience::Restricted,
        allowed_owner_ids: vec![f.owner.clone()],
    });
    crate::services::credential_test_fixtures::catalog_secret(
        &f.state.encryption_keys,
        &mut service,
        Uuid::new_v4().to_string().as_bytes(),
    )
    .await;
    service.billing = Some(billing());
    telnyx::validate_catalog(&service).unwrap();
    let catalog = service.id.clone();
    f.state
        .db
        .collection("downstream_services")
        .insert_one(service)
        .await
        .unwrap();
    let mut endpoint = test_utils::test_service_endpoint(
        &catalog,
        "complete",
        "POST",
        &format!("/{}", telnyx::CHAT_PATH),
    );
    endpoint.request_body_required = true;
    endpoint.request_content_type = Some("application/json".into());
    endpoint.request_body_schema = Some(json!({"type":"object","properties":{
        "model":{"type":"string"},"messages":{"type":"array","items":{"type":"object"}},
        "max_tokens":{"type":"integer"},"stream":{"type":"boolean"}},
        "required":["model","messages","max_tokens"]}));
    f.state
        .db
        .collection("service_endpoints")
        .insert_one(endpoint)
        .await
        .unwrap();
    let id = connection(&f, &f.owner, "managed-policy", Some(&catalog)).await;
    f.state.db.collection::<Document>("user_services").update_one(doc! {"_id":&id},
        doc! {"$set":{"credential_binding":"platform","auth_method":"bearer","auth_key_name":"Authorization"}}).await.unwrap();
    super::compatibility::grant(&f, &id).await;
    f.auth.allowed_service_ids.push(id.clone());
    choose(&f, &id).await;
    (f, id, catalog)
}
// Keep the resource owner distinct from the acting person and billing wallet.
async fn org_connection(f: &Fixture, id: &str, catalog: &str) {
    let owner = org(f).await;
    let row = crate::services::user_service_service::find_user_service_by_id(&f.state.db, id)
        .await
        .unwrap()
        .unwrap();
    f.state
        .db
        .collection::<Document>("user_services")
        .update_one(doc! {"_id":&id}, doc! {"$set":{"user_id":&owner}})
        .await
        .unwrap();
    f.state
        .db
        .collection::<Document>("user_endpoints")
        .update_one(
            doc! {"_id":row.endpoint_id},
            doc! {"$set":{"user_id":&owner}},
        )
        .await
        .unwrap();
    f.state
        .db
        .collection::<Document>("downstream_services")
        .update_one(
            doc! {"_id":&catalog},
            doc! {"$set":{"platform_key.allowed_owner_ids":[&owner]}},
        )
        .await
        .unwrap();
}

async fn call(f: &Fixture, id: &str, mcp: bool) -> crate::errors::AppResult<u16> {
    if !mcp {
        use axum::{
            body::{Body, to_bytes},
            extract::{Path, State},
            http::Request,
        };
        let mut auth = f.auth.clone();
        auth.assistant_chat = f.auth.api_key_id.as_ref().map(|_| Arc::new(f.chat.clone()));
        let mut request = Request::builder()
            .method("POST")
            .uri(format!(
                "/api/v1/proxy/s/managed-policy/{}",
                telnyx::CHAT_PATH
            ))
            .header("content-type", "application/json")
            .body(Body::from(request().to_string()))
            .unwrap();
        request.extensions_mut().insert(
            crate::services::billing::route_inventory::BillingRoutePolicy::Metered(
                crate::services::billing::BillingIngress::Proxy,
            ),
        );
        let response = crate::handlers::proxy::proxy_request_by_slug(
            State(f.state.clone()),
            auth,
            Default::default(),
            Path(("managed-policy".into(), telnyx::CHAT_PATH.into())),
            request,
        )
        .await?;
        let status = response.status().as_u16();
        to_bytes(response.into_body(), 8192).await.unwrap();
        return Ok(status);
    }
    let services =
        mcp_service::load_user_tools_all(&f.state.db, &f.state.node_ws_manager, &f.owner).await?;
    let service = services
        .iter()
        .find(|s| s.service_id == id)
        .expect("managed connection is published");
    let endpoint = service
        .endpoints
        .iter()
        .find(|e| e.name == "complete")
        .unwrap();
    let prepared = mcp_service::prepare_proxy_tool_call(service, endpoint, &request())?;
    let context = mcp_service::McpExecContext {
        calling_app: None,
        principal: Box::new(crate::services::identity_service::PrincipalClaims::from_auth(&f.auth)),
        strict_response_utf8: false,
        execution_permission: None,

        attachment_owner_key: false,
        assistant_chat: f.auth.api_key_id.as_ref().map(|_| &f.chat),
        response_body_limit: None,
        actor_user_id: None,
        caller_token: None,
        delegation_restrictions: Default::default(),
        attribution: None,
        org_agent_access: None,
        agent_owner: None,
        operation_scopes: None,
        api_key_id: f.auth.api_key_id.as_deref(),
        api_key_credential_id: f.auth.api_key_credential_id.as_deref(),
        allow_all_nodes: true,
        allowed_node_ids: &[],
    };
    let response = mcp_service::execute_tool_response(
        &f.state.http_client,
        &f.state.db,
        &f.state.encryption_keys,
        &f.state.node_ws_manager,
        &f.state.billing,
        &f.owner,
        &f.owner,
        service,
        endpoint,
        prepared,
        &f.state.jwt_keys,
        &f.state.config,
        &f.state.connection_expiry_notifier,
        &f.state.token_exchange_cache,
        &f.state.cloud_response_cache,
        &context,
        crate::services::billing::route_inventory::internal_node_dispatch_permit(),
    )
    .await?;
    Ok(response.status)
}
async fn execution(f: &Fixture) -> ManagedExecution {
    f.state
        .db
        .collection::<ManagedExecution>(crate::models::managed_execution::COLLECTION_NAME)
        .find_one(doc! {})
        .await
        .unwrap()
        .unwrap()
}
async fn wallet(f: &Fixture) -> BillingWallet {
    f.state
        .db
        .collection::<BillingWallet>(crate::models::billing_wallet::COLLECTION_NAME)
        .find_one(doc! {"owner_id":&f.owner})
        .await
        .unwrap()
        .unwrap()
}
async fn receipt_count(f: &Fixture) -> u64 {
    f.state
        .db
        .collection::<Document>("assistant_acknowledgements")
        .count_documents(
            doc! {"conversation_id":&f.row.id,"decided_by":"access_mode","status":"allowed"},
        )
        .await
        .unwrap()
}
fn pinned_telnyx(
    fixture: &nyxid_service_adapters::test_support::ScriptedFixture,
) -> crate::services::channel_media_service::TestPinnedTransport {
    let certificate = fixture.certificate.clone();
    crate::services::channel_media_service::TestPinnedTransport {
        host: "api.telnyx.com".into(),
        target: format!("https://api.telnyx.com/v2/{}", telnyx::CHAT_PATH),
        addresses: vec![fixture.address],
        builder: Arc::new(move || {
            reqwest::Client::builder().add_root_certificate(certificate.clone())
        }),
    }
}
fn pause() -> telnyx::Pause {
    telnyx::Pause {
        entered: Arc::new(Notify::new()),
        resume: Arc::new(Notify::new()),
    }
}

#[tokio::test]
async fn actual_managed_http_and_mcp_refuse_stop_after_funding_without_vendor_send() {
    refused(false, "stop").await;
}
#[tokio::test]
async fn actual_managed_http_and_mcp_final_sender_refuses_stop_and_releases_forwarded_holds() {
    refused(true, "stop").await;
}
#[tokio::test]
async fn actual_managed_http_and_mcp_final_sender_refuses_catalog_revocation() {
    refused(true, "catalog").await;
}
// Keep the shared fixture on the heap while its nested billing request polls.
fn refused(admitted: bool, drift: &str) -> futures::future::BoxFuture<'_, ()> {
    Box::pin(async move {
        for mcp in [false, true] {
            let (f, id, catalog) = fixture(false).await;
            let mut provider = nyxid_service_adapters::test_support::scripted_fixture(
                "api.telnyx.com",
                vec![response(true)],
            )
            .await;
            let pause = pause();
            let hooks = telnyx::TestHooks {
                transport: pinned_telnyx(&provider),
                funded: (!admitted).then(|| pause.clone()),
                admitted: admitted.then(|| pause.clone()),
                completed: None,
            };
            let pending = telnyx::TEST_HOOKS.scope(hooks, call(&f, &id, mcp));
            tokio::pin!(pending);
            tokio::select! { result=&mut pending => panic!("request ended before authority pause: {result:?}"), ()=pause.entered.notified()=>{} }
            let row = execution(&f).await;
            assert_eq!(
                row.state,
                if admitted {
                    ManagedExecutionState::DispatchAdmitted
                } else {
                    ManagedExecutionState::Funded
                }
            );
            assert!(wallet(&f).await.reserved_credits > Credits::ZERO);
            if drift == "stop" {
                f.state
                    .db
                    .collection::<Document>("assistant_conversations")
                    .update_one(
                        doc! {"_id":&f.row.id},
                        doc! {"$set":{"active_turn.stop_requested":true}},
                    )
                    .await
                    .unwrap();
            } else {
                f.state
                    .db
                    .collection::<Document>("downstream_services")
                    .update_one(
                        doc! {"_id":catalog},
                        doc! {"$set":{"platform_key.enabled":false}},
                    )
                    .await
                    .unwrap();
            }
            pause.resume.notify_one();
            let error = pending
                .await
                .expect_err("revoked authority must refuse dispatch");
            assert!(
                !matches!(error, AppError::ManagedExecutionPending(_)),
                "proven final refusal must retain its definite rejection classification"
            );
            assert_eq!(execution(&f).await.state, ManagedExecutionState::Released);
            assert_eq!(wallet(&f).await.reserved_credits, Credits::ZERO);
            assert_eq!(wallet(&f).await.pending_lago_debits, Credits::ZERO);
            assert_eq!(
                f.state
                    .db
                    .collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME)
                    .count_documents(doc! {"released":true,"forwarded":false,"status":"failed"})
                    .await
                    .unwrap(),
                3
            );
            assert_eq!(receipt_count(&f).await, 0);
            assert!(matches!(
                provider.requests.try_recv(),
                Err(tokio::sync::mpsc::error::TryRecvError::Empty)
            ));
        }
    })
}

#[tokio::test]
async fn actual_managed_http_and_mcp_success_settles_once_and_records_one_receipt() {
    for mcp in [false, true] {
        let (f, id, catalog) = fixture(!mcp).await;
        if mcp {
            // The direct executor's organization policy floor yields a real
            // automatic service-action receipt for this ordinary POST.
            org_connection(&f, &id, &catalog).await;
            f.state
                .db
                .collection::<Document>(COLLECTION)
                .delete_many(
                    doc! {"kind":"selection","conversation_id":&f.row.id,"connection_id":&id},
                )
                .await
                .unwrap();
            choose(&f, &id).await;
        } else {
            // Catalog-backed HTTP resolves approval policy under the catalog ID.
            super::receipts::require_approval(&f, &catalog).await;
        }
        let mut provider = nyxid_service_adapters::test_support::scripted_fixture(
            "api.telnyx.com",
            vec![response(true)],
        )
        .await;
        let hooks = telnyx::TestHooks {
            transport: pinned_telnyx(&provider),
            funded: None,
            admitted: None,
            completed: None,
        };
        assert_eq!(
            telnyx::TEST_HOOKS
                .scope(hooks, call(&f, &id, mcp))
                .await
                .unwrap(),
            200,
            "mcp={mcp}"
        );
        assert_eq!(execution(&f).await.state, ManagedExecutionState::Settled);
        assert_eq!(wallet(&f).await.reserved_credits, Credits::ZERO);
        assert_eq!(
            wallet(&f).await.pending_lago_debits,
            Credits::from_pico(105).unwrap()
        );
        assert_eq!(receipt_count(&f).await, 1, "mcp={mcp}");
        let receipt = f
            .state
            .db
            .collection::<Document>("assistant_acknowledgements")
            .find_one(doc! {"conversation_id":&f.row.id,"decided_by":"access_mode"})
            .await
            .unwrap()
            .unwrap();
        // Direct MCP execution chooses its service-action receipt; the HTTP
        // approval handler chooses the existing approval reason instead.
        assert_eq!(
            receipt.get_str("tool_name").unwrap(),
            if mcp {
                "nyxid.service_execution"
            } else {
                "service_approval"
            },
            "mcp={mcp}"
        );
        assert_eq!(
            receipt
                .get_document("confirmation")
                .unwrap()
                .get_str("reason")
                .unwrap(),
            if mcp { "policy" } else { "approval" },
            "mcp={mcp}"
        );
        let sent = provider.requests.try_recv().unwrap();
        assert!(sent.starts_with(b"POST /v2/ai/openai/chat/completions HTTP/1.1\r\n"));
        assert!(matches!(
            provider.requests.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
    }
}

#[tokio::test]
async fn actual_managed_http_and_mcp_incomplete_usage_retains_liability_without_success_receipt() {
    for mcp in [false, true] {
        let (f, id, _) = fixture(false).await;
        let mut provider = nyxid_service_adapters::test_support::scripted_fixture(
            "api.telnyx.com",
            vec![response(false)],
        )
        .await;
        let hooks = telnyx::TestHooks {
            transport: pinned_telnyx(&provider),
            funded: None,
            admitted: None,
            completed: None,
        };
        assert!(matches!(
            telnyx::TEST_HOOKS.scope(hooks, call(&f, &id, mcp)).await,
            Err(AppError::ManagedExecutionPending(_))
        ));
        assert_eq!(execution(&f).await.state, ManagedExecutionState::Pending);
        assert!(wallet(&f).await.reserved_credits > Credits::ZERO);
        assert_eq!(wallet(&f).await.pending_lago_debits, Credits::ZERO);
        assert_eq!(receipt_count(&f).await, 0);
        assert!(provider.requests.try_recv().is_ok());
        assert_eq!(
            f.state
                .db
                .collection::<UsageMeterRow>(crate::models::usage_meter::COLLECTION_NAME)
                .count_documents(doc! {"forwarded":true,"released":false})
                .await
                .unwrap(),
            3
        );
    }
}

#[tokio::test]
async fn actual_managed_exchange_finishes_accounting_after_caller_disconnect_and_stop() {
    for mcp in [false, true] {
        let (f, id, _) = fixture(false).await;
        let (mut provider, entered, release) =
            nyxid_service_adapters::test_support::scripted_fixture_paused(
                "api.telnyx.com",
                vec![response(true)],
            )
            .await;
        let completed = Arc::new(Notify::new());
        let hooks = telnyx::TestHooks {
            transport: pinned_telnyx(&provider),
            funded: None,
            admitted: None,
            completed: Some(completed.clone()),
        };
        {
            let pending = telnyx::TEST_HOOKS.scope(hooks, call(&f, &id, mcp));
            tokio::pin!(pending);
            tokio::select! { result=&mut pending=>panic!("response before provider release: {result:?}"),()=entered.notified()=>{} }
            assert_eq!(
                execution(&f).await.state,
                ManagedExecutionState::DispatchAdmitted
            );
            assert!(wallet(&f).await.reserved_credits > Credits::ZERO);
            // Dropping the caller here must not cancel a dispatched operation.
        }
        f.state
            .db
            .collection::<Document>("assistant_conversations")
            .update_one(
                doc! {"_id":&f.row.id},
                doc! {"$set":{"active_turn.stop_requested":true}},
            )
            .await
            .unwrap();
        release.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(10), completed.notified())
            .await
            .unwrap();
        assert_eq!(execution(&f).await.state, ManagedExecutionState::Settled);
        assert_eq!(wallet(&f).await.reserved_credits, Credits::ZERO);
        assert_eq!(
            wallet(&f).await.pending_lago_debits,
            Credits::from_pico(105).unwrap()
        );
        assert!(provider.requests.try_recv().is_ok());
        assert!(matches!(
            provider.requests.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
    }
}

#[tokio::test]
async fn actual_managed_nonassistant_org_connection_keeps_resource_acl_and_personal_billing() {
    for mcp in [false, true] {
        let (mut f, id, catalog) = fixture(false).await;
        org_connection(&f, &id, &catalog).await;
        f.auth = test_utils::test_auth_user(&f.owner);
        let mut provider = nyxid_service_adapters::test_support::scripted_fixture(
            "api.telnyx.com",
            vec![response(true)],
        )
        .await;
        let hooks = telnyx::TestHooks {
            transport: pinned_telnyx(&provider),
            funded: None,
            admitted: None,
            completed: None,
        };
        assert_eq!(
            telnyx::TEST_HOOKS
                .scope(hooks, call(&f, &id, mcp))
                .await
                .unwrap(),
            200
        );
        let execution = execution(&f).await;
        assert_eq!(execution.state, ManagedExecutionState::Settled);
        assert_eq!(execution.billing_owner_id, f.owner);
        assert_eq!(
            wallet(&f).await.pending_lago_debits,
            Credits::from_pico(105).unwrap()
        );
        assert_eq!(receipt_count(&f).await, 0);
        assert!(provider.requests.try_recv().is_ok());
    }
}

#[tokio::test]
async fn actual_managed_catalog_only_call_keeps_final_turn_and_scope_fences() {
    for drift in ["stop", "scope"] {
        let (mut f, id, catalog) = fixture(false).await;
        f.state
            .db
            .collection::<Document>("user_services")
            .delete_one(doc! {"_id":id})
            .await
            .unwrap();
        f.state
            .db
            .collection::<Document>(COLLECTION)
            .delete_many(doc! {"kind":"selection"})
            .await
            .unwrap();
        f.state
            .db
            .collection::<Document>("api_keys")
            .update_one(
                doc! {"_id":&f.chat.api_key_id},
                doc! {"$set":{"allowed_service_ids":[],"allowed_platform_service_ids":[&catalog]}},
            )
            .await
            .unwrap();
        f.auth.allowed_service_ids = vec![catalog];
        let mut provider = nyxid_service_adapters::test_support::scripted_fixture(
            "api.telnyx.com",
            vec![response(true)],
        )
        .await;
        let pause = pause();
        let hooks = telnyx::TestHooks {
            transport: pinned_telnyx(&provider),
            funded: None,
            admitted: Some(pause.clone()),
            completed: None,
        };
        let pending = telnyx::TEST_HOOKS.scope(hooks, call(&f, "", false));
        tokio::pin!(pending);
        tokio::select! { result=&mut pending=>panic!("catalog call did not reach final guard: {result:?}"),()=pause.entered.notified()=>{} }
        assert_eq!(
            execution(&f).await.state,
            ManagedExecutionState::DispatchAdmitted
        );
        if drift == "stop" {
            f.state
                .db
                .collection::<Document>("assistant_conversations")
                .update_one(
                    doc! {"_id":&f.row.id},
                    doc! {"$set":{"active_turn.stop_requested":true}},
                )
                .await
                .unwrap();
        } else {
            f.state
                .db
                .collection::<Document>("api_keys")
                .update_one(
                    doc! {"_id":&f.chat.api_key_id},
                    doc! {"$set":{"allowed_platform_service_ids":[]}},
                )
                .await
                .unwrap();
        }
        pause.resume.notify_one();
        let error = pending
            .await
            .expect_err("revoked catalog authority must refuse dispatch");
        assert!(
            !matches!(error, AppError::ManagedExecutionPending(_)),
            "proven catalog refusal must retain its definite rejection classification"
        );
        assert_eq!(execution(&f).await.state, ManagedExecutionState::Released);
        assert_eq!(wallet(&f).await.reserved_credits, Credits::ZERO);
        assert_eq!(wallet(&f).await.pending_lago_debits, Credits::ZERO);
        assert_eq!(receipt_count(&f).await, 0);
        assert!(matches!(
            provider.requests.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
    }
}

async fn assert_shared_transports_managed_actor_funding_once_consent_and_pre_dispatch_revocation(
    outcome: &str,
) {
    use crate::models::assistant_sharing::{AgentConsent, ConsentDecision};
    use crate::services::{
        assistant_team_service as team, feature_flag_service as flags,
        shared_agent_consent as consent, shared_agent_service as sharing,
    };
    let revoke = matches!(outcome, "pre_dispatch" | "turn_replaced");
    let (mut f, id, _catalog) = fixture(false).await;
    crate::services::security_readiness_service::ready_test_replica(&f.state.db).await;
    sharing::ensure_indexes(&f.state.db).await.unwrap();
    flags::set_platform_override(
        &f.state.db,
        sharing::FLAG,
        &flags::FlagTarget::Global,
        true,
        &f.owner,
    )
    .await
    .unwrap();
    let publisher = Uuid::new_v4().to_string();
    f.state
        .db
        .collection("users")
        .insert_one(test_utils::test_user(&publisher, UserType::Person))
        .await
        .unwrap();
    let (agent, _) = team::create_specialist(
        &f.state.db,
        &f.state.encryption_keys,
        &publisher,
        team::CreateRequest {
            name: "managed-specialist".into(),
            description: "Managed service".into(),
            display_name: None,
            persona: None,
            voice_instructions: None,
            targets: Default::default(),
            account_read: false,
            machines: None,
            logins: None,
            specialty: None,
            created_by: "user",
        },
    )
    .await
    .unwrap()
    .unwrap();
    f.state
        .db
        .collection::<Document>("assistant_agents")
        .update_one(
            doc! {"_id":&agent.id},
            doc! {"$set":{"grants.platform_service_ids":[&_catalog]}},
        )
        .await
        .unwrap();
    let user = f
        .state
        .db
        .collection::<crate::models::user::User>("users")
        .find_one(doc! {"_id":&f.owner})
        .await
        .unwrap()
        .unwrap();
    sharing::update(
        &f.state.db,
        &publisher,
        &agent.id,
        sharing::SharingUpdate {
            expected_version: 0,
            enabled: true,
            audience: vec![
                serde_json::from_value(
                    json!({"subject_kind":"person","email":user.email,"role":"user"}),
                )
                .unwrap(),
            ],
            shared_access: Default::default(),
        },
        true,
    )
    .await
    .unwrap();
    let row = team::home_thread_for(&f.state.db, &f.state.encryption_keys, &f.owner, &agent)
        .await
        .unwrap();
    f.row = crate::services::assistant_authority_tests::pin_assignment(
        &f.state.db,
        &f.owner,
        &row.id,
        None,
    )
    .await;
    let key = crate::services::key_service::get_api_key(
        &f.state.db,
        &f.owner,
        &f.row.credential_api_key_id,
    )
    .await
    .unwrap();
    f.auth = crate::mw::auth::api_key_auth_user(&f.state.db, &key, None, None, None)
        .await
        .unwrap();
    f.chat = f.auth.assistant_chat.as_deref().unwrap().clone();
    let first = call(&f, &id, false).await;
    assert!(
        first.is_err() || first.unwrap() != 200,
        "private connection consent is mandatory"
    );
    let card = f
        .state
        .db
        .collection::<AgentConsent>("assistant_agent_consents")
        .find_one(doc! {"agent_id":&agent.id,"decision":"pending"})
        .await
        .unwrap()
        .expect("managed consent");
    consent::decide(&f.state.db, &f.owner, &card.id, ConsentDecision::Once)
        .await
        .unwrap();
    let (mut provider, dispatched, release) =
        nyxid_service_adapters::test_support::scripted_fixture_paused(
            "api.telnyx.com",
            vec![response(true)],
        )
        .await;
    if outcome != "in_flight" {
        release.notify_one();
    }
    let gate = pause();
    let hooks = telnyx::TestHooks {
        transport: pinned_telnyx(&provider),
        funded: revoke.then(|| gate.clone()),
        admitted: None,
        completed: None,
    };
    let pending = telnyx::TEST_HOOKS.scope(hooks, call(&f, &id, false));
    tokio::pin!(pending);
    if revoke {
        tokio::select! {result=&mut pending=>panic!("ended before funding fence: {result:?}"),()=gate.entered.notified()=>{}}
        if outcome == "turn_replaced" {
            f.state
                .db
                .collection::<Document>("assistant_conversations")
                .update_one(
                    doc! {"_id":&f.row.id},
                    doc! {"$set":{"active_turn.turn_id":Uuid::new_v4().to_string()}},
                )
                .await
                .unwrap();
        } else {
            sharing::update(
                &f.state.db,
                &publisher,
                &agent.id,
                sharing::SharingUpdate {
                    expected_version: 1,
                    enabled: false,
                    audience: vec![],
                    shared_access: Default::default(),
                },
                true,
            )
            .await
            .unwrap();
        }
        gate.resume.notify_one();
        assert!(pending.await.is_err());
        assert_eq!(execution(&f).await.state, ManagedExecutionState::Released);
        assert!(provider.requests.try_recv().is_err());
    } else if outcome == "in_flight" {
        tokio::select! {
            result = &mut pending => panic!("ended before provider response: {result:?}"),
            () = dispatched.notified() => {}
        }
        sharing::update(
            &f.state.db,
            &publisher,
            &agent.id,
            sharing::SharingUpdate {
                expected_version: 1,
                enabled: false,
                audience: vec![],
                shared_access: Default::default(),
            },
            true,
        )
        .await
        .unwrap();
        let result = tokio::time::timeout(std::time::Duration::from_secs(10), pending)
            .await
            .unwrap();
        assert!(matches!(result, Err(AppError::ManagedExecutionPending(_))));
        let saved = execution(&f).await;
        assert_eq!(saved.billing_owner_id, f.owner);
        assert_eq!(saved.shared_execution.as_ref().unwrap().owner, publisher);
        assert!(
            wallet(&f).await.reserved_credits > Credits::ZERO,
            "dispatched liability must be retained"
        );
        assert!(provider.requests.try_recv().is_ok());
        assert!(
            provider.requests.try_recv().is_err(),
            "no redispatch after revocation"
        );
        release.notify_one();
    } else {
        assert_eq!(pending.await.unwrap(), 200);
        let saved = execution(&f).await;
        assert_eq!(saved.state, ManagedExecutionState::Settled);
        assert_eq!(saved.billing_owner_id, f.owner);
        assert_eq!(saved.actor_user_id, f.owner);
        assert_eq!(saved.shared_execution.as_ref().unwrap().owner, publisher);
        assert_eq!(
            wallet(&f).await.pending_lago_debits,
            Credits::from_pico(105).unwrap()
        );
        let usage: Vec<UsageMeterRow> = f
            .state
            .db
            .collection(crate::models::usage_meter::COLLECTION_NAME)
            .find(doc! {})
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        assert_eq!(usage.len(), 3);
        assert!(
            usage
                .iter()
                .all(|r| r.billing_owner_id == f.owner && r.actor_user_id == f.owner)
        );
        assert!(provider.requests.try_recv().is_ok());
        let again = call(&f, &id, false).await;
        assert!(
            again.is_err() || again.unwrap() != 200,
            "Once never authorizes a second detached job"
        );
    }
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn shared_transports_managed_actor_success_funding_consent_and_revocation() {
    assert_shared_transports_managed_actor_funding_once_consent_and_pre_dispatch_revocation(
        "success",
    )
    .await;
}

#[tokio::test]
async fn shared_transports_managed_actor_pre_dispatch_funding_consent_and_revocation() {
    assert_shared_transports_managed_actor_funding_once_consent_and_pre_dispatch_revocation(
        "pre_dispatch",
    )
    .await;
}

#[tokio::test]
async fn shared_transports_managed_actor_turn_replaced_funding_consent_and_revocation() {
    assert_shared_transports_managed_actor_funding_once_consent_and_pre_dispatch_revocation(
        "turn_replaced",
    )
    .await;
}

#[tokio::test]
async fn shared_transports_managed_actor_in_flight_funding_consent_and_revocation() {
    assert_shared_transports_managed_actor_funding_once_consent_and_pre_dispatch_revocation(
        "in_flight",
    )
    .await;
}

#[tokio::test]
async fn program_managed_tariff_refusal_allows_repaired_send() {
    use crate::handlers::mcp_transport::service_tool_outcome_tests::programs_tests::{
        caught_refusal, chat_key, enable, run,
    };
    let (f, _, catalog) = fixture(false).await;
    enable(&f).await;
    let key = chat_key(&f).await;
    let services = f.state.db.collection::<Document>("downstream_services");
    let filter = doc! {"_id":catalog};
    let tariff = |days| {
        doc! {"$set":{"billing.managed_execution.tariff_verified_at":
        bson::DateTime::from_millis((Utc::now()-Duration::days(days)).timestamp_millis())}}
    };
    let mut provider = nyxid_service_adapters::test_support::scripted_fixture(
        "api.telnyx.com",
        vec![response(true)],
    )
    .await;
    let hooks = telnyx::TestHooks {
        transport: pinned_telnyx(&provider),
        funded: None,
        admitted: None,
        completed: None,
    };
    telnyx::TEST_HOOKS
        .scope(hooks, async {
            services
                .update_one(filter.clone(), tariff(31))
                .await
                .unwrap();
            let mut args = Box::pin(caught_refusal(
                &f,
                &key,
                "managed-policy__complete",
                request(),
            ))
            .await;
            assert!(provider.requests.try_recv().is_err());
            services.update_one(filter, tariff(1)).await.unwrap();
            args["run"] = json!("new");
            let out = Box::pin(run(&f, &key, args, false)).await;
            assert_eq!(out["status"], "done", "{out}");
            assert_eq!(out["changes"], 1);
            assert!(provider.requests.try_recv().is_ok());
            assert!(provider.requests.try_recv().is_err());
        })
        .await;
}

#[tokio::test]
async fn managed_service_each_mcp_handler_settles_the_same_charge_once() {
    use crate::handlers::mcp_transport::service_tool_outcome_tests::{Handler, paid_call};
    for handler in [
        Handler::Direct,
        Handler::Wrapped,
        Handler::Program,
        Handler::Runner,
    ] {
        let (f, id, catalog) = fixture(false).await;
        org_connection(&f, &id, &catalog).await;
        f.state
            .db
            .collection::<Document>(COLLECTION)
            .delete_many(doc! {"kind":"selection","conversation_id":&f.row.id,"connection_id":&id})
            .await
            .unwrap();
        choose(&f, &id).await;
        let mut provider = nyxid_service_adapters::test_support::scripted_fixture(
            "api.telnyx.com",
            vec![response(true)],
        )
        .await;
        let hooks = telnyx::TestHooks {
            transport: pinned_telnyx(&provider),
            funded: None,
            admitted: None,
            completed: None,
        };
        telnyx::TEST_HOOKS
            .scope(hooks, paid_call(&f, handler, request()))
            .await;
        assert_eq!(execution(&f).await.state, ManagedExecutionState::Settled);
        let wallet = wallet(&f).await;
        assert_eq!(wallet.reserved_credits, Credits::ZERO);
        assert_eq!(wallet.pending_lago_debits, Credits::from_pico(105).unwrap());
        assert_eq!(receipt_count(&f).await, 1);
        assert!(provider.requests.try_recv().is_ok());
        assert!(provider.requests.try_recv().is_err());
    }
}
