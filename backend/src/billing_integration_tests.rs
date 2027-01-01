mod billing_profile_tests;
mod bills;
pub(crate) mod hold_release;
mod invoice_fx_pdf_tests;
mod operations;
mod org_wallet;
mod ssh_routes;
mod stripe_purchases;
mod taxes;
mod usage;
pub(crate) mod usage_checkpoints;
mod usage_volume;
mod wallet_setup;
mod wallet_snapshot;
mod wallet_view;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use crate::crypto::hmac_keys::HmacKeyInit;
use async_trait::async_trait;
use axum::body::{Body, to_bytes};
use axum::extract::ws::WebSocketUpgrade;
use axum::http::{Method, Request, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{any, get};
use axum::{Json, Router};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use chrono::{Duration, Utc};
use futures::{SinkExt, StreamExt};
use hmac::{Hmac, Mac};
use mongodb::IndexModel;
use mongodb::bson::{self, doc};
use mongodb::options::IndexOptions;
use sha2::Sha256;
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tower::ServiceExt;
use uuid::Uuid;

use crate::errors::{AppError, AppResult};
use crate::models::approval_request::{
    ApprovalRequest, COLLECTION_NAME as APPROVAL_REQUESTS, ExactServiceApprovalBinding,
    ExactServiceExecutionAuthorityBinding,
};
use crate::models::audit_log::{AuditLog, COLLECTION_NAME as AUDIT_LOG};
use crate::models::billing_rate_cache::{BillingRateCache, COLLECTION_NAME as BILLING_RATE_CACHE};
use crate::models::billing_wallet::{
    BillingWallet, COLLECTION_NAME as BILLING_WALLET, CollectionState, PlanKind,
};
use crate::models::downstream_service::{
    COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService,
};
use crate::models::node::{COLLECTION_NAME as NODES, Node, NodeMetrics, NodeStatus};
use crate::models::notification_channel::{
    COLLECTION_NAME as NOTIFICATION_CHANNELS, NotificationChannel,
};
use crate::models::provider_config::{COLLECTION_NAME as PROVIDER_CONFIGS, ProviderConfig};
use crate::models::service_approval_config::ApprovalMode;
use crate::models::service_billing::{BillingMetric, PlatformUsage, ServiceBilling};
use crate::models::ssh_auth_mode::SshAuthMode;
use crate::models::usage_meter::{
    COLLECTION_NAME as USAGE_METER, CredentialClass, UsageMeterRow, UsageStatus,
};
use crate::models::user::{COLLECTION_NAME as USERS, User, UserType};
use crate::models::user_endpoint::{COLLECTION_NAME as USER_ENDPOINTS, UserEndpoint};
use crate::models::user_provider_token::{
    COLLECTION_NAME as USER_PROVIDER_TOKENS, UserProviderToken,
};
use crate::models::user_service::{COLLECTION_NAME as USER_SERVICES, UserService};
use crate::services::billing::lago_client::{
    Entitlement, LagoAck, LagoApi, LagoError, LagoEvent, LagoUsage, LagoWallet, OwnerProvisionInput,
};
use crate::services::billing::route_inventory::{
    ALL_BILLING_INGRESSES, BILLING_ROUTE_INVENTORY, BillingIngress, BillingRoutePolicy,
};
use crate::services::billing::{BillingRouteContext, BillingService, NodeIntent};
use crate::services::node_ws_manager::{NodeOutboundMessage, NodeProxyResponse, NodeSshExecResult};
use crate::test_utils::{
    connect_test_database, test_app_config, test_app_state_with_config, test_user,
    test_user_endpoint, test_user_service,
};

#[derive(Clone, Copy)]
struct CoverageCase {
    ingress: BillingIngress,
    scenario: &'static str,
    node_intent: NodeIntent,
    metric: BillingMetric,
}

const COVERAGE_CASES: &[CoverageCase] = &[
    CoverageCase {
        ingress: BillingIngress::LlmGateway,
        scenario: "buffered",
        node_intent: NodeIntent::Direct,
        metric: BillingMetric::Tokens,
    },
    CoverageCase {
        ingress: BillingIngress::LlmGateway,
        scenario: "streamed-usage-omitted",
        node_intent: NodeIntent::Direct,
        metric: BillingMetric::Tokens,
    },
    CoverageCase {
        ingress: BillingIngress::LlmProvider,
        scenario: "buffered",
        node_intent: NodeIntent::Direct,
        metric: BillingMetric::Tokens,
    },
    CoverageCase {
        ingress: BillingIngress::LlmProvider,
        scenario: "streamed",
        node_intent: NodeIntent::Direct,
        metric: BillingMetric::Tokens,
    },
    CoverageCase {
        ingress: BillingIngress::Proxy,
        scenario: "direct-buffered",
        node_intent: NodeIntent::Direct,
        metric: BillingMetric::Bytes,
    },
    CoverageCase {
        ingress: BillingIngress::Proxy,
        scenario: "direct-streamed",
        node_intent: NodeIntent::Direct,
        metric: BillingMetric::Bytes,
    },
    CoverageCase {
        ingress: BillingIngress::Proxy,
        scenario: "node-buffered",
        node_intent: NodeIntent::Node,
        metric: BillingMetric::Bytes,
    },
    CoverageCase {
        ingress: BillingIngress::Proxy,
        scenario: "node-streamed",
        node_intent: NodeIntent::Node,
        metric: BillingMetric::Bytes,
    },
    CoverageCase {
        ingress: BillingIngress::Proxy,
        scenario: "direct-websocket",
        node_intent: NodeIntent::Direct,
        metric: BillingMetric::Bytes,
    },
    CoverageCase {
        ingress: BillingIngress::Proxy,
        scenario: "node-websocket",
        node_intent: NodeIntent::Node,
        metric: BillingMetric::Bytes,
    },
    CoverageCase {
        ingress: BillingIngress::Proxy,
        scenario: "direct-llm-stream-usage-omitted",
        node_intent: NodeIntent::Direct,
        metric: BillingMetric::Tokens,
    },
    CoverageCase {
        ingress: BillingIngress::Mcp,
        scenario: "direct",
        node_intent: NodeIntent::Direct,
        metric: BillingMetric::Requests,
    },
    CoverageCase {
        ingress: BillingIngress::Mcp,
        scenario: "node",
        node_intent: NodeIntent::Node,
        metric: BillingMetric::Requests,
    },
    CoverageCase {
        ingress: BillingIngress::Mcp,
        scenario: "node-streamed",
        node_intent: NodeIntent::Node,
        metric: BillingMetric::Requests,
    },
    CoverageCase {
        ingress: BillingIngress::SshExec,
        scenario: "node-exec",
        node_intent: NodeIntent::Node,
        metric: BillingMetric::Bytes,
    },
    CoverageCase {
        ingress: BillingIngress::SshTunnel,
        scenario: "direct-tunnel",
        node_intent: NodeIntent::Direct,
        metric: BillingMetric::Bytes,
    },
    CoverageCase {
        ingress: BillingIngress::SshTunnel,
        scenario: "node-tunnel",
        node_intent: NodeIntent::Node,
        metric: BillingMetric::Bytes,
    },
    CoverageCase {
        ingress: BillingIngress::SshWebTerminal,
        scenario: "node-terminal",
        node_intent: NodeIntent::Node,
        metric: BillingMetric::Bytes,
    },
    CoverageCase {
        ingress: BillingIngress::ChannelInbound,
        scenario: "x-webhook",
        node_intent: NodeIntent::Direct,
        metric: BillingMetric::Requests,
    },
    CoverageCase {
        ingress: BillingIngress::ChannelOutbound,
        scenario: "x-dm-send",
        node_intent: NodeIntent::Direct,
        metric: BillingMetric::Requests,
    },
];

#[derive(Default)]
pub(crate) struct FakeLago {
    offline_until: Option<std::time::Instant>,
    entitlement_reads_left: Option<AtomicUsize>,
    other_plan: bool,
    profile_safe: Option<bool>,
    pdf_test_url: Option<Option<String>>,
    pdf_test_detail_failure: bool,
    pdf_test_download_failure: bool,
    profile_test_provider_balance: Option<i64>,
    profile_gate: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
    profile_names: std::sync::Mutex<Vec<String>>,
    pub(crate) recorded_events: AtomicUsize,
    tax_rate: Option<String>,
    tax_unavailable: bool,
    tax_delay: Option<std::time::Duration>,
    tax_fetches: AtomicUsize,
    tax_read_gate: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
    bill_data: Option<serde_json::Value>,
    invoice_data: Option<serde_json::Value>,
    invoice: Option<crate::services::billing::lago_client::InvoiceSummary>,
    wallet_creates: AtomicUsize,
    topup_wallets: std::sync::Mutex<Vec<String>>,
    wallet_balance: Option<crate::models::credits::Credits>,
    external_purchases: Option<stripe_purchases::LagoPurchaseFixture>,
    external_purchase_gate: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
    external_purchase_gate_used: std::sync::atomic::AtomicBool,
    balance_read_gate: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
    wallet_gate: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
}

impl FakeLago {
    pub(crate) fn other_plan() -> Self {
        Self {
            other_plan: true,
            ..Default::default()
        }
    }
    pub(crate) fn silent_after_one_read() -> Self {
        Self {
            entitlement_reads_left: Some(AtomicUsize::new(1)),
            ..Default::default()
        }
    }
    pub(crate) fn offline_for(duration: std::time::Duration) -> Self {
        Self {
            offline_until: Some(std::time::Instant::now() + duration),
            ..Default::default()
        }
    }
    pub(crate) fn with_wallet_balance(balance: crate::models::credits::Credits) -> Self {
        Self {
            wallet_balance: Some(balance),
            ..Default::default()
        }
    }
    pub(crate) fn with_wallet_gate(
        entered: Arc<tokio::sync::Notify>,
        resume: Arc<tokio::sync::Notify>,
    ) -> Self {
        Self {
            wallet_gate: Some((entered, resume)),
            ..Default::default()
        }
    }
}

#[async_trait]
impl LagoApi for FakeLago {
    async fn sync_customer_profile(
        &self,
        _: &str,
        input: &crate::services::billing::lago_client::LagoCustomerProfileSync,
    ) -> Result<
        crate::services::billing::lago_client::LagoProfileSyncOutcome,
        crate::services::billing::lago_client::ProfileSyncError,
    > {
        self.profile_names.lock().unwrap().push(input.name.clone());
        if let Some((entered, resume)) = &self.profile_gate {
            entered.notify_one();
            resume.notified().await;
        }
        self.profile_safe
            .map(|safe| {
                if safe {
                    crate::services::billing::lago_client::LagoProfileSyncOutcome::Synced
                } else {
                    crate::services::billing::lago_client::LagoProfileSyncOutcome::HeldEuAutoTax
                }
            })
            .ok_or(crate::services::billing::lago_client::ProfileSyncError::DefiniteNoWrite)
    }

    async fn record_external_credit_refund(
        &self,
        _wallet: &BillingWallet,
        _purchase_id: &str,
        refund: &crate::services::billing::lago_client::external_purchases::ExternalReversal<'_>,
        _secret: &str,
    ) -> AppResult<String> {
        self.external_purchases
            .as_ref()
            .ok_or_else(|| AppError::BillingProviderUnavailable("fixture unavailable".into()))?
            .apply_reversal(refund)
    }

    async fn verify_external_credit_wallet(
        &self,
        _: &BillingWallet,
        _: &str,
        _: &str,
    ) -> AppResult<()> {
        self.external_purchases
            .as_ref()
            .map(|_| ())
            .ok_or_else(|| AppError::BillingProviderUnavailable("fixture unavailable".into()))
    }

    async fn record_external_credit_purchase(
        &self,
        wallet: &BillingWallet,
        payment: &crate::services::billing::lago_client::external_purchases::ExternalPayment,
        _: &str,
    ) -> AppResult<crate::services::billing::lago_client::external_purchases::ExternalPurchaseReceipt>
    {
        let receipt = self
            .external_purchases
            .as_ref()
            .ok_or_else(|| AppError::BillingProviderUnavailable("fixture unavailable".into()))?
            .apply(wallet, payment)?;
        // Provider credits already exist: a wallet.updated may publish them
        // before the external purchase response returns to the payer process.
        if let Some((entered, resume)) = &self.external_purchase_gate
            && !self
                .external_purchase_gate_used
                .swap(true, Ordering::SeqCst)
        {
            entered.notify_one();
            resume.notified().await;
        }
        Ok(receipt)
    }

    async fn wallet_transactions(
        &self,
        _: &str,
    ) -> AppResult<Vec<crate::services::billing::lago_client::LagoWalletTransaction>> {
        Ok(vec![])
    }
    async fn tax_config(
        &self,
        _: &str,
        _: &str,
    ) -> crate::errors::AppResult<crate::services::billing::lago_client::LagoTaxConfig> {
        let attempt = self.tax_fetches.fetch_add(1, Ordering::SeqCst);
        if attempt == 0
            && let Some((entered, resume)) = &self.tax_read_gate
        {
            entered.notify_one();
            resume.notified().await;
        }
        if let Some(delay) = self.tax_delay {
            tokio::time::sleep(delay).await;
        }
        if self.tax_unavailable {
            return Err(AppError::BillingProviderUnavailable(
                "test tax outage".into(),
            ));
        }
        let mut config = crate::services::billing::taxes::zero_config();
        if self.external_purchases.is_some() {
            config.plan["amount_cents"] = serde_json::json!(0);
            config.plan["amount_currency"] = serde_json::json!("USD");
        }
        if let Some(rate) = &self.tax_rate {
            config.customer["taxes"] = serde_json::json!([{"code":"gst","name":"GST","rate":rate}]);
        }
        Ok(config)
    }
    async fn subscription_invoices(&self, _: &str, _: u32, _: u32) -> AppResult<serde_json::Value> {
        Ok(self
            .invoice_data
            .clone()
            .unwrap_or(serde_json::json!({"invoices":[], "meta":{"total_count":0}})))
    }
    async fn invoice_detail(&self, id: &str) -> AppResult<Option<serde_json::Value>> {
        if self.pdf_test_detail_failure {
            return Err(AppError::BillingProviderUnavailable(
                "synthetic detail failure".into(),
            ));
        }
        Ok(self
            .invoice_data
            .as_ref()
            .and_then(|v| v.get("invoices"))
            .and_then(serde_json::Value::as_array)
            .and_then(|rows| rows.iter().find(|i| i["lago_id"].as_str() == Some(id)))
            .cloned())
    }
    async fn invoice_summary(
        &self,
        id: &str,
    ) -> AppResult<Option<crate::services::billing::lago_client::InvoiceSummary>> {
        Ok(self.invoice.clone().filter(|i| i.lago_id == id))
    }
    async fn invoice_download_url(&self, _: &str) -> AppResult<Option<String>> {
        if self.pdf_test_download_failure {
            return Err(AppError::BillingProviderUnavailable(
                "synthetic download failure".into(),
            ));
        }
        Ok(self
            .pdf_test_url
            .clone()
            .unwrap_or_else(|| Some("https://example.test/invoice.pdf".into())))
    }
    async fn ensure_customer(&self, owner: &OwnerProvisionInput) -> AppResult<String> {
        Ok(owner.external_customer_id.clone())
    }

    async fn ensure_subscription(&self, customer_id: &str, plan_code: &str) -> AppResult<String> {
        Ok(format!("{customer_id}:{plan_code}"))
    }

    async fn ensure_wallet(&self, customer_id: &str) -> AppResult<LagoWallet> {
        self.wallet_creates.fetch_add(1, Ordering::SeqCst);
        if let Some((entered, resume)) = &self.wallet_gate {
            entered.notify_one();
            resume.notified().await;
        }
        Ok(LagoWallet {
            id: format!("{customer_id}:wallet"),
            balance_credits: self
                .wallet_balance
                .unwrap_or_else(|| crate::models::credits::Credits::from_whole(10_000)),
        })
    }

    async fn create_wallet_topup(
        &self,
        wallet_id: &str,
        _: &crate::services::billing::lago_client::WalletTopUpInput,
    ) -> AppResult<crate::services::billing::lago_client::WalletTopUpCheckout> {
        self.topup_wallets.lock().unwrap().push(wallet_id.into());
        Ok(crate::services::billing::lago_client::WalletTopUpCheckout {
            wallet_transaction_id: format!("{wallet_id}:topup"),
            lago_invoice_id: Some(format!("{wallet_id}:invoice")),
            payment_url: "https://pay.example/checkout".into(),
            payment_provider: Some("stripe".into()),
        })
    }

    async fn record_event(&self, event: &LagoEvent) -> Result<LagoAck, LagoError> {
        self.recorded_events.fetch_add(1, Ordering::SeqCst);
        Ok(LagoAck {
            transaction_id: event.transaction_id.clone(),
        })
    }

    async fn record_events_batch(&self, events: &[LagoEvent]) -> Result<Vec<LagoAck>, LagoError> {
        self.recorded_events
            .fetch_add(events.len(), Ordering::SeqCst);
        Ok(events
            .iter()
            .map(|event| LagoAck {
                transaction_id: event.transaction_id.clone(),
            })
            .collect())
    }

    async fn current_usage(
        &self,
        customer_id: &str,
        subscription_id: &str,
    ) -> AppResult<LagoUsage> {
        crate::services::billing::lago_client::require_subscription_id(subscription_id)?;
        let bump = self
            .external_purchases
            .as_ref()
            .and_then(|fixture| fixture.bump_generation_on_usage.lock().unwrap().take());
        if let Some(db) = bump {
            let changed = db.collection::<BillingWallet>(BILLING_WALLET)
                .update_one(
                    doc! {"lago_customer_id":customer_id,"sandbox_financial_revision":{"$exists":false}},
                    doc! {"$inc":{"snapshot_generation":1_i64}},
                )
                .await?;
            assert_eq!(changed.modified_count, 1);
        }
        Ok(LagoUsage {
            customer_id: customer_id.to_string(),
            subscription_id: subscription_id.to_string(),
            raw: self.bill_data.clone().unwrap_or(serde_json::json!({})),
        })
    }

    async fn wallet_balance(&self, _customer_id: &str) -> AppResult<i64> {
        if let Some(balance) = self.profile_test_provider_balance {
            return Ok(balance);
        }
        if let Some(fixture) = &self.external_purchases {
            return Ok(fixture.balance());
        }
        if let Some((entered, resume)) = &self.balance_read_gate {
            entered.notify_one();
            resume.notified().await;
        }
        Ok(10_000)
    }

    async fn entitlements(&self, _subscription_id: &str) -> AppResult<Vec<Entitlement>> {
        if self
            .entitlement_reads_left
            .as_ref()
            .is_some_and(|n| n.swap(0, std::sync::atomic::Ordering::SeqCst) == 0)
        {
            return std::future::pending().await;
        }
        if self
            .offline_until
            .is_some_and(|until| until > std::time::Instant::now())
        {
            return Err(crate::errors::AppError::BillingProviderUnavailable(
                "offline".into(),
            ));
        }
        Ok(vec![Entitlement {
            code: if self.other_plan {
                "different-service"
            } else {
                "*"
            }
            .to_string(),
            raw: serde_json::json!({}),
        }])
    }
}

#[test]
fn billing_route_coverage_smoke() {
    // This single matrix constructs all ingress fixtures and handler futures.
    // Give its debug-build construction stack room as additive model fields grow;
    // the cases and assertions still run unchanged on the normal Tokio runtime.
    std::thread::Builder::new()
        .name("billing-route-matrix".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(async {
                    tokio::spawn(Box::pin(run_billing_route_coverage_smoke()))
                        .await
                        .expect("billing route coverage task");
                });
        })
        .expect("billing route coverage thread")
        .join()
        .expect("billing route coverage result");
}

#[path = "billing_integration_tests/credit_holds.rs"]
mod credit_holds;

async fn run_billing_route_coverage_smoke() {
    assert_route_inventory_matches_router();
    assert_coverage_cases_are_exhaustive();
    assert_http_egress_classification_is_fail_closed();
    let mut exercised_routes = BTreeSet::new();

    let Some(db) = connect_test_database("billing_route_coverage").await else {
        eprintln!("skipping billing route coverage smoke: no local MongoDB available");
        return;
    };
    create_usage_index(&db).await;
    insert_fresh_rates(&db).await;

    let lago = Arc::new(FakeLago::default());
    let owner_id = insert_owner(&db).await;
    // Billing-route tests select the owner's ordinary no-prompt preference.
    // Fresh users otherwise require approval, including without delivery.
    set_billing_fixture_approval_required(&db, &owner_id, false).await;
    let (downstream_url, downstream) = start_billing_downstream().await;
    let mut proxy_catalog = crate::models::downstream_service::test_helpers::dummy_service();
    proxy_catalog.id = Uuid::new_v4().to_string();
    proxy_catalog.slug = "billing-proxy-catalog".to_string();
    proxy_catalog.name = "Billing proxy route boundary".to_string();
    proxy_catalog.base_url = downstream_url.clone();
    db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .insert_one(&proxy_catalog)
        .await
        .expect("insert route proxy catalog service");
    let proxy = insert_route_service(
        &db,
        &owner_id,
        "billing-proxy-route",
        &downstream_url,
        Some(&proxy_catalog.id),
        None,
    )
    .await;
    let llm_catalog = insert_llm_route_service(&db, &owner_id, &downstream_url).await;
    let mut direct_catalog = crate::models::downstream_service::test_helpers::dummy_service();
    direct_catalog.id = Uuid::new_v4().to_string();
    direct_catalog.slug = crate::services::assistant_direct::DIRECT_LLM_SLUG.to_string();
    direct_catalog.name = "Direct Chrono-LLM route boundary".to_string();
    direct_catalog.base_url = format!("{downstream_url}/direct");
    direct_catalog.service_category = "internal".to_string();
    direct_catalog.streaming_supported = true;
    direct_catalog.billing = Some(ServiceBilling {
        platform_billable: true,
        platform_charge_nyxid_credentials_only: false,
        platform_metric: Some(BillingMetric::Tokens),
        ..Default::default()
    });
    db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .insert_one(&direct_catalog)
        .await
        .expect("insert direct assistant catalog service");
    crate::services::feature_flag_service::set_platform_override(
        &db,
        crate::services::feature_flag_service::DIRECT_CHAT_ENGINE_FLAG_KEY,
        &crate::services::feature_flag_service::FlagTarget::Global,
        true,
        "billing-route-test",
    )
    .await
    .expect("enable direct assistant route for billing smoke");

    let state = billing_route_state(db.clone(), lago, 100);
    let token = route_access_token(&state, &owner_id);
    let (_, private) = crate::routes::build_router();
    let app = private.with_state(state.clone());

    // Permission ingress requires its dedicated key even for a caller with proxy scope.
    // Accepted effects reuse the Proxy lifecycle exercised below.
    for (method, path, inventory_path) in [
        (
            Method::GET,
            "/api/v1/permission-execution/rest/drive/v3/files/report",
            "/api/v1/permission-execution/rest/{*path}",
        ),
        (
            Method::POST,
            "/api/v1/permission-execution/mcp",
            "/api/v1/permission-execution/mcp",
        ),
    ] {
        let response = app
            .clone()
            .oneshot(route_request(method, path, &token, Body::empty()))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        exercised_routes.insert(inventory_path);
    }

    // The public callback has its own primary-key authority boundary. Neither
    // an owner JWT nor an ordinary API key may enter its sponsor funding path.
    let ordinary_key = crate::services::key_service::create_api_key(
        &db,
        &owner_id,
        "public-callback-boundary",
        "proxy",
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
        None,
    )
    .await
    .expect("create ordinary callback-refusal key");
    for (credential, status) in [
        (token.as_str(), StatusCode::UNAUTHORIZED),
        (ordinary_key.full_key.as_str(), StatusCode::FORBIDDEN),
    ] {
        let response = app
            .clone()
            .oneshot(route_request(
                Method::POST,
                &format!(
                    "/api/v1/public-nyxbot/models/{}/v1/responses",
                    proxy_catalog.id
                ),
                credential,
                Body::from(r#"{"model":"test","input":"route boundary"}"#),
            ))
            .await
            .expect("call public model callback boundary");
        assert_eq!(response.status(), status);
    }
    exercised_routes.insert("/api/v1/public-nyxbot/models/{service_id}/{*path}");
    assert_eq!(
        db.collection::<UsageMeterRow>(USAGE_METER)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0,
        "refused public callback credentials must not open sponsor meters"
    );

    let aliases = call_mounted_route(
        &app,
        route_request(Method::GET, "/api/v1/llm/pools", &token, Body::empty()),
    )
    .await;
    let aliases: serde_json::Value = serde_json::from_slice(&aliases).unwrap();
    assert_eq!(aliases["pools"], serde_json::json!([]));
    assert_eq!(
        db.collection::<UsageMeterRow>(USAGE_METER)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0,
        "alias discovery must remain billing-exempt"
    );

    let direct_body = serde_json::json!({
        "messages": [{"role": "user", "content": "route boundary"}],
        "model": "gpt-5.5",
        "skill_slug": "nyxid",
    });
    let direct_response = call_mounted_route(
        &app,
        route_request(
            Method::POST,
            "/api/v1/assistant/direct/completions",
            &token,
            Body::from(direct_body.to_string()),
        ),
    )
    .await;
    assert!(String::from_utf8_lossy(&direct_response).contains("\"total_tokens\":149"));
    exercised_routes.insert("/api/v1/assistant/direct/completions");
    assert_direct_reported_usage(&db, &direct_catalog).await;

    Box::pin(exercise_nyxagent_routes(
        &db,
        &app,
        &owner_id,
        &token,
        &downstream_url,
    ))
    .await;
    // Admission is disabled by default; still exercise the mounted billing boundary.
    let refusal = app
        .clone()
        .oneshot(route_request(
            Method::POST,
            "/api/v1/assistant/nyxagent/invocations",
            &token,
            Body::from(
                serde_json::json!({"idempotency_key":Uuid::new_v4().to_string(),"text":"boundary"})
                    .to_string(),
            ),
        ))
        .await
        .unwrap();
    assert_eq!(refusal.status(), StatusCode::NOT_FOUND);
    exercised_routes.extend([
        "/api/v1/assistant/nyxagent/invocations",
        "/api/v1/assistant/nyxagent/turns",
        "/api/v1/assistant/nyxagent/models",
        "/api/v1/assistant/nyxagent/conversations/{id}",
        "/api/v1/assistant/nyxagent/conversations/{id}/capabilities",
        "/api/v1/assistant/nyxagent/conversations/{id}/steer",
    ]);

    call_mounted_route(
        &app,
        route_request(
            Method::GET,
            "/api/v1/proxy/s/billing-proxy-route/buffered",
            &token,
            Body::empty(),
        ),
    )
    .await;
    exercised_routes.insert("/api/v1/proxy/s/{slug}/{*path}");
    assert_route_settled(&db, &proxy.slug, BillingMetric::Requests).await;

    call_mounted_route(
        &app,
        route_request(
            Method::GET,
            "/api/v1/proxy/s/billing-proxy-route/stream",
            &token,
            Body::empty(),
        ),
    )
    .await;
    assert_route_settled_count(&db, &proxy.slug, BillingMetric::Requests, 2).await;

    for (path, mounted_route) in [
        (
            format!("/api/v1/proxy/s/{}", proxy.slug),
            "/api/v1/proxy/s/{slug}",
        ),
        (
            format!("/api/v1/proxy/{}/buffered", proxy_catalog.id),
            "/api/v1/proxy/{service_id}/{*path}",
        ),
        (
            format!("/api/v1/proxy/{}", proxy_catalog.id),
            "/api/v1/proxy/{service_id}",
        ),
        (
            format!("/api/v1/proxy/s/{}/", proxy.slug),
            "/api/v1/proxy/s/{slug}/",
        ),
        (
            format!("/api/v1/proxy/{}/", proxy_catalog.id),
            "/api/v1/proxy/{service_id}/",
        ),
    ] {
        call_mounted_route(
            &app,
            route_request(Method::GET, &path, &token, Body::empty()),
        )
        .await;
        exercised_routes.insert(mounted_route);
    }
    assert_route_settled_count(&db, &proxy.slug, BillingMetric::Requests, 7).await;

    let node = insert_route_node(&state, &owner_id, "billing-route-node").await;
    let node_proxy = insert_route_service(
        &db,
        &owner_id,
        "billing-node-proxy-route",
        "https://node-route.invalid",
        None,
        Some(&node.id),
    )
    .await;
    let (node_tx, node_rx) = mpsc::channel(256);
    crate::test_utils::register_test_node_connection(&state, &node.id, node_tx).await;
    let node_responder = spawn_node_http_responder(&state, &node.id, node_rx, 5);

    call_mounted_route(
        &app,
        route_request(
            Method::GET,
            "/api/v1/proxy/s/billing-node-proxy-route/buffered",
            &token,
            Body::empty(),
        ),
    )
    .await;
    assert_route_settled(&db, &node_proxy.slug, BillingMetric::Requests).await;
    call_mounted_route(
        &app,
        route_request(
            Method::GET,
            "/api/v1/proxy/s/billing-node-proxy-route/stream",
            &token,
            Body::empty(),
        ),
    )
    .await;
    assert_route_settled_count(&db, &node_proxy.slug, BillingMetric::Requests, 2).await;

    let node_model = insert_route_service(
        &db,
        &owner_id,
        "llm-node-json",
        "https://node-route.invalid",
        None,
        Some(&node.id),
    )
    .await;
    for path in ["json", "chunked-json"] {
        call_mounted_route(
            &app,
            route_request(
                Method::GET,
                &format!("/api/v1/proxy/s/{}/{path}", node_model.slug),
                &token,
                Body::empty(),
            ),
        )
        .await;
    }
    assert_route_settled_count(&db, &node_model.slug, BillingMetric::Tokens, 2).await;
    assert_eq!(
        db.collection::<UsageMeterRow>(USAGE_METER)
            .count_documents(doc! {"service_slug": &node_model.slug, "quantity": 15})
            .await
            .unwrap(),
        2
    );

    for (path, stream, mounted_route) in [
        (
            "/api/v1/llm/deepseek/v1/chat/completions",
            false,
            "/api/v1/llm/{provider_slug}/v1/{*path}",
        ),
        (
            "/api/v1/llm/deepseek/v1/stream",
            true,
            "/api/v1/llm/{provider_slug}/v1/{*path}",
        ),
        (
            "/api/v1/llm/gateway/v1/chat/completions",
            false,
            "/api/v1/llm/gateway/v1/{*path}",
        ),
        (
            "/api/v1/llm/gateway/v1/stream",
            true,
            "/api/v1/llm/gateway/v1/{*path}",
        ),
    ] {
        let body = serde_json::json!({
            "model": "deepseek-chat",
            "messages": [{"role": "user", "content": "route boundary"}],
            "stream": stream,
        });
        call_mounted_route(
            &app,
            route_request(Method::POST, path, &token, Body::from(body.to_string())),
        )
        .await;
        exercised_routes.insert(mounted_route);
    }
    assert_route_settled_count(&db, &llm_catalog.slug, BillingMetric::Tokens, 4).await;

    Box::pin(exercise_codex_verification_route(
        &db,
        &app,
        &owner_id,
        &token,
        &llm_catalog,
        &downstream_url,
    ))
    .await;
    exercised_routes.insert("/api/v1/providers/codex-connection/verify");

    Box::pin(exercise_credential_verification_route(&state, &app)).await;
    exercised_routes.insert("/api/v1/keys/{key_id}/verify");

    let mcp = insert_route_service(
        &db,
        &owner_id,
        "billing-mcp-route",
        &downstream_url,
        None,
        None,
    )
    .await;
    let initialize = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 0,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "billing-route-smoke", "version": "1"},
        },
    });
    let initialize_response = app
        .clone()
        .oneshot(route_request(
            Method::POST,
            "/mcp",
            &token,
            Body::from(initialize.to_string()),
        ))
        .await
        .expect("initialize mounted MCP route");
    assert_eq!(initialize_response.status(), StatusCode::OK);
    let mcp_session_id = initialize_response
        .headers()
        .get("mcp-session-id")
        .expect("mounted MCP initialize returns a session")
        .clone();
    let _ = to_bytes(initialize_response.into_body(), usize::MAX)
        .await
        .expect("consume MCP initialize response");
    let mcp_body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {
            "name": "nyx__call_tool",
            "arguments": {
                "tool_name": "billing-mcp-route__request",
                "arguments": {
                    "method": "GET",
                    "path": "/mcp-query?tag=a&tag=b&name=Nyx%20ID&empty="
                },
            },
        },
    });
    let mut mcp_request = route_request(
        Method::POST,
        "/mcp",
        &token,
        Body::from(mcp_body.to_string()),
    );
    mcp_request
        .headers_mut()
        .insert("mcp-session-id", mcp_session_id.clone());
    let mcp_response = call_mounted_route(&app, mcp_request).await;
    assert!(
        !String::from_utf8_lossy(&mcp_response).contains("\"isError\":true"),
        "mounted MCP tool call failed: {}",
        String::from_utf8_lossy(&mcp_response)
    );
    assert_route_settled(&db, &mcp.slug, BillingMetric::Requests).await;
    exercised_routes.insert("/mcp (POST)");

    let now = Utc::now();
    // Toggle the same stored preference to required for the exact redemption
    // cases; notification delivery is independent of the approval requirement.
    let channel = crate::services::notification_service::get_or_create_channel(&db, &owner_id)
        .await
        .expect("load billing owner approval preference");
    let updated = db
        .collection::<NotificationChannel>(NOTIFICATION_CHANNELS)
        .update_one(
            doc! { "_id": &channel.id, "user_id": &owner_id },
            doc! { "$set": {
                "approval_required": true,
                "approval_timeout_secs": 300_i64,
                "telegram_chat_id": 4242_i64,
                "telegram_username": "billing-smoke",
                "telegram_enabled": true,
                "updated_at": bson::DateTime::from_chrono(now),
            } },
        )
        .await
        .expect("enable per-request approval for exact redemption smoke");
    assert_eq!(updated.matched_count, 1);
    assert!(
        crate::services::approval_service::user_requires_approval(
            &db,
            &owner_id,
            &crate::models::service_approval_config::ApprovalVerb::Write
        )
        .await
        .unwrap()
    );
    let exact_arguments = serde_json::json!({
        "method": "GET",
        "path": "/exact-billing?source=approval",
    });
    let exact_catalog = crate::services::mcp_service::load_operation_catalog(
        &db,
        state.node_ws_manager.as_ref(),
        &owner_id,
        crate::services::mcp_service::NodeScope::Unrestricted,
        crate::services::mcp_service::ServiceScope::Unrestricted,
    )
    .await
    .expect("load exact redemption catalog");
    let exact_service = exact_catalog
        .services
        .iter()
        .find(|service| service.service_id == mcp.id)
        .expect("billing MCP service is present in exact catalog");
    let exact_endpoint = exact_service
        .endpoints
        .iter()
        .find(|endpoint| endpoint.endpoint_id == "nyx_generic_proxy_v1")
        .expect("generic billing MCP request endpoint");
    let endpoint_id = exact_endpoint.endpoint_id.clone();
    let endpoint_contract_digest =
        crate::services::mcp_service::endpoint_contract_digest(exact_endpoint);
    let operation_digest = crate::services::mcp_service::exact_operation_digest(
        &mcp.id,
        exact_endpoint,
        &exact_arguments,
    );
    let catalog_digest =
        crate::services::mcp_service::operation_catalog_digest(&exact_catalog.services);
    let execution_resolution =
        crate::services::proxy_service::read_proxy_authority_snapshot_by_user_service_id(
            &db,
            &state.encryption_keys,
            &owner_id,
            &mcp.id,
            Some(&mcp.slug),
        )
        .await
        .expect("resolve exact redemption execution authority")
        .expect("exact redemption user service exists");
    let configured_fallback_node_ids =
        crate::services::node_routing_service::list_configured_binding_node_ids(
            &db,
            &owner_id,
            &execution_resolution.target.service.id,
        )
        .await
        .expect("resolve exact redemption configured node authority");
    let execution_authority_projection = crate::services::execution_authority::build_projection(
        &execution_resolution,
        None,
        configured_fallback_node_ids,
    );
    let execution_authority_digest =
        crate::services::execution_authority::digest(&execution_authority_projection);
    let legacy_execution_authority_digest =
        crate::services::execution_authority::legacy_digest(&execution_authority_projection);
    let request_id = Uuid::new_v4().to_string();
    let operation_id = "billing-exact-operation".to_string();
    let operation_generation = 1;
    let effect_idempotency_key = "billing-exact-idempotency".to_string();
    let request_key = crate::services::mcp_service::canonical_sha256(serde_json::json!({
        "contract_version": "nyxid-exact-approval-request.v1",
        "requester_type": "access_token",
        "requester_id": owner_id,
        "actor_user_id": owner_id,
        "operation_id": operation_id,
        "operation_generation": operation_generation,
        "idempotency_key": effect_idempotency_key,
    }));
    db.collection::<ApprovalRequest>(APPROVAL_REQUESTS)
        .insert_one(ApprovalRequest {
            fresh_decision: false,
            caller_api_key_id: None,
            approval_protocol: None,
            grant_expiry_days_snapshot: None,
            org_policy: None,
            activity_outcome: None,
            activity_execution: None,
            execution_proposal: None,
            supervisor_write: None,
            assistant_group: None,
            id: request_id.clone(),
            user_id: owner_id.clone(),
            service_id: mcp.id.clone(),
            service_name: exact_service.service_name.clone(),
            service_slug: exact_service.service_slug.clone(),
            requester_type: "access_token".to_string(),
            requester_id: owner_id.clone(),
            requester_label: None,
            operation_summary: "GET /exact-billing".to_string(),
            action_description: None,
            http_method: Some("GET".to_string()),
            resource: Some("/exact-billing".to_string()),
            verb: Some("read".to_string()),
            grant_scope: None,
            tool_name: None,
            tool_call_id: None,
            tool_arguments: None,
            is_destructive: None,
            approval_mode: ApprovalMode::PerRequest,
            status: "approved".to_string(),
            idempotency_key: request_key.clone(),
            notification_channel: None,
            telegram_message_id: None,
            telegram_chat_id: None,
            expires_at: now + Duration::minutes(5),
            decided_at: Some(now),
            decision_channel: Some("web".to_string()),
            decision_idempotency_key: Some("billing-exact-decision".to_string()),
            notify_user_ids: vec![owner_id.clone()],
            from_org_policy: false,
            exact_service: Some(ExactServiceApprovalBinding {
                request_key,
                actor_user_id: owner_id.clone(),
                user_service_id: mcp.id.clone(),
                endpoint_id,
                catalog_digest: catalog_digest.clone(),
                exact_view_digest: None,
                exact_view_digest_binding: None,
                endpoint_contract_digest,
                operation_digest: operation_digest.clone(),
                operation_id: operation_id.clone(),
                operation_generation,
                producer_generation_bound: true,
                effect_idempotency_key: effect_idempotency_key.clone(),
                arguments: exact_arguments,
                execution_authority_digest: Some(legacy_execution_authority_digest),
                execution_authority_binding: Some(ExactServiceExecutionAuthorityBinding {
                    projection_version: crate::services::execution_authority::CONTRACT_VERSION
                        .to_string(),
                    digest: execution_authority_digest,
                }),
                optional_provider_authority_digest: None,
                redemption: None,
            }),
            created_at: now,
        })
        .await
        .expect("insert approved exact-service authority");
    let redeem_body = serde_json::json!({
        "catalog_digest": catalog_digest,
        "operation_digest": operation_digest,
        "operation_id": operation_id,
        "operation_generation": operation_generation,
        "idempotency_key": effect_idempotency_key,
    });
    let redeem_response = call_mounted_route(
        &app,
        route_request(
            Method::POST,
            &format!("/api/v1/approvals/exact-service/requests/{request_id}/redeem"),
            &token,
            Body::from(redeem_body.to_string()),
        ),
    )
    .await;
    let redeemed: serde_json::Value =
        serde_json::from_slice(&redeem_response).expect("parse exact redemption response");
    assert_eq!(redeemed["state"], "redeemed");
    assert_route_settled_count(&db, &mcp.slug, BillingMetric::Requests, 2).await;
    exercised_routes.insert("/api/v1/approvals/exact-service/requests/{request_id}/redeem");
    // Absence selects the fresh-user true default. Restore the explicit false
    // preference for the remaining billing routes instead of deleting the row.
    set_billing_fixture_approval_required(&db, &owner_id, false).await;

    let node_mcp = insert_route_service(
        &db,
        &owner_id,
        "billing-node-mcp-route",
        "https://node-mcp-route.invalid",
        None,
        Some(&node.id),
    )
    .await;
    let node_mcp_body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "nyx__call_tool",
            "arguments": {
                "tool_name": "billing-node-mcp-route__request",
                "arguments": {
                    "method": "GET",
                    "path": "/mcp-query?tag=a&tag=b&name=Nyx%20ID&empty="
                },
            },
        },
    });
    let mut node_mcp_request = route_request(
        Method::POST,
        "/mcp",
        &token,
        Body::from(node_mcp_body.to_string()),
    );
    node_mcp_request
        .headers_mut()
        .insert("mcp-session-id", mcp_session_id.clone());
    let node_mcp_response = call_mounted_route(&app, node_mcp_request).await;
    assert!(
        !String::from_utf8_lossy(&node_mcp_response).contains("\"isError\":true"),
        "mounted node MCP tool call failed: {}",
        String::from_utf8_lossy(&node_mcp_response)
    );
    assert_route_settled(&db, &node_mcp.slug, BillingMetric::Requests).await;
    node_responder.await.expect("node HTTP responder");

    let (ws_downstream_url, ws_downstream) = start_billing_ws_downstream().await;
    let direct_ws = insert_route_service(
        &db,
        &owner_id,
        "billing-direct-ws-route",
        &ws_downstream_url,
        None,
        None,
    )
    .await;
    let (route_address, route_server) = start_mounted_route_server(app.clone()).await;
    exercise_mounted_websocket(
        &route_address,
        "/api/v1/proxy/s/billing-direct-ws-route/socket",
        &token,
    )
    .await;
    assert_route_settled(&db, &direct_ws.slug, BillingMetric::Bytes).await;

    let node_ws = insert_route_service(
        &db,
        &owner_id,
        "billing-node-ws-route",
        "https://node-ws-route.invalid",
        None,
        Some(&node.id),
    )
    .await;
    let (node_ws_tx, node_ws_rx) = mpsc::channel(256);
    crate::test_utils::register_test_node_connection(&state, &node.id, node_ws_tx).await;
    let node_ws_responder = spawn_node_ws_responder(&state, &node.id, node_ws_rx);
    exercise_mounted_websocket(
        &route_address,
        "/api/v1/proxy/s/billing-node-ws-route/socket",
        &token,
    )
    .await;
    node_ws_responder.await.expect("node WebSocket responder");
    assert_route_settled(&db, &node_ws.slug, BillingMetric::Bytes).await;

    let (ssh_host, ssh_port, ssh_target) = start_billing_ssh_target().await;
    let (direct_ssh, direct_ssh_binding) = insert_ssh_route_service(
        &state,
        &owner_id,
        "billing-direct-ssh-route",
        &ssh_host,
        ssh_port,
        SshAuthMode::ProxyOnly,
        None,
    )
    .await;
    exercise_mounted_ssh_websocket(
        &route_address,
        &format!("/api/v1/ssh/{}", direct_ssh.id),
        &token,
    )
    .await;
    assert_route_settled(&db, &direct_ssh_binding.slug, BillingMetric::Bytes).await;
    exercised_routes.insert("/api/v1/ssh/{service_id}");
    ssh_target.await.expect("direct SSH target");

    let (node_tunnel, node_tunnel_binding) = insert_ssh_route_service(
        &state,
        &owner_id,
        "billing-node-ssh-route",
        "node-ssh-route.invalid",
        22,
        SshAuthMode::ProxyOnly,
        Some(&node.id),
    )
    .await;
    let (node_tunnel_tx, node_tunnel_rx) = mpsc::channel(256);
    crate::test_utils::register_test_node_connection(&state, &node.id, node_tunnel_tx).await;
    let node_tunnel_responder = spawn_node_ssh_tunnel_responder(&state, &node.id, node_tunnel_rx);
    exercise_mounted_ssh_websocket(
        &route_address,
        &format!("/api/v1/ssh/{}", node_tunnel.id),
        &token,
    )
    .await;
    node_tunnel_responder
        .await
        .expect("node SSH tunnel responder");
    assert_route_settled(&db, &node_tunnel_binding.slug, BillingMetric::Bytes).await;

    let (node_shell, node_shell_binding) = insert_ssh_route_service(
        &state,
        &owner_id,
        "billing-node-shell-route",
        "node-shell-route.invalid",
        22,
        SshAuthMode::NodeKey,
        Some(&node.id),
    )
    .await;
    let (node_exec_tx, node_exec_rx) = mpsc::channel(256);
    crate::test_utils::register_test_node_connection(&state, &node.id, node_exec_tx).await;
    let node_exec_responder = spawn_node_ssh_exec_responder(&state, &node.id, node_exec_rx);
    let exec_response = reqwest::Client::new()
        .post(format!(
            "http://{route_address}/api/v1/ssh/{}/exec",
            node_shell.id
        ))
        .bearer_auth(&token)
        .json(&serde_json::json!({
            "command": "echo route-boundary",
            "principal": "route",
            "timeout_secs": 5,
        }))
        .send()
        .await
        .expect("call mounted SSH exec route");
    let exec_status = exec_response.status();
    let exec_body = exec_response.text().await.unwrap_or_default();
    assert!(
        exec_status.is_success(),
        "mounted SSH exec returned {}: {}",
        exec_status,
        exec_body
    );
    node_exec_responder.await.expect("node SSH exec responder");
    assert_route_settled(&db, &node_shell_binding.slug, BillingMetric::Bytes).await;
    exercised_routes.insert("/api/v1/ssh/{service_id}/exec");

    let (_mcp_ssh, mcp_ssh_binding) = insert_ssh_route_service(
        &state,
        &owner_id,
        "billing-mcp-ssh-route",
        "mcp-ssh-route.invalid",
        22,
        SshAuthMode::Cert,
        Some(&node.id),
    )
    .await;
    let (mcp_ssh_tx, mcp_ssh_rx) = mpsc::channel(256);
    crate::test_utils::register_test_node_connection(&state, &node.id, mcp_ssh_tx).await;
    let mcp_ssh_responder = spawn_node_ssh_cert_exec_responder(&state, &node.id, mcp_ssh_rx);
    let mcp_ssh_body = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "nyx__ssh_exec",
            "arguments": {
                "service": mcp_ssh_binding.slug,
                "command": "echo route-boundary",
                "principal": "route",
                "timeout_secs": 5,
            },
        },
    });
    let mut mcp_ssh_request = route_request(
        Method::POST,
        "/mcp",
        &token,
        Body::from(mcp_ssh_body.to_string()),
    );
    mcp_ssh_request
        .headers_mut()
        .insert("mcp-session-id", mcp_session_id);
    let mcp_ssh_response = call_mounted_route(&app, mcp_ssh_request).await;
    assert!(
        !String::from_utf8_lossy(&mcp_ssh_response).contains("\"isError\":true"),
        "mounted MCP SSH exec failed: {}",
        String::from_utf8_lossy(&mcp_ssh_response)
    );
    mcp_ssh_responder.await.expect("MCP SSH exec responder");
    assert_route_settled(&db, &mcp_ssh_binding.slug, BillingMetric::Requests).await;

    let (node_terminal_tx, node_terminal_rx) = mpsc::channel(256);
    crate::test_utils::register_test_node_connection(&state, &node.id, node_terminal_tx).await;
    let node_terminal_responder = spawn_node_terminal_responder(&state, &node.id, node_terminal_rx);
    exercise_mounted_ssh_websocket(
        &route_address,
        &format!("/api/v1/ssh/{}/terminal?principal=route", node_shell.id),
        &token,
    )
    .await;
    node_terminal_responder
        .await
        .expect("node SSH terminal responder");
    assert_route_settled_count(&db, &node_shell_binding.slug, BillingMetric::Bytes, 2).await;
    exercised_routes.insert("/api/v1/ssh/{service_id}/terminal");

    assert_mounted_routes_are_exercised(&exercised_routes);

    route_server.abort();
    ws_downstream.abort();
    downstream.abort();
}

#[tokio::test]
async fn billing_service_lifecycle_regression() {
    let Some(db) = connect_test_database("billing_service_lifecycle").await else {
        return;
    };
    create_usage_index(&db).await;
    insert_fresh_rates(&db).await;

    let lago = Arc::new(FakeLago::default());
    let service = billing_service(&db, lago.clone(), 7);

    for case in COVERAGE_CASES {
        let owner_id = Uuid::new_v4().to_string();
        db.collection::<User>(USERS)
            .insert_one(test_user(&owner_id, UserType::Person))
            .await
            .expect("insert billing coverage owner");
        let request_id = format!(
            "{}-{}-{}",
            case.ingress.as_str(),
            case.scenario,
            Uuid::new_v4()
        );
        let ctx = route_context(case, &request_id, &owner_id);

        let metered = service.open(&ctx).await.expect("open route meter");
        assert!(metered.is_enabled(), "{} must be metered", case.scenario);
        let reserved = usage_row(&db, &request_id).await;
        assert_eq!(reserved.status, UsageStatus::Reserved);
        assert!(!reserved.forwarded);
        assert!(reserved.wallet_id.is_some());
        assert_eq!(
            metered.route.as_ref().map(|route| route.ingress),
            Some(case.ingress)
        );

        service
            .mark_forwarded(&metered)
            .await
            .expect("mark route forwarded");
        let forwarded = usage_row(&db, &request_id).await;
        assert_eq!(forwarded.status, UsageStatus::Forwarded);
        assert!(forwarded.forwarded);

        let (usage, expected_quantity) = usage_for(case);
        service
            .settle(&metered, usage, None, None)
            .await
            .expect("settle route");

        let settled = usage_row(&db, &request_id).await;
        assert_eq!(settled.status, UsageStatus::Finalized);
        assert!(settled.forwarded);
        assert!(settled.released);
        assert_eq!(settled.quantity, Some(expected_quantity));
        assert_eq!(settled.transaction_id, format!("{request_id}:platform"));
        assert_eq!(
            db.collection::<UsageMeterRow>(USAGE_METER)
                .count_documents(doc! { "billing_request_id": &request_id })
                .await
                .expect("count route rows"),
            1,
            "settlement must create one charge for {}",
            case.scenario
        );

        let wallet = wallet(&db, &owner_id).await;
        assert_eq!(
            wallet.overdraft_cap_credits,
            crate::models::credits::Credits::from_whole(7)
        );
        assert_eq!(
            wallet.reserved_credits,
            crate::models::credits::Credits::from_whole(0)
        );
        assert_eq!(
            wallet.pending_lago_debits,
            crate::models::credits::Credits::from_whole(expected_quantity)
        );
    }

    assert_eq!(
        lago.wallet_creates.load(Ordering::SeqCst),
        COVERAGE_CASES.len(),
        "wallet-less owners must be provisioned before every billable route"
    );
}

#[tokio::test]
async fn billing_gate_rejects_missing_and_stale_rate_cache_entries() {
    let Some(db) = connect_test_database("billing_rate_gate_regression").await else {
        return;
    };
    create_usage_index(&db).await;
    let lago = Arc::new(FakeLago::default());
    let service = billing_service(&db, lago, 0);

    let missing_owner = insert_owner(&db).await;
    let missing_request = Uuid::new_v4().to_string();
    let missing_ctx = route_context(
        &CoverageCase {
            ingress: BillingIngress::Proxy,
            scenario: "missing-rate",
            node_intent: NodeIntent::Direct,
            metric: BillingMetric::Requests,
        },
        &missing_request,
        &missing_owner,
    );
    assert!(matches!(
        service.open(&missing_ctx).await,
        Err(AppError::BillingNotConfigured(message)) if message.contains("missing")
    ));
    assert_no_usage_row(&db, &missing_request).await;

    db.collection::<BillingRateCache>(BILLING_RATE_CACHE)
        .insert_one(BillingRateCache {
            id: BillingRateCache::cache_id("platform_requests", None),
            lago_metric_code: "platform_requests".to_string(),
            model: None,
            credits_per_unit_micros: 1_000_000,
            credits_per_unit_pico: None,
            synced_at: Utc::now() - Duration::seconds(901),
            retired_at: None,
        })
        .await
        .expect("insert stale rate");
    let stale_owner = insert_owner(&db).await;
    let stale_request = Uuid::new_v4().to_string();
    let stale_ctx = route_context(
        &CoverageCase {
            ingress: BillingIngress::Proxy,
            scenario: "stale-rate",
            node_intent: NodeIntent::Direct,
            metric: BillingMetric::Requests,
        },
        &stale_request,
        &stale_owner,
    );
    assert!(matches!(
        service.open(&stale_ctx).await,
        Err(AppError::BillingNotConfigured(message)) if message.contains("stale")
    ));
    assert_no_usage_row(&db, &stale_request).await;
}

#[tokio::test]
async fn settle_after_midstream_suspension_remains_durable() {
    let Some(db) = connect_test_database("billing_settle_after_suspend").await else {
        return;
    };
    create_usage_index(&db).await;
    insert_fresh_rates(&db).await;
    let service = billing_service(&db, Arc::new(FakeLago::default()), 0);
    let owner_id = insert_owner(&db).await;
    let request_id = Uuid::new_v4().to_string();
    let case = CoverageCase {
        ingress: BillingIngress::Proxy,
        scenario: "stream-suspended",
        node_intent: NodeIntent::Direct,
        metric: BillingMetric::Bytes,
    };
    let metered = service
        .open(&route_context(&case, &request_id, &owner_id))
        .await
        .expect("open stream meter");
    service
        .mark_forwarded(&metered)
        .await
        .expect("mark stream forwarded");
    db.collection::<BillingWallet>(BILLING_WALLET)
        .update_one(
            doc! { "owner_id": &owner_id },
            doc! { "$set": { "suspended": true, "collection_state": "suspended" } },
        )
        .await
        .expect("suspend wallet mid-stream");

    service
        .settle(&metered, PlatformUsage::single_request(23), None, None)
        .await
        .expect("settle forwarded stream after suspension");

    let row = usage_row(&db, &request_id).await;
    assert_eq!(row.status, UsageStatus::Finalized);
    assert!(row.released);
    assert_eq!(row.quantity, Some(23));
    let saved_wallet = wallet(&db, &owner_id).await;
    assert!(saved_wallet.suspended);
    assert_eq!(
        saved_wallet.pending_lago_debits,
        crate::models::credits::Credits::from_whole(23)
    );
}

#[tokio::test]
async fn card_backed_wallet_cannot_reserve_past_the_overdraft_cap() {
    let Some(db) = connect_test_database("billing_overdraft_cap").await else {
        return;
    };
    create_usage_index(&db).await;
    insert_fresh_rates(&db).await;
    let service = billing_service(&db, Arc::new(FakeLago::default()), 2);
    let owner_id = insert_owner(&db).await;
    service
        .ensure_wallet(&owner_id)
        .await
        .expect("provision card-backed test wallet");
    db.collection::<BillingWallet>(BILLING_WALLET)
        .update_one(
            doc! { "owner_id": &owner_id },
            doc! { "$set": {
                "plan_kind": "subscription",
                "balance_credits": 0_i64,
                "has_payment_instrument": true,
            } },
        )
        .await
        .expect("configure card-backed wallet");
    let case = CoverageCase {
        ingress: BillingIngress::Mcp,
        scenario: "overdraft-cap",
        node_intent: NodeIntent::Direct,
        metric: BillingMetric::Requests,
    };

    for _ in 0..2 {
        let request_id = Uuid::new_v4().to_string();
        service
            .open(&route_context(&case, &request_id, &owner_id))
            .await
            .expect("reserve within overdraft cap");
    }
    let denied_request = Uuid::new_v4().to_string();
    assert!(matches!(
        service
            .open(&route_context(&case, &denied_request, &owner_id))
            .await,
        Err(AppError::WalletSuspended)
    ));
    assert_no_usage_row(&db, &denied_request).await;

    let saved_wallet = wallet(&db, &owner_id).await;
    assert_eq!(saved_wallet.plan_kind, PlanKind::Subscription);
    assert_eq!(
        saved_wallet.overdraft_cap_credits,
        crate::models::credits::Credits::from_whole(2)
    );
    assert_eq!(
        saved_wallet.reserved_credits,
        crate::models::credits::Credits::from_whole(2)
    );
    assert!(saved_wallet.suspended);
    assert_eq!(saved_wallet.collection_state, CollectionState::Suspended);
}

#[tokio::test]
async fn buffered_route_preserves_success_when_settlement_failure_is_replayed() {
    let Some(db) = connect_test_database("billing_route_settle_recovery").await else {
        return;
    };
    create_usage_index(&db).await;
    insert_fresh_rates(&db).await;
    let owner_id = insert_owner(&db).await;
    set_billing_fixture_approval_required(&db, &owner_id, false).await;
    let (downstream_url, forwarded_request, release_response, downstream) =
        start_controlled_billing_downstream().await;
    // Platform charging is opt-in per catalog service, so the recovery
    // route must resolve to a platform_billable catalog entry for the
    // wallet hold this test exercises.
    let mut recovery_catalog = crate::models::downstream_service::test_helpers::dummy_service();
    recovery_catalog.id = Uuid::new_v4().to_string();
    recovery_catalog.slug = "billing-recovery-catalog".to_string();
    recovery_catalog.base_url = downstream_url.clone();
    recovery_catalog.billing = Some(crate::models::service_billing::ServiceBilling {
        platform_billable: true,
        platform_charge_nyxid_credentials_only: false,
        ..Default::default()
    });
    db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .insert_one(&recovery_catalog)
        .await
        .expect("insert recovery catalog service");
    let service = insert_route_service(
        &db,
        &owner_id,
        "billing-recovery-route",
        &downstream_url,
        Some(&recovery_catalog.id),
        None,
    )
    .await;
    let state = billing_route_state(db.clone(), Arc::new(FakeLago::default()), 0);
    let token = route_access_token(&state, &owner_id);
    let (_, private) = crate::routes::build_router();
    let app = private.with_state(state.clone());

    let route = tokio::spawn(async move {
        app.oneshot(route_request(
            Method::GET,
            "/api/v1/proxy/s/billing-recovery-route/blocked",
            &token,
            Body::empty(),
        ))
        .await
        .expect("call mounted recovery route")
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), forwarded_request)
        .await
        .expect("mounted route reached controlled downstream")
        .expect("controlled downstream reported request");

    let forwarded = wait_for_route_usage_status(&db, &service.slug, UsageStatus::Forwarded).await;
    assert!(forwarded.forwarded);
    assert!(!forwarded.released);
    assert_eq!(forwarded.quantity, None);

    let held_wallet = wallet(&db, &owner_id).await;
    db.collection::<BillingWallet>(BILLING_WALLET)
        .delete_one(doc! { "_id": &held_wallet.id })
        .await
        .expect("remove wallet to force settlement failure");

    release_response
        .send(())
        .expect("release controlled downstream response");
    let response = route.await.expect("mounted recovery route task");
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("consume controlled downstream response");
    assert_eq!(body.as_ref(), br#"{"ok":true}"#);

    let failed = wait_for_route_usage_status(&db, &service.slug, UsageStatus::Failed).await;
    assert!(failed.forwarded);
    assert!(!failed.released);
    assert_eq!(failed.quantity, Some(1));

    db.collection::<BillingWallet>(BILLING_WALLET)
        .insert_one(&held_wallet)
        .await
        .expect("restore wallet before reconcile");
    db.collection::<UsageMeterRow>(USAGE_METER)
        .update_one(
            doc! { "_id": &failed.id },
            doc! { "$set": {
                "settlement_next_retry_at": bson::DateTime::from_chrono(Utc::now() - Duration::seconds(1))
            } },
        )
        .await
        .expect("make settlement retry due");

    let stats = state
        .billing
        .reconciler()
        .run_once()
        .await
        .expect("reconcile failed settlement");
    assert_eq!(stats.recovered_settlements, 1);
    let recovered = wait_for_route_usage_status(&db, &service.slug, UsageStatus::Finalized).await;
    assert!(recovered.released);

    let replay = state
        .billing
        .reconciler()
        .run_once()
        .await
        .expect("replay completed reconcile sweep");
    assert_eq!(replay.recovered_settlements, 0);
    assert_eq!(
        db.collection::<UsageMeterRow>(USAGE_METER)
            .count_documents(doc! { "billing_request_id": &recovered.billing_request_id })
            .await
            .expect("count recovered route rows"),
        1
    );
    let saved_wallet = wallet(&db, &owner_id).await;
    assert_eq!(
        saved_wallet.reserved_credits,
        crate::models::credits::Credits::from_whole(0)
    );
    assert_eq!(
        saved_wallet.pending_lago_debits,
        crate::models::credits::Credits::from_whole(1)
    );
    downstream.abort();
}

#[tokio::test]
async fn lago_webhook_signature_is_verified_at_the_mounted_route() {
    let Some(db) = connect_test_database("billing_webhook_signature_route").await else {
        return;
    };
    let secret = "integration-webhook-secret";
    let mut config = test_app_config();
    config.lago_webhook_secret = Some(secret.to_string());
    let state = test_app_state_with_config(db, config);
    let (_, private) = crate::routes::build_router();
    let app = private.with_state(state);
    let body = br#"{"webhook_type":"integration.signature_probe"}"#;

    let valid = app
        .clone()
        .oneshot(webhook_request(body, &lago_signature(secret, body)))
        .await
        .expect("call mounted Lago webhook");
    assert_eq!(valid.status(), StatusCode::OK);

    let invalid = app
        .oneshot(webhook_request(body, &lago_signature("wrong-secret", body)))
        .await
        .expect("call mounted Lago webhook with invalid signature");
    assert_eq!(invalid.status(), StatusCode::UNAUTHORIZED);
}

async fn exercise_credential_verification_route(state: &crate::AppState, app: &Router) {
    use crate::models::credential_verification::CredentialVerificationCheck;
    use crate::models::credits::Credits;
    use crate::models::service_endpoint::EndpointRisk;
    use futures::TryStreamExt;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{header, method, path},
    };

    let db = &state.db;
    let owner = insert_owner(db).await;
    let token = route_access_token(state, &owner);
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .and(header(
            "authorization",
            "Bearer verification-billing-fixture",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"data":[]})))
        .expect(3)
        .mount(&server)
        .await;
    let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
    catalog.id = Uuid::new_v4().to_string();
    catalog.slug = "billing-verification-fixture".into();
    catalog.base_url = server.uri();
    catalog.auth_method = "bearer".into();
    catalog.auth_key_name = "Authorization".into();
    catalog.requires_user_credential = true;
    catalog.credential_verification = Some(CredentialVerificationCheck {
        operation: "models_list".into(),
        query: Default::default(),
    });
    catalog.billing = Some(ServiceBilling {
        platform_billable: true,
        platform_charge_nyxid_credentials_only: false,
        platform_metric: Some(BillingMetric::Requests),
        ..Default::default()
    });
    db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .insert_one(&catalog)
        .await
        .unwrap();
    let mut operation =
        crate::test_utils::test_service_endpoint(&catalog.id, "models_list", "GET", "/models");
    operation.risk = Some(EndpointRisk::Read);
    db.collection("service_endpoints")
        .insert_one(operation)
        .await
        .unwrap();

    // Saving and explicitly checking both cross the mounted routes and normal
    // proxy transport. Neither is a purchased request even on a priced service.
    let saved = call_mounted_route(
        app,
        route_request(
            Method::POST,
            "/api/v1/keys",
            &token,
            Body::from(
                serde_json::json!({
                    "service_slug": catalog.slug,
                    "label": "Billing verification fixture",
                    "credential": "verification-billing-fixture",
                })
                .to_string(),
            ),
        ),
    )
    .await;
    let saved: serde_json::Value = serde_json::from_slice(&saved).unwrap();
    assert_eq!(saved["credential_verification"]["state"], "verified");
    let id = saved["id"].as_str().unwrap();
    // Advance the durable attempt fence without sleeping ten seconds.
    db.collection::<bson::Document>(USER_SERVICES).update_one(doc! {"_id":id},
        doc! {"$set":{"credential_verification.started_at":bson::DateTime::from_chrono(Utc::now()-Duration::seconds(11))}})
        .await.unwrap();
    let checked = call_mounted_route(
        app,
        route_request(
            Method::POST,
            &format!("/api/v1/keys/{id}/verify"),
            &token,
            Body::empty(),
        ),
    )
    .await;
    let checked: serde_json::Value = serde_json::from_slice(&checked).unwrap();
    assert_eq!(checked["state"], "verified");
    let slug = saved["slug"].as_str().unwrap();
    assert_route_settled_count(db, slug, BillingMetric::Requests, 2).await;
    let rows: Vec<UsageMeterRow> = db
        .collection(USAGE_METER)
        .find(doc! {"billing_owner_id":&owner})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    for row in &rows {
        assert_eq!(row.metric, BillingMetric::Requests);
        assert_eq!(row.quantity, Some(1));
        assert_eq!(row.reserved_credits, Credits::ZERO);
        assert!(row.wallet_id.is_none());
        assert!(
            row.funding.is_none(),
            "checks cannot consume wallets, grants or allowances"
        );
    }
    assert_eq!(
        db.collection::<bson::Document>(BILLING_WALLET)
            .count_documents(doc! {"owner_id":&owner})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        db.collection::<bson::Document>("billing_ledger")
            .count_documents(doc! {"owner_id":&owner})
            .await
            .unwrap(),
        0
    );

    // The internal check context must not exempt an ordinary request through
    // the very same connection. This control would fail if pricing were off.
    call_mounted_route(
        app,
        route_request(
            Method::GET,
            &format!("/api/v1/proxy/{}/models?_nyxid_via={id}", catalog.id),
            &token,
            Body::empty(),
        ),
    )
    .await;
    wait_for_charged_usage(
        db,
        doc! {"billing_owner_id":&owner,"wallet_id":{"$type":"string"}},
        1,
    )
    .await;
    server.verify().await;
}

async fn exercise_codex_verification_route(
    db: &mongodb::Database,
    app: &Router,
    owner_id: &str,
    token: &str,
    llm_catalog: &DownstreamService,
    downstream_url: &str,
) {
    // Keep this future boxed at the call site: the encompassing route smoke
    // already exercises every ingress on the default test thread stack.
    let mut codex_provider = db
        .collection::<ProviderConfig>(PROVIDER_CONFIGS)
        .find_one(doc! {"slug":"deepseek"})
        .await
        .unwrap()
        .unwrap();
    codex_provider.id = Uuid::new_v4().to_string();
    codex_provider.slug = "openai".into();
    codex_provider.name = "Fixture OpenAI".into();
    db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
        .insert_one(&codex_provider)
        .await
        .unwrap();
    let mut codex_catalog = llm_catalog.clone();
    codex_catalog.id = Uuid::new_v4().to_string();
    codex_catalog.slug = "llm-openai".into();
    codex_catalog.provider_config_id = Some(codex_provider.id);
    codex_catalog.base_url = format!("{downstream_url}/codex-connection");
    codex_catalog.auth_method = "bearer".into();
    codex_catalog.auth_key_name = "Authorization".into();
    codex_catalog.billing = Some(ServiceBilling {
        platform_billable: true,
        platform_metric: Some(BillingMetric::Requests),
        ..Default::default()
    });
    db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .insert_one(&codex_catalog)
        .await
        .unwrap();
    let imported = call_mounted_route(app,route_request(Method::POST,
        "/api/v1/providers/codex-connection",token,Body::from(serde_json::json!({
            "account_id":owner_id,"api_key":"sk-billing-codex-fixture","expected_connection":null,
        }).to_string()))).await;
    let imported: serde_json::Value = serde_json::from_slice(&imported).unwrap();
    assert_eq!(imported["status"], "saved");
    let verified = call_mounted_route(
        app,
        route_request(
            Method::POST,
            "/api/v1/providers/codex-connection/verify",
            token,
            Body::from(
                serde_json::json!({
                    "connection":imported["connection"],"model":"gpt-4.1-mini",
                })
                .to_string(),
            ),
        ),
    )
    .await;
    let verified: serde_json::Value = serde_json::from_slice(&verified).unwrap();
    assert_eq!(verified["status"], "usable");
    assert_eq!(verified["connection"], imported["connection"]);
    let imported_service = db
        .collection::<UserService>(USER_SERVICES)
        .find_one(doc! {"_id":imported["service_id"].as_str().unwrap()})
        .await
        .unwrap()
        .unwrap();
    assert_route_settled(db, &imported_service.slug, BillingMetric::Requests).await;
}

async fn exercise_nyxagent_routes(
    db: &mongodb::Database,
    app: &Router,
    owner: &str,
    token: &str,
    upstream: &str,
) {
    crate::services::assistant_nyxagent::ensure_indexes(db)
        .await
        .unwrap();
    let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
    catalog.id = Uuid::new_v4().to_string();
    catalog.slug = "llm-nyx".into();
    catalog.base_url = format!("{upstream}/nyxagent");
    catalog.service_category = "internal".into();
    catalog.auth_method = "none".into();
    catalog.requires_user_credential = false;
    catalog.forward_access_token = true;
    catalog.inject_delegation_token = false;
    catalog.credential_encrypted.clear();
    catalog.billing = Some(ServiceBilling {
        platform_billable: true,
        platform_charge_nyxid_credentials_only: false,
        platform_metric: Some(BillingMetric::Requests),
        ..Default::default()
    });
    db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .insert_one(&catalog)
        .await
        .unwrap();
    let response = call_mounted_route(
        app,
        route_request(
            Method::POST,
            "/api/v1/assistant/nyxagent/turns",
            token,
            Body::from(r#"{"text":"billing route boundary"}"#),
        ),
    )
    .await;
    assert!(String::from_utf8_lossy(&response).contains("\"status\":\"completed\""));
    let row = crate::services::assistant_nyxagent::list(db, owner, 1, None, None)
        .await
        .unwrap()
        .remove(0);
    assert!(row.nyxagent_session_id.is_some());
    let models = call_mounted_route(
        app,
        route_request(
            Method::GET,
            "/api/v1/assistant/nyxagent/models",
            token,
            Body::empty(),
        ),
    )
    .await;
    assert!(String::from_utf8_lossy(&models).contains("nyxagent/research"));
    let capabilities = call_mounted_route(
        app,
        route_request(
            Method::GET,
            &format!(
                "/api/v1/assistant/nyxagent/conversations/{}/capabilities",
                row.id
            ),
            token,
            Body::empty(),
        ),
    )
    .await;
    assert!(String::from_utf8_lossy(&capabilities).contains("\"max_per_turn\":20"));
    // Steering needs a live web turn with a running response on this thread.
    let turn_id = Uuid::new_v4().to_string();
    let now = Utc::now();
    db.collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
        .update_one(
            doc! {"_id": &row.id, "user_id": owner},
            doc! {"$set": {"active_turn": {
                "turn_id": &turn_id,
                "started_at": bson::DateTime::from_chrono(now),
                "lease_expires_at": bson::DateTime::from_chrono(now + Duration::minutes(5)),
                "heartbeat_at": bson::DateTime::from_chrono(now),
                "stop_requested": false,
                "running_response": {
                    "credential_api_key_id": &row.credential_api_key_id,
                    "response_id": BILLING_STEER_RESPONSE,
                    "session_id": BILLING_STEER_SESSION,
                },
            }}},
        )
        .await
        .unwrap();
    let steered = call_mounted_route(
        app,
        route_request(
            Method::POST,
            &format!("/api/v1/assistant/nyxagent/conversations/{}/steer", row.id),
            token,
            Body::from(
                serde_json::json!({
                    "text": "billing steer boundary",
                    "turn_id": turn_id,
                    "clientRequestId": "billing-steer-1",
                })
                .to_string(),
            ),
        ),
    )
    .await;
    assert!(String::from_utf8_lossy(&steered).contains("\"outcome\":\"applied\""));
    call_mounted_route(
        app,
        route_request(
            Method::DELETE,
            &format!("/api/v1/assistant/nyxagent/conversations/{}", row.id),
            token,
            Body::empty(),
        ),
    )
    .await;
    // turns, models, capabilities, steer (capabilities cached) and delete.
    assert_route_settled_count(db, &catalog.slug, BillingMetric::Requests, 5).await;
}

const BILLING_STEER_SESSION: &str = "conv_33333333333333333333333333333333";
const BILLING_STEER_RESPONSE: &str =
    "resp_33333333333333333333333333333333_44444444444444444444444444444444";

async fn start_billing_downstream() -> (String, tokio::task::JoinHandle<()>) {
    async fn respond(request: Request<Body>) -> axum::response::Response {
        let path = request.uri().path().to_string();
        if path == "/nyxagent/v1/responses" {
            assert!(
                request.headers()["authorization"]
                    .to_str()
                    .unwrap()
                    .starts_with("Bearer nyxid_ag_")
            );
            let body: serde_json::Value =
                serde_json::from_slice(&to_bytes(request.into_body(), 100_000).await.unwrap())
                    .unwrap();
            crate::services::assistant_everyday::assert_guided_input(
                &body,
                "billing route boundary",
            );
            let event = serde_json::json!({"type":"response.completed","sequence_number":0,"response":{
                "id":"resp_11111111111111111111111111111111_22222222222222222222222222222222",
                "conversation":{"id":"conv_11111111111111111111111111111111"},"status":"completed",
                "output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"ok"}]}]
            }});
            return (
                [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                format!("data: {event}\n\n"),
            )
                .into_response();
        }
        if path == "/nyxagent/v1/models" {
            return Json(serde_json::json!({"object":"list","data":[{"id":"nyxagent/research"}]}))
                .into_response();
        }
        if path == "/nyxagent/v1/capabilities" {
            return Json(
                serde_json::json!({"steer":{"version":1,"protocol":"nyxagent-steer-v1",
                "input":["text"],"max_chars":32000,"max_per_turn":20}}),
            )
            .into_response();
        }
        if path == format!("/nyxagent/v1/conversations/{BILLING_STEER_SESSION}/steer") {
            let body: serde_json::Value =
                serde_json::from_slice(&to_bytes(request.into_body(), 100_000).await.unwrap())
                    .unwrap();
            assert_eq!(body["input"], "billing steer boundary");
            assert_eq!(body["expected_response_id"], BILLING_STEER_RESPONSE);
            return Json(serde_json::json!({"object":"conversation.steer",
                "conversation_id":BILLING_STEER_SESSION,"response_id":BILLING_STEER_RESPONSE,
                "status":"accepted"}))
            .into_response();
        }

        if path == "/codex-connection/responses" {
            assert_eq!(
                request.headers().get("authorization").unwrap(),
                "Bearer sk-billing-codex-fixture"
            );
            let body = to_bytes(request.into_body(), 64 * 1024).await.unwrap();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["model"], "gpt-4.1-mini");
            assert_eq!(body["store"], false);
            return Json(serde_json::json!({"object":"response","status":"completed",
                "output":[{"type":"message","status":"completed","content":[{"type":"output_text","text":"OK\n"}]}],
                "usage":{"input_tokens":2,"output_tokens":1,"total_tokens":3}})).into_response();
        }
        if path == "/buffered" {
            assert_eq!(request.headers()["accept-encoding"], "gzip");
        }
        if matches!(
            path.as_str(),
            "/v1/chat/completions" | "/v1/stream" | "/chat/completions" | "/mcp-query"
        ) {
            assert_eq!(request.headers()["accept-encoding"], "identity");
        }
        if path == "/mcp-query" {
            assert_eq!(
                request.uri().query(),
                Some("tag=a&tag=b&name=Nyx%20ID&empty=")
            );
        }

        if path == "/direct/chat/completions" {
            let body = to_bytes(request.into_body(), 512 * 1024)
                .await
                .expect("read direct assistant upstream request");
            let body: serde_json::Value =
                serde_json::from_slice(&body).expect("parse direct assistant upstream request");
            assert_eq!(body["stream"], true);
            assert_eq!(body["stream_options"]["include_usage"], true);
            assert_eq!(body["messages"][0]["role"], "system");
            return (
                [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                include_str!(
                    "../../frontend/src/lib/assistant/__fixtures__/chrono-llm-direct-stream.sse"
                ),
            )
                .into_response();
        }

        if path.contains("stream") {
            return (
                [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
                concat!(
                    "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
                    "data: [DONE]\n\n"
                ),
            )
                .into_response();
        }

        Json(serde_json::json!({
            "id": "route-boundary",
            "choices": [{"message": {"role": "assistant", "content": "ok"}}],
            "usage": {
                "prompt_tokens": 2,
                "completion_tokens": 3,
                "total_tokens": 5,
            },
        }))
        .into_response()
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind billing downstream");
    let address = listener.local_addr().expect("billing downstream address");
    let app = Router::new().fallback(any(respond));
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .await
            .expect("serve billing downstream");
    });
    (format!("http://{address}"), server)
}

// Async settlement can lag far behind the request under coverage
// instrumentation (llvm-cov roughly halves throughput), so the assertion
// polls until a generous wall-clock deadline instead of a fixed iteration
// budget that can be exhausted by slow shared CI runners.
const SETTLEMENT_DEADLINE: std::time::Duration = std::time::Duration::from_secs(60);

async fn assert_direct_reported_usage(db: &mongodb::Database, service: &DownstreamService) {
    let started = Instant::now();
    let (saw_usage, saw_provenance) = loop {
        let usage = db
            .collection::<UsageMeterRow>(USAGE_METER)
            .find_one(doc! {
                "service_slug": &service.slug,
                "metric": "tokens",
                "status": "finalized",
                "forwarded": true,
                "released": true,
            })
            .await
            .expect("query direct assistant usage row");
        let provenance = db
            .collection::<AuditLog>(AUDIT_LOG)
            .find_one(doc! {
                "event_type": "llm_usage_reported",
                "event_data.service_id": &service.id,
            })
            .await
            .expect("query direct assistant reported-usage audit");

        let saw_usage = usage.is_some();
        let saw_provenance = provenance.is_some();
        if let (Some(usage), Some(provenance)) = (usage, provenance) {
            assert_eq!(usage.quantity, Some(149));
            let data = provenance.event_data.expect("reported usage audit data");
            assert_eq!(data["prompt_tokens"], 30);
            assert_eq!(data["completion_tokens"], 119);
            assert_eq!(data["total_tokens"], 149);
            assert_eq!(data["path"], "chat/completions");
            return;
        }
        if started.elapsed() >= SETTLEMENT_DEADLINE {
            break (saw_usage, saw_provenance);
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    panic!(
        "direct assistant route did not settle from the fixture's reported usage provenance (saw_usage={}, saw_provenance={}) after {:.1}s",
        saw_usage,
        saw_provenance,
        started.elapsed().as_secs_f64()
    );
}

async fn start_controlled_billing_downstream() -> (
    String,
    oneshot::Receiver<()>,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<()>,
) {
    let (forwarded_tx, forwarded_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let forwarded_tx = Arc::new(tokio::sync::Mutex::new(Some(forwarded_tx)));
    let release_rx = Arc::new(tokio::sync::Mutex::new(Some(release_rx)));
    let app = Router::new().fallback(any({
        let forwarded_tx = forwarded_tx.clone();
        let release_rx = release_rx.clone();
        move || {
            let forwarded_tx = forwarded_tx.clone();
            let release_rx = release_rx.clone();
            async move {
                if let Some(forwarded_tx) = forwarded_tx.lock().await.take() {
                    let _ = forwarded_tx.send(());
                }
                if let Some(release_rx) = release_rx.lock().await.take() {
                    let _ = release_rx.await;
                }
                Json(serde_json::json!({"ok": true}))
            }
        }
    }));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind controlled billing downstream");
    let address = listener
        .local_addr()
        .expect("controlled billing downstream address");
    let server = tokio::spawn(async move {
        axum::serve(listener, app)
            .await
            .expect("serve controlled billing downstream");
    });
    (
        format!("http://{address}"),
        forwarded_rx,
        release_tx,
        server,
    )
}

async fn start_billing_ws_downstream() -> (String, tokio::task::JoinHandle<()>) {
    async fn websocket(ws: WebSocketUpgrade) -> impl IntoResponse {
        ws.on_upgrade(|mut socket| async move {
            if let Some(Ok(message)) = socket.recv().await {
                let _ = socket.send(message).await;
            }
            let _ = socket.close().await;
        })
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind billing WebSocket downstream");
    let address = listener
        .local_addr()
        .expect("billing WebSocket downstream address");
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().route("/{*path}", get(websocket)))
            .await
            .expect("serve billing WebSocket downstream");
    });
    (format!("http://{address}"), server)
}

async fn start_billing_ssh_target() -> (String, u16, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind billing SSH target");
    let address = listener.local_addr().expect("billing SSH target address");
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept billing SSH tunnel");
        stream
            .write_all(b"SSH-2.0-NyxID-route-test\r\n")
            .await
            .expect("write billing SSH banner");
        let mut buffer = [0_u8; 256];
        if let Ok(read) = stream.read(&mut buffer).await
            && read > 0
        {
            let _ = stream.write_all(&buffer[..read]).await;
        }
    });
    (address.ip().to_string(), address.port(), server)
}

async fn start_mounted_route_server(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mounted route server");
    let address = listener.local_addr().expect("mounted route server address");
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .expect("serve mounted route app");
    });
    (address.to_string(), server)
}

async fn exercise_mounted_websocket(address: &str, path: &str, token: &str) {
    let mut request = format!("ws://{address}{path}")
        .into_client_request()
        .expect("build mounted WebSocket request");
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {token}")
            .parse()
            .expect("WebSocket authorization header"),
    );
    let (mut socket, response) = tokio_tungstenite::connect_async(request)
        .await
        .expect("upgrade mounted billing WebSocket route");
    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
    socket
        .send(tokio_tungstenite::tungstenite::Message::Text(
            "billing-route-frame".into(),
        ))
        .await
        .expect("send mounted WebSocket frame");
    while let Some(message) = socket.next().await {
        if let tokio_tungstenite::tungstenite::Message::Close(_) =
            message.expect("read mounted WebSocket frame")
        {
            break;
        }
    }
}

async fn exercise_mounted_ssh_websocket(address: &str, path: &str, token: &str) {
    let mut request = format!("ws://{address}{path}")
        .into_client_request()
        .expect("build mounted SSH WebSocket request");
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {token}")
            .parse()
            .expect("SSH WebSocket authorization header"),
    );
    let (mut socket, response) = tokio_tungstenite::connect_async(request)
        .await
        .expect("upgrade mounted SSH route");
    assert_eq!(response.status(), StatusCode::SWITCHING_PROTOCOLS);
    while let Some(message) = socket.next().await {
        match message.expect("read mounted SSH WebSocket frame") {
            tokio_tungstenite::tungstenite::Message::Binary(_) => {
                socket
                    .send(tokio_tungstenite::tungstenite::Message::Binary(
                        b"route-boundary".to_vec().into(),
                    ))
                    .await
                    .expect("send mounted SSH WebSocket bytes");
            }
            tokio_tungstenite::tungstenite::Message::Text(_) => {}
            tokio_tungstenite::tungstenite::Message::Ping(payload) => {
                socket
                    .send(tokio_tungstenite::tungstenite::Message::Pong(payload))
                    .await
                    .expect("reply to mounted SSH WebSocket ping");
            }
            tokio_tungstenite::tungstenite::Message::Close(_) => break,
            _ => {}
        }
    }
}

fn billing_route_state(
    db: mongodb::Database,
    lago: Arc<FakeLago>,
    default_overdraft_cap_credits: i64,
) -> crate::AppState {
    let mut config = test_app_config();
    config.billing_enabled = true;
    config.billing_fail_closed = false;
    config.billing_rate_cache_ttl_secs = 900;
    config.billing_default_overdraft_cap_credits = default_overdraft_cap_credits;
    config.node_hmac_signing_enabled = false;
    let mut state = test_app_state_with_config(db.clone(), config.clone());
    state.billing = Arc::new(BillingService::new_with_lago(db, Arc::new(config), lago));
    state
}

fn route_access_token(state: &crate::AppState, owner_id: &str) -> String {
    crate::crypto::jwt::generate_access_token(
        &state.jwt_keys,
        &state.config,
        &Uuid::parse_str(owner_id).expect("route owner UUID"),
        "proxy",
        None,
        None,
        None,
        None,
        None,
    )
    .expect("generate route access token")
}

fn route_request(method: Method, uri: &str, token: &str, body: Body) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .header("accept-encoding", "gzip")
        .header("content-type", "application/json")
        .body(body)
        .expect("build mounted route request")
}

async fn call_mounted_route(app: &Router, request: Request<Body>) -> bytes::Bytes {
    let method = request.method().clone();
    let path = request.uri().path().to_owned();
    let response = app
        .clone()
        .oneshot(request)
        .await
        .expect("call mounted billing route");
    let status = response.status();
    let body = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("consume mounted route response");
    assert!(
        status.is_success(),
        "mounted route {method} {path} returned {status}: {}",
        String::from_utf8_lossy(&body)
    );
    body
}

async fn insert_route_service(
    db: &mongodb::Database,
    owner_id: &str,
    slug: &str,
    base_url: &str,
    catalog_service_id: Option<&str>,
    node_id: Option<&str>,
) -> UserService {
    let endpoint = test_user_endpoint(
        &Uuid::new_v4().to_string(),
        owner_id,
        slug,
        base_url,
        None,
        catalog_service_id,
    );
    let service = test_user_service(
        &Uuid::new_v4().to_string(),
        owner_id,
        slug,
        &endpoint.id,
        catalog_service_id,
        node_id,
    );
    db.collection::<UserEndpoint>(USER_ENDPOINTS)
        .insert_one(endpoint)
        .await
        .expect("insert route endpoint");
    db.collection::<UserService>(USER_SERVICES)
        .insert_one(&service)
        .await
        .expect("insert route service");
    service
}

async fn insert_route_node(state: &crate::AppState, owner_id: &str, name: &str) -> Node {
    let now = Utc::now();
    let node = Node {
        machine: None,
        machine_confirm: Default::default(),
        allow_single_user_saved_logins: false,
        id: Uuid::new_v4().to_string(),
        user_id: owner_id.to_string(),
        name: name.to_string(),
        status: NodeStatus::Online,
        auth_token_hash: crate::crypto::token::hash_token("billing-route-node-token"),
        signing_secret_encrypted: None,
        signing_secret_context_version: None,
        signing_secret_hash: String::new(),
        last_heartbeat_at: Some(now),
        connected_at: Some(now),
        metadata: None,
        metrics: NodeMetrics::default(),
        connection_owner: None,
        is_active: true,
        created_at: now,
        updated_at: now,
    };
    state
        .db
        .collection::<Node>(NODES)
        .insert_one(&node)
        .await
        .expect("insert route node");
    node
}

async fn insert_ssh_route_service(
    state: &crate::AppState,
    owner_id: &str,
    slug: &str,
    host: &str,
    port: u16,
    auth_mode: SshAuthMode,
    node_id: Option<&str>,
) -> (DownstreamService, UserService) {
    let db = &state.db;
    let mut service = crate::models::downstream_service::test_helpers::dummy_service();
    service.id = Uuid::new_v4().to_string();
    service.slug = format!("_ssh_{}", Uuid::new_v4().simple());
    service.name = slug.to_string();
    service.base_url = format!("ssh://{host}:{port}");
    service.service_type = "ssh".to_string();
    service.visibility = "private".to_string();
    service.created_by = owner_id.to_string();
    let allowed_principals = vec!["route".to_string()];
    service.ssh_config = Some(
        crate::services::ssh_service::build_ssh_config(
            &state.encryption_keys,
            &service.id,
            None,
            crate::services::ssh_service::SshConfigInput {
                host,
                port,
                certificate_auth_enabled: auth_mode.certificate_auth_enabled(),
                ssh_auth_mode: Some(auth_mode),
                certificate_ttl_minutes: 30,
                allowed_principals: &allowed_principals,
            },
        )
        .await
        .expect("build route SSH config"),
    );
    db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .insert_one(&service)
        .await
        .expect("insert route SSH service");

    let endpoint = test_user_endpoint(
        &Uuid::new_v4().to_string(),
        owner_id,
        slug,
        &service.base_url,
        None,
        Some(&service.id),
    );
    let mut binding = test_user_service(
        &Uuid::new_v4().to_string(),
        owner_id,
        slug,
        &endpoint.id,
        Some(&service.id),
        node_id,
    );
    binding.service_type = "ssh".to_string();
    binding.ssh_auth_mode = auth_mode;
    db.collection::<UserEndpoint>(USER_ENDPOINTS)
        .insert_one(endpoint)
        .await
        .expect("insert route SSH endpoint");
    db.collection::<UserService>(USER_SERVICES)
        .insert_one(&binding)
        .await
        .expect("insert route SSH binding");
    (service, binding)
}

fn spawn_node_http_responder(
    state: &crate::AppState,
    node_id: &str,
    mut receiver: mpsc::Receiver<NodeOutboundMessage>,
    expected_requests: usize,
) -> tokio::task::JoinHandle<()> {
    let manager = state.node_ws_manager.clone();
    let node_id = node_id.to_string();
    tokio::spawn(async move {
        for _ in 0..expected_requests {
            let Some(NodeOutboundMessage::Text(message)) = receiver.recv().await else {
                panic!("expected outbound node proxy request");
            };
            let parsed: serde_json::Value =
                serde_json::from_str(&message).expect("parse outbound node proxy request");
            assert_eq!(parsed["type"].as_str(), Some("proxy_request"));
            let request_id = parsed["request_id"]
                .as_str()
                .expect("node proxy request id");
            let path = parsed["path"]
                .as_str()
                .unwrap_or_default()
                .trim_start_matches('/');

            if path == "mcp-query" {
                assert_eq!(parsed["headers"]["accept-encoding"], "identity");
                assert_eq!(
                    parsed["query"].as_str(),
                    Some("tag=a&tag=b&name=Nyx%20ID&empty=")
                );
            }

            if matches!(path, "json" | "chunked-json") {
                assert_eq!(parsed["headers"]["accept-encoding"], "identity");
                let headers = vec![("content-type".into(), "application/json".into())];
                let body = br#"{"usage":{"input_tokens":12,"output_tokens":3,"total_tokens":15}}"#;
                if path == "json" {
                    manager.deliver_proxy_response(
                        &node_id,
                        NodeProxyResponse {
                            request_id: request_id.to_string(),
                            status: 200,
                            headers,
                            body: body.to_vec(),
                        },
                    );
                } else {
                    assert!(manager.deliver_stream_start(&node_id, request_id, 200, headers));
                    for chunk in body.chunks(23) {
                        manager.deliver_stream_chunk(&node_id, request_id, chunk.to_vec());
                    }
                    manager.deliver_stream_end(&node_id, request_id);
                }
            } else if path.contains("stream") {
                assert!(manager.deliver_stream_start(
                    &node_id,
                    request_id,
                    200,
                    vec![("content-type".to_string(), "text/event-stream".to_string())],
                ));
                manager.deliver_stream_chunk(
                    &node_id,
                    request_id,
                    b"data: {\"ok\":true}\n\n".to_vec(),
                );
                manager.deliver_stream_end(&node_id, request_id);
            } else {
                manager.deliver_proxy_response(
                    &node_id,
                    NodeProxyResponse {
                        request_id: request_id.to_string(),
                        status: 200,
                        headers: vec![("content-type".to_string(), "application/json".to_string())],
                        body: br#"{"ok":true}"#.to_vec(),
                    },
                );
            }
        }
    })
}

fn spawn_node_ws_responder(
    state: &crate::AppState,
    node_id: &str,
    mut receiver: mpsc::Receiver<NodeOutboundMessage>,
) -> tokio::task::JoinHandle<()> {
    let manager = state.node_ws_manager.clone();
    let node_id = node_id.to_string();
    tokio::spawn(async move {
        let Some(NodeOutboundMessage::Text(message)) = receiver.recv().await else {
            panic!("expected outbound node WebSocket open");
        };
        let parsed: serde_json::Value =
            serde_json::from_str(&message).expect("parse outbound node WebSocket open");
        assert_eq!(parsed["type"].as_str(), Some("ws_proxy_open"));
        let session_id = parsed["session_id"]
            .as_str()
            .expect("node WebSocket session id")
            .to_string();
        assert!(manager.deliver_ws_proxy_opened(&node_id, &session_id, None));

        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        manager.deliver_ws_proxy_text(
            &node_id,
            &session_id,
            "billing-node-route-frame".to_string(),
        );
        manager.deliver_ws_proxy_closed(
            &node_id,
            &session_id,
            Some(1000),
            Some("complete".to_string()),
        );
    })
}

fn spawn_node_ssh_tunnel_responder(
    state: &crate::AppState,
    node_id: &str,
    mut receiver: mpsc::Receiver<NodeOutboundMessage>,
) -> tokio::task::JoinHandle<()> {
    let manager = state.node_ws_manager.clone();
    let node_id = node_id.to_string();
    tokio::spawn(async move {
        let Some(NodeOutboundMessage::Text(message)) = receiver.recv().await else {
            panic!("expected outbound node SSH tunnel open");
        };
        let parsed: serde_json::Value =
            serde_json::from_str(&message).expect("parse outbound node SSH tunnel open");
        assert_eq!(parsed["type"].as_str(), Some("ssh_tunnel_open"));
        let session_id = parsed["session_id"]
            .as_str()
            .expect("node SSH tunnel session id")
            .to_string();
        assert!(manager.deliver_ssh_tunnel_opened(&node_id, &session_id));
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        manager.deliver_ssh_tunnel_data(
            &node_id,
            &session_id,
            b"SSH-2.0-NyxID-node-route\r\n".to_vec(),
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        manager.deliver_ssh_tunnel_closed(&node_id, &session_id, None);
    })
}

#[tokio::test]
async fn http_ssh_exec_falls_back_only_before_delivery() {
    ssh_exec_delivery_boundary(false).await;
}

#[tokio::test]
async fn mcp_ssh_exec_falls_back_only_before_delivery() {
    ssh_exec_delivery_boundary(true).await;
}

async fn ssh_exec_delivery_boundary(mcp: bool) {
    let db = connect_test_database("ssh_exec_handover").await.unwrap();
    let owner = insert_owner(&db).await;
    set_billing_fixture_approval_required(&db, &owner, false).await;
    let mut config = test_app_config();
    config.node_hmac_signing_enabled = false;
    config.billing_enabled = true;
    create_usage_index(&db).await;
    crate::services::security_readiness_service::ready_test_replica(&db).await;
    let state = test_app_state_with_config(db.clone(), config);
    let token = route_access_token(&state, &owner);
    let (_, private) = crate::routes::build_router();
    let app =
        private
            .with_state(state.clone())
            .layer(axum::extract::connect_info::MockConnectInfo(
                std::net::SocketAddr::from(([127, 0, 0, 1], 12345)),
            ));
    let first = insert_route_node(&state, &owner, "first").await;
    let second = insert_route_node(&state, &owner, "second").await;
    let mode = if mcp {
        SshAuthMode::Cert
    } else {
        SshAuthMode::NodeKey
    };
    let (service, binding) = insert_ssh_route_service(
        &state,
        &owner,
        "ssh-handover",
        "ssh.invalid",
        22,
        mode,
        Some(&first.id),
    )
    .await;
    crate::services::node_service::create_binding(&db, &owner, &second.id, &service.id)
        .await
        .unwrap();
    for delivered in [false, true] {
        let (primary_tx, mut primary_rx) = mpsc::channel(8);
        crate::test_utils::register_test_node_connection(&state, &first.id, primary_tx).await;
        let (fallback_tx, mut fallback_rx) = mpsc::channel(8);
        crate::test_utils::register_test_node_connection(&state, &second.id, fallback_tx).await;
        let args =
            serde_json::json!({"command":"test-command","principal":"route","timeout_secs":1});
        let request = if mcp {
            let mut args = args;
            args["service"] = serde_json::json!(binding.slug);
            let call = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                "params":{"name":"nyx__ssh_exec","arguments":args}});
            let init = serde_json::json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{
                "protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"ssh-test","version":"1"}}});
            let initialized = app
                .clone()
                .oneshot(route_request(
                    Method::POST,
                    "/mcp",
                    &token,
                    Body::from(init.to_string()),
                ))
                .await
                .unwrap();
            let mut request =
                route_request(Method::POST, "/mcp", &token, Body::from(call.to_string()));
            request.headers_mut().insert(
                "mcp-session-id",
                initialized.headers()["mcp-session-id"].clone(),
            );
            request
        } else {
            route_request(
                Method::POST,
                &format!("/api/v1/ssh/{}/exec", service.id),
                &token,
                Body::from(args.to_string()),
            )
        };
        // A closed receiver proves that try_send cannot have enqueued the command.
        if !delivered {
            primary_rx.close();
        }
        let mut call = tokio::spawn(app.clone().oneshot(request));
        let receiver = if delivered {
            &mut primary_rx
        } else {
            &mut fallback_rx
        };
        let frame = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::select! {
                frame = receiver.recv() => frame.expect("SSH writer closed"),
                early = &mut call => {
                    let response = early.unwrap().unwrap();
                    let status = response.status();
                    let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
                    panic!("SSH request ended before dispatch: {status} {}", String::from_utf8_lossy(&body));
                }
            }
        }).await.expect("SSH command on the selected node");
        let NodeOutboundMessage::Text(frame) = frame else {
            panic!("expected SSH command")
        };
        let frame: serde_json::Value = serde_json::from_str(&frame).unwrap();
        assert_eq!(
            frame["type"],
            if mcp {
                "ssh_exec"
            } else {
                "ssh_node_exec_open"
            }
        );
        if delivered {
            state.node_ws_manager.unregister_connection(&first.id);
        } else {
            state.node_ws_manager.deliver_ssh_exec_result(
                &second.id,
                NodeSshExecResult {
                    request_id: frame["request_id"].as_str().unwrap().into(),
                    exit_code: 0,
                    stdout: "fallback-result".into(),
                    stderr: String::new(),
                    duration_ms: 1,
                    timed_out: false,
                    error: None,
                    error_code: None,
                },
            );
        }
        let response = tokio::time::timeout(std::time::Duration::from_secs(5), call)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let body = String::from_utf8(body.to_vec()).unwrap();
        assert!(
            body.contains(if delivered {
                "outcome is unknown"
            } else {
                "fallback-result"
            }),
            "{body}"
        );
        assert!(
            fallback_rx.try_recv().is_err(),
            "unexpected second SSH command"
        );
        if delivered {
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                loop {
                    let row = db
                        .collection::<bson::Document>(USAGE_METER)
                        .find_one(doc! {"status":"forwarded"})
                        .await
                        .unwrap();
                    if row
                        .as_ref()
                        .and_then(|r| r.get_document("forwarded_owner").ok())
                        .is_some_and(|owner| {
                            owner.get_str("ingress").ok()
                                == Some(if mcp { "mcp" } else { "ssh_exec" })
                                && owner.get_datetime("exited_at").is_ok()
                        })
                    {
                        break;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("dispatched-unknown SSH records its task exit on the serving replica");
        }
    }
    crate::services::security_readiness_service::stop_test_replica(&db).await;
    db.drop().await.unwrap();
}

fn spawn_node_ssh_exec_responder(
    state: &crate::AppState,
    node_id: &str,
    mut receiver: mpsc::Receiver<NodeOutboundMessage>,
) -> tokio::task::JoinHandle<()> {
    let manager = state.node_ws_manager.clone();
    let node_id = node_id.to_string();
    tokio::spawn(async move {
        let Some(NodeOutboundMessage::Text(message)) = receiver.recv().await else {
            panic!("expected outbound node SSH exec");
        };
        let parsed: serde_json::Value =
            serde_json::from_str(&message).expect("parse outbound node SSH exec");
        assert_eq!(parsed["type"].as_str(), Some("ssh_node_exec_open"));
        let request_id = parsed["request_id"]
            .as_str()
            .expect("node SSH exec request id")
            .to_string();
        manager.deliver_ssh_node_exec_data(
            &node_id,
            &request_id,
            Some("stdout"),
            b"route-boundary\n".to_vec(),
        );
        manager.deliver_ssh_node_exec_close(&node_id, request_id, 0, 1, false);
    })
}

fn spawn_node_ssh_cert_exec_responder(
    state: &crate::AppState,
    node_id: &str,
    mut receiver: mpsc::Receiver<NodeOutboundMessage>,
) -> tokio::task::JoinHandle<()> {
    let manager = state.node_ws_manager.clone();
    let node_id = node_id.to_string();
    tokio::spawn(async move {
        let Some(NodeOutboundMessage::Text(message)) = receiver.recv().await else {
            panic!("expected outbound certificate SSH exec");
        };
        let parsed: serde_json::Value =
            serde_json::from_str(&message).expect("parse outbound certificate SSH exec");
        assert_eq!(parsed["type"].as_str(), Some("ssh_exec"));
        let request_id = parsed["request_id"]
            .as_str()
            .expect("certificate SSH exec request id")
            .to_string();
        manager.deliver_ssh_exec_result(
            &node_id,
            NodeSshExecResult {
                request_id,
                exit_code: 0,
                stdout: "route-boundary\n".to_string(),
                stderr: String::new(),
                duration_ms: 1,
                timed_out: false,
                error: None,
                error_code: None,
            },
        );
    })
}

fn spawn_node_terminal_responder(
    state: &crate::AppState,
    node_id: &str,
    mut receiver: mpsc::Receiver<NodeOutboundMessage>,
) -> tokio::task::JoinHandle<()> {
    let manager = state.node_ws_manager.clone();
    let node_id = node_id.to_string();
    tokio::spawn(async move {
        let Some(NodeOutboundMessage::Text(message)) = receiver.recv().await else {
            panic!("expected outbound node terminal open");
        };
        let parsed: serde_json::Value =
            serde_json::from_str(&message).expect("parse outbound node terminal open");
        assert_eq!(parsed["type"].as_str(), Some("web_terminal_open"));
        let session_id = parsed["session_id"]
            .as_str()
            .expect("node terminal session id")
            .to_string();
        assert!(manager.deliver_web_terminal_started(&node_id, &session_id));
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        manager.deliver_web_terminal_data(
            &node_id,
            &session_id,
            b"route-boundary terminal\n".to_vec(),
        );
        manager.deliver_web_terminal_closed(&node_id, &session_id, None, None);
    })
}

async fn insert_llm_route_service(
    db: &mongodb::Database,
    owner_id: &str,
    base_url: &str,
) -> DownstreamService {
    let now = Utc::now();
    let provider = ProviderConfig {
        apex_profile: None,
        client_assertion: None,
        client_signing_key_encrypted: None,
        apex_api_key_encrypted: None,
        secret_context_versions: Default::default(),
        id: Uuid::new_v4().to_string(),
        slug: "deepseek".to_string(),
        name: "DeepSeek".to_string(),
        description: None,
        provider_type: "api_key".to_string(),
        authorization_url: None,
        token_url: None,
        revocation_url: None,
        revocation: None,
        default_scopes: None,
        client_id_encrypted: None,
        client_secret_encrypted: None,
        supports_pkce: false,
        device_code_url: None,
        device_token_url: None,
        device_verification_url: None,
        hosted_callback_url: None,
        api_key_instructions: None,
        api_key_url: None,
        icon_url: None,
        documentation_url: None,
        is_active: true,
        credential_mode: "admin".to_string(),
        token_endpoint_auth_method: "client_secret_post".to_string(),
        token_request_encoding: None,
        oauth_request_headers: Default::default(),
        supports_oauth_scopes: true,
        extra_auth_params: None,
        device_code_format: "rfc8628".to_string(),
        client_id_param_name: None,
        authorization_nonce_required: false,
        requires_gateway_url: false,
        created_by: "billing-route-test".to_string(),
        revocation_seed_version: 0,
        created_at: now,
        updated_at: now,
    };
    db.collection::<ProviderConfig>(PROVIDER_CONFIGS)
        .insert_one(&provider)
        .await
        .expect("insert route LLM provider");

    let mut catalog = crate::models::downstream_service::test_helpers::dummy_service();
    catalog.id = Uuid::new_v4().to_string();
    catalog.slug = "llm-deepseek".to_string();
    catalog.name = "DeepSeek route boundary".to_string();
    catalog.base_url = base_url.to_string();
    catalog.provider_config_id = Some(provider.id.clone());
    catalog.streaming_supported = true;
    db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .insert_one(&catalog)
        .await
        .expect("insert route LLM catalog service");

    insert_route_service(
        db,
        owner_id,
        "billing-llm-route",
        base_url,
        Some(&catalog.id),
        None,
    )
    .await;
    db.collection::<UserProviderToken>(USER_PROVIDER_TOKENS)
        .insert_one(UserProviderToken {
            secret_context_versions: Default::default(),
            id: Uuid::new_v4().to_string(),
            user_id: owner_id.to_string(),
            provider_config_id: provider.id,
            connection_id: None,
            credential_user_id: None,
            token_type: "api_key".to_string(),
            access_token_encrypted: None,
            refresh_token_encrypted: None,
            token_scopes: None,
            expires_at: None,
            api_key_encrypted: None,
            status: "active".to_string(),
            state_version: 1,
            last_refreshed_at: None,
            last_used_at: None,
            error_message: None,
            label: Some("route boundary".to_string()),
            metadata: None,
            gateway_url: None,
            created_at: now,
            updated_at: now,
        })
        .await
        .expect("insert route LLM readiness token");
    catalog
}

async fn assert_route_settled(db: &mongodb::Database, service_slug: &str, metric: BillingMetric) {
    assert_route_settled_count(db, service_slug, metric, 1).await;
}

/// Provider completion precedes the asynchronous wallet release and journal
/// append. Return only durable charged settlements, with a bounded test wait.
pub(crate) async fn wait_for_charged_usage(
    db: &mongodb::Database,
    filter: bson::Document,
    expected: usize,
) -> Vec<UsageMeterRow> {
    use futures::TryStreamExt;
    let started = Instant::now();
    loop {
        let rows: Vec<UsageMeterRow> = db
            .collection(USAGE_METER)
            .find(filter.clone())
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        let mut settled = rows.len() == expected;
        for row in &rows {
            settled &= row.status == UsageStatus::Finalized
                && row.forwarded
                && row.released
                && row.wallet_id.is_some()
                && row.funding.as_ref().is_some_and(|funding| funding.settled);
            settled &= db
                .collection::<bson::Document>("billing_ledger")
                .find_one(doc! {"reference_id": &row.id, "owner_id": &row.billing_owner_id})
                .await
                .unwrap()
                .is_some();
        }
        if settled {
            return rows;
        }
        assert!(
            started.elapsed() < SETTLEMENT_DEADLINE,
            "expected {expected} charged settlements, got {rows:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

async fn assert_route_settled_count(
    db: &mongodb::Database,
    service_slug: &str,
    metric: BillingMetric,
    expected_count: u64,
) {
    let started = Instant::now();
    let last_count = loop {
        let count = db
            .collection::<UsageMeterRow>(USAGE_METER)
            .count_documents(doc! {
                "service_slug": service_slug,
                "metric": bson::to_bson(&metric).expect("serialize billing metric"),
                "status": "finalized",
                "forwarded": true,
                "released": true,
            })
            .await
            .expect("count settled route usage");
        if count == expected_count {
            return;
        }
        if started.elapsed() >= SETTLEMENT_DEADLINE {
            break count;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    panic!(
        "expected {} finalized {:?} rows for route {}, saw {} after {:.1}s",
        expected_count,
        metric,
        service_slug,
        last_count,
        started.elapsed().as_secs_f64()
    );
}

fn assert_route_inventory_matches_router() {
    let mounted_specs = crate::routes::mounted_billing_route_inventory();
    let mounted: BTreeSet<_> = mounted_specs.iter().copied().collect();
    let classified: BTreeSet<_> = BILLING_ROUTE_INVENTORY.iter().copied().collect();
    assert_eq!(
        mounted, classified,
        "mounted routes and the Metered/Exempt billing inventory must stay identical"
    );
    assert_eq!(mounted.len(), mounted_specs.len());
}

fn assert_http_egress_classification_is_fail_closed() {
    let request_with_policy = |policy| {
        let mut request = Request::new(Body::empty());
        if let Some(policy) = policy {
            request.extensions_mut().insert(policy);
        }
        request
    };

    let classified = request_with_policy(Some(BillingRoutePolicy::Metered(BillingIngress::Proxy)));
    assert!(crate::handlers::proxy::enforce_proxy_billing_classification(&classified).is_ok());
    for policy in [
        None,
        Some(BillingRoutePolicy::Exempt("test exemption")),
        Some(BillingRoutePolicy::Metered(BillingIngress::LlmGateway)),
    ] {
        let request = request_with_policy(policy);
        assert!(
            matches!(
                crate::handlers::proxy::enforce_proxy_billing_classification(&request),
                Err(AppError::Internal(_))
            ),
            "unclassified, exempt, or mismatched routes must fail before proxy egress"
        );
    }

    for ingress in [BillingIngress::LlmGateway, BillingIngress::LlmProvider] {
        let classified = request_with_policy(Some(BillingRoutePolicy::Metered(ingress)));
        assert!(
            crate::handlers::llm_gateway::enforce_llm_billing_classification(&classified, ingress,)
                .is_ok()
        );
        for policy in [
            None,
            Some(BillingRoutePolicy::Exempt("test exemption")),
            Some(BillingRoutePolicy::Metered(BillingIngress::Proxy)),
        ] {
            let request = request_with_policy(policy);
            assert!(
                matches!(
                    crate::handlers::llm_gateway::enforce_llm_billing_classification(
                        &request, ingress,
                    ),
                    Err(AppError::Internal(_))
                ),
                "unclassified, exempt, or mismatched routes must fail before LLM egress"
            );
        }
    }

    let exempt = request_with_policy(Some(BillingRoutePolicy::Exempt("test exemption")));
    assert!(
        crate::services::billing::route_inventory::enforce_billing_exempt_egress_classification(
            exempt.extensions().get::<BillingRoutePolicy>().copied(),
        )
        .is_ok()
    );
}

fn assert_mounted_routes_are_exercised(exercised_routes: &BTreeSet<&str>) {
    let mounted_routes: BTreeSet<&str> = crate::routes::mounted_billing_route_inventory()
        .iter()
        .filter_map(|entry| match entry.policy {
            BillingRoutePolicy::Metered(_) => Some(entry.route),
            BillingRoutePolicy::Exempt(_) => None,
        })
        .collect();
    assert_eq!(
        exercised_routes, &mounted_routes,
        "every mounted metered route must cross its real route boundary in the smoke test"
    );
}

fn assert_coverage_cases_are_exhaustive() {
    let covered: BTreeSet<BillingIngress> =
        COVERAGE_CASES.iter().map(|case| case.ingress).collect();
    let expected: BTreeSet<BillingIngress> = ALL_BILLING_INGRESSES.iter().copied().collect();
    assert_eq!(covered, expected);

    for entry in BILLING_ROUTE_INVENTORY {
        assert!(!entry.route.is_empty());
        if let BillingRoutePolicy::Metered(ingress) = entry.policy {
            assert!(
                covered.contains(&ingress),
                "{} has no durable lifecycle coverage",
                entry.route
            );
        }
    }
}

pub(crate) fn billing_service(
    db: &mongodb::Database,
    lago: Arc<FakeLago>,
    default_overdraft_cap_credits: i64,
) -> BillingService {
    let mut config = test_app_config();
    config.billing_enabled = true;
    config.billing_rate_cache_ttl_secs = 900;
    config.billing_default_overdraft_cap_credits = default_overdraft_cap_credits;
    BillingService::new_with_lago(db.clone(), Arc::new(config), lago)
}

fn route_context(case: &CoverageCase, request_id: &str, owner_id: &str) -> BillingRouteContext {
    // These cases exercise the platform charging gate, which is an admin
    // opt-in per service.
    let billing = crate::models::service_billing::ServiceBilling {
        platform_billable: true,
        platform_charge_nyxid_credentials_only: false,
        ..Default::default()
    };
    BillingRouteContext::new(
        case.ingress,
        request_id.to_string(),
        owner_id.to_string(),
        owner_id.to_string(),
        Some(Uuid::new_v4().to_string()),
        Some(format!("{}-user-service", case.ingress.as_str())),
        Some(format!("{}-catalog", case.ingress.as_str())),
        Some(format!("{}-{}", case.ingress.as_str(), case.scenario)),
        case.node_intent,
        "test".to_string(),
        if matches!(case.node_intent, NodeIntent::Direct) {
            CredentialClass::UserOwned
        } else {
            CredentialClass::NodeManaged
        },
        case.metric,
        Some(&billing),
        false,
    )
}

fn usage_for(case: &CoverageCase) -> (PlatformUsage, i64) {
    match case.metric {
        BillingMetric::Tokens => {
            if case.scenario.contains("usage-omitted") {
                let usage = if case.ingress == BillingIngress::Proxy {
                    crate::services::proxy_http_response::llm_platform_usage(None, 19)
                } else {
                    crate::handlers::llm_gateway::llm_platform_usage(None, 19)
                };
                let expected = usage.tokens;
                (usage, expected)
            } else {
                (PlatformUsage::llm_completion(19, 11), 11)
            }
        }
        BillingMetric::Requests => (PlatformUsage::single_request(9), 1),
        BillingMetric::Bytes => (PlatformUsage::single_request(23), 23),
        _ => panic!("Legacy route matrix uses legacy metrics"),
    }
}

pub(crate) async fn create_usage_index(db: &mongodb::Database) {
    db.collection::<UsageMeterRow>(USAGE_METER)
        .create_index(
            IndexModel::builder()
                .keys(doc! { "transaction_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await
        .expect("create usage transaction index");
}

async fn insert_fresh_rates(db: &mongodb::Database) {
    let now = Utc::now();
    db.collection::<BillingRateCache>(BILLING_RATE_CACHE)
        .insert_many([
            rate("platform_tokens", now),
            rate("platform_requests", now),
            rate("platform_bytes", now),
        ])
        .await
        .expect("insert billing coverage rates");
}

pub(crate) fn rate(metric: &str, synced_at: chrono::DateTime<Utc>) -> BillingRateCache {
    BillingRateCache {
        id: BillingRateCache::cache_id(metric, None),
        lago_metric_code: metric.to_string(),
        model: None,
        credits_per_unit_micros: 1_000_000,
        credits_per_unit_pico: None,
        synced_at,
        retired_at: None,
    }
}

async fn set_billing_fixture_approval_required(
    db: &mongodb::Database,
    owner_id: &str,
    required: bool,
) {
    let channel = crate::services::notification_service::get_or_create_channel(db, owner_id)
        .await
        .expect("create or load billing fixture approval preference");
    let updated = db
        .collection::<NotificationChannel>(NOTIFICATION_CHANNELS)
        .update_one(
            doc! { "_id": &channel.id, "user_id": owner_id },
            doc! { "$set": { "approval_required": required } },
        )
        .await
        .expect("set explicit billing fixture approval preference");
    assert_eq!(updated.matched_count, 1);
    assert_eq!(
        db.collection::<NotificationChannel>(NOTIFICATION_CHANNELS)
            .count_documents(doc! { "user_id": owner_id })
            .await
            .unwrap(),
        1,
        "billing fixture must retain one authoritative preference row"
    );
    assert_eq!(
        crate::services::approval_service::user_requires_approval(
            db,
            owner_id,
            &crate::models::service_approval_config::ApprovalVerb::Write
        )
        .await
        .unwrap(),
        required
    );
}

async fn insert_owner(db: &mongodb::Database) -> String {
    let owner_id = Uuid::new_v4().to_string();
    db.collection::<User>(USERS)
        .insert_one(test_user(&owner_id, UserType::Person))
        .await
        .expect("insert billing owner");
    owner_id
}

async fn usage_row(db: &mongodb::Database, request_id: &str) -> UsageMeterRow {
    db.collection::<UsageMeterRow>(USAGE_METER)
        .find_one(doc! { "billing_request_id": request_id })
        .await
        .expect("query usage row")
        .expect("usage row exists")
}

async fn usage_row_for_service(db: &mongodb::Database, service_slug: &str) -> UsageMeterRow {
    db.collection::<UsageMeterRow>(USAGE_METER)
        .find_one(doc! { "service_slug": service_slug })
        .await
        .expect("query route usage row")
        .expect("route usage row exists")
}

async fn wait_for_route_usage_status(
    db: &mongodb::Database,
    service_slug: &str,
    expected: UsageStatus,
) -> UsageMeterRow {
    let started = Instant::now();
    let last_status = loop {
        let row = usage_row_for_service(db, service_slug).await;
        if row.status == expected {
            return row;
        }
        if started.elapsed() >= SETTLEMENT_DEADLINE {
            break row.status;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    };
    panic!(
        "route {} did not reach {:?}, saw {:?} after {:.1}s",
        service_slug,
        expected,
        last_status,
        started.elapsed().as_secs_f64()
    );
}

async fn assert_no_usage_row(db: &mongodb::Database, request_id: &str) {
    let count = db
        .collection::<UsageMeterRow>(USAGE_METER)
        .count_documents(doc! { "billing_request_id": request_id })
        .await
        .expect("count usage rows");
    assert_eq!(count, 0);
}

async fn wallet(db: &mongodb::Database, owner_id: &str) -> BillingWallet {
    db.collection::<BillingWallet>(BILLING_WALLET)
        .find_one(doc! { "owner_id": owner_id })
        .await
        .expect("query wallet")
        .expect("wallet exists")
}

fn lago_signature(secret: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC secret");
    mac.update(body);
    BASE64_STANDARD.encode(mac.finalize().into_bytes())
}

fn webhook_request(body: &[u8], signature: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/api/v1/webhooks/lago")
        .header("content-type", "application/json")
        .header("x-lago-signature-algorithm", "hmac")
        .header("x-lago-signature", signature)
        .body(Body::from(body.to_vec()))
        .expect("build Lago webhook request")
}

mod neon_profile_checkout_tests;
mod stripe_checkout_profile_tests;

mod country_tax_tests;
