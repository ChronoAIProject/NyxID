//! Profile write-certainty, explicit payer repair and immutable checkout recovery.
use super::*;
use crate::{
    handlers::billing::{self, ProvisionWalletRequest},
    models::{
        billing_profile::{BillingProfile, BillingProfileSyncStatus, COLLECTION_NAME as PROFILES},
        billing_topup_session::{
            BillingTopUpSession, BillingTopUpStatus, COLLECTION_NAME as TOPUPS, StripePurchase,
        },
        billing_wallet::StripeWalletEnrollment,
        credits::Credits,
    },
    services::{
        audit_service::AuditActor,
        billing::{
            lago_client::LagoClient,
            profile::{self, ProfileUpdate},
            stripe::{Stripe, StripeMode, StripeSettings},
        },
    },
};
use axum::extract::State;
use bson::Document;
use std::sync::Mutex;
use tokio::sync::Notify;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

fn company(name: &str) -> ProfileUpdate {
    serde_json::from_value(serde_json::json!({"customer_type":"company","legal_name":name,"registration_number":"202600001A","address":{"country":"SG","line1":"1 Test Street"}})).unwrap()
}
struct Fixture {
    db: mongodb::Database,
    owner: String,
    wallet: BillingWallet,
    actor: AuditActor,
    key: Vec<u8>,
    fake: Arc<FakeLago>,
}
impl Fixture {
    async fn new() -> Self {
        let db = crate::test_utils::connect_transaction_test_database("b2608np").await;
        let owner = insert_owner(&db).await;
        let fake = Arc::new(FakeLago::default());
        let state = billing_route_state(db.clone(), fake.clone(), 0);
        let wallet = state.billing.ensure_wallet(&owner).await.unwrap().wallet;
        let actor = AuditActor::from_auth_user(&crate::test_utils::test_auth_user(&owner));
        let key = state.audit_chain_hmac_key.as_slice().to_vec();
        profile::save(&db, &owner, company("Company v1"), &actor, &key)
            .await
            .unwrap();
        Self {
            db,
            owner,
            wallet,
            actor,
            key,
            fake,
        }
    }
    async fn get(&self) -> BillingProfile {
        profile::get(&self.db, &self.owner).await.unwrap().unwrap()
    }
    async fn sync(&self, lago: &dyn LagoApi, stripe: Option<&Stripe>) -> BillingProfile {
        profile::sync(&self.db, lago, stripe, &self.owner, Some(&self.wallet))
            .await
            .unwrap()
            .unwrap()
    }
    fn state(&self, lago: Arc<dyn LagoApi>) -> crate::AppState {
        let mut state = billing_route_state(self.db.clone(), self.fake.clone(), 0);
        state.billing = Arc::new(BillingService::new_with_lago(
            self.db.clone(),
            Arc::new(state.config.clone()),
            lago,
        ));
        state
    }
}
#[derive(Default)]
struct HttpLago {
    owner: String,
    mode: AtomicUsize,
    gets: AtomicUsize,
    entities: AtomicUsize,
    posts: AtomicUsize,
    bodies: Mutex<Vec<serde_json::Value>>,
    entered: Notify,
    resume: Notify,
}
async fn lago_request(
    State(s): State<Arc<HttpLago>>,
    request: Request<Body>,
) -> axum::response::Response {
    let mode = s.mode.load(Ordering::SeqCst);
    if request.method() == Method::GET && request.uri().path().contains("/billing_entities/") {
        s.entities.fetch_add(1, Ordering::SeqCst);
        if mode == 2 {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        return Json(serde_json::json!({"billing_entity":{"eu_tax_management":false}}))
            .into_response();
    }
    if request.method() == Method::GET {
        s.gets.fetch_add(1, Ordering::SeqCst);
        if mode == 9 {
            s.entered.notify_one();
            s.resume.notified().await;
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        if mode == 1 {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        return Json(serde_json::json!({"customer":{"external_id":s.owner,"billing_entity_code":"sg","taxes":[{"code":"sg_gst_9"}]}})).into_response();
    }
    s.posts.fetch_add(1, Ordering::SeqCst);
    let bytes = to_bytes(request.into_body(), 1_000_000).await.unwrap();
    s.bodies
        .lock()
        .unwrap()
        .push(serde_json::from_slice(&bytes).unwrap());
    if mode == 7 {
        tokio::time::sleep(std::time::Duration::from_secs(9)).await;
    }
    if mode == 3 {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if mode == 4 {
        return (StatusCode::OK, "broken-json").into_response();
    }
    if mode == 10 {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    if mode == 11 {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    }
    let owner = if mode == 5 { "wrong-owner" } else { &s.owner };
    let taxes = if mode == 6 {
        serde_json::Value::Null
    } else {
        serde_json::json!([{"code":"sg_gst_9"}])
    };
    Json(serde_json::json!({"customer":{"external_id":owner,"taxes":taxes}})).into_response()
}
struct HttpFixture {
    state: Arc<HttpLago>,
    lago: Arc<LagoClient>,
    task: tokio::task::JoinHandle<()>,
}
impl HttpFixture {
    async fn new(owner: &str) -> Self {
        let state = Arc::new(HttpLago {
            owner: owner.into(),
            ..Default::default()
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let router = Router::new()
            .fallback(lago_request)
            .with_state(state.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        let lago =
            Arc::new(LagoClient::new(format!("http://{address}"), "synthetic".into()).unwrap());
        Self { state, lago, task }
    }
}
impl Drop for HttpFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct BillingHttpFixture {
    base: String,
    task: tokio::task::JoinHandle<()>,
}
impl BillingHttpFixture {
    async fn new(state: crate::AppState) -> Self {
        let (public, private) = crate::routes::build_router_with_state(state.clone());
        let app = public.merge(private).with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            base: format!("http://{address}"),
            task,
        }
    }
}
impl Drop for BillingHttpFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
#[tokio::test]
async fn neon_profile_real_get_failures_allow_immediate_retry_put_and_checkout() {
    for phase in [1, 2] {
        let f = Fixture::new().await;
        let http = HttpFixture::new(&f.owner).await;
        http.state.mode.store(phase, Ordering::SeqCst);
        let failed = f.sync(http.lago.as_ref(), None).await;
        assert_eq!(
            failed.lago_sync_status,
            BillingProfileSyncStatus::PendingRetry
        );
        assert!(failed.sync_claim_id.is_none());
        assert_eq!(http.state.posts.load(Ordering::SeqCst), 0);
        http.state.mode.store(0, Ordering::SeqCst);
        let state = f.state(http.lago.clone());
        let token = route_access_token(&state, &f.owner);
        let api = BillingHttpFixture::new(state).await;
        let client = reqwest::Client::new();
        let reply = client
            .post(format!("{}/api/v1/billing/profile/sync", api.base))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        let retry: serde_json::Value = reply.json().await.unwrap();
        assert_eq!(retry["lago_synced_version"], 1);
        assert_eq!(http.state.posts.load(Ordering::SeqCst), 1);
        http.state.mode.store(phase, Ordering::SeqCst);
        let reply = client
            .put(format!("{}/api/v1/billing/profile", api.base))
            .bearer_auth(&token)
            .json(&serde_json::json!({"customer_type":"company","legal_name":"Company v2"}))
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        let edit: serde_json::Value = reply.json().await.unwrap();
        assert_eq!(edit["version"], 2);
        assert_eq!(edit["lago_sync_status"], "pending_retry");
        assert!(f.get().await.sync_claim_id.is_none());
        http.state.mode.store(0, Ordering::SeqCst);
        profile::checkout_ready(&f.db, http.lago.as_ref(), None, &f.owner, &f.wallet, true)
            .await
            .unwrap();
        assert_eq!(f.get().await.lago_synced_version, 2);
        assert_eq!(http.state.posts.load(Ordering::SeqCst), 2);
        assert_eq!(
            http.state.bodies.lock().unwrap()[1]["customer"]["name"],
            "Company v2"
        );
        assert_eq!(http.state.gets.load(Ordering::SeqCst), 4);
        let fake_state = billing_route_state(f.db.clone(), f.fake.clone(), 0);
        let fake_token = route_access_token(&fake_state, &f.owner);
        let fake_api = BillingHttpFixture::new(fake_state).await;
        let reply = client
            .post(format!("{}/api/v1/billing/topup", fake_api.base))
            .bearer_auth(&fake_token)
            .json(&serde_json::json!({"amount_credits":20,"idempotency_key":"after-definite"}))
            .send()
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::OK);
        let checkout: serde_json::Value = reply.json().await.unwrap();
        assert!(
            checkout["checkout_url"]
                .as_str()
                .unwrap()
                .starts_with("https://pay.example/")
        );
        assert_eq!(http.state.posts.load(Ordering::SeqCst), 2);
    }
}

#[tokio::test]
async fn neon_profile_stale_definite_failure_releases_exact_claim_and_never_acknowledges_new_edit()
{
    let f = Arc::new(Fixture::new().await);
    let http = HttpFixture::new(&f.owner).await;
    http.state.mode.store(9, Ordering::SeqCst);
    let f2 = f.clone();
    let lago = http.lago.clone();
    let task = tokio::spawn(async move { f2.sync(lago.as_ref(), None).await });
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        http.state.entered.notified(),
    )
    .await
    .unwrap();
    let claimed = f.get().await;
    assert!(claimed.sync_claim_id.is_some());
    let edited = profile::save(&f.db, &f.owner, company("Company v2"), &f.actor, &f.key)
        .await
        .unwrap();
    assert_eq!(edited.sync_claim_id, claimed.sync_claim_id);
    http.state.resume.notify_one();
    let released = task.await.unwrap();
    assert_eq!(released.version, 2);
    assert_eq!(released.lago_synced_version, 0);
    assert!(released.sync_claim_id.is_none());
    http.state.mode.store(0, Ordering::SeqCst);
    let retry = f.sync(http.lago.as_ref(), None).await;
    assert_eq!(retry.lago_synced_version, 2);
    assert_eq!(http.state.posts.load(Ordering::SeqCst), 1);
    assert_eq!(
        http.state.bodies.lock().unwrap()[0]["customer"]["name"],
        "Company v2"
    );
}

#[tokio::test]
async fn neon_profile_mutating_5xx_decode_identity_and_tax_uncertainty_retain_quiet_claim() {
    for phase in [3, 4, 5, 6] {
        let f = Fixture::new().await;
        let http = HttpFixture::new(&f.owner).await;
        http.state.mode.store(phase, Ordering::SeqCst);
        let failed = f.sync(http.lago.as_ref(), None).await;
        assert_eq!(
            failed.lago_sync_status,
            BillingProfileSyncStatus::PendingRetry
        );
        assert_eq!(failed.lago_synced_version, 0);
        assert!(failed.sync_claim_id.is_some());
        assert!(failed.sync_claim_until.unwrap() > Utc::now());
        let edited = profile::save(&f.db, &f.owner, company("Company v2"), &f.actor, &f.key)
            .await
            .unwrap();
        assert_eq!(edited.sync_claim_id, failed.sync_claim_id);
        http.state.mode.store(0, Ordering::SeqCst);
        let retry = f.sync(http.lago.as_ref(), None).await;
        assert_eq!(retry.sync_claim_id, failed.sync_claim_id);
        assert_eq!(http.state.posts.load(Ordering::SeqCst), 1);
        assert_eq!(http.state.gets.load(Ordering::SeqCst), 1);
        assert!(matches!(
            profile::checkout_ready(&f.db, http.lago.as_ref(), None, &f.owner, &f.wallet, true)
                .await,
            Err(AppError::BillingProfileSyncPending)
        ));
        assert_eq!(http.state.posts.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn neon_profile_real_outer_eight_second_deadline_retains_claim() {
    let f = Fixture::new().await;
    let http = HttpFixture::new(&f.owner).await;
    http.state.mode.store(7, Ordering::SeqCst);
    let start = Instant::now();
    let failed = f.sync(http.lago.as_ref(), None).await;
    assert!(start.elapsed() >= std::time::Duration::from_secs(8));
    assert!(start.elapsed() < std::time::Duration::from_secs(12));
    assert_eq!(failed.lago_sync_error.as_deref(), Some("provider_timeout"));
    assert!(failed.sync_claim_id.is_some());
    f.sync(http.lago.as_ref(), None).await;
    assert_eq!(http.state.posts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn neon_profile_deterministic_post_refusals_release_claim() {
    for phase in [10, 11] {
        let f = Fixture::new().await;
        let http = HttpFixture::new(&f.owner).await;
        http.state.mode.store(phase, Ordering::SeqCst);
        assert!(
            f.sync(http.lago.as_ref(), None)
                .await
                .sync_claim_id
                .is_none()
        );
        http.state.mode.store(0, Ordering::SeqCst);
        assert_eq!(
            f.sync(http.lago.as_ref(), None).await.lago_synced_version,
            1
        );
        assert_eq!(http.state.posts.load(Ordering::SeqCst), 2);
    }
}

// Read-only preflight replies use separate closed connections, then either close
// the listener BEFORE POST connects or read the full POST and drop its response.
async fn transport_lago(
    owner: &str,
    after_dispatch: bool,
) -> (LagoClient, tokio::task::JoinHandle<usize>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let owner = owner.to_owned();
    let task = tokio::spawn(async move {
        let mut listener = Some(listener);
        for entity in [false, true] {
            let (mut stream, _) = listener.as_ref().unwrap().accept().await.unwrap();
            let mut buf = Vec::new();
            loop {
                let mut byte = [0; 1];
                stream.read_exact(&mut byte).await.unwrap();
                buf.push(byte[0]);
                if buf.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            let body=if entity {serde_json::json!({"billing_entity":{"eu_tax_management":false}})}else{serde_json::json!({"customer":{"external_id":owner,"billing_entity_code":"sg","taxes":[]}})}.to_string();
            if entity && !after_dispatch {
                drop(listener.take());
            }
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            stream.shutdown().await.unwrap();
        }
        if after_dispatch {
            let (mut stream, _) = listener.as_ref().unwrap().accept().await.unwrap();
            let mut head = Vec::new();
            loop {
                let mut byte = [0; 1];
                stream.read_exact(&mut byte).await.unwrap();
                head.push(byte[0]);
                if head.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            let headers = String::from_utf8(head).unwrap();
            assert!(headers.starts_with("POST "));
            let size: usize = headers
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().parse().unwrap())
                })
                .unwrap();
            let mut body = vec![0; size];
            stream.read_exact(&mut body).await.unwrap();
            assert!(serde_json::from_slice::<serde_json::Value>(&body).is_ok());
            drop(stream);
            1
        } else {
            0
        }
    });
    (
        LagoClient::new(format!("http://{addr}"), "synthetic".into()).unwrap(),
        task,
    )
}
#[tokio::test]
async fn neon_profile_connect_refusal_releases_but_post_send_disconnect_keeps_claim() {
    for after_dispatch in [false, true] {
        let f = Fixture::new().await;
        let (lago, task) = transport_lago(&f.owner, after_dispatch).await;
        let failed = f.sync(&lago, None).await;
        assert_eq!(task.await.unwrap(), usize::from(after_dispatch));
        assert_eq!(failed.sync_claim_id.is_some(), after_dispatch);
        let healthy = HttpFixture::new(&f.owner).await;
        let retried = f.sync(healthy.lago.as_ref(), None).await;
        assert_eq!(
            healthy.state.posts.load(Ordering::SeqCst),
            usize::from(!after_dispatch)
        );
        assert_eq!(
            retried.lago_synced_version,
            if after_dispatch { 0 } else { 1 }
        );
    }
}
fn stripe(endpoint: &str, maximum: i64) -> Stripe {
    Stripe::with_endpoint(
        StripeSettings {
            mode: StripeMode::Test,
            account_id: "acct_fixture".into(),
            portal_configuration_id: "bpc_fixture".into(),
            offer_version: "fixture-v1".into(),
            unit_amount_minor: 100,
            maximum_subtotal_minor: maximum,
        },
        "http://localhost:3000",
        "sk_test_fixture".into(),
        "whsec_fixture-long-enough-secret".into(),
        "fixture-lago-secret".into(),
        &format!("{endpoint}/"),
    )
    .unwrap()
}
fn enrollment(w: &BillingWallet) -> StripeWalletEnrollment {
    StripeWalletEnrollment {
        stripe_account_id: "acct_fixture".into(),
        livemode: false,
        stripe_customer_id: "cus_fixture".into(),
        lago_wallet_id: w.lago_wallet_id.clone().unwrap(),
        lago_subscription_id: w.lago_subscription_id.clone().unwrap(),
        plan_code: String::new(),
        usage_verified_until: Some(Utc::now() + Duration::minutes(10)),
        activated_at: Some(Utc::now()),
        reversal_holds: vec![],
    }
}
async fn stripe_reads(server: &MockServer, owner: &str, customer_status: u16) {
    Mock::given(method("GET"))
        .and(path("/account"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!({"id":"acct_fixture"})),
        )
        .mount(server)
        .await;
    Mock::given(method("GET")).and(path("/customers/cus_fixture")).respond_with(ResponseTemplate::new(customer_status).set_body_json(serde_json::json!({"id":"cus_fixture","livemode":false,"metadata":{"nyxid_owner_id":owner}}))).mount(server).await;
}
#[tokio::test]
async fn neon_profile_lago_success_stripe_get_failure_releases_and_reposts_lago_on_retry() {
    let mut f = Fixture::new().await;
    f.wallet.stripe_enrollment = Some(enrollment(&f.wallet));
    let http = HttpFixture::new(&f.owner).await;
    let provider = MockServer::start().await;
    stripe_reads(&provider, &f.owner, 503).await;
    let stripe = stripe(&provider.uri(), 1_000_000);
    let failed = f.sync(http.lago.as_ref(), Some(&stripe)).await;
    assert!(failed.sync_claim_id.is_none());
    assert_eq!(failed.stripe_synced_version, 0);
    assert_eq!(failed.lago_synced_version, 0);
    assert_eq!(http.state.posts.load(Ordering::SeqCst), 1);
    provider.reset().await;
    stripe_reads(&provider, &f.owner, 200).await;
    Mock::given(method("POST")).and(path("/customers/cus_fixture")).respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id":"cus_fixture","livemode":false,"metadata":{"nyxid_owner_id":f.owner}}))).expect(1).mount(&provider).await;
    let success = f.sync(http.lago.as_ref(), Some(&stripe)).await;
    assert_eq!(success.stripe_synced_version, 1);
    assert_eq!(success.lago_synced_version, 1);
    assert_eq!(http.state.posts.load(Ordering::SeqCst), 2);
}
#[tokio::test]
async fn neon_profile_local_owner_or_stripe_preflight_never_mutates_lago() {
    let mut f = Fixture::new().await;
    let http = HttpFixture::new(&f.owner).await;
    f.wallet.stripe_enrollment = Some(enrollment(&f.wallet));
    assert!(
        f.sync(http.lago.as_ref(), None)
            .await
            .sync_claim_id
            .is_none()
    );
    assert_eq!(http.state.gets.load(Ordering::SeqCst), 0);
    f.wallet.stripe_enrollment = None;
    let before_removal = f.get().await;
    let removed =
        f.db.collection::<Document>(USERS)
            .delete_one(doc! {"_id":&f.owner})
            .await
            .unwrap();
    assert_eq!(removed.deleted_count, 1);
    // The shared owner fence refuses a removed owner before provider work.
    // Keep Fixture::sync strict for every case expecting a returned profile.
    assert!(matches!(
        profile::sync(&f.db, http.lago.as_ref(), None, &f.owner, Some(&f.wallet)).await,
        Err(AppError::NotFound(ref reason)) if reason == "Billing owner unavailable"
    ));
    assert_eq!(http.state.gets.load(Ordering::SeqCst), 0);
    assert_eq!(http.state.entities.load(Ordering::SeqCst), 0);
    assert_eq!(http.state.posts.load(Ordering::SeqCst), 0);
    assert!(http.state.bodies.lock().unwrap().is_empty());
    let after_removal = f.get().await;
    assert_eq!(after_removal.version, before_removal.version);
    assert_eq!(after_removal.sync_claim_id, before_removal.sync_claim_id);
    assert!(after_removal.sync_claim_id.is_none());
    assert_eq!(after_removal.lago_synced_version, 0);
    let other = insert_owner(&f.db).await;
    let state = billing_route_state(f.db.clone(), f.fake.clone(), 0);
    let w = state.billing.ensure_wallet(&other).await.unwrap().wallet;
    let actor = AuditActor::from_auth_user(&crate::test_utils::test_auth_user(&other));
    profile::save(&f.db, &other, company("Other"), &actor, &f.key)
        .await
        .unwrap();
    let safe = FakeLago {
        profile_safe: Some(true),
        ..Default::default()
    };
    let synced = profile::sync(&f.db, &safe, None, &other, Some(&w))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(synced.lago_synced_version, 1);
    {
        let names = safe.profile_names.lock().unwrap();
        assert_eq!(names.len(), 1);
        assert_eq!(names[0], "Other");
    }
    assert_eq!(f.get().await.lago_synced_version, 0);
    assert_eq!(http.state.gets.load(Ordering::SeqCst), 0);
    assert_eq!(http.state.entities.load(Ordering::SeqCst), 0);
    assert_eq!(http.state.posts.load(Ordering::SeqCst), 0);
}
#[tokio::test]
async fn neon_profile_warm_wallet_repairs_save_between_cold_sync_and_wallet_insert_once() {
    let db = crate::test_utils::connect_transaction_test_database("b2608warmrace").await;
    let owner = insert_owner(&db).await;
    let entered = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let fake = Arc::new(FakeLago {
        profile_safe: Some(true),
        wallet_gate: Some((entered.clone(), resume.clone())),
        ..Default::default()
    });
    let state = billing_route_state(db.clone(), fake.clone(), 0);
    let actor = AuditActor::from_auth_user(&crate::test_utils::test_auth_user(&owner));
    profile::save(
        &db,
        &owner,
        company("Company v1"),
        &actor,
        state.audit_chain_hmac_key.as_slice(),
    )
    .await
    .unwrap();
    let s = state.clone();
    let o = owner.clone();
    let task = tokio::spawn(async move { s.billing.ensure_wallet(&o).await.unwrap() });
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    assert_eq!(fake.profile_names.lock().unwrap().len(), 1);
    let edit = profile::save(
        &db,
        &owner,
        company("Company v2"),
        &actor,
        state.audit_chain_hmac_key.as_slice(),
    )
    .await
    .unwrap();
    assert_eq!(edit.version, 2);
    resume.notify_one();
    assert!(task.await.unwrap().created);
    assert_eq!(
        profile::get(&db, &owner)
            .await
            .unwrap()
            .unwrap()
            .lago_synced_version,
        1
    );
    for _ in 0..2 {
        let response = billing::provision_wallet(
            State(state.clone()),
            crate::test_utils::test_auth_user(&owner),
            Json(ProvisionWalletRequest { owner_id: None }),
        )
        .await
        .unwrap();
        assert!(!response.0.created);
    }
    assert_eq!(
        *fake.profile_names.lock().unwrap(),
        vec!["Company v1", "Company v2"]
    );
    assert_eq!(
        profile::get(&db, &owner)
            .await
            .unwrap()
            .unwrap()
            .lago_synced_version,
        2
    );
}

fn stub(f: &Fixture, key: &str, amount: i64) -> BillingTopUpSession {
    let now = bson::DateTime::now().to_chrono();
    BillingTopUpSession {
        id: crate::services::billing::provisioning::deterministic_topup_session_id(&f.owner, key),
        owner_id: f.owner.clone(),
        idempotency_key: key.into(),
        amount_credits: amount,
        lago_wallet_id: f.wallet.lago_wallet_id.clone().unwrap(),
        stripe_purchase: None,
        lago_wallet_transaction_id: None,
        lago_invoice_id: None,
        payment_url: None,
        payment_provider: None,
        status: BillingTopUpStatus::Failed,
        paid_at: None,
        credits_expire_at: None,
        expired_credits: Credits::ZERO,
        transferred_out_credits: Credits::ZERO,
        credits_expired_at: None,
        expiry_void_transaction_id: None,
        created_at: now,
        updated_at: now,
    }
}
fn purchase() -> StripePurchase {
    StripePurchase {
        checkout_params_version: Default::default(),
        profile_version_at_checkout: None,
        initiated_by_user_id: None,
        profile_capture: None,
        customer_resync: None,
        account_id: "acct_fixture".into(),
        livemode: false,
        customer_id: "cus_fixture".into(),
        currency: "usd".into(),
        subtotal_minor: 2000,
        unit_amount_minor: 100,
        offer_version: "fixture-v1".into(),
        return_url: "http://localhost:3000/billing".into(),
        checkout_expires_at: bson::DateTime::now().to_chrono() + Duration::hours(2),
        checkout_session_id: None,
        payment_intent_id: None,
        stripe_invoice_id: None,
        total_minor: None,
        expired: false,
        async_failed: false,
        reversal_review_required: false,
        reversal_totals_agree: false,
        stripe_charge_id: None,
        refunded_minor: 0,
        reversals: vec![],
        used_reversal_decision_ids: vec![],
        payment_observed_at: None,
        credits_available_at: None,
    }
}
#[tokio::test]
async fn neon_checkout_invalid_new_amounts_precede_all_provider_work_and_key_reservation() {
    let db = crate::test_utils::connect_transaction_test_database("b2608invalid").await;
    let owner = insert_owner(&db).await;
    let fake = Arc::new(FakeLago {
        profile_safe: Some(true),
        ..Default::default()
    });
    let state = billing_route_state(db.clone(), fake.clone(), 0);
    let actor = AuditActor::from_auth_user(&crate::test_utils::test_auth_user(&owner));
    profile::save(
        &db,
        &owner,
        company("Company"),
        &actor,
        state.audit_chain_hmac_key.as_slice(),
    )
    .await
    .unwrap();
    for amount in [9, 10_000_001] {
        let e = state
            .billing
            .create_topup_checkout(&owner, amount, &format!("invalid-{amount}"))
            .await
            .unwrap_err();
        assert_eq!(e.status_code(), StatusCode::BAD_REQUEST);
    }
    assert_eq!(fake.wallet_creates.load(Ordering::SeqCst), 0);
    assert!(fake.profile_names.lock().unwrap().is_empty());
    assert!(fake.topup_wallets.lock().unwrap().is_empty());
    assert_eq!(
        db.collection::<Document>(TOPUPS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    let f = Fixture::new().await;
    let provider = MockServer::start().await;
    let enrolled = enrollment(&f.wallet);
    f.db.collection::<Document>(BILLING_WALLET)
        .update_one(
            doc! {"_id":&f.wallet.id},
            doc! {"$set":{"stripe_enrollment":bson::to_document(&enrolled).unwrap()}},
        )
        .await
        .unwrap();
    let service =
        billing_service(&f.db, f.fake.clone(), 0).with_stripe(stripe(&provider.uri(), 1000));
    let e = service
        .create_topup_checkout(&f.owner, 20, "offer-ceiling")
        .await
        .unwrap_err();
    assert_eq!(e.status_code(), StatusCode::BAD_REQUEST);
    assert!(provider.received_requests().await.unwrap().is_empty());
    assert!(f.fake.profile_names.lock().unwrap().is_empty());
    assert!(f.fake.topup_wallets.lock().unwrap().is_empty());
    assert_eq!(
        f.db.collection::<Document>(TOPUPS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
}
#[tokio::test]
async fn neon_checkout_failed_unbound_gates_mismatch_first_and_bound_historical_replay_survives() {
    let f = Fixture::new().await;
    let service = billing_service(&f.db, f.fake.clone(), 0);
    let order = stub(&f, "failed", 20);
    f.db.collection::<BillingTopUpSession>(TOPUPS)
        .insert_one(&order)
        .await
        .unwrap();
    assert!(matches!(
        service.create_topup_checkout(&f.owner, 21, "failed").await,
        Err(AppError::Conflict(_))
    ));
    assert!(matches!(
        service.create_topup_checkout(&f.owner, 20, "failed").await,
        Err(AppError::BillingProfileSyncPending)
    ));
    assert!(f.fake.topup_wallets.lock().unwrap().is_empty());
    let safe = FakeLago {
        profile_safe: Some(true),
        ..Default::default()
    };
    f.sync(&safe, None).await;
    let result = service
        .create_topup_checkout(&f.owner, 20, "failed")
        .await
        .unwrap();
    assert!(result.session.payment_url.is_some());
    assert_eq!(result.session.id, order.id);
    profile::save(
        &f.db,
        &f.owner,
        company("New unsynced details"),
        &f.actor,
        &f.key,
    )
    .await
    .unwrap();
    let mut historic = stub(&f, "old-small", 1);
    historic.status = BillingTopUpStatus::CheckoutCreated;
    historic.payment_url = Some("https://pay.example/historical".into());
    historic.paid_at = Some(historic.created_at);
    f.db.collection::<BillingTopUpSession>(TOPUPS)
        .insert_one(&historic)
        .await
        .unwrap();
    let before = f.fake.profile_names.lock().unwrap().len();
    let replay = service
        .create_topup_checkout(&f.owner, 1, "old-small")
        .await
        .unwrap();
    assert!(replay.reused);
    assert_eq!(replay.session, historic);
    assert_eq!(f.fake.profile_names.lock().unwrap().len(), before);
}
#[tokio::test]
async fn neon_profile_stripe_mutating_failures_retain_claim_after_lago_success() {
    for phase in [0, 1, 2] {
        let mut f = Fixture::new().await;
        f.wallet.stripe_enrollment = Some(enrollment(&f.wallet));
        let http = HttpFixture::new(&f.owner).await;
        let server = MockServer::start().await;
        stripe_reads(&server, &f.owner, 200).await;
        let reply=match phase {
            0=>ResponseTemplate::new(503),
            1=>ResponseTemplate::new(200).set_body_string("not-json"),
            _=>ResponseTemplate::new(200).set_body_json(serde_json::json!({"id":"wrong-customer","livemode":false,"metadata":{"nyxid_owner_id":f.owner}})),
        };
        Mock::given(method("POST"))
            .and(path("/customers/cus_fixture"))
            .respond_with(reply)
            .expect(1)
            .mount(&server)
            .await;
        let stripe = stripe(&server.uri(), 1_000_000);
        let first = f.sync(http.lago.as_ref(), Some(&stripe)).await;
        assert!(first.sync_claim_id.is_some());
        assert_eq!(first.stripe_synced_version, 0);
        let retry = f.sync(http.lago.as_ref(), Some(&stripe)).await;
        assert_eq!(retry.sync_claim_id, first.sync_claim_id);
        assert_eq!(http.state.posts.load(Ordering::SeqCst), 1);
    }
}
async fn stripe_fixture() -> (Fixture, MockServer, Stripe) {
    let mut f = Fixture::new().await;
    f.fake = Arc::new(FakeLago {
        profile_safe: Some(true),
        external_purchases: Some(stripe_purchases::LagoPurchaseFixture::default()),
        ..Default::default()
    });
    f.wallet.stripe_enrollment = Some(enrollment(&f.wallet));
    f.db.collection::<Document>(BILLING_WALLET).update_one(doc!{"_id":&f.wallet.id},doc!{"$set":{"stripe_enrollment":bson::to_document(f.wallet.stripe_enrollment.as_ref().unwrap()).unwrap()}}).await.unwrap();
    let server = MockServer::start().await;
    stripe_reads(&server, &f.owner, 200).await;
    Mock::given(method("POST")).and(path("/customers/cus_fixture")).respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"id":"cus_fixture","livemode":false,"metadata":{"nyxid_owner_id":f.owner}}))).mount(&server).await;
    let stripe = stripe(&server.uri(), 1_000_000);
    (f, server, stripe)
}
#[tokio::test]
async fn neon_checkout_unbound_stripe_gates_pending_held_and_preserves_terminal_conflicts() {
    let (f, provider, stripe) = stripe_fixture().await;
    let service = billing_service(&f.db, f.fake.clone(), 0).with_stripe(stripe);
    let rows = f.db.collection::<BillingTopUpSession>(TOPUPS);
    let mut row = stub(&f, "unbound", 20);
    row.stripe_purchase = Some(purchase());
    row.status = BillingTopUpStatus::Pending;
    rows.insert_one(&row).await.unwrap();
    for held in [false, true] {
        // Held or active uncertain claims cannot authorize a new Checkout object.
        f.db.collection::<Document>(PROFILES).update_one(doc!{"owner_id":&f.owner},doc!{"$set":{"lago_sync_status":if held {"held_tax_guard"}else{"pending_retry"},"sync_claim_id":"quiet","sync_claim_until":bson::DateTime::from_chrono(Utc::now()+Duration::seconds(120))}}).await.unwrap();
        assert!(matches!(
            service.create_topup_checkout(&f.owner, 20, "unbound").await,
            Err(AppError::BillingProfileSyncPending)
        ));
        assert!(matches!(
            service.create_topup_checkout(&f.owner, 21, "unbound").await,
            Err(AppError::Conflict(_))
        ));
        assert_eq!(
            rows.find_one(doc! {"_id":&row.id}).await.unwrap().unwrap(),
            row
        );
    }
    for terminal in ["expired", "async_failed", "past_expiry", "paid_at"] {
        let mut terminal_row = stub(&f, terminal, 20);
        let mut p = purchase();
        match terminal {
            "expired" => p.expired = true,
            "async_failed" => p.async_failed = true,
            "past_expiry" => p.checkout_expires_at = Utc::now() - Duration::seconds(1),
            _ => terminal_row.paid_at = Some(Utc::now()),
        }
        terminal_row.stripe_purchase = Some(p);
        rows.insert_one(&terminal_row).await.unwrap();
        let error = service
            .create_topup_checkout(&f.owner, 20, terminal)
            .await
            .unwrap_err();
        assert!(
            matches!(error,AppError::Conflict(ref s) if s.contains("no longer open")),
            "{error:?}"
        );
    }
    assert!(
        provider.received_requests().await.unwrap().is_empty(),
        "all terminal outcomes precede Stripe writes"
    );
    assert!(f.fake.profile_names.lock().unwrap().is_empty());
}
#[tokio::test]
async fn neon_checkout_lost_response_recovers_identical_stripe_body_and_key_after_profile_edit() {
    let (f, provider, stripe) = stripe_fixture().await;
    let requests = Arc::new(Mutex::new(Vec::<(String, Vec<u8>)>::new()));
    let remote = Arc::new(Mutex::new(
        std::collections::HashMap::<String, Vec<u8>>::new(),
    ));
    let seen = requests.clone();
    let objects = remote.clone();
    Mock::given(method("POST")).and(path("/checkout/sessions")).respond_with(move |request:&wiremock::Request| {
        let key=request.headers.get("Idempotency-Key").unwrap().to_str().unwrap().to_string();
        let mut calls=seen.lock().unwrap();let mut objects=objects.lock().unwrap();
        if let Some(previous)=objects.get(&key) {assert_eq!(previous,&request.body,"stored Stripe session inputs never drift with profile changes");}else{objects.insert(key.clone(),request.body.clone());}
        calls.push((key.clone(),request.body.clone()));
        if calls.len()==1 {return ResponseTemplate::new(503);}
        ResponseTemplate::new(200).set_body_json(serde_json::json!({"id":format!("cs_test_{key}"),"url":"https://checkout.stripe.com/c/pay/fixture","livemode":false,"customer":"cus_fixture","client_reference_id":key,"mode":"payment","status":"open","payment_status":"unpaid","currency":"usd","amount_subtotal":2000,"amount_total":2000,"automatic_tax":{"enabled":false},"total_details":{"amount_tax":0,"amount_discount":0,"amount_shipping":0},"payment_intent":null,"invoice":null}))
    }).expect(2).mount(&provider).await;
    f.sync(f.fake.as_ref(), Some(&stripe)).await;
    let service = billing_service(&f.db, f.fake.clone(), 0).with_stripe(stripe.clone());
    assert!(matches!(
        service
            .create_topup_checkout(&f.owner, 20, "lost-response")
            .await,
        Err(AppError::BillingProviderUnavailable(_))
    ));
    let first =
        f.db.collection::<BillingTopUpSession>(TOPUPS)
            .find_one(doc! {"owner_id":&f.owner})
            .await
            .unwrap()
            .unwrap();
    assert!(
        first
            .stripe_purchase
            .as_ref()
            .unwrap()
            .checkout_session_id
            .is_none()
    );
    profile::save(
        &f.db,
        &f.owner,
        company("Completely different buyer name"),
        &f.actor,
        &f.key,
    )
    .await
    .unwrap();
    let recovered = service
        .create_topup_checkout(&f.owner, 20, "lost-response")
        .await
        .unwrap();
    assert!(recovered.reused);
    assert!(recovered.session.payment_url.is_some());
    assert_eq!(recovered.session.id, first.id);
    {
        let calls = requests.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], calls[1]);
    }
    assert_eq!(remote.lock().unwrap().len(), 1);
    assert_eq!(
        f.db.collection::<Document>(TOPUPS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        1
    );
    assert_eq!(f.get().await.stripe_synced_version, 2);
}
