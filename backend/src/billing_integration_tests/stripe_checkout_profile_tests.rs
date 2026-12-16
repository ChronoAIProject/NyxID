//! Default-off buyer collection, transactional capture and one-shot drift repair.
use super::*;
use crate::{
    models::{
        billing_profile::{
            BillingAddress, BillingCustomerType, BillingProfile, BillingProfileSyncStatus,
            COLLECTION_NAME as PROFILES,
        },
        billing_topup_session::{
            BillingTopUpSession, BillingTopUpStatus, COLLECTION_NAME as ORDERS,
            StripeCheckoutParamsVersion as Version, StripeCustomerResyncStatus as Resync,
            StripeProfileCaptureReason as Reason, StripeProfileCaptureState as CaptureState,
            StripePurchase,
        },
        billing_wallet::StripeWalletEnrollment,
        credits::Credits,
    },
    services::{
        audit_service::AuditActor,
        billing::{
            checkout_profile,
            profile::{self, ProfileUpdate},
            stripe::{Stripe, StripeMode, StripeSettings},
        },
    },
};
use bson::Document;
use serde_json::{Value, json};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

fn input(name: Option<&str>, tax: Option<&str>) -> ProfileUpdate {
    ProfileUpdate {
        customer_type: if name.is_some() {
            BillingCustomerType::Company
        } else {
            BillingCustomerType::Individual
        },
        legal_name: name.map(str::to_owned),
        registration_number: None,
        tax_id: tax.map(str::to_owned),
        address: None,
    }
}
fn fields(company: &str, uen: &str) -> Value {
    json!([{"key":"companyname","type":"text","text":{"value":company}},{"key":"companyuen","type":"text","text":{"value":uen}}])
}
fn tax(value: &str) -> Value {
    json!({"tax_ids":[{"type":"sg_gst","value":value}]})
}
fn purchase(version: Version) -> StripePurchase {
    StripePurchase {
        checkout_params_version: version,
        profile_version_at_checkout: Some(0),
        initiated_by_user_id: None,
        profile_capture: None,
        customer_resync: Some(Resync::Pending),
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
        total_minor: Some(2000),
        expired: false,
        async_failed: false,
        reversal_review_required: false,
        reversal_totals_agree: true,
        stripe_charge_id: None,
        refunded_minor: 0,
        reversals: vec![],
        used_reversal_decision_ids: vec![],
        payment_observed_at: Some(bson::DateTime::now().to_chrono()),
        credits_available_at: Some(bson::DateTime::now().to_chrono()),
    }
}
struct Fixture {
    db: mongodb::Database,
    owner: String,
    wallet: BillingWallet,
    actor: AuditActor,
    key: Vec<u8>,
    fake: Arc<FakeLago>,
    stripe: Stripe,
    provider: MockServer,
}
impl Fixture {
    async fn new() -> Self {
        Self::with_lago(Arc::new(FakeLago {
            profile_safe: Some(true),
            external_purchases: Some(stripe_purchases::LagoPurchaseFixture::default()),
            ..Default::default()
        }))
        .await
    }
    async fn with_lago(fake: Arc<FakeLago>) -> Self {
        let db = crate::test_utils::connect_transaction_test_database("b3205p4").await;
        db.collection::<Document>(PROFILES)
            .create_index(
                IndexModel::builder()
                    .keys(doc! {"owner_id":1})
                    .options(IndexOptions::builder().unique(true).build())
                    .build(),
            )
            .await
            .unwrap();
        let owner = insert_owner(&db).await;
        let state = billing_route_state(db.clone(), fake.clone(), 0);
        let key = state.audit_chain_hmac_key.as_slice().to_vec();
        let actor = AuditActor::from_auth_user(&crate::test_utils::test_auth_user(&owner));
        let mut wallet = state.billing.ensure_wallet(&owner).await.unwrap().wallet;
        wallet.stripe_enrollment = Some(StripeWalletEnrollment {
            stripe_account_id: "acct_fixture".into(),
            livemode: false,
            stripe_customer_id: "cus_fixture".into(),
            lago_wallet_id: wallet.lago_wallet_id.clone().unwrap(),
            lago_subscription_id: wallet.lago_subscription_id.clone().unwrap(),
            plan_code: String::new(),
            usage_verified_until: Some(Utc::now() + Duration::minutes(10)),
            activated_at: Some(Utc::now()),
            reversal_holds: vec![],
        });
        db.collection::<BillingWallet>(BILLING_WALLET)
            .replace_one(doc! {"_id":&wallet.id}, &wallet)
            .await
            .unwrap();
        let provider = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/account"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":"acct_fixture"})))
            .mount(&provider)
            .await;
        let customer =
            json!({"id":"cus_fixture","livemode":false,"metadata":{"nyxid_owner_id":owner}});
        for verb in ["GET", "POST"] {
            Mock::given(method(verb))
                .and(path("/customers/cus_fixture"))
                .respond_with(ResponseTemplate::new(200).set_body_json(customer.clone()))
                .mount(&provider)
                .await;
        }
        let stripe = Stripe::with_endpoint(
            StripeSettings {
                mode: StripeMode::Test,
                account_id: "acct_fixture".into(),
                portal_configuration_id: "bpc_fixture".into(),
                offer_version: "fixture-v1".into(),
                unit_amount_minor: 100,
                maximum_subtotal_minor: 1_000_000,
            },
            "http://localhost:3000",
            "sk_test_fixture".into(),
            "fixture-webhook-secret".into(),
            "fixture-lago-secret".into(),
            &format!("{}/", provider.uri()),
        )
        .unwrap();
        Self {
            db,
            owner,
            wallet,
            actor,
            key,
            fake,
            stripe,
            provider,
        }
    }
    async fn save(&self, value: ProfileUpdate) -> BillingProfile {
        profile::save(&self.db, &self.owner, value, &self.actor, &self.key)
            .await
            .unwrap()
    }
    async fn profile(&self) -> Option<BillingProfile> {
        profile::get(&self.db, &self.owner).await.unwrap()
    }
    async fn sync(&self) -> BillingProfile {
        profile::sync(
            &self.db,
            self.fake.as_ref(),
            Some(&self.stripe),
            &self.owner,
            Some(&self.wallet),
        )
        .await
        .unwrap()
        .unwrap()
    }
    async fn order(
        &self,
        version: Version,
        expected: Option<i64>,
        details: Value,
        custom: Value,
    ) -> BillingTopUpSession {
        let id = Uuid::new_v4().to_string();
        let now = bson::DateTime::now().to_chrono();
        let checkout_id = format!("cs_test_{id}");
        let mut p = purchase(version);
        p.profile_version_at_checkout = expected;
        p.initiated_by_user_id = Some(self.owner.clone());
        p.checkout_session_id = Some(checkout_id.clone());
        p.payment_intent_id = Some(format!("pi_{id}"));
        let order = BillingTopUpSession {
            id: id.clone(),
            owner_id: self.owner.clone(),
            idempotency_key: id.clone(),
            amount_credits: 20,
            lago_wallet_id: self.wallet.lago_wallet_id.clone().unwrap(),
            stripe_purchase: Some(p),
            lago_wallet_transaction_id: Some(format!("wt_{id}")),
            lago_invoice_id: None,
            payment_url: None,
            payment_provider: Some("stripe".into()),
            status: BillingTopUpStatus::CheckoutCreated,
            paid_at: Some(now),
            credits_expire_at: Some(now + Duration::days(365)),
            expired_credits: Credits::ZERO,
            transferred_out_credits: Credits::ZERO,
            credits_expired_at: None,
            expiry_void_transaction_id: None,
            created_at: now,
            updated_at: now,
        };
        self.db
            .collection::<BillingTopUpSession>(ORDERS)
            .insert_one(&order)
            .await
            .unwrap();
        Mock::given(method("GET")).and(path(format!("/checkout/sessions/{checkout_id}"))).respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":checkout_id,"livemode":false,"customer":"cus_fixture","client_reference_id":id,"mode":"payment","status":"complete","payment_status":"paid","currency":"usd","amount_subtotal":2000,"amount_total":2000,"total_details":{"amount_tax":0,"amount_discount":0,"amount_shipping":0},"automatic_tax":{"enabled":false},"payment_intent":format!("pi_{id}"),"customer_details":details,"custom_fields":custom}))).mount(&self.provider).await;
        order
    }
    async fn process(&self, id: &str) {
        checkout_profile::process_for_test(
            &self.db,
            self.fake.as_ref(),
            &self.stripe,
            id,
            &self.key,
        )
        .await;
    }
    async fn current(&self, id: &str) -> BillingTopUpSession {
        self.db
            .collection::<BillingTopUpSession>(ORDERS)
            .find_one(doc! {"_id":id})
            .await
            .unwrap()
            .unwrap()
    }
    async fn reason(&self, id: &str) -> Option<Reason> {
        self.current(id)
            .await
            .stripe_purchase
            .unwrap()
            .profile_capture
            .unwrap()
            .reason_code
    }
    async fn writes(&self) -> usize {
        self.provider
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.method == "POST" && r.url.path() == "/customers/cus_fixture")
            .count()
    }
}

#[tokio::test]
async fn stripe_capture_field_mapping_is_atomic_and_never_uses_cardholder_name() {
    let f = Fixture::new().await;
    assert_eq!(
        checkout_profile::merge(None, &json!({"name":"PRIVATE_CARDHOLDER"}), &fields("", "")),
        Err(Reason::NoChange)
    );
    let (merged, adopted) =
        checkout_profile::merge(None, &tax(" GST-1 "), &fields("", " ")).unwrap();
    assert_eq!(merged.customer_type, BillingCustomerType::Individual);
    assert!(merged.legal_name.is_none());
    assert_eq!(merged.tax_id.as_deref(), Some("GST-1"));
    assert!(adopted);
    assert_eq!(
        checkout_profile::merge(None, &json!({}), &fields("", "UEN")),
        Err(Reason::UenWithoutCompany)
    );
    for bad in [
        json!({"tax_ids":[{"type":"eu_vat","value":"EU"}]}),
        json!({"tax_ids":[{"type":"sg_gst","value":"ONE"},{"type":"sg_gst","value":"TWO"}]}),
    ] {
        assert_eq!(
            checkout_profile::merge(None, &bad, &fields("Valid company", "UEN")),
            Err(Reason::AmbiguousTaxId)
        );
    }
    for (details, custom) in [
        (json!({}), fields("bad\nname", "")),
        (json!({}), fields(&"界".repeat(201), "")),
        (json!({"address":{"country":"XX"}}), fields("Valid", "")),
        (json!({"address":{"country":"SG\n"}}), fields("Valid", "")),
        (
            json!({"tax_ids":[{"type":"sg_gst","value":""}]}),
            fields("Valid", ""),
        ),
    ] {
        assert_eq!(
            checkout_profile::merge(None, &details, &custom),
            Err(Reason::InvalidField)
        );
    }
    let mut saved = f
        .save(input(Some("Canonical"), Some("CANONICAL-GST")))
        .await;
    saved.registration_number = Some("SAVED-UEN".into());
    saved.address = Some(BillingAddress {
        line1: Some("Canonical address".into()),
        country: "SG".into(),
        ..Default::default()
    });
    let (merged,adopted)=checkout_profile::merge(Some(&saved),&json!({"name":"PRIVATE_CARDHOLDER","tax_ids":"invalid ignored tax","address":{"country":"INVALID"}}),&fields("New company"," ")).unwrap();
    assert_eq!(merged.legal_name.as_deref(), Some("New company"));
    assert_eq!(merged.registration_number, saved.registration_number);
    assert_eq!(merged.tax_id, saved.tax_id);
    assert_eq!(merged.address, saved.address);
    assert!(!adopted);
    assert!(f.profile().await.unwrap().legal_name.as_deref() == Some("Canonical"));
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn stripe_capture_applied_is_one_transaction_with_metadata_audit_and_no_double_epoch() {
    let f = Fixture::new().await;
    let order = f
        .order(
            Version::BuyerDetailsV1,
            Some(0),
            tax("PRIVATE-GST"),
            fields("PRIVATE-COMPANY", "PRIVATE-UEN"),
        )
        .await;
    f.process(&order.id).await;
    let p = f.profile().await.unwrap();
    assert_eq!(p.version, 1);
    assert_eq!(p.source, "user_profile");
    assert!(p.checkout_tax_id_closed);
    assert_eq!(p.tax_id.as_deref(), Some("PRIVATE-GST"));
    assert_eq!(p.stripe_resync_epoch, 0);
    assert_eq!(p.lago_sync_status, BillingProfileSyncStatus::Synced);
    assert_eq!(f.writes().await, 1);
    let saved = f.current(&order.id).await;
    let purchase = saved.stripe_purchase.as_ref().unwrap();
    assert_eq!(
        purchase.profile_capture.as_ref().unwrap().state,
        CaptureState::Applied
    );
    assert_eq!(purchase.customer_resync, Some(Resync::Done));
    assert_eq!(saved.paid_at, order.paid_at);
    assert_eq!(
        purchase.credits_available_at,
        order.stripe_purchase.unwrap().credits_available_at
    );
    let audit =
        f.db.collection::<AuditLog>(AUDIT_LOG)
            .find_one(
                doc! {"event_type":"billing_profile_updated","event_data.source":"stripe_checkout"},
            )
            .await
            .unwrap()
            .unwrap();
    let audit_json = serde_json::to_string(&audit).unwrap();
    assert!(audit_json.contains(&order.id));
    assert!(!audit_json.contains("PRIVATE-"));
    assert!(!audit_json.contains("checkout_tax_id_closed"));
    assert!(!audit_json.contains("stripe_resync_epoch"));
    assert!(
        !bson::to_document(&saved)
            .unwrap()
            .to_string()
            .contains("PRIVATE-")
    );
    f.process(&order.id).await;
    assert_eq!(f.writes().await, 1);
    assert_eq!(f.profile().await.unwrap().stripe_resync_epoch, 0);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn stripe_capture_returning_tax_edit_echo_preserves_new_and_still_applies_company() {
    let f = Fixture::new().await;
    let first = f
        .order(Version::BuyerDetailsV1, Some(0), tax("OLD"), fields("", ""))
        .await;
    f.process(&first.id).await;
    let human = f.save(input(None, Some("NEW"))).await;
    for company in ["", "New company"] {
        let version = f.profile().await.unwrap().version;
        let next = f
            .order(
                Version::BuyerDetailsV1,
                Some(version),
                tax("OLD"),
                fields(company, ""),
            )
            .await;
        f.process(&next.id).await;
        let p = f.profile().await.unwrap();
        assert_eq!(p.tax_id.as_deref(), Some("NEW"));
        assert!(p.checkout_tax_id_closed);
        if company.is_empty() {
            assert_eq!(f.reason(&next.id).await, Some(Reason::NoChange));
            assert_eq!(p.version, human.version);
        } else {
            assert_eq!(p.legal_name.as_deref(), Some(company));
            assert_eq!(p.version, version + 1);
        }
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn stripe_capture_human_clear_never_resurrects_returning_tax() {
    let f = Fixture::new().await;
    let first = f
        .order(Version::BuyerDetailsV1, Some(0), tax("OLD"), fields("", ""))
        .await;
    f.process(&first.id).await;
    let cleared = f.save(input(None, None)).await;
    assert!(cleared.checkout_tax_id_closed);
    let next = f
        .order(
            Version::BuyerDetailsV1,
            Some(cleared.version),
            tax("OLD"),
            fields("", ""),
        )
        .await;
    f.process(&next.id).await;
    assert_eq!(f.reason(&next.id).await, Some(Reason::NoChange));
    let p = f.profile().await.unwrap();
    assert!(p.tax_id.is_none());
    assert!(p.checkout_tax_id_closed);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn stripe_capture_skipping_first_tax_keeps_later_adoption_open() {
    let f = Fixture::new().await;
    let first = f
        .order(
            Version::BuyerDetailsV1,
            Some(0),
            json!({"tax_ids":[]}),
            fields("", ""),
        )
        .await;
    f.process(&first.id).await;
    assert_eq!(f.reason(&first.id).await, Some(Reason::NoChange));
    assert!(f.profile().await.is_none());
    let next = f
        .order(
            Version::BuyerDetailsV1,
            Some(0),
            tax("FIRST"),
            fields("", ""),
        )
        .await;
    f.process(&next.id).await;
    let p = f.profile().await.unwrap();
    assert_eq!(p.tax_id.as_deref(), Some("FIRST"));
    assert!(p.checkout_tax_id_closed);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn stripe_capture_stale_then_tax_clear_closes_but_unrelated_edit_keeps_adoption_open() {
    for changed_tax in [true, false] {
        let f = Fixture::new().await;
        let first = f
            .order(Version::BuyerDetailsV1, Some(0), tax("OLD"), fields("", ""))
            .await;
        let mut edited = input(None, changed_tax.then_some("HUMAN"));
        edited.address = Some(BillingAddress {
            country: "SG".into(),
            line1: Some("Edited address".into()),
            ..Default::default()
        });
        f.save(edited.clone()).await;
        f.process(&first.id).await;
        assert_eq!(f.reason(&first.id).await, Some(Reason::StaleProfileVersion));
        if changed_tax {
            edited.tax_id = None;
            f.save(edited).await;
        }
        let current = f.profile().await.unwrap();
        assert_eq!(current.checkout_tax_id_closed, changed_tax);
        let next = f
            .order(
                Version::BuyerDetailsV1,
                Some(current.version),
                tax("OLD"),
                fields("", ""),
            )
            .await;
        f.process(&next.id).await;
        let p = f.profile().await.unwrap();
        assert_eq!(
            p.tax_id.as_deref(),
            if changed_tax { None } else { Some("OLD") }
        );
        assert!(p.checkout_tax_id_closed);
        assert_eq!(p.address.unwrap().line1.as_deref(), Some("Edited address"));
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn stripe_capture_preupgrade_defaults_epoch_materialization_and_human_preservation() {
    let f = Fixture::new().await;
    let p = f.save(input(Some("Canonical"), None)).await;
    f.db.collection::<Document>(PROFILES)
        .update_one(
            doc! {"_id":&p.id},
            doc! {"$unset":{"stripe_resync_epoch":"","checkout_tax_id_closed":""}},
        )
        .await
        .unwrap();
    let before = f.profile().await.unwrap();
    assert_eq!(before.stripe_resync_epoch, 0);
    assert!(!before.checkout_tax_id_closed);
    let synced = f.sync().await;
    assert_eq!(synced.lago_sync_status, BillingProfileSyncStatus::Synced);
    assert_eq!(synced.lago_synced_version, 1);
    assert_eq!(synced.stripe_synced_version, 1);
    assert!(synced.sync_claim_id.is_none());
    let doc =
        f.db.collection::<Document>(PROFILES)
            .find_one(doc! {"_id":&p.id})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(doc.get_i64("stripe_resync_epoch").unwrap(), 0);
    f.db.collection::<Document>(PROFILES)
        .update_one(
            doc! {"_id":&p.id},
            doc! {"$set":{"stripe_resync_epoch":7_i64,"checkout_tax_id_closed":true}},
        )
        .await
        .unwrap();
    let edited = f.save(input(Some("New name"), None)).await;
    assert_eq!(edited.stripe_resync_epoch, 7);
    assert!(edited.checkout_tax_id_closed);
    let audit =
        f.db.collection::<Document>(AUDIT_LOG)
            .find_one(doc! {"event_type":"billing_profile_updated"})
            .await
            .unwrap()
            .unwrap()
            .to_string();
    assert!(!audit.contains("checkout_tax_id_closed"));
    assert!(!audit.contains("stripe_resync_epoch"));
    let state = billing_route_state(f.db.clone(), f.fake.clone(), 0);
    let dto = crate::handlers::billing::get_profile(
        axum::extract::State(state),
        crate::test_utils::test_auth_user(&f.owner),
        axum::extract::Query(crate::handlers::billing::ProvisionWalletRequest { owner_id: None }),
    )
    .await
    .unwrap()
    .0;
    let json = serde_json::to_value(dto).unwrap();
    assert!(json.get("checkout_tax_id_closed").is_none());
    assert!(json.get("stripe_resync_epoch").is_none());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn stripe_capture_stale_versions_never_replace_some_zero_insert_or_newer_profile() {
    for expected in [0, 1] {
        let f = Fixture::new().await;
        if expected == 1 {
            f.save(input(Some("v1"), None)).await;
        }
        let order = f
            .order(
                Version::BuyerDetailsV1,
                Some(expected),
                tax("PROVIDER-GST"),
                fields("PROVIDER-NAME", ""),
            )
            .await;
        let latest = f.save(input(Some("Human newer"), None)).await;
        f.process(&order.id).await;
        let p = f.profile().await.unwrap();
        assert_eq!(p.version, latest.version);
        assert_eq!(p.legal_name, latest.legal_name);
        assert!(p.tax_id.is_none());
        assert_eq!(p.stripe_resync_epoch, 1);
        assert_eq!(f.reason(&order.id).await, Some(Reason::StaleProfileVersion));
        assert_eq!(
            f.db.collection::<Document>(PROFILES)
                .count_documents(doc! {})
                .await
                .unwrap(),
            1
        );
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn stripe_capture_lost_actor_skips_capture_but_system_restores_owner_details() {
    let f = Fixture::new().await;
    let canonical = f.save(input(Some("Canonical"), None)).await;
    let order = f
        .order(
            Version::BuyerDetailsV1,
            Some(canonical.version),
            tax("PROVIDER-GST"),
            fields("PROVIDER-NAME", ""),
        )
        .await;
    let stranger = insert_owner(&f.db).await;
    f.db.collection::<Document>(ORDERS)
        .update_one(
            doc! {"_id":&order.id},
            doc! {"$set":{"stripe_purchase.initiated_by_user_id":&stranger}},
        )
        .await
        .unwrap();
    f.process(&order.id).await;
    assert_eq!(f.reason(&order.id).await, Some(Reason::AuthorityLost));
    let p = f.profile().await.unwrap();
    assert_eq!(p.legal_name, canonical.legal_name);
    assert_eq!(p.stripe_resync_epoch, 1);
    assert_eq!(f.writes().await, 1);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn stripe_capture_unavailable_owner_never_recreates_profile_or_pushes() {
    for state in ["missing", "deleting", "erased"] {
        let f = Fixture::new().await;
        let order = f
            .order(
                Version::BuyerDetailsV1,
                Some(0),
                tax("GST"),
                fields("Company", ""),
            )
            .await;
        if state == "erased" {
            f.db.collection::<Document>(crate::services::erasure_admission::COLLECTION)
                .update_one(
                    doc! {"_id":&f.owner},
                    doc! {"$set":{"erasure_accepted":true}},
                )
                .upsert(true)
                .await
                .unwrap();
        } else if state == "deleting" {
            f.db.collection::<Document>(USERS)
                .update_one(
                    doc! {"_id":&f.owner},
                    doc! {"$set":{"credit_funding_deleting":true}},
                )
                .await
                .unwrap();
        } else {
            f.db.collection::<Document>(USERS)
                .delete_one(doc! {"_id":&f.owner})
                .await
                .unwrap();
        }
        f.process(&order.id).await;
        assert!(f.profile().await.is_none());
        assert_eq!(f.reason(&order.id).await, Some(Reason::OwnerUnavailable));
        assert_eq!(
            f.current(&order.id)
                .await
                .stripe_purchase
                .unwrap()
                .customer_resync,
            Some(Resync::Done)
        );
        assert_eq!(f.writes().await, 0);
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn stripe_capture_transient_readback_retries_backoff_caps_and_replay_cannot_redirty() {
    let f = Fixture::new().await;
    f.save(input(Some("Canonical"), None)).await;
    let order = f
        .order(
            Version::BuyerDetailsV1,
            Some(1),
            tax("GST"),
            fields("Company", ""),
        )
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/checkout/sessions/cs_test_{}", order.id)))
        .respond_with(ResponseTemplate::new(503))
        .with_priority(1)
        .mount(&f.provider)
        .await;
    for attempt in 1..=checkout_profile::MAX_CAPTURE_ATTEMPTS {
        f.process(&order.id).await;
        let marker = f
            .current(&order.id)
            .await
            .stripe_purchase
            .unwrap()
            .profile_capture
            .unwrap();
        assert_eq!(marker.attempts, attempt);
        if attempt < checkout_profile::MAX_CAPTURE_ATTEMPTS {
            assert_eq!(marker.state, CaptureState::Pending);
            assert!(marker.next_attempt_at.unwrap() > Utc::now());
            f.process(&order.id).await;
            assert_eq!(
                f.current(&order.id)
                    .await
                    .stripe_purchase
                    .unwrap()
                    .profile_capture
                    .unwrap()
                    .attempts,
                attempt
            );
            f.db.collection::<Document>(ORDERS).update_one(doc!{"_id":&order.id},doc!{"$set":{"stripe_purchase.profile_capture.next_attempt_at":bson::DateTime::from_chrono(Utc::now()-Duration::seconds(1))}}).await.unwrap();
        } else {
            assert_eq!(marker.state, CaptureState::Skipped);
            assert_eq!(marker.reason_code, Some(Reason::AttemptsExhausted));
        }
    }
    assert_eq!(f.profile().await.unwrap().stripe_resync_epoch, 1);
    assert_eq!(f.writes().await, 1);
    f.process(&order.id).await;
    assert_eq!(f.writes().await, 1);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn stripe_legacy_no_change_and_held_repair_are_one_shot_and_historical_rows_untouched() {
    for held in [false, true] {
        let f = Fixture::new().await;
        let initial = f.save(input(Some("Canonical"), None)).await;
        f.sync().await;
        if held {
            f.db.collection::<Document>(PROFILES).update_one(doc!{"_id":&initial.id},doc!{"$set":{"lago_sync_status":"held_tax_guard","lago_sync_error":"eu_auto_tax"}}).await.unwrap();
        }
        for version in [Version::Legacy, Version::BuyerDetailsV1] {
            let before = f.profile().await.unwrap();
            let writes = f.writes().await;
            let calls = f.fake.profile_names.lock().unwrap().len();
            let order = f
                .order(
                    version,
                    Some(before.version),
                    json!({"name":"BUYER-EDITED-NAME","address":{"country":"SG"}}),
                    fields("", ""),
                )
                .await;
            // Keep this fixture a no-op by omitting address adoption.
            let no_change = f
                .order(
                    version,
                    Some(before.version),
                    json!({"name":"BUYER-EDITED-NAME"}),
                    fields("", ""),
                )
                .await;
            f.process(&no_change.id).await;
            let p = f.profile().await.unwrap();
            assert_eq!(p.version, before.version);
            assert_eq!(p.stripe_resync_epoch, before.stripe_resync_epoch + 1);
            if held {
                assert_eq!(p.lago_sync_status, BillingProfileSyncStatus::HeldTaxGuard);
                assert_eq!(p.lago_sync_error.as_deref(), Some("eu_auto_tax"));
                assert_eq!(f.writes().await, writes);
            } else {
                assert_eq!(f.writes().await, writes + 1);
            }
            let writes = f.writes().await;
            let calls_after = f.fake.profile_names.lock().unwrap().len();
            f.process(&no_change.id).await;
            assert_eq!(f.writes().await, writes);
            assert_eq!(f.fake.profile_names.lock().unwrap().len(), calls_after);
            assert!(calls_after >= calls);
            f.db.collection::<Document>(ORDERS).update_one(doc!{"_id":&order.id},doc!{"$set":{"stripe_purchase.customer_resync":bson::Bson::Null,"stripe_purchase.profile_version_at_checkout":bson::Bson::Null}}).await.unwrap();
            let before = f.profile().await.unwrap();
            f.process(&order.id).await;
            assert_eq!(
                f.profile().await.unwrap().stripe_resync_epoch,
                before.stripe_resync_epoch
            );
            assert_eq!(f.writes().await, writes);
        }
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn stripe_resync_epoch_refuses_inflight_completion_then_repushes_canonical_details() {
    let entered = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    let fake = Arc::new(FakeLago {
        profile_safe: Some(true),
        profile_gate: Some((entered.clone(), resume.clone())),
        ..Default::default()
    });
    let f = Fixture::with_lago(fake).await;
    f.save(input(Some("Canonical name"), None)).await;
    let order=f.order(Version::Legacy,None,json!({"name":"BUYER-EDITED-NAME","address":{"country":"SG","line1":"BUYER-EDITED-ADDRESS"}}),fields("","")).await;
    let remote = Arc::new(std::sync::Mutex::new("Canonical name".to_owned()));
    let remote_for_post = remote.clone();
    let owner_for_post = f.owner.clone();
    Mock::given(method("POST")).and(path("/customers/cus_fixture"))
        .respond_with(move |request: &wiremock::Request| {
            let form = url::form_urlencoded::parse(&request.body).into_owned().collect::<std::collections::HashMap<_,_>>();
            *remote_for_post.lock().unwrap() = form["name"].clone();
            ResponseTemplate::new(200).set_body_json(json!({"id":"cus_fixture","livemode":false,"metadata":{"nyxid_owner_id":owner_for_post}}))
        }).with_priority(1).mount(&f.provider).await;
    let db = f.db.clone();
    let owner = f.owner.clone();
    let lago = f.fake.clone();
    let stripe = f.stripe.clone();
    let wallet = f.wallet.clone();
    let task = tokio::spawn(async move {
        profile::sync(&db, lago.as_ref(), Some(&stripe), &owner, Some(&wallet))
            .await
            .unwrap()
            .unwrap()
    });
    entered.notified().await;
    // Checkout's customer_update=auto has persisted the buyer's entered value
    // while the older canonical sync still owns its claim.
    *remote.lock().unwrap() = "BUYER-EDITED-NAME".into();
    f.process(&order.id).await;
    assert_eq!(*remote.lock().unwrap(), "BUYER-EDITED-NAME");
    let dirty = f.profile().await.unwrap();
    assert_eq!(dirty.stripe_resync_epoch, 1);
    assert!(dirty.sync_claim_id.is_some());
    assert_eq!(
        dirty.lago_sync_status,
        BillingProfileSyncStatus::PendingRetry
    );
    assert_eq!(dirty.stripe_synced_version, 0);
    resume.notify_one();
    let stale = task.await.unwrap();
    assert_eq!(*remote.lock().unwrap(), "Canonical name");
    assert_ne!(stale.lago_sync_status, BillingProfileSyncStatus::Synced);
    assert!(stale.sync_claim_id.is_none());
    assert_eq!(stale.stripe_synced_version, 0);
    let db = f.db.clone();
    let owner = f.owner.clone();
    let lago = f.fake.clone();
    let stripe = f.stripe.clone();
    let wallet = f.wallet.clone();
    let task = tokio::spawn(async move {
        profile::sync(&db, lago.as_ref(), Some(&stripe), &owner, Some(&wallet))
            .await
            .unwrap()
            .unwrap()
    });
    entered.notified().await;
    resume.notify_one();
    let repaired = task.await.unwrap();
    assert_eq!(repaired.stripe_resync_epoch, 1);
    assert_eq!(repaired.stripe_synced_version, repaired.version);
    assert_eq!(repaired.lago_sync_status, BillingProfileSyncStatus::Synced);
    let requests = f.provider.received_requests().await.unwrap();
    let writes: Vec<_> = requests.iter().filter(|r| r.method == "POST").collect();
    assert_eq!(writes.len(), 2);
    for request in writes {
        let form = url::form_urlencoded::parse(&request.body)
            .into_owned()
            .collect::<std::collections::HashMap<_, _>>();
        assert_eq!(form["name"], "Canonical name");
        assert!(!String::from_utf8_lossy(&request.body).contains("BUYER-EDITED"));
    }
    f.process(&order.id).await;
    assert_eq!(f.writes().await, 2);
    assert_eq!(f.profile().await.unwrap().stripe_resync_epoch, 1);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn stripe_concurrent_captures_fence_both_absent_and_existing_profile_versions() {
    for expected in [0, 1] {
        let f = Fixture::new().await;
        if expected == 1 {
            f.save(input(Some("Original"), None)).await;
        }
        let a = f
            .order(
                Version::BuyerDetailsV1,
                Some(expected),
                json!({}),
                fields("A", ""),
            )
            .await;
        let b = f
            .order(
                Version::BuyerDetailsV1,
                Some(expected),
                json!({}),
                fields("B", ""),
            )
            .await;
        tokio::join!(f.process(&a.id), f.process(&b.id));
        let a = f
            .current(&a.id)
            .await
            .stripe_purchase
            .unwrap()
            .profile_capture
            .unwrap();
        let b = f
            .current(&b.id)
            .await
            .stripe_purchase
            .unwrap()
            .profile_capture
            .unwrap();
        assert_eq!(
            [a.state, b.state]
                .iter()
                .filter(|s| **s == CaptureState::Applied)
                .count(),
            1
        );
        let skipped = if a.state == CaptureState::Skipped {
            a
        } else {
            b
        };
        assert_eq!(skipped.state, CaptureState::Skipped);
        assert_eq!(skipped.reason_code, Some(Reason::StaleProfileVersion));
        let p = f.profile().await.unwrap();
        assert_eq!(p.version, expected + 1);
        assert!(matches!(p.legal_name.as_deref(), Some("A" | "B")));
        assert_eq!(
            f.db.collection::<Document>(PROFILES)
                .count_documents(doc! {})
                .await
                .unwrap(),
            1
        );
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn stripe_capture_untrusted_identity_and_wallet_binding_never_adopt() {
    let f = Fixture::new().await;
    let order = f
        .order(
            Version::BuyerDetailsV1,
            Some(0),
            tax("GST"),
            fields("Untrusted", ""),
        )
        .await;
    Mock::given(method("GET")).and(path(format!("/checkout/sessions/cs_test_{}",order.id))).respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":format!("cs_test_{}",order.id),"livemode":false,"customer":"cus_other","client_reference_id":order.id,"mode":"payment","status":"complete","payment_status":"paid","currency":"usd","amount_subtotal":2000,"amount_total":2000,"total_details":{"amount_tax":0,"amount_discount":0,"amount_shipping":0},"customer_details":tax("GST"),"custom_fields":fields("Untrusted","")}))).with_priority(1).mount(&f.provider).await;
    f.process(&order.id).await;
    assert!(f.profile().await.is_none());
    let marker = f
        .current(&order.id)
        .await
        .stripe_purchase
        .unwrap()
        .profile_capture
        .unwrap();
    assert_eq!(marker.state, CaptureState::Pending);
    assert_eq!(marker.attempts, 1);
    let other = f
        .order(
            Version::BuyerDetailsV1,
            Some(0),
            tax("GST"),
            fields("Untrusted", ""),
        )
        .await;
    f.db.collection::<Document>(BILLING_WALLET)
        .update_one(
            doc! {"_id":&f.wallet.id},
            doc! {"$set":{"stripe_enrollment.stripe_customer_id":"cus_changed"}},
        )
        .await
        .unwrap();
    f.process(&other.id).await;
    assert!(f.profile().await.is_none());
    assert_eq!(f.writes().await, 0);
    assert_eq!(
        f.current(&other.id)
            .await
            .stripe_purchase
            .unwrap()
            .profile_capture
            .unwrap()
            .state,
        CaptureState::Pending
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn stripe_per_order_forms_recover_identically_across_flag_and_profile_changes() {
    for version in [Version::Legacy, Version::BuyerDetailsV1] {
        let f = Fixture::new().await;
        let key = "phase4-recovery";
        let mut order = f.order(version, Some(0), json!({}), fields("", "")).await;
        f.db.collection::<Document>(ORDERS)
            .delete_one(doc! {"_id":&order.id})
            .await
            .unwrap();
        order.id =
            crate::services::billing::provisioning::deterministic_topup_session_id(&f.owner, key);
        order.idempotency_key = key.into();
        order.paid_at = None;
        order.lago_wallet_transaction_id = None;
        let p = order.stripe_purchase.as_mut().unwrap();
        p.checkout_session_id = None;
        p.payment_intent_id = None;
        p.credits_available_at = None;
        p.customer_resync = None;
        f.db.collection::<BillingTopUpSession>(ORDERS)
            .insert_one(&order)
            .await
            .unwrap();
        let calls = Arc::new(std::sync::Mutex::new(Vec::<Vec<u8>>::new()));
        let seen = calls.clone();
        let id = order.id.clone();
        Mock::given(method("POST")).and(path("/checkout/sessions")).respond_with(move |request:&wiremock::Request|{
            assert_eq!(request.headers["stripe-version"],"2025-05-28.basil");assert_eq!(request.headers["idempotency-key"].to_str().unwrap(),id);
            let mut calls=seen.lock().unwrap();calls.push(request.body.clone());
            if calls.len()==1{return ResponseTemplate::new(400).set_body_json(json!({"error":{"type":"idempotency_error","message":"fixture mismatch"}}));}
            ResponseTemplate::new(200).set_body_json(json!({"id":format!("cs_test_{id}"),"url":"https://checkout.stripe.com/c/pay/fixture","livemode":false,"customer":"cus_fixture","client_reference_id":id,"mode":"payment","status":"open","payment_status":"unpaid","currency":"usd","amount_subtotal":2000,"amount_total":2000,"total_details":{"amount_tax":0,"amount_discount":0,"amount_shipping":0}}))
        }).expect(2).mount(&f.provider).await;
        let mut config = test_app_config();
        config.billing_enabled = true;
        config.billing_stripe_checkout_buyer_details = version == Version::Legacy;
        let first =
            BillingService::new_with_lago(f.db.clone(), Arc::new(config.clone()), f.fake.clone())
                .with_stripe(f.stripe.clone());
        assert!(matches!(
            first
                .create_topup_checkout_for_actor(&f.owner, 20, key, &f.owner)
                .await,
            Err(AppError::BillingProviderUnavailable(_))
        ));
        let uncertain = f.current(&order.id).await;
        assert!(!uncertain.stripe_purchase.unwrap().expired);
        f.save(input(Some("Entirely new profile"), Some("HUMAN-GST")))
            .await;
        config.billing_stripe_checkout_buyer_details =
            !config.billing_stripe_checkout_buyer_details;
        let second = BillingService::new_with_lago(f.db.clone(), Arc::new(config), f.fake.clone())
            .with_stripe(f.stripe.clone());
        let recovered = second
            .create_topup_checkout_for_actor(&f.owner, 20, key, &f.owner)
            .await
            .unwrap();
        assert!(recovered.reused);
        let calls = calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0], calls[1]);
        let form = url::form_urlencoded::parse(&calls[0])
            .into_owned()
            .collect::<std::collections::HashMap<_, _>>();
        assert!(
            !form
                .keys()
                .any(|k| k.contains("automatic_tax") || k.contains("name_collection"))
        );
        assert_eq!(form["customer_update[name]"], "auto");
        assert_eq!(form["customer_update[address]"], "auto");
        if version == Version::BuyerDetailsV1 {
            assert_eq!(form["tax_id_collection[enabled]"], "true");
            assert_eq!(form["tax_id_collection[required]"], "never");
            for (i, key, label, max) in [
                (0, "companyname", "Company / legal name", "200"),
                (1, "companyuen", "Company registration / UEN", "64"),
            ] {
                assert_eq!(form[&format!("custom_fields[{i}][key]")], key);
                assert_eq!(form[&format!("custom_fields[{i}][optional]")], "true");
                assert_eq!(form[&format!("custom_fields[{i}][type]")], "text");
                assert_eq!(form[&format!("custom_fields[{i}][label][custom]")], label);
                assert_eq!(
                    form[&format!("custom_fields[{i}][text][maximum_length]")],
                    max
                );
            }
        } else {
            let expected=vec![("mode","payment".to_owned()),("customer","cus_fixture".into()),("client_reference_id",order.id.clone()),("success_url",order.stripe_purchase.as_ref().unwrap().return_url.clone()),("cancel_url",order.stripe_purchase.as_ref().unwrap().return_url.clone()),("expires_at",order.stripe_purchase.as_ref().unwrap().checkout_expires_at.timestamp().to_string()),("adaptive_pricing[enabled]","false".into()),("billing_address_collection","required".into()),("customer_update[address]","auto".into()),("customer_update[name]","auto".into()),("invoice_creation[enabled]","true".into()),("invoice_creation[invoice_data][footer]","Prepayment receipt: not a tax invoice. GST, where applicable, is charged when credits are used and shown on the monthly usage tax invoice.".into()),("line_items[0][quantity]","20".into()),("line_items[0][price_data][currency]","usd".into()),("line_items[0][price_data][unit_amount]","100".into()),("line_items[0][price_data][product_data][name]","NyxID credits".into()),("metadata[nyxid_purchase_id]",order.id.clone()),("payment_intent_data[metadata][nyxid_purchase_id]",order.id.clone()),("invoice_creation[invoice_data][metadata][nyxid_purchase_id]",order.id.clone())];
            let body = url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(expected)
                .finish();
            assert_eq!(
                &calls[0],
                body.as_bytes(),
                "Legacy request matches the pre-upgrade ordered form bytes"
            );
        }
        let p = recovered.session.stripe_purchase.unwrap();
        assert_eq!(p.checkout_params_version, version);
        assert_eq!(p.profile_version_at_checkout, Some(0));
        drop(calls);
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn stripe_new_order_collection_is_default_off_and_pins_authenticated_actor_version() {
    assert!(!test_app_config().billing_stripe_checkout_buyer_details);
    for enabled in [false, true] {
        let f = Fixture::new().await;
        Mock::given(method("POST"))
            .and(path("/checkout/sessions"))
            .respond_with(ResponseTemplate::new(503))
            .expect(1)
            .mount(&f.provider)
            .await;
        let mut config = test_app_config();
        config.billing_enabled = true;
        config.billing_stripe_checkout_buyer_details = enabled;
        let service = BillingService::new_with_lago(f.db.clone(), Arc::new(config), f.fake.clone())
            .with_stripe(f.stripe.clone());
        assert!(
            service
                .create_topup_checkout_for_actor(&f.owner, 20, "fresh-order", &f.owner)
                .await
                .is_err()
        );
        let order =
            f.db.collection::<BillingTopUpSession>(ORDERS)
                .find_one(doc! {"owner_id":&f.owner})
                .await
                .unwrap()
                .unwrap();
        let p = order.stripe_purchase.unwrap();
        assert_eq!(
            p.checkout_params_version,
            if enabled {
                Version::BuyerDetailsV1
            } else {
                Version::Legacy
            }
        );
        assert_eq!(
            p.profile_version_at_checkout,
            if enabled { Some(0) } else { None }
        );
        assert_eq!(
            p.initiated_by_user_id.as_deref(),
            if enabled {
                Some(f.owner.as_str())
            } else {
                None
            }
        );
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn stripe_metadata_sweep_is_bounded_and_recovers_one_shot_pending_receipts() {
    let f = Fixture::new().await;
    for _ in 0..65 {
        let order = f
            .order(Version::Legacy, None, json!({}), fields("", ""))
            .await;
        f.db.collection::<Document>(ORDERS)
            .update_one(
                doc! {"_id":&order.id},
                doc! {"$set":{"stripe_purchase.stripe_invoice_id":format!("in_{}",order.id)}},
            )
            .await
            .unwrap();
    }
    let count = checkout_profile::sweep_for_test(&f.db, f.fake.as_ref(), &f.stripe, &f.key)
        .await
        .unwrap();
    assert_eq!(count, 64);
    let rows = f.db.collection::<Document>(ORDERS);
    assert_eq!(
        rows.count_documents(doc! {"stripe_purchase.customer_resync":"done"})
            .await
            .unwrap(),
        64
    );
    assert_eq!(
        rows.count_documents(doc! {"stripe_purchase.customer_resync":"pending"})
            .await
            .unwrap(),
        1
    );
    assert_eq!(f.writes().await, 0);
    assert_eq!(
        checkout_profile::sweep_for_test(&f.db, f.fake.as_ref(), &f.stripe, &f.key)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        rows.count_documents(doc! {"stripe_purchase.customer_resync":"done"})
            .await
            .unwrap(),
        65
    );
    assert_eq!(
        checkout_profile::sweep_for_test(&f.db, f.fake.as_ref(), &f.stripe, &f.key)
            .await
            .unwrap(),
        0
    );
    assert!(
        f.provider.received_requests().await.unwrap().is_empty(),
        "metadata-only repair without a saved profile never calls providers"
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn stripe_capture_tax_echo_does_not_close_preupgrade_adoption_flag() {
    let f = Fixture::new().await;
    let p = f
        .save(input(Some("Saved company"), Some("CANONICAL")))
        .await;
    f.db.collection::<Document>(PROFILES)
        .update_one(
            doc! {"_id":&p.id},
            doc! {"$unset":{"checkout_tax_id_closed":""}},
        )
        .await
        .unwrap();
    assert!(!f.profile().await.unwrap().checkout_tax_id_closed);
    let order=f.order(Version::BuyerDetailsV1,Some(p.version),json!({"tax_ids":[{"type":"non-sg","value":"IGNORED"},{"type":"sg_gst","value":"OLD"}]}),fields("Renamed company","")).await;
    f.process(&order.id).await;
    let next = f.profile().await.unwrap();
    assert_eq!(next.version, p.version + 1);
    assert_eq!(next.tax_id.as_deref(), Some("CANONICAL"));
    assert_eq!(next.legal_name.as_deref(), Some("Renamed company"));
    assert!(
        !next.checkout_tax_id_closed,
        "echo/ignored tax payload never closes the flag"
    );
    let cleared = f.save(input(Some("Renamed company"), None)).await;
    assert!(cleared.checkout_tax_id_closed);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn stripe_capture_transient_failure_refetches_then_applies_without_replaying_settlement() {
    let f = Fixture::new().await;
    let order = f
        .order(Version::BuyerDetailsV1, Some(0), json!({}), fields("", ""))
        .await;
    let attempts = Arc::new(AtomicUsize::new(0));
    let calls = attempts.clone();
    let id = order.id.clone();
    Mock::given(method("GET")).and(path(format!("/checkout/sessions/cs_test_{id}"))).respond_with(move |_:&wiremock::Request| {
        if calls.fetch_add(1,Ordering::SeqCst)==0 {return ResponseTemplate::new(503);}
        ResponseTemplate::new(200).set_body_json(json!({"id":format!("cs_test_{id}"),"livemode":false,"customer":"cus_fixture","client_reference_id":id,"mode":"payment","status":"complete","payment_status":"paid","currency":"usd","amount_subtotal":2000,"amount_total":2000,"total_details":{"amount_tax":0,"amount_discount":0,"amount_shipping":0},"customer_details":tax("RECOVERED-GST"),"custom_fields":fields("Recovered company","UEN")}))
    }).with_priority(1).mount(&f.provider).await;
    f.process(&order.id).await;
    assert!(f.profile().await.is_none());
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    let pending = f.current(&order.id).await;
    assert_eq!(
        pending
            .stripe_purchase
            .as_ref()
            .unwrap()
            .profile_capture
            .as_ref()
            .unwrap()
            .state,
        CaptureState::Pending
    );
    f.db.collection::<Document>(ORDERS).update_one(doc!{"_id":&order.id},doc!{"$set":{"stripe_purchase.profile_capture.next_attempt_at":bson::DateTime::from_chrono(Utc::now()-Duration::seconds(1))}}).await.unwrap();
    f.process(&order.id).await;
    let applied = f.current(&order.id).await;
    let p = applied.stripe_purchase.unwrap();
    let marker = p.profile_capture.unwrap();
    assert_eq!(marker.state, CaptureState::Applied);
    assert_eq!(marker.attempts, 2);
    assert_eq!(
        p.credits_available_at,
        pending.stripe_purchase.unwrap().credits_available_at
    );
    assert_eq!(applied.paid_at, order.paid_at);
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(
        f.profile().await.unwrap().legal_name.as_deref(),
        Some("Recovered company")
    );
    f.process(&order.id).await;
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(f.writes().await, 1);
    f.db.drop().await.unwrap();
}
#[tokio::test]
async fn stripe_settled_webhook_and_recent_replay_never_repeat_profile_repair() {
    for version in [Version::Legacy, Version::BuyerDetailsV1] {
        settled_webhook_and_replay(version, false).await;
    }
}
#[tokio::test]
async fn stripe_credit_webhook_before_capture_denies_new_wallet_work_but_preserves_benefits() {
    settled_webhook_and_replay(Version::BuyerDetailsV1, true).await;
}
async fn settled_webhook_and_replay(version: Version, country_unresolved: bool) {
    let credit_entered = Arc::new(tokio::sync::Notify::new());
    let credit_resume = Arc::new(tokio::sync::Notify::new());
    let mut f = Fixture::with_lago(Arc::new(FakeLago {
        profile_safe: Some(true),
        wallet_balance: Some(Credits::ZERO),
        external_purchases: Some(stripe_purchases::LagoPurchaseFixture::default()),
        external_purchase_gate: country_unresolved
            .then(|| (credit_entered.clone(), credit_resume.clone())),
        ..Default::default()
    }))
    .await;
    let country_policy = crate::services::billing::country_tax::CountryTaxPolicy {
        enabled: country_unresolved,
        tax_code: Some("sg_gst_9".into()),
        expected_rate_percent: Some("9".parse().unwrap()),
        seller_entity_codes: vec!["seller_sg".into()],
        ..Default::default()
    };
    if country_unresolved {
        f.stripe = f
            .stripe
            .clone()
            .with_country_tax(country_policy.clone(), 900);
        create_usage_index(&f.db).await;
        insert_fresh_rates(&f.db).await;
    }
    let saved = f.save(input(Some("Canonical invoice company"), None)).await;
    let synced = f.sync().await;
    assert_eq!(synced.lago_sync_status, BillingProfileSyncStatus::Synced);
    assert_eq!(synced.stripe_synced_version, saved.version);
    assert_eq!(
        f.writes().await,
        1,
        "setup must have made a real Stripe profile update"
    );
    assert_eq!(f.fake.profile_names.lock().unwrap().len(), 1);

    let order = f
        .order(
            version,
            Some(saved.version),
            json!({"name":"Buyer-edited cardholder name"}),
            fields("", ""),
        )
        .await;
    // Begin from an actual bound, uncredited order, not the metadata helper.
    f.db.collection::<Document>(ORDERS)
        .update_one(
            doc! {"_id":&order.id},
            doc! {"$set":{
                "paid_at":bson::Bson::Null,"lago_wallet_transaction_id":bson::Bson::Null,
                "stripe_purchase.credits_available_at":bson::Bson::Null,
                "stripe_purchase.customer_resync":bson::Bson::Null,
                "stripe_purchase.payment_intent_id":bson::Bson::Null,
                "stripe_purchase.stripe_invoice_id":bson::Bson::Null,
            }},
        )
        .await
        .unwrap();
    let checkout_id = format!("cs_test_{}", order.id);
    Mock::given(method("GET")).and(path(format!("/checkout/sessions/{checkout_id}")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "id":checkout_id,"livemode":false,"customer":"cus_fixture",
                "client_reference_id":order.id,"mode":"payment","status":"complete",
                "payment_status":"paid","currency":"usd","amount_subtotal":2000,"amount_total":2000,
                "total_details":{"amount_tax":0,"amount_discount":0,"amount_shipping":0},
                "automatic_tax":{"enabled":false},"payment_intent":format!("pi_{}",order.id),
                "invoice":format!("in_{}",order.id),
                "customer_details":{"name":"Buyer-edited cardholder name"},"custom_fields":fields("", ""),
            }))).with_priority(1).mount(&f.provider).await;
    Mock::given(method("GET"))
        .and(path(format!("/payment_intents/pi_{}", order.id)))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id":format!("pi_{}",order.id),"livemode":false,"customer":"cus_fixture",
            "status":"succeeded","currency":"usd","amount_received":2000,
            "latest_charge":{"id":format!("ch_{}",order.id),"amount_refunded":0,"disputed":false},
        })))
        .mount(&f.provider)
        .await;
    for endpoint in ["refunds", "disputes"] {
        Mock::given(method("GET"))
            .and(path(format!("/{endpoint}")))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"data":[],"has_more":false})),
            )
            .mount(&f.provider)
            .await;
    }
    let mut state = billing_route_state(f.db.clone(), f.fake.clone(), 0);
    state.config.billing_country_tax = country_policy;
    state.billing = Arc::new(
        BillingService::new_with_lago(f.db.clone(), Arc::new(state.config.clone()), f.fake.clone())
            .with_stripe(f.stripe.clone()),
    );
    let billing = state.billing.clone();
    let (public, private) = crate::routes::build_router_with_state(state.clone());
    let app = public.merge(private).with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();
    let send = || async {
        let body=json!({"type":"checkout.session.completed","livemode":false,
                "account":"acct_fixture","data":{"object":{"id":checkout_id,"client_reference_id":order.id}}}).to_string();
        let timestamp = Utc::now().timestamp();
        let mut mac = Hmac::<Sha256>::new_from_slice(b"fixture-webhook-secret").unwrap();
        mac.update(format!("{timestamp}.{body}").as_bytes());
        let signature = format!(
            "t={timestamp},v1={}",
            hex::encode(mac.finalize().into_bytes())
        );
        let response = client
            .post(format!("http://{address}/api/v1/webhooks/stripe-billing"))
            .header("stripe-signature", signature)
            .body(body)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let body = response.text().await.unwrap();
        assert_eq!(status, reqwest::StatusCode::NO_CONTENT, "{body}");
    };
    if country_unresolved {
        let observe = async {
            tokio::time::timeout(
                std::time::Duration::from_secs(10),
                credit_entered.notified(),
            )
            .await
            .unwrap();
            crate::services::billing::webhook::handle_lago_webhook_event(
                &f.db,
                Some(f.fake.as_ref()),
                "wallet.updated",
                &json!({"wallet":{"external_customer_id":f.wallet.lago_customer_id}}),
                900,
            )
            .await
            .unwrap();
            assert_eq!(
                wallet(&f.db, &f.owner).await.balance_credits,
                Credits::from_whole(20)
            );
            assert!(
                f.current(&order.id)
                    .await
                    .stripe_purchase
                    .unwrap()
                    .credits_available_at
                    .is_none()
            );
            let country = f
                .db
                .collection::<crate::models::billing_country_tax_state::BillingCountryTaxState>(
                    "billing_country_tax_states",
                )
                .find_one(doc! {"owner_id":&f.owner})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(country.status,crate::models::billing_country_tax_state::CountryTaxReadiness::PendingCheckoutCapture);
            let make_request = |id: &str| {
                route_context(
                    &CoverageCase {
                        ingress: BillingIngress::Proxy,
                        scenario: "country-credit-race",
                        node_intent: NodeIntent::Direct,
                        metric: BillingMetric::Requests,
                    },
                    id,
                    &f.owner,
                )
            };
            assert!(
                matches!(billing.open(&make_request("country-pending-wallet")).await,
                    Err(AppError::BillingProviderUnavailable(ref reason)) if reason=="Billing country tax readiness requires verification")
            );
            assert_eq!(
                f.db.collection::<Document>(USAGE_METER)
                    .count_documents(doc! {"billing_request_id":"country-pending-wallet"})
                    .await
                    .unwrap(),
                0
            );
            let now = bson::DateTime::now();
            f.db.collection::<Document>("credit_grants").insert_one(doc! {
                    "_id":Uuid::new_v4().to_string(),"batch_id":"country-race","recipient_user_id":&f.owner,"target_kind":"selected_users",
                    "amount_credits":1_i64,"amount":Credits::from_whole(1),"remaining":Credits::from_whole(1),"reserved":Credits::ZERO,
                    "scope":{"all_services":true,"service_ids":[],"service_slugs":[]},"status":"active","issued_ledgered_at":now,
                    "granted_by":"admin","terminal_amount":Credits::ZERO,"created_at":now,"updated_at":now,
                }).await.unwrap();
            let admitted = billing
                .open(&make_request("country-pending-benefit"))
                .await
                .unwrap();
            billing.mark_forwarded(&admitted).await.unwrap();
            billing
                .settle(&admitted, PlatformUsage::single_request(0), None, None)
                .await
                .unwrap();
            let row = usage_row(&f.db, "country-pending-benefit").await;
            let funding = row.funding.unwrap();
            assert_eq!(funding.wallet_funded, Some(Credits::ZERO));
            assert_eq!(funding.grant_funded, Some(Credits::from_whole(1)));
            assert_eq!(
                wallet(&f.db, &f.owner).await.pending_lago_debits,
                Credits::ZERO
            );
            credit_resume.notify_one();
        };
        tokio::join!(send(), observe);
        // The independent wallet webhook won snapshot publication. Reconcile
        // the same bound purchase, whose provider delivery remains deduped.
        send().await;
    } else {
        send().await;
    }
    let settled = f.current(&order.id).await;
    let purchase = settled.stripe_purchase.as_ref().unwrap();
    assert!(settled.paid_at.is_some());
    assert!(purchase.credits_available_at.is_some());
    assert_eq!(
        purchase.stripe_invoice_id.as_deref(),
        Some(format!("in_{}", order.id).as_str())
    );
    assert_eq!(purchase.customer_resync, Some(Resync::Done));
    if version == Version::BuyerDetailsV1 {
        assert_eq!(
            purchase.profile_capture.as_ref().unwrap().state,
            CaptureState::Skipped
        );
        assert_eq!(
            purchase.profile_capture.as_ref().unwrap().reason_code,
            Some(Reason::NoChange)
        );
    } else {
        assert!(purchase.profile_capture.is_none());
    }
    let repaired = f.profile().await.unwrap();
    assert_eq!(repaired.version, saved.version);
    assert_eq!(
        repaired.stripe_resync_epoch,
        synced.stripe_resync_epoch + 1,
        "first settlement must perform one actual repair"
    );
    assert_eq!(repaired.lago_sync_status, BillingProfileSyncStatus::Synced);
    assert_eq!(f.writes().await, 2);
    assert_eq!(f.fake.profile_names.lock().unwrap().len(), 2);
    assert_eq!(f.fake.external_purchases.as_ref().unwrap().balance(), 20);

    assert_eq!(
        f.db.collection::<Document>("billing_ledger")
            .count_documents(doc! {"dedupe_key":format!("wallet-credit:stripe:{}",order.id)})
            .await
            .unwrap(),
        1
    );
    if country_unresolved {
        let country =
            f.db.collection::<crate::models::billing_country_tax_state::BillingCountryTaxState>(
                "billing_country_tax_states",
            )
            .find_one(doc! {"owner_id":&f.owner})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            country.status,
            crate::models::billing_country_tax_state::CountryTaxReadiness::MissingBillingCountry
        );
        assert!(
            repaired.address.is_none(),
            "terminal skip cannot adopt raw Checkout country"
        );
    }
    let assert_unchanged = || async {
        let p = f.profile().await.unwrap();
        assert_eq!(p.version, repaired.version);
        assert_eq!(p.stripe_resync_epoch, repaired.stripe_resync_epoch);
        assert_eq!(p.lago_sync_status, BillingProfileSyncStatus::Synced);
        assert_eq!(
            f.writes().await,
            2,
            "replay must make zero additional Stripe profile calls"
        );
        assert_eq!(
            f.fake.profile_names.lock().unwrap().len(),
            2,
            "replay must make zero additional Lago customer calls"
        );
        let current = f.current(&order.id).await;
        assert_eq!(current.paid_at, settled.paid_at);
        assert_eq!(
            current
                .stripe_purchase
                .as_ref()
                .unwrap()
                .credits_available_at,
            purchase.credits_available_at
        );
        assert_eq!(f.fake.external_purchases.as_ref().unwrap().balance(), 20);
        assert_eq!(
            f.db.collection::<Document>("billing_ledger")
                .count_documents(doc! {"dedupe_key":format!("wallet-credit:stripe:{}",order.id)})
                .await
                .unwrap(),
            1
        );
    };
    // Authoritative signed webhook replay enters real handle_event/reconcile_order.
    send().await;
    assert_unchanged().await;

    let old = bson::DateTime::from_chrono(Utc::now() - Duration::hours(2));
    f.db.collection::<Document>(ORDERS)
        .update_one(doc! {"_id":&order.id}, doc! {"$set":{"updated_at":old}})
        .await
        .unwrap();
    // Prove this row belongs only to the recent sweep, not pending or metadata.
    assert_eq!(f.db.collection::<Document>(ORDERS).count_documents(doc!{
            "_id":&order.id,"paid_at":{"$gte":bson::DateTime::from_chrono(Utc::now()-Duration::days(180))},
            "updated_at":{"$lte":bson::DateTime::from_chrono(Utc::now()-Duration::hours(1))},
            "stripe_purchase.credits_available_at":{"$type":"date"},
            "stripe_purchase.stripe_invoice_id":{"$type":"string"},
            "stripe_purchase.reversal_review_required":false,
            "stripe_purchase.customer_resync":"done",
        }).await.unwrap(),1);
    assert_eq!(
        checkout_profile::sweep_for_test(&f.db, f.fake.as_ref(), &f.stripe, &f.key)
            .await
            .unwrap(),
        1,
        "one recent order must really execute reconcile_order"
    );
    assert_unchanged().await;
    assert!(
        f.current(&order.id).await.updated_at > old.to_chrono(),
        "recent sweep must actually touch its selected order"
    );
    server.abort();
    f.db.drop().await.unwrap();
}
#[tokio::test]
async fn stripe_definite_wallet_repair_mismatches_finish_without_epoch_or_provider_writes() {
    for mismatch in [
        "missing",
        "enrollment",
        "account",
        "mode",
        "customer",
        "wallet",
        "enrolled-wallet",
        "subscription",
        "malformed",
    ] {
        let f = Fixture::new().await;
        let saved = f.save(input(Some("Saved canonical company"), None)).await;
        f.sync().await;
        f.db.collection::<Document>(PROFILES)
            .update_one(
                doc! {"_id":&saved.id},
                doc! {"$set":{"stripe_resync_epoch":7_i64}},
            )
            .await
            .unwrap();
        let before = f.profile().await.unwrap();
        assert_eq!(before.lago_sync_status, BillingProfileSyncStatus::Synced);
        assert_eq!(before.stripe_synced_version, before.version);
        assert_eq!(f.writes().await, 1);
        assert_eq!(f.fake.profile_names.lock().unwrap().len(), 1);
        let order = f
            .order(Version::Legacy, None, json!({}), fields("", ""))
            .await;
        if mismatch == "missing" {
            f.db.collection::<Document>(BILLING_WALLET)
                .delete_one(doc! {"_id":&f.wallet.id})
                .await
                .unwrap();
        } else {
            let change = match mismatch {
                "enrollment" => doc! {"stripe_enrollment":bson::Bson::Null},
                "account" => doc! {"stripe_enrollment.stripe_account_id":"acct_different"},
                "mode" => doc! {"stripe_enrollment.livemode":true},
                "customer" => doc! {"stripe_enrollment.stripe_customer_id":"cus_different"},
                "wallet" => doc! {"lago_wallet_id":"wallet_different"},
                "enrolled-wallet" => doc! {"stripe_enrollment.lago_wallet_id":"wallet_different"},
                "subscription" => {
                    doc! {"stripe_enrollment.lago_subscription_id":"subscription_different"}
                }
                "malformed" => doc! {"stripe_enrollment.livemode":"invalid Mongo field type"},
                _ => unreachable!(),
            };
            f.db.collection::<Document>(BILLING_WALLET)
                .update_one(doc! {"_id":&f.wallet.id}, doc! {"$set":change})
                .await
                .unwrap();
        }
        let requests = f.provider.received_requests().await.unwrap().len();
        f.process(&order.id).await;
        let after = f.profile().await.unwrap();
        assert_eq!(
            bson::to_document(&after).unwrap(),
            bson::to_document(&before).unwrap(),
            "{mismatch}"
        );
        assert_eq!(
            f.writes().await,
            1,
            "no additional Stripe profile call: {mismatch}"
        );
        assert_eq!(
            f.fake.profile_names.lock().unwrap().len(),
            1,
            "no additional Lago customer call: {mismatch}"
        );
        assert_eq!(
            f.provider.received_requests().await.unwrap().len(),
            requests,
            "no provider call at all: {mismatch}"
        );
        let receipt = f
            .current(&order.id)
            .await
            .stripe_purchase
            .unwrap()
            .customer_resync;
        assert_eq!(
            receipt,
            Some(if mismatch == "malformed" {
                Resync::Pending
            } else {
                Resync::Done
            }),
            "only a definite successful local read consumes receipt: {mismatch}"
        );
        f.process(&order.id).await;
        assert_eq!(
            bson::to_document(&f.profile().await.unwrap()).unwrap(),
            bson::to_document(&before).unwrap()
        );
        assert_eq!(
            f.provider.received_requests().await.unwrap().len(),
            requests
        );
        f.db.drop().await.unwrap();
    }
}

#[test]
fn stripe_address_mapping_ignores_unknown_fields_but_validates_six_known_fields() {
    let details = json!({"address":{"line1":" 1 Captured Street ","country":"sg","future_field":{"raw":"UNKNOWN-MUST-NOT-PERSIST\n"}}});
    let (merged, _) = checkout_profile::merge(None, &details, &fields("", "")).unwrap();
    let address = merged.address.unwrap();
    assert_eq!(address.country, "SG");
    assert_eq!(address.line1.as_deref(), Some("1 Captured Street"));
    let stored = serde_json::to_value(&address).unwrap();
    assert!(stored.get("future_field").is_none());
    assert!(!stored.to_string().contains("UNKNOWN-MUST-NOT-PERSIST"));
    for known in ["line1", "line2", "city", "state", "postal_code", "country"] {
        for value in [json!(123), json!({"unexpected":true}), json!("bad\nvalue")] {
            let mut address = json!({"country":"SG"});
            address[known] = value;
            assert_eq!(
                checkout_profile::merge(
                    None,
                    &json!({"address":address}),
                    &fields("Valid company", "")
                ),
                Err(Reason::InvalidField),
                "{known}"
            );
        }
    }
    for country in [json!(null), json!(""), json!(" "), json!("XX")] {
        assert_eq!(
            checkout_profile::merge(
                None,
                &json!({"address":{"country":country}}),
                &fields("Valid company", "")
            ),
            Err(Reason::InvalidField)
        );
    }
    for address in [json!({"line1":"missing country"}), json!("not an object")] {
        assert_eq!(
            checkout_profile::merge(
                None,
                &json!({"address":address}),
                &fields("Valid company", "")
            ),
            Err(Reason::InvalidField)
        );
    }
    for (key, max) in [
        ("line1", 200),
        ("line2", 200),
        ("city", 100),
        ("state", 100),
        ("postal_code", 32),
    ] {
        let mut address = json!({"country":"SG"});
        address[key] = json!("x".repeat(max));
        assert!(
            checkout_profile::merge(None, &json!({"address":address.clone()}), &fields("", ""))
                .is_ok()
        );
        address[key] = json!("x".repeat(max + 1));
        assert_eq!(
            checkout_profile::merge(None, &json!({"address":address}), &fields("", "")),
            Err(Reason::InvalidField)
        );
    }
    assert!(serde_json::from_value::<ProfileUpdate>(json!({"customer_type":"individual","address":{"country":"SG","future_field":"strict human input"}})).is_err(),"human PUT retains deny_unknown_fields");
}

#[tokio::test]
async fn stripe_captured_profile_keeps_stored_get_and_sync_source_user_profile_with_audit_origin() {
    for existing in [false, true] {
        let f = Fixture::new().await;
        let expected = if existing {
            f.save(input(Some("Old canonical company"), None))
                .await
                .version
        } else {
            0
        };
        let order=f.order(Version::BuyerDetailsV1,Some(expected),json!({"address":{"line1":"1 Captured Street","country":"SG","future_field":{"raw":"UNKNOWN-MUST-NOT-PERSIST"}}}),fields("Captured legal company","UEN")).await;
        f.process(&order.id).await;
        let p = f.profile().await.unwrap();
        assert_eq!(p.source, "user_profile");
        assert_eq!(p.version, expected + 1);
        let marker = f
            .current(&order.id)
            .await
            .stripe_purchase
            .unwrap()
            .profile_capture
            .unwrap();
        assert_eq!(marker.state, CaptureState::Applied);
        let stored =
            f.db.collection::<Document>(PROFILES)
                .find_one(doc! {"_id":&p.id})
                .await
                .unwrap()
                .unwrap();
        assert_eq!(stored.get_str("source").unwrap(), "user_profile");
        assert_eq!(
            stored
                .get_document("address")
                .unwrap()
                .get_str("country")
                .unwrap(),
            "SG"
        );
        assert!(!stored.to_string().contains("UNKNOWN-MUST-NOT-PERSIST"));
        let audit = f
            .db
            .collection::<AuditLog>(AUDIT_LOG)
            .find_one(
                doc! {"event_type":"billing_profile_updated","event_data.purchase_id":&order.id},
            )
            .await
            .unwrap()
            .unwrap();
        let metadata = audit.event_data.as_ref().unwrap();
        assert_eq!(metadata["source"], "stripe_checkout");
        assert_eq!(metadata["purchase_id"], order.id);
        let audit_json = serde_json::to_string(&audit).unwrap();
        assert!(!audit_json.contains("Captured legal company"));
        assert!(!audit_json.contains("1 Captured Street"));
        assert!(!audit_json.contains("UNKNOWN-MUST-NOT-PERSIST"));

        let mut state = billing_route_state(f.db.clone(), f.fake.clone(), 0);
        state.billing = Arc::new(
            BillingService::new_with_lago(
                f.db.clone(),
                Arc::new(state.config.clone()),
                f.fake.clone(),
            )
            .with_stripe(f.stripe.clone()),
        );
        let token = route_access_token(&state, &f.owner);
        let (public, private) = crate::routes::build_router_with_state(state.clone());
        let app = public.merge(private).with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::new();
        for (method, path) in [
            (reqwest::Method::GET, "/api/v1/billing/profile"),
            (reqwest::Method::POST, "/api/v1/billing/profile/sync"),
        ] {
            let response = client
                .request(method, format!("http://{address}{path}"))
                .bearer_auth(&token)
                .send()
                .await
                .unwrap();
            let status = response.status();
            let body: Value = response.json().await.unwrap();
            assert_eq!(status, reqwest::StatusCode::OK, "{body}");
            assert_eq!(
                body["source"], "user_profile",
                "existing frontend literal remains valid after Applied"
            );
            assert_eq!(body["version"], expected + 1);
            assert_eq!(body["legal_name"], "Captured legal company");
            assert!(body.get("checkout_tax_id_closed").is_none());
            assert!(body.get("stripe_resync_epoch").is_none());
        }
        server.abort();
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn stripe_duplicate_metadata_waits_for_capture_before_one_shot_repair() {
    let f = Fixture::new().await;
    let saved = f.save(input(Some("Canonical v1"), None)).await;
    f.sync().await;
    let order = f
        .order(
            Version::BuyerDetailsV1,
            Some(saved.version),
            json!({}),
            fields("Captured v2", "NEW-UEN"),
        )
        .await;
    let (entered, resume) = checkout_profile::pause_capture_after_claim_for_test(&order.id);
    let (db, fake, stripe, key, id) = (
        f.db.clone(),
        f.fake.clone(),
        f.stripe.clone(),
        f.key.clone(),
        order.id.clone(),
    );
    let winning = tokio::spawn(async move {
        checkout_profile::process_for_test(&db, fake.as_ref(), &stripe, &id, &key).await;
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    f.process(&order.id).await;
    let waiting = f.profile().await.unwrap();
    assert_eq!(waiting.version, saved.version);
    assert_eq!(waiting.stripe_resync_epoch, 0);
    assert_eq!(
        f.writes().await,
        1,
        "claim loser must not push stale canonical v1"
    );
    assert_eq!(
        f.fake.profile_names.lock().unwrap().as_slice(),
        &["Canonical v1"]
    );
    let markers = f.current(&order.id).await.stripe_purchase.unwrap();
    assert_eq!(
        markers.profile_capture.unwrap().state,
        CaptureState::Pending
    );
    assert_eq!(markers.customer_resync, Some(Resync::Pending));
    // The sweep must not select a capture in its retry window via resync's OR.
    f.db.collection::<Document>(ORDERS)
        .update_one(
            doc! {"_id":&order.id},
            doc! {"$set":{"stripe_purchase.stripe_invoice_id":"in_complete"}},
        )
        .await
        .unwrap();
    assert_eq!(
        checkout_profile::sweep_for_test(&f.db, f.fake.as_ref(), &f.stripe, &f.key)
            .await
            .unwrap(),
        0
    );
    resume.notify_one();
    tokio::time::timeout(std::time::Duration::from_secs(10), winning)
        .await
        .unwrap()
        .unwrap();
    let captured = f.profile().await.unwrap();
    assert_eq!(captured.version, saved.version + 1);
    assert_eq!(captured.legal_name.as_deref(), Some("Captured v2"));
    assert_eq!(captured.stripe_resync_epoch, 0);
    assert_eq!(captured.lago_sync_status, BillingProfileSyncStatus::Synced);
    assert_eq!(captured.lago_synced_version, captured.version);
    assert_eq!(captured.stripe_synced_version, captured.version);
    assert_eq!(f.writes().await, 2);
    assert_eq!(
        f.fake.profile_names.lock().unwrap().as_slice(),
        &["Canonical v1", "Captured v2"]
    );
    let done = f.current(&order.id).await.stripe_purchase.unwrap();
    assert_eq!(done.profile_capture.unwrap().state, CaptureState::Applied);
    assert_eq!(done.customer_resync, Some(Resync::Done));
    f.process(&order.id).await;
    assert_eq!(f.writes().await, 2);
    assert_eq!(f.profile().await.unwrap().stripe_resync_epoch, 0);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn stripe_metadata_poison_page_rotates_and_cannot_starve_healthy_repair() {
    let f = Fixture::new().await;
    let template = f
        .order(Version::Legacy, None, json!({}), fields("", ""))
        .await;
    f.db.collection::<Document>(ORDERS)
        .delete_one(doc! {"_id":&template.id})
        .await
        .unwrap();
    let old = bson::DateTime::from_chrono(Utc::now() - Duration::minutes(10));
    for _ in 0..64 {
        let mut row = bson::to_document(&template).unwrap();
        row.insert("_id", Uuid::new_v4().to_string());
        row.insert("updated_at", old);
        row.get_document_mut("stripe_purchase")
            .unwrap()
            .insert("stripe_invoice_id", "in_complete");
        f.db.collection::<Document>(ORDERS)
            .insert_one(row)
            .await
            .unwrap();
    }
    f.db.collection::<Document>(BILLING_WALLET)
        .update_one(
            doc! {"_id":&f.wallet.id},
            doc! {"$set":{"stripe_enrollment.livemode":"malformed-local-poison"}},
        )
        .await
        .unwrap();
    let healthy_owner = insert_owner(&f.db).await;
    let mut healthy_wallet = f.wallet.clone();
    healthy_wallet.id = Uuid::new_v4().to_string();
    healthy_wallet.owner_id = healthy_owner.clone();
    f.db.collection::<BillingWallet>(BILLING_WALLET)
        .insert_one(healthy_wallet)
        .await
        .unwrap();
    let mut healthy = template;
    healthy.id = Uuid::new_v4().to_string();
    healthy.owner_id = healthy_owner;
    healthy.updated_at = Utc::now() - Duration::minutes(1);
    healthy.stripe_purchase.as_mut().unwrap().stripe_invoice_id = Some("in_healthy".into());
    f.db.collection::<BillingTopUpSession>(ORDERS)
        .insert_one(&healthy)
        .await
        .unwrap();
    checkout_profile::sweep_for_test(&f.db, f.fake.as_ref(), &f.stripe, &f.key)
        .await
        .unwrap();
    assert_eq!(
        f.current(&healthy.id)
            .await
            .stripe_purchase
            .unwrap()
            .customer_resync,
        Some(Resync::Pending)
    );
    assert_eq!(
        f.db.collection::<Document>(ORDERS)
            .count_documents(doc! {"owner_id":&f.owner,"updated_at":{"$gt":old}})
            .await
            .unwrap(),
        64,
        "every poison unit must rotate even when typed wallet decode fails"
    );
    checkout_profile::sweep_for_test(&f.db, f.fake.as_ref(), &f.stripe, &f.key)
        .await
        .unwrap();
    assert_eq!(
        f.current(&healthy.id)
            .await
            .stripe_purchase
            .unwrap()
            .customer_resync,
        Some(Resync::Done)
    );
    assert_eq!(
        f.db.collection::<Document>(ORDERS)
            .count_documents(doc! {"owner_id":&f.owner,"stripe_purchase.customer_resync":"pending"})
            .await
            .unwrap(),
        64,
        "poison failures remain retryable, never hidden as success"
    );
    assert!(f.provider.received_requests().await.unwrap().is_empty());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn stripe_org_checkout_actor_demotion_or_removal_refuses_capture() {
    use crate::models::{
        org_membership::{MemberScopeSource, OrgMembership, OrgRole},
        user::UserType,
    };
    use crate::services::billing::owner_resolver::BillingOwnerResolver;
    for remove in [false, true] {
        let f = Fixture::new().await;
        f.db.collection::<Document>("users")
            .update_one(doc! {"_id":&f.owner}, doc! {"$set":{"user_type":"org"}})
            .await
            .unwrap();
        let actor = Uuid::new_v4().to_string();
        f.db.collection("users")
            .insert_one(crate::test_utils::test_user(&actor, UserType::Person))
            .await
            .unwrap();
        let membership = OrgMembership {
            id: Uuid::new_v4().to_string(),
            org_user_id: f.owner.clone(),
            member_user_id: actor.clone(),
            role: OrgRole::Admin,
            eligibility_revision: 0,
            scope_source: MemberScopeSource::Override,
            allowed_service_ids: None,
            created_at: Utc::now(),
            revoked_at: None,
        };
        f.db.collection::<crate::models::org_membership::OrgMembership>("org_memberships")
            .insert_one(&membership)
            .await
            .unwrap();
        let resolver = BillingOwnerResolver::new(f.db.clone());
        resolver
            .resolve_for_wallet_management(&actor, Some(&f.owner))
            .await
            .unwrap();
        let saved = f.save(input(Some("Canonical org"), None)).await;
        f.sync().await;
        let order = f
            .order(
                Version::BuyerDetailsV1,
                Some(saved.version),
                json!({}),
                fields("Refused captured org", "REFUSED"),
            )
            .await;
        f.db.collection::<Document>(ORDERS)
            .update_one(
                doc! {"_id":&order.id},
                doc! {"$set":{"stripe_purchase.initiated_by_user_id":&actor}},
            )
            .await
            .unwrap();
        if remove {
            f.db.collection::<Document>("org_memberships")
                .delete_one(doc! {"_id":&membership.id})
                .await
                .unwrap();
        } else {
            f.db.collection::<Document>("org_memberships")
                .update_one(doc! {"_id":&membership.id}, doc! {"$set":{"role":"member"}})
                .await
                .unwrap();
            resolver
                .resolve_for_benefit_read(&actor, Some(&f.owner))
                .await
                .unwrap();
        }
        assert!(matches!(
            resolver
                .resolve_for_wallet_management(&actor, Some(&f.owner))
                .await,
            Err(AppError::Forbidden(_))
        ));
        f.process(&order.id).await;
        assert_eq!(f.reason(&order.id).await, Some(Reason::AuthorityLost));
        let current = f.profile().await.unwrap();
        assert_eq!(current.version, saved.version);
        assert_eq!(current.legal_name.as_deref(), Some("Canonical org"));
        assert!(current.registration_number.is_none());
        assert_eq!(
            f.db.collection::<Document>("audit_log")
                .count_documents(doc! {"event_data.source":"stripe_checkout"})
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            f.current(&order.id)
                .await
                .stripe_purchase
                .unwrap()
                .customer_resync,
            Some(Resync::Done)
        );
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn stripe_captured_profile_export_omits_internal_adoption_and_epoch_fields() {
    let f = Fixture::new().await;
    let order = f
        .order(
            Version::BuyerDetailsV1,
            Some(0),
            tax("CAPTURED-GST"),
            fields("Captured company", "CAPTURED-UEN"),
        )
        .await;
    f.process(&order.id).await;
    let profile = f.profile().await.unwrap();
    assert!(profile.checkout_tax_id_closed);
    f.db.collection::<Document>(PROFILES)
        .update_one(
            doc! {"_id":&profile.id},
            doc! {"$set":{"stripe_resync_epoch":7_i64}},
        )
        .await
        .unwrap();
    assert_eq!(f.profile().await.unwrap().stripe_resync_epoch, 7);
    let export = crate::services::account_export_service::build_admitted(
        &f.db,
        &f.owner,
        tokio::time::Instant::now(),
    )
    .await
    .unwrap();
    let json = serde_json::to_value(export).unwrap();
    let profiles = json
        .pointer("/sections/billing/profile/items")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(
        profiles.len(),
        1,
        "assert against actual exported captured profile"
    );
    assert_eq!(profiles[0]["legal_name"], "Captured company");
    assert_eq!(profiles[0]["tax_id"], "CAPTURED-GST");
    assert!(profiles[0].get("checkout_tax_id_closed").is_none());
    assert!(profiles[0].get("stripe_resync_epoch").is_none());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn stripe_country_capture_terminal_paths_use_only_canonical_country() {
    use crate::models::billing_country_tax_state::{
        BillingCountryTaxState, CountryTaxReadiness as Country,
    };
    for mode in ["adopt", "canonical", "invalid_skip", "legacy"] {
        let mut f = Fixture::new().await;
        f.stripe = f.stripe.clone().with_country_tax(
            crate::services::billing::country_tax::CountryTaxPolicy {
                enabled: true,
                tax_code: Some("sg_gst_9".into()),
                expected_rate_percent: Some("9".parse().unwrap()),
                seller_entity_codes: vec!["seller_sg".into()],
                ..Default::default()
            },
            900,
        );
        let expected = if mode == "canonical" {
            let mut value = input(Some("Canonical company"), None);
            value.address = Some(BillingAddress {
                line1: None,
                line2: None,
                city: None,
                state: None,
                postal_code: None,
                country: "SG".into(),
            });
            Some(
                profile::save_with_country(&f.db, &f.owner, value, &f.actor, &f.key, true)
                    .await
                    .unwrap()
                    .version,
            )
        } else {
            Some(0)
        };
        let details = json!({"address":{"country":if mode=="canonical"{"US"}else{"SG"}}});
        let order = f
            .order(
                if mode == "legacy" {
                    Version::Legacy
                } else {
                    Version::BuyerDetailsV1
                },
                expected,
                details,
                if mode == "invalid_skip" {
                    fields("", "UEN-WITHOUT-COMPANY")
                } else {
                    fields("", "")
                },
            )
            .await;
        crate::services::billing::country_tax::before_credit(&f.db, &order, true, &f.key)
            .await
            .unwrap();
        f.process(&order.id).await;
        let value =
            f.db.collection::<BillingCountryTaxState>("billing_country_tax_states")
                .find_one(doc! {"owner_id":&f.owner})
                .await
                .unwrap()
                .unwrap();
        assert_ne!(
            value.status,
            Country::PendingCheckoutCapture,
            "terminal {mode} cannot strand capture readiness"
        );
        if ["invalid_skip", "legacy"].contains(&mode) {
            assert!(f.profile().await.is_none());
            assert_eq!(value.status, Country::MissingBillingCountry);
            assert!(
                value.country.is_none(),
                "raw order country cannot fill a terminal skip/Legacy profile"
            );
        } else {
            assert_eq!(f.profile().await.unwrap().address.unwrap().country, "SG");
            assert_eq!(value.country.as_deref(), Some("SG"));
        }
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn stripe_org_capture_fences_midflight_demotion_revocation_removal_and_actor_erasure() {
    use crate::models::{
        org_membership::{MemberScopeSource, OrgMembership, OrgRole},
        user::UserType,
    };
    for change in ["demote", "revoke", "remove", "deactivate", "erase"] {
        let mut f = Fixture::new().await;
        f.db.collection::<Document>("users")
            .update_one(doc! {"_id":&f.owner}, doc! {"$set":{"user_type":"org"}})
            .await
            .unwrap();
        let actor = Uuid::new_v4().to_string();
        f.db.collection("users")
            .insert_one(crate::test_utils::test_user(&actor, UserType::Person))
            .await
            .unwrap();
        let membership = OrgMembership {
            id: Uuid::new_v4().to_string(),
            org_user_id: f.owner.clone(),
            member_user_id: actor.clone(),
            role: OrgRole::Admin,
            eligibility_revision: 0,
            scope_source: MemberScopeSource::Override,
            allowed_service_ids: None,
            created_at: Utc::now(),
            revoked_at: None,
        };
        f.db.collection::<OrgMembership>("org_memberships")
            .insert_one(&membership)
            .await
            .unwrap();
        let saved = f.save(input(Some("Canonical org"), None)).await;
        f.sync().await;
        let order = f
            .order(
                Version::BuyerDetailsV1,
                Some(saved.version),
                json!({}),
                fields("Forbidden late buyer", "FORBIDDEN"),
            )
            .await;
        f.db.collection::<Document>(ORDERS)
            .update_one(
                doc! {"_id":&order.id},
                doc! {"$set":{"stripe_purchase.initiated_by_user_id":&actor}},
            )
            .await
            .unwrap();
        f.db.collection::<Document>(BILLING_WALLET)
            .update_one(
                doc! {"owner_id":&f.owner},
                doc! {"$set":{"balance_credits":Credits::from_whole(20)}},
            )
            .await
            .unwrap();
        let credited_at = order.stripe_purchase.as_ref().unwrap().credits_available_at;
        let entered = Arc::new(tokio::sync::Notify::new());
        let resume = Arc::new(tokio::sync::Notify::new());
        let (on_enter, on_resume, upstream) = (entered.clone(), resume.clone(), f.provider.uri());
        let app = Router::new().fallback(
            move |method: axum::http::Method, uri: axum::http::Uri, body: axum::body::Bytes| {
                let (entered, resume, upstream) =
                    (on_enter.clone(), on_resume.clone(), upstream.clone());
                async move {
                    let response = reqwest::Client::new()
                        .request(method.clone(), format!("{upstream}{uri}"))
                        .body(body)
                        .send()
                        .await
                        .unwrap();
                    let status = response.status();
                    let body: Value = response.json().await.unwrap();
                    if method == axum::http::Method::GET
                        && uri.path().starts_with("/checkout/sessions/")
                    {
                        // Capture's live authority check and Stripe customer/account
                        // readback have succeeded before this response is released.
                        entered.notify_one();
                        resume.notified().await;
                    }
                    (status, Json(body))
                }
            },
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        f.stripe = Stripe::with_endpoint(
            StripeSettings {
                mode: StripeMode::Test,
                account_id: "acct_fixture".into(),
                portal_configuration_id: "bpc_fixture".into(),
                offer_version: "fixture-v1".into(),
                unit_amount_minor: 100,
                maximum_subtotal_minor: 1_000_000,
            },
            "http://localhost:3000",
            "sk_test_fixture".into(),
            "fixture-webhook-secret".into(),
            "fixture-lago-secret".into(),
            &format!("http://{address}/"),
        )
        .unwrap();
        let ((), ()) = tokio::join!(f.process(&order.id), async {
            tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
                .await
                .unwrap();
            match change {
                "demote" => {
                    f.db.collection::<Document>("org_memberships")
                        .update_one(doc! {"_id":&membership.id}, doc! {"$set":{"role":"member"}})
                        .await
                        .unwrap();
                }
                "revoke" => {
                    f.db.collection::<Document>("org_memberships")
                        .update_one(
                            doc! {"_id":&membership.id},
                            doc! {"$set":{"revoked_at":bson::DateTime::now()}},
                        )
                        .await
                        .unwrap();
                }
                "remove" => {
                    f.db.collection::<Document>("org_memberships")
                        .delete_one(doc! {"_id":&membership.id})
                        .await
                        .unwrap();
                }
                "deactivate" => {
                    f.db.collection::<Document>("users")
                        .update_one(doc! {"_id":&actor}, doc! {"$set":{"is_active":false}})
                        .await
                        .unwrap();
                }
                "erase" => {
                    f.db.collection::<Document>(crate::services::erasure_admission::COLLECTION)
                        .update_one(doc! {"_id":&actor}, doc! {"$set":{"erasure_accepted":true}})
                        .upsert(true)
                        .await
                        .unwrap();
                }
                _ => unreachable!(),
            }
            resume.notify_one();
        });
        assert_eq!(
            f.reason(&order.id).await,
            Some(Reason::AuthorityLost),
            "{change}"
        );
        let current = f.profile().await.unwrap();
        assert_eq!(current.version, saved.version, "{change}");
        assert_eq!(current.legal_name.as_deref(), Some("Canonical org"));
        assert!(current.registration_number.is_none());
        assert_eq!(f.db.collection::<Document>("audit_log").count_documents(doc! {"event_type":"billing_profile_updated","event_data.source":"stripe_checkout"}).await.unwrap(), 0, "{change}");
        let settled = f.current(&order.id).await;
        assert_eq!(
            settled
                .stripe_purchase
                .as_ref()
                .unwrap()
                .credits_available_at,
            credited_at
        );
        assert_eq!(
            settled
                .stripe_purchase
                .as_ref()
                .unwrap()
                .profile_capture
                .as_ref()
                .unwrap()
                .state,
            CaptureState::Skipped
        );
        assert_eq!(
            settled.lago_wallet_transaction_id,
            order.lago_wallet_transaction_id
        );
        assert_eq!(
            wallet(&f.db, &f.owner).await.balance_credits,
            Credits::from_whole(20)
        );
        server.abort();
        let _ = server.await;
        f.db.drop().await.unwrap();
    }
}
