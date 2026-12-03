//! Country readiness exercises real MongoDB transactions and the real HTTP client.
use super::*;
use crate::{
    models::{
        billing_country_tax_state::{
            BillingCountryTaxState as TaxState, CountryTaxReadiness as Status,
        },
        billing_profile::{BillingAddress, BillingCustomerType, BillingProfile},
        credits::Credits,
    },
    services::{
        audit_service::AuditActor,
        billing::{
            country_tax::{self, CountryTaxPolicy},
            lago_client::LagoClient,
            profile::{self, ProfileUpdate},
        },
    },
};
use axum::extract::State;
use serde_json::{Value, json};
use std::sync::Mutex;
use wiremock::{Mock, MockServer, ResponseTemplate, matchers::any};

#[derive(Default)]
struct ProviderState {
    customer_taxes: Vec<Value>,
    entity_taxes: Vec<Value>,
    plan_taxes: Vec<Value>,
    charges: Vec<Value>,
    receipts: std::collections::HashMap<String, Value>,
    posts: Vec<Value>,
    reads: Vec<String>,
    fail_post: bool,
    commit_before_failure: bool,
    capability: bool,
    country: String,
}
struct Fixture {
    db: mongodb::Database,
    owner: String,
    wallet: BillingWallet,
    lago: LagoClient,
    provider: MockServer,
    remote: Arc<Mutex<ProviderState>>,
    policy: CountryTaxPolicy,
    key: Vec<u8>,
    actor: AuditActor,
}
impl Fixture {
    async fn new() -> Self {
        let db = crate::test_utils::connect_transaction_test_database("b3236country").await;
        for collection in [
            "billing_profiles",
            "billing_country_tax_states",
            "billing_lago_customer_claims",
            "billing_tax_profiles",
        ] {
            db.collection::<bson::Document>(collection)
                .create_index(
                    IndexModel::builder()
                        .keys(doc! {"owner_id":1})
                        .options(IndexOptions::builder().unique(true).build())
                        .build(),
                )
                .await
                .unwrap();
        }
        let owner = insert_owner(&db).await;
        let fake = Arc::new(FakeLago::default());
        let state = billing_route_state(db.clone(), fake, 0);
        let wallet = state.billing.ensure_wallet(&owner).await.unwrap().wallet;
        let key = state.audit_chain_hmac_key.as_slice().to_vec();
        let actor = AuditActor::from_auth_user(&crate::test_utils::test_auth_user(&owner));
        let provider = MockServer::start().await;
        let remote = Arc::new(Mutex::new(ProviderState {
            capability: true,
            country: "SG".into(),
            charges: vec![json!({"billable_metric_code":"metric","taxes":[]})],
            ..Default::default()
        }));
        let observed = remote.clone();
        let customer = wallet.lago_customer_id.clone();
        let subscription = wallet.lago_subscription_id.clone().unwrap();
        let customer_uuid = Uuid::new_v4().to_string();
        Mock::given(any()).respond_with(move |req:&wiremock::Request| {
            let mut s=observed.lock().unwrap();let path=req.url.path().to_owned();s.reads.push(format!("{} {path}",req.method));
            let tax=json!({"code":"sg_gst_9","name":"Singapore GST","rate":"9","applied_to_organization":false});
            if path.ends_with("/customer_tax_assignment/capabilities") {return ResponseTemplate::new(if s.capability{200}else{404}).set_body_json(json!({"supported":true,"protocol_version":1,"apply_taxes_locked":true,"receipt_table_ready":true,"upstream_commit":"32efd35931cca340050c2623d811b14e75d78de9"}));}
            if path.ends_with("/customer_tax_assignments") && req.method=="POST" {
                let body:Value=serde_json::from_slice(&req.body).unwrap();let input=body["customer_tax_assignment"].clone();s.posts.push(input.clone());let id=input["operation_id"].as_str().unwrap().to_owned();
                if let Some(prior)=s.receipts.get(&id){return ResponseTemplate::new(200).set_body_json(json!({"customer_tax_assignment":prior}));}
                let failing=s.fail_post;
                if failing&&!s.commit_before_failure{return ResponseTemplate::new(503)}
                let outcome=if s.customer_taxes.is_empty(){s.customer_taxes=vec![tax.clone()];"applied"}else{"conflict_existing"};
                let mut receipt=input;receipt["outcome"]=json!(outcome);receipt["observed_tax_codes"]=json!(s.customer_taxes.iter().map(|t|t["code"].as_str().unwrap()).collect::<Vec<_>>());receipt["created_at"]=json!("2026-12-04T00:00:00Z");s.receipts.insert(id,receipt.clone());
                return ResponseTemplate::new(if failing{503}else{200}).set_body_json(json!({"customer_tax_assignment":receipt}));
            }
            if path.contains("/customer_tax_assignments/") {let id=path.rsplit('/').next().unwrap();return s.receipts.get(id).map_or(ResponseTemplate::new(404),|r|ResponseTemplate::new(200).set_body_json(json!({"customer_tax_assignment":r})));}
            if path.ends_with("/taxes/sg_gst_9") {return ResponseTemplate::new(200).set_body_json(json!({"tax":tax}));}
            if path.ends_with(&format!("/customers/{customer}"))||path.ends_with("/customers") {
                return ResponseTemplate::new(200).set_body_json(json!({"customer":{"external_id":customer,"lago_id":customer_uuid,"billing_entity_code":"seller_sg","country":s.country,"currency":"USD","timezone":"UTC","taxes":s.customer_taxes}}));
            }
            if path.ends_with(&format!("/subscriptions/{subscription}")){return ResponseTemplate::new(200).set_body_json(json!({"subscription":{"external_id":subscription,"external_customer_id":customer,"plan":{"code":"usage","taxes":s.plan_taxes,"charges":s.charges}}}));}
            if path.ends_with("/billing_entities/seller_sg"){return ResponseTemplate::new(200).set_body_json(json!({"billing_entity":{"code":"seller_sg","country":"SG","eu_tax_management":false,"taxes":s.entity_taxes}}));}
            ResponseTemplate::new(404)
        }).mount(&provider).await;
        let lago = LagoClient::new(provider.uri(), "synthetic-profile-api-key".into()).unwrap();
        let policy = CountryTaxPolicy {
            enabled: true,
            tax_code: Some("sg_gst_9".into()),
            expected_rate_percent: Some("9".parse().unwrap()),
            seller_entity_codes: vec!["seller_sg".into()],
            api_key: zeroize::Zeroizing::new("synthetic-dedicated-key".into()),
            secret: zeroize::Zeroizing::new("synthetic-secret-longer-than-thirty-two-bytes".into()),
        };
        Self {
            db,
            owner,
            wallet,
            lago,
            provider,
            remote,
            policy,
            key,
            actor,
        }
    }
    async fn save(&self, country: Option<&str>) -> BillingProfile {
        profile::save_with_country(
            &self.db,
            &self.owner,
            ProfileUpdate {
                customer_type: BillingCustomerType::Individual,
                legal_name: None,
                registration_number: None,
                tax_id: None,
                address: country.map(|c| BillingAddress {
                    line1: None,
                    line2: None,
                    city: None,
                    state: None,
                    postal_code: None,
                    country: c.into(),
                }),
            },
            &self.actor,
            &self.key,
            true,
        )
        .await
        .unwrap()
    }
    async fn run(&self) {
        country_tax::reconcile_owner(
            &self.db,
            &self.lago,
            &self.owner,
            &self.policy,
            &self.key,
            900,
        )
        .await
        .unwrap();
    }
    async fn state(&self) -> TaxState {
        self.db
            .collection::<TaxState>("billing_country_tax_states")
            .find_one(doc! {"owner_id":&self.owner})
            .await
            .unwrap()
            .unwrap()
    }
    async fn expire_retry(&self) {
        self.db
            .collection::<bson::Document>("billing_lago_customer_claims")
            .update_one(
                doc! {"_id":&self.owner},
                doc! {"$set":{"claim_until":bson::DateTime::from_millis(0)}},
            )
            .await
            .unwrap();
        self.db
            .collection::<bson::Document>("billing_country_tax_states")
            .update_one(
                doc! {"owner_id":&self.owner},
                doc! {"$set":{"next_retry_at":bson::DateTime::from_millis(0)}},
            )
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn country_sg_with_or_without_tax_id_assigns_usage_tax_once() {
    for with_tax_id in [false, true] {
        let f = Fixture::new().await;
        let p = f.save(Some("SG")).await;
        if with_tax_id {
            f.db.collection::<bson::Document>("billing_profiles")
                .update_one(doc! {"_id":&p.id}, doc! {"$set":{"tax_id":"OPTIONAL-GST"}})
                .await
                .unwrap();
        }
        f.run().await;
        let ready = f.state().await;
        assert_eq!(ready.status, Status::Ready);
        assert_eq!(ready.reason, "sg_gst_auto_assigned");
        assert!(ready.pending_operation.is_none());
        assert_eq!(f.remote.lock().unwrap().posts.len(), 1);
        country_tax::require_ready(&f.db, &f.wallet).await.unwrap();
        let tax =
            f.db.collection::<crate::models::billing_tax_profile::BillingTaxProfile>(
                "billing_tax_profiles",
            )
            .find_one(doc! {"owner_id":&f.owner})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            crate::services::billing::taxes::snapshot(&tax, "metric")
                .unwrap()
                .rate_percent,
            "9".parse::<Credits>().unwrap()
        );
        let wallet =
            f.db.collection::<BillingWallet>(BILLING_WALLET)
                .find_one(doc! {"owner_id":&f.owner})
                .await
                .unwrap()
                .unwrap();
        assert!(wallet.tax_generation >= 2);
        f.run().await;
        assert_eq!(f.remote.lock().unwrap().posts.len(), 1);
        assert!(
            f.provider
                .received_requests()
                .await
                .unwrap()
                .iter()
                .filter(|r| r.method == "POST")
                .all(|r| r.url.path().ends_with("/nyxid/customer_tax_assignments")),
            "never stock customer tax replacement"
        );
        f.db.drop().await.unwrap();
    }
}
#[tokio::test]
async fn country_missing_unsupported_and_foreign_never_certify_empty_cache() {
    for mode in ["missing", "unsupported", "foreign", "entity_sg_foreign"] {
        let f = Fixture::new().await;
        f.save(if mode == "missing" {
            None
        } else if mode.contains("foreign") {
            Some("US")
        } else {
            Some("SG")
        })
        .await;
        if mode.contains("foreign") {
            f.remote.lock().unwrap().country = "US".into();
        }
        if mode == "unsupported" {
            f.remote.lock().unwrap().capability = false;
        }
        if mode == "entity_sg_foreign" {
            f.remote.lock().unwrap().entity_taxes =
                vec![json!({"code":"sg_gst_9","name":"SG GST","rate":"9"})];
        }
        f.run().await;
        assert_eq!(
            f.state().await.status,
            match mode {
                "missing" => Status::MissingBillingCountry,
                "unsupported" => Status::TaxAssignmentUnsupported,
                _ => Status::NonSgReviewRequired,
            }
        );
        assert!(matches!(
            country_tax::require_ready(&f.db, &f.wallet).await,
            Err(AppError::BillingProviderUnavailable(_))
        ));
        assert!(f.remote.lock().unwrap().posts.is_empty());
        f.db.drop().await.unwrap();
    }
}
#[tokio::test]
async fn country_preserves_overrides_and_full_but_not_partial_charge_precedence() {
    for mode in [
        "operator",
        "plan",
        "all_charges",
        "partial",
        "qualified_foreign",
    ] {
        let f = Fixture::new().await;
        f.save(Some(if mode == "qualified_foreign" {
            "US"
        } else {
            "SG"
        }))
        .await;
        if mode == "qualified_foreign" {
            f.remote.lock().unwrap().country = "US".into();
        }
        let exemption = json!({"code":"operator_qualified_0","name":"Operator policy","rate":"0"});
        {
            let mut s = f.remote.lock().unwrap();
            match mode {
                "operator" | "qualified_foreign" => s.customer_taxes = vec![exemption.clone()],
                "plan" => s.plan_taxes = vec![exemption.clone()],
                "all_charges" => {
                    s.charges = vec![json!({"billable_metric_code":"metric","taxes":[exemption]})]
                }
                _ => s
                    .charges
                    .push(json!({"billable_metric_code":"other","taxes":[exemption]})),
            }
        }
        f.run().await;
        assert_eq!(f.state().await.status, Status::Ready);
        assert_eq!(
            f.remote.lock().unwrap().posts.len(),
            usize::from(mode == "partial")
        );
        f.db.drop().await.unwrap();
    }
}
#[tokio::test]
async fn country_uncertain_receipt404_retries_identical_operation_and_body() {
    let f = Fixture::new().await;
    f.save(Some("SG")).await;
    f.remote.lock().unwrap().fail_post = true;
    f.run().await;
    let pending = f.state().await;
    assert_eq!(pending.status, Status::ProviderRetryPending);
    let immutable = pending.pending_operation.unwrap();
    f.run().await;
    assert_eq!(
        f.remote.lock().unwrap().posts.len(),
        1,
        "quiet interval forbids resend"
    );
    f.expire_retry().await;
    f.remote.lock().unwrap().fail_post = false;
    f.run().await;
    assert_eq!(f.state().await.status, Status::Ready);
    let calls = f.remote.lock().unwrap().posts.clone();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0], calls[1]);
    assert_eq!(calls[1]["operation_id"], immutable.operation_id);
    f.db.drop().await.unwrap();
}
#[tokio::test]
async fn country_committed_receipt_recovers_then_operator_removal_never_reapplies() {
    let f = Fixture::new().await;
    f.save(Some("SG")).await;
    {
        let mut s = f.remote.lock().unwrap();
        s.fail_post = true;
        s.commit_before_failure = true;
    }
    f.run().await;
    assert!(f.state().await.pending_operation.is_some());
    f.expire_retry().await;
    f.run().await;
    assert_eq!(f.state().await.status, Status::Ready);
    assert_eq!(f.remote.lock().unwrap().posts.len(), 1);
    f.remote.lock().unwrap().customer_taxes.clear();
    f.expire_retry().await;
    f.run().await;
    assert_eq!(f.state().await.status, Status::TaxConfigConflict);
    assert_eq!(f.remote.lock().unwrap().posts.len(), 1);
    f.db.drop().await.unwrap();
}
#[tokio::test]
async fn country_profile_version_country_change_and_first_entry_are_transactional() {
    let f = Fixture::new().await;
    f.save(None).await;
    f.run().await;
    assert_eq!(f.state().await.status, Status::MissingBillingCountry);
    let p = f.save(Some("SG")).await;
    assert_eq!(f.state().await.status, Status::PendingEvaluation);
    f.run().await;
    let before = f.remote.lock().unwrap().reads.len();
    let next = profile::save_with_country(
        &f.db,
        &f.owner,
        ProfileUpdate {
            customer_type: BillingCustomerType::Company,
            legal_name: Some("Changed name only".into()),
            registration_number: None,
            tax_id: None,
            address: p.address,
        },
        &f.actor,
        &f.key,
        true,
    )
    .await
    .unwrap();
    let ready = f.state().await;
    assert_eq!(ready.status, Status::Ready);
    assert_eq!(ready.evaluated_profile_version, next.version);
    assert_eq!(f.remote.lock().unwrap().reads.len(), before);
    f.save(Some("US")).await;
    assert_eq!(f.state().await.status, Status::CountryChangeReviewRequired);
    f.run().await;
    assert_eq!(f.remote.lock().unwrap().posts.len(), 1);
    f.db.drop().await.unwrap();
}
#[tokio::test]
async fn country_and_real_profile_sync_contend_on_same_common_claim() {
    let f = Fixture::new().await;
    f.save(Some("SG")).await;
    let entered = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    let fake = Arc::new(FakeLago {
        profile_safe: Some(true),
        profile_gate: Some((entered.clone(), resume.clone())),
        ..Default::default()
    });
    let (db, owner, wallet) = (f.db.clone(), f.owner.clone(), f.wallet.clone());
    let writer = fake.clone();
    let sync = tokio::spawn(async move {
        profile::sync(&db, writer.as_ref(), None, &owner, Some(&wallet))
            .await
            .unwrap()
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
        .await
        .unwrap();
    f.run().await;
    assert!(f.remote.lock().unwrap().posts.is_empty());
    let active =
        f.db.collection::<bson::Document>("billing_lago_customer_claims")
            .find_one(doc! {"_id":&f.owner})
            .await
            .unwrap()
            .unwrap();
    let token = active.get_str("token").unwrap().to_owned();
    country_tax::claim::release(&f.db, &f.owner, "wrong-token")
        .await
        .unwrap();
    assert_eq!(
        f.db.collection::<bson::Document>("billing_lago_customer_claims")
            .find_one(doc! {"_id":&f.owner})
            .await
            .unwrap()
            .unwrap()
            .get_str("token")
            .unwrap(),
        token
    );
    resume.notify_one();
    sync.await.unwrap();
    f.run().await;
    assert_eq!(f.state().await.status, Status::Ready);
    assert_eq!(f.remote.lock().unwrap().posts.len(), 1);
    f.db.drop().await.unwrap();
}
#[tokio::test]
async fn country_flag_off_has_no_state_provider_calls_or_admission_hold() {
    let mut f = Fixture::new().await;
    f.policy.enabled = false;
    country_tax::reconcile_owner(&f.db, &f.lago, &f.owner, &f.policy, &f.key, 900)
        .await
        .unwrap();
    assert_eq!(
        f.db.collection::<bson::Document>("billing_country_tax_states")
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    assert!(f.provider.received_requests().await.unwrap().is_empty());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn country_repeated_human_edits_cannot_release_verified_country_review() {
    let f = Fixture::new().await;
    f.save(Some("SG")).await;
    f.run().await;
    f.save(Some("US")).await;
    f.save(Some("US")).await;
    assert_eq!(f.state().await.status, Status::CountryChangeReviewRequired);
    assert_eq!(f.state().await.verified_country.as_deref(), Some("SG"));
    f.run().await;
    assert_eq!(f.remote.lock().unwrap().posts.len(), 1);
    assert_eq!(f.state().await.status, Status::CountryChangeReviewRequired);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn country_public_read_is_readonly_and_export_excludes_operation_and_claims() {
    let f = Fixture::new().await;
    f.save(Some("SG")).await;
    f.remote.lock().unwrap().fail_post = true;
    f.run().await;
    let before = f.state().await;
    assert!(before.pending_operation.is_some());
    let mut state = billing_route_state(f.db.clone(), Arc::new(FakeLago::default()), 0);
    state.config.billing_country_tax = f.policy.clone();
    let requests = f.provider.received_requests().await.unwrap().len();
    let response = crate::handlers::billing::get_country_tax(
        State(state),
        crate::test_utils::test_auth_user(&f.owner),
        axum::extract::Query(crate::handlers::billing::ProvisionWalletRequest { owner_id: None }),
    )
    .await
    .unwrap();
    let dto = serde_json::to_value(response.0).unwrap();
    assert_eq!(dto["status"], "provider_retry_pending");
    assert_eq!(dto["country"], "SG");
    assert_eq!(dto["enabled"], true);
    assert_eq!(f.state().await.revision, before.revision);
    assert_eq!(
        f.provider.received_requests().await.unwrap().len(),
        requests,
        "GET cannot trigger provider work"
    );
    let export = crate::services::account_export_service::build_admitted(
        &f.db,
        &f.owner,
        tokio::time::Instant::now(),
    )
    .await
    .unwrap();
    let json = serde_json::to_value(export).unwrap();
    let items = json
        .pointer("/sections/billing/country_tax/items")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["status"], "provider_retry_pending");
    assert_eq!(items[0]["country"], "SG");
    for private in [
        "pending_operation",
        "pending_checkout_id",
        "effective_tax_fingerprint",
        "attempts",
        "next_retry_at",
        "revision",
        "token",
        "claim_until",
    ] {
        assert!(
            items[0].get(private).is_none(),
            "private field leaked: {private}"
        );
    }
    assert!(
        json.pointer("/sections/billing/billing_lago_customer_claims")
            .is_none()
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn country_common_claim_quiet_window_fences_admin_and_profile_writers() {
    let f = Fixture::new().await;
    f.save(Some("SG")).await;
    f.remote.lock().unwrap().fail_post = true;
    f.run().await;
    let before = f.state().await;
    let fake = FakeLago {
        profile_safe: Some(true),
        ..Default::default()
    };
    profile::sync(&f.db, &fake, None, &f.owner, Some(&f.wallet))
        .await
        .unwrap();
    assert!(
        fake.profile_names.lock().unwrap().is_empty(),
        "profile cannot steal country uncertain claim"
    );
    let error = country_tax::reverify(
        &f.db,
        &f.lago,
        &f.owner,
        country_tax::ReverifyCountryTax {
            reason: "Verify pending country assignment".into(),
        },
        country_tax::ReverifyContext {
            actor: &f.actor,
            key: &f.key,
            policy: &f.policy,
            ttl: 900,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(error, AppError::Conflict(_)));
    assert_eq!(f.state().await.revision, before.revision);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn country_admin_reverify_requires_human_admin_audits_policy_and_honors_erasure() {
    let f = Fixture::new().await;
    f.save(Some("SG")).await;
    f.run().await;
    f.save(Some("US")).await;
    {
        let mut s = f.remote.lock().unwrap();
        s.country = "US".into();
        s.customer_taxes =
            vec![json!({"code":"operator_foreign_0","name":"Verified foreign policy","rate":"0"})];
    }
    crate::services::role_service::seed_system_roles(&f.db)
        .await
        .unwrap();
    let role = crate::services::role_service::get_platform_role_ids(&f.db)
        .await
        .unwrap()
        .admin;
    f.db.collection::<bson::Document>("users")
        .update_one(doc! {"_id":&f.owner}, doc! {"$set":{"role_ids":[role]}})
        .await
        .unwrap();
    let mut state = billing_route_state(f.db.clone(), Arc::new(FakeLago::default()), 0);
    state.config.billing_country_tax = f.policy.clone();
    for method in [
        crate::mw::auth::AuthMethod::ApiKey,
        crate::mw::auth::AuthMethod::AccessToken,
    ] {
        let mut auth = crate::test_utils::test_auth_user(&f.owner);
        auth.auth_method = method.clone();
        if method == crate::mw::auth::AuthMethod::AccessToken {
            auth.oauth_client_id = Some("synthetic-client".into());
        }
        let error = crate::handlers::admin_billing::reverify_country_tax(
            State(state.clone()),
            auth,
            axum::extract::Path(f.owner.clone()),
            Json(country_tax::ReverifyCountryTax {
                reason: "Operator verified foreign exemption".into(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(error.status_code(), StatusCode::FORBIDDEN);
    }
    country_tax::reverify(
        &f.db,
        &f.lago,
        &f.owner,
        country_tax::ReverifyCountryTax {
            reason: "Operator verified foreign exemption".into(),
        },
        country_tax::ReverifyContext {
            actor: &f.actor,
            key: &f.key,
            policy: &f.policy,
            ttl: 900,
        },
    )
    .await
    .unwrap();
    assert_eq!(f.state().await.status, Status::Ready);
    assert_eq!(f.state().await.reason, "preserved_qualified_non_sg_policy");
    let audit=f.db.collection::<bson::Document>("audit_log").find_one(doc! {"event_type":"billing_country_tax_reverify_requested","event_data.owner_id":&f.owner}).await.unwrap().unwrap();
    assert_eq!(
        audit
            .get_document("event_data")
            .unwrap()
            .get_str("reason")
            .unwrap(),
        "Operator verified foreign exemption"
    );
    assert!(
        audit.get("entry_hash").is_some(),
        "reverify uses actual chained audit"
    );
    let posts = f.remote.lock().unwrap().posts.len();
    crate::services::personal_erasure_service::accept(&f.db, &f.owner, &f.owner, None)
        .await
        .unwrap();
    assert!(
        country_tax::reverify(
            &f.db,
            &f.lago,
            &f.owner,
            country_tax::ReverifyCountryTax {
                reason: "Cannot resurrect erased owner".into()
            },
            country_tax::ReverifyContext {
                actor: &f.actor,
                key: &f.key,
                policy: &f.policy,
                ttl: 900
            }
        )
        .await
        .is_err()
    );
    assert_eq!(f.remote.lock().unwrap().posts.len(), posts);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn personal_wallet_lifecycle_ready_is_independent_of_country_readiness() {
    let f = Fixture::new().await;
    f.save(None).await;
    f.run().await;
    let before = f.state().await;
    assert_eq!(before.status, Status::MissingBillingCountry);
    crate::services::feature_flag_service::set_platform_override(
        &f.db,
        crate::services::feature_flag_service::BILLING_FLAG_KEY,
        &crate::services::feature_flag_service::FlagTarget::Global,
        true,
        "country-lifecycle-test",
    )
    .await
    .unwrap();
    let fake = Arc::new(FakeLago::default());
    let mut config = test_app_config();
    config.billing_enabled = true;
    config.billing_country_tax = f.policy.clone();
    let billing = BillingService::new_with_lago(f.db.clone(), Arc::new(config), fake.clone());
    let requests = f.provider.received_requests().await.unwrap().len();
    let observed = crate::services::billing::wallet_setup::readiness(&f.db, &billing, &f.owner)
        .await
        .unwrap();
    assert_eq!(observed.status, "ready");
    assert!(observed.wallet.is_some());
    assert!(matches!(
        country_tax::require_ready(&f.db, &f.wallet).await,
        Err(AppError::BillingProviderUnavailable(_))
    ));
    assert!(
        !billing.ensure_wallet(&f.owner).await.unwrap().created,
        "warm wallet lookup retains existing lifecycle identity"
    );
    assert_eq!(f.state().await.revision, before.revision);
    assert_eq!(
        f.provider.received_requests().await.unwrap().len(),
        requests
    );
    assert_eq!(fake.wallet_creates.load(Ordering::SeqCst), 0);
    assert!(fake.profile_names.lock().unwrap().is_empty());
    f.db.drop().await.unwrap();
}
