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
    capability_status: Option<u16>,
    capability_supported: Option<bool>,
    receipt_status: Option<u16>,
    customer_status: Option<u16>,
    seller_country: Option<String>,
    eu_tax_management: bool,
    definition_org_default: bool,
    definition_rate: Option<String>,
    malformed_customer_taxes: bool,
    malformed_plan: bool,
    draft_refresh_pending: bool,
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
            let tax=json!({"code":"sg_gst_9","name":"Singapore GST","rate":s.definition_rate.as_deref().unwrap_or("9"),"applied_to_organization":s.definition_org_default});
            if path.ends_with("/customer_tax_assignment/capabilities") {return ResponseTemplate::new(s.capability_status.unwrap_or(if s.capability{200}else{404})).set_body_json(json!({"supported":s.capability_supported.unwrap_or(true),"protocol_version":1,"apply_taxes_locked":true,"receipt_table_ready":true,"upstream_commit":"32efd35931cca340050c2623d811b14e75d78de9"}));}
            if path.ends_with("/customer_tax_assignments") && req.method=="POST" {
                let body:Value=serde_json::from_slice(&req.body).unwrap();let input=body["customer_tax_assignment"].clone();s.posts.push(input.clone());let id=input["operation_id"].as_str().unwrap().to_owned();
                if let Some(prior)=s.receipts.get(&id){return ResponseTemplate::new(200).set_body_json(json!({"customer_tax_assignment":prior}));}
                let failing=s.fail_post;
                if failing&&!s.commit_before_failure{return ResponseTemplate::new(503)}
                let outcome=if s.customer_taxes.is_empty(){s.customer_taxes=vec![tax.clone()];"applied"}else{"conflict_existing"};
                let mut receipt=input;receipt["outcome"]=json!(outcome);receipt["observed_tax_codes"]=json!(s.customer_taxes.iter().map(|t|t["code"].as_str().unwrap()).collect::<Vec<_>>());receipt["created_at"]=json!("2026-12-04T00:00:00Z");s.receipts.insert(id,receipt.clone());
                return ResponseTemplate::new(if failing{503}else{200}).set_body_json(json!({"customer_tax_assignment":receipt}));
            }
            if path.contains("/customer_tax_assignments/") {
                if let Some(status)=s.receipt_status {return ResponseTemplate::new(status);}
                let id=path.rsplit('/').next().unwrap();
                return s.receipts.get(id).filter(|r|req.url.query_pairs().any(|(k,v)|k=="customer_external_id"&&Some(v.as_ref())==r["customer_external_id"].as_str()))
                    .map_or(ResponseTemplate::new(404),|r|ResponseTemplate::new(200).set_body_json(json!({"customer_tax_assignment":r,"draft_refresh_pending":s.draft_refresh_pending})));
            }
            if path.ends_with("/current_usage") {return ResponseTemplate::new(200).set_body_json(json!({"customer_usage":{
                "currency":"USD","from_datetime":"2026-12-01T00:00:00Z","to_datetime":"2026-12-31T23:59:59Z",
                "amount_cents":100,"taxes_amount_cents":9,"total_amount_cents":109,
                "charges_usage":[{"billable_metric":{"code":"metric","name":"Fixture requests"},"amount_cents":100,"units":"1","charge":{}}]
            }}));}
            if path.ends_with("/taxes/sg_gst_new") {return ResponseTemplate::new(200).set_body_json(json!({"tax":{"code":"sg_gst_new","name":"Changed configured GST","rate":"9","applied_to_organization":false}}));}
            if path.ends_with("/taxes/sg_gst_9") {return ResponseTemplate::new(200).set_body_json(json!({"tax":tax}));}
            if path.ends_with(&format!("/customers/{customer}"))||path.ends_with("/customers") {
                if let Some(status)=s.customer_status {return ResponseTemplate::new(status);}
                return ResponseTemplate::new(200).set_body_json(json!({"customer":{"external_id":customer,"lago_id":customer_uuid,"billing_entity_code":"seller_sg","country":s.country,"currency":"USD","timezone":"UTC","taxes":if s.malformed_customer_taxes {json!("malformed")}else{json!(s.customer_taxes)}}}));
            }
            if path.ends_with(&format!("/subscriptions/{}",urlencoding::encode(&subscription))){return ResponseTemplate::new(200).set_body_json(json!({"subscription":{"external_id":subscription,"external_customer_id":customer,"plan":{"code":"usage","taxes":s.plan_taxes,"charges":if s.malformed_plan {json!("malformed")}else{json!(s.charges)}}}}));}
            if path.ends_with("/billing_entities/seller_sg"){return ResponseTemplate::new(200).set_body_json(json!({"billing_entity":{"code":"seller_sg","country":s.seller_country.as_deref().unwrap_or("SG"),"eu_tax_management":s.eu_tax_management,"taxes":s.entity_taxes}}));}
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
    // Strict success only. A handled assignment503 persists pending state and
    // returns Ok; deliberate provider READ failures use explicit error asserts.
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
    async fn audit_count(&self) -> u64 {
        self.db.collection::<bson::Document>("audit_log").count_documents(doc! {"event_type":"billing_country_tax_readiness_updated","event_data.owner_id":&self.owner}).await.unwrap()
    }
    async fn claim_released(&self) {
        let row = self
            .db
            .collection::<bson::Document>("billing_lago_customer_claims")
            .find_one(doc! {"_id":&self.owner})
            .await
            .unwrap()
            .unwrap();
        assert!(
            row.get("token").is_none_or(|v| v == &bson::Bson::Null),
            "read-only claim leaked: {row:?}"
        );
    }
    async fn reverify(&self) -> AppResult<()> {
        country_tax::reverify(
            &self.db,
            &self.lago,
            &self.owner,
            country_tax::ReverifyCountryTax {
                reason: "Operator verified current country tax baseline".into(),
            },
            country_tax::ReverifyContext {
                actor: &self.actor,
                key: &self.key,
                policy: &self.policy,
                ttl: 900,
            },
        )
        .await
    }
    async fn hold(&self, status: Status) {
        self.db.collection::<bson::Document>("billing_country_tax_states").update_one(doc! {"owner_id":&self.owner},doc! {"$set":{"status":bson::to_bson(&status).unwrap(),"reason":"fixture_review_hold","next_retry_at":null}}).await.unwrap();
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
        let subscription_path = format!(
            "/api/v1/subscriptions/{}",
            urlencoding::encode(f.wallet.lago_subscription_id.as_deref().unwrap())
        );
        let requests = f.provider.received_requests().await.unwrap();
        assert!(
            requests
                .iter()
                .any(|request| request.method == "GET" && request.url.path() == subscription_path),
            "the real escaped subscription read must reach the fixture"
        );
        assert!(subscription_path.contains("%3A"));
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

#[tokio::test]
async fn country_routes_use_actual_public_and_admin_router_paths() {
    let f = Fixture::new().await;
    f.save(None).await;
    f.run().await;
    crate::services::feature_flag_service::set_platform_override(
        &f.db,
        crate::services::feature_flag_service::BILLING_FLAG_KEY,
        &crate::services::feature_flag_service::FlagTarget::Global,
        true,
        "country-router-test",
    )
    .await
    .unwrap();
    crate::services::role_service::seed_system_roles(&f.db)
        .await
        .unwrap();
    let admin = crate::services::role_service::get_platform_role_ids(&f.db)
        .await
        .unwrap()
        .admin;
    f.db.collection::<bson::Document>("users")
        .update_one(doc! {"_id":&f.owner}, doc! {"$set":{"role_ids":[admin]}})
        .await
        .unwrap();
    let mut state = billing_route_state(f.db.clone(), Arc::new(FakeLago::default()), 0);
    state.config.billing_country_tax = f.policy.clone();
    let token = route_access_token(&state, &f.owner);
    let (public, private) = crate::routes::build_router_with_state(state.clone());
    let app = public.merge(private).with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = reqwest::Client::new();
    let response = client
        .get(format!("http://{address}/api/v1/billing/country-tax"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let dto: Value = response.json().await.unwrap();
    assert_eq!(dto["owner_id"], f.owner);
    assert_eq!(dto["status"], "missing_billing_country");
    let wrong = client
        .get(format!(
            "http://{address}/api/v1/billing/billing/country-tax"
        ))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), reqwest::StatusCode::NOT_FOUND);
    let response = client
        .post(format!(
            "http://{address}/api/v1/admin/billing/country-tax/{}/reverify",
            f.owner
        ))
        .bearer_auth(&token)
        .json(&json!({"reason":"Verify missing country without inventing readiness"}))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body = response.text().await.unwrap();
    assert_eq!(status, reqwest::StatusCode::NO_CONTENT, "{body}");
    let profile = client
        .get(format!("http://{address}/api/v1/billing/profile"))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(
        profile.status(),
        reqwest::StatusCode::OK,
        "Invoice Details stays accessible during country refusal"
    );
    assert_eq!(f.state().await.status, Status::MissingBillingCountry);
    // Exercise the actual router's read-only admin failure path and existing
    // AppError response serialization, including its public Display prefix.
    f.save(Some("SG")).await;
    f.run().await;
    f.hold(Status::TaxConfigConflict).await;
    f.db.collection::<bson::Document>(BILLING_WALLET)
        .update_one(
            doc! {"owner_id":&f.owner},
            doc! {"$set":{"lago_subscription_id":null}},
        )
        .await
        .unwrap();
    let refused = client
        .post(format!(
            "http://{address}/api/v1/admin/billing/country-tax/{}/reverify",
            f.owner
        ))
        .bearer_auth(&token)
        .json(&json!({"reason":"Verify actual public provider-error contract"}))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), reqwest::StatusCode::PAYMENT_REQUIRED);
    let error: Value = refused.json().await.unwrap();
    assert_eq!(error["error"], "billing_provider_unavailable");
    assert_eq!(error["error_code"], 11302);
    assert_eq!(
        error["message"],
        "Billing provider unavailable: Billing country tax readiness requires verification"
    );
    assert_eq!(f.state().await.status, Status::TaxConfigConflict);
    f.claim_released().await;
    server.abort();
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn country_delayed_applied_receipt_retains_sg_provenance_after_country_change() {
    let f = Fixture::new().await;
    f.save(Some("SG")).await;
    {
        let mut s = f.remote.lock().unwrap();
        s.fail_post = true;
        s.commit_before_failure = true;
    }
    f.run().await;
    f.save(Some("US")).await;
    f.remote.lock().unwrap().country = "US".into();
    f.expire_retry().await;
    f.run().await;
    let held = f.state().await;
    assert_eq!(held.status, Status::TaxConfigConflict);
    assert_eq!(held.managed_country.as_deref(), Some("SG"));
    assert_eq!(held.managed_tax_code.as_deref(), Some("sg_gst_9"));
    assert!(held.pending_operation.is_none());
    assert!(matches!(f.reverify().await, Err(AppError::Conflict(_))));
    f.claim_released().await;
    assert_eq!(f.state().await.status, Status::TaxConfigConflict);
    assert_eq!(f.remote.lock().unwrap().posts.len(), 1);
    f.remote.lock().unwrap().customer_taxes =
        vec![json!({"code":"operator_us_0","rate":"0","name":"Qualified foreign policy"})];
    f.reverify().await.unwrap();
    assert_eq!(f.state().await.status, Status::Ready);
    assert_eq!(f.remote.lock().unwrap().posts.len(), 1);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn country_definitive_receipt_config_drift_is_terminal_with_managed_provenance() {
    for config_change in ["seller_country", "expected_rate"] {
        let mut f = Fixture::new().await;
        f.save(Some("SG")).await;
        {
            let mut s = f.remote.lock().unwrap();
            s.fail_post = true;
            s.commit_before_failure = true;
        }
        f.run().await;
        if config_change == "seller_country" {
            f.remote.lock().unwrap().seller_country = Some("US".into());
        } else {
            f.policy.expected_rate_percent = Some("10".parse().unwrap());
        }
        f.expire_retry().await;
        f.run().await;
        let held = f.state().await;
        assert_eq!(held.status, Status::TaxConfigConflict);
        assert!(held.pending_operation.is_none());
        assert_eq!(held.managed_country.as_deref(), Some("SG"));
        assert_eq!(held.managed_tax_code.as_deref(), Some("sg_gst_9"));
        let requests = f.remote.lock().unwrap().reads.len();
        f.expire_retry().await;
        f.run().await;
        assert_eq!(
            f.remote.lock().unwrap().reads.len(),
            requests,
            "terminal conflict cannot become a provider retry loop"
        );
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn country_every_admin_hold_precedes_pending_receipt_and_provider_work() {
    for status in [
        Status::CountryChangeReviewRequired,
        Status::TaxConfigConflict,
        Status::EuAutoTaxGuardHeld,
    ] {
        let f = Fixture::new().await;
        f.save(Some("SG")).await;
        f.remote.lock().unwrap().fail_post = true;
        f.run().await;
        f.hold(status).await;
        f.save(None).await;
        f.expire_retry().await;
        f.remote.lock().unwrap().receipt_status = Some(503);
        let before = f.state().await;
        let requests = f.remote.lock().unwrap().reads.len();
        f.run().await;
        let after = f.state().await;
        assert_eq!(after.status, status);
        assert_eq!(after.pending_operation, before.pending_operation);
        assert_eq!(after.managed_tax_code, before.managed_tax_code);
        assert_eq!(f.remote.lock().unwrap().reads.len(), requests);
        f.claim_released().await;
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn country_ready_read_failure_keeps_ready_without_quiet_claim_or_noop_audit() {
    let f = Fixture::new().await;
    f.save(Some("SG")).await;
    f.run().await;
    let before = f.state().await;
    let audits = f.audit_count().await;
    f.expire_retry().await;
    f.remote.lock().unwrap().customer_status = Some(503);
    assert!(matches!(
        country_tax::reconcile_owner(&f.db, &f.lago, &f.owner, &f.policy, &f.key, 900).await,
        Err(AppError::BillingProviderUnavailable(_))
    ));
    let after = f.state().await;
    assert_eq!(after.status, Status::Ready);
    assert_eq!(after.revision, before.revision);
    assert_eq!(
        after.effective_tax_fingerprint,
        before.effective_tax_fingerprint
    );
    assert_eq!(f.audit_count().await, audits);
    f.claim_released().await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn country_admin404_changed_qualified_context_keeps_operation_then_recognizes_late_receipt() {
    let f = Fixture::new().await;
    f.save(Some("SG")).await;
    f.remote.lock().unwrap().fail_post = true;
    f.run().await;
    let op = f.state().await.pending_operation.unwrap();
    f.save(Some("US")).await;
    {
        let mut s = f.remote.lock().unwrap();
        s.country = "US".into();
        s.customer_taxes =
            vec![json!({"code":"operator_us_0","name":"Qualified foreign policy","rate":"0"})];
    }
    f.expire_retry().await;
    f.run().await;
    assert_eq!(f.state().await.status, Status::TaxConfigConflict);
    let before = f.state().await;
    for _ in 0..2 {
        let error = f.reverify().await.unwrap_err();
        assert!(
            matches!(error,AppError::Conflict(ref reason) if reason.contains("Pending operation"))
        );
        let after = f.state().await;
        assert_eq!(after.pending_operation, Some(op.clone()));
        assert_eq!(after.status, before.status);
        assert_eq!(after.managed_tax_code, before.managed_tax_code);
        f.claim_released().await;
    }
    // A late original commit remains bound to the immutable request even after
    //404 plus quiet expiry and an independently qualified replacement readback.
    {
        let mut s = f.remote.lock().unwrap();
        let mut receipt = serde_json::to_value(&op).unwrap();
        receipt["outcome"] = json!("applied");
        receipt["observed_tax_codes"] = json!(["sg_gst_9"]);
        receipt["created_at"] = json!("2026-12-04T00:00:00Z");
        s.receipts.insert(op.operation_id.clone(), receipt);
        s.customer_taxes = vec![json!({"code":"sg_gst_9","name":"SG GST","rate":"9"})];
    }
    assert!(matches!(f.reverify().await, Err(AppError::Conflict(_))));
    let after = f.state().await;
    assert!(after.pending_operation.is_none());
    assert_eq!(after.managed_country.as_deref(), Some("SG"));
    assert_eq!(after.managed_tax_code.as_deref(), Some("sg_gst_9"));
    assert_eq!(after.status, Status::TaxConfigConflict);
    f.claim_released().await;
    f.remote.lock().unwrap().customer_taxes =
        vec![json!({"code":"operator_us_0","name":"Qualified foreign policy","rate":"0"})];
    f.reverify().await.unwrap();
    assert_eq!(f.state().await.status, Status::Ready);
    assert_eq!(
        f.remote.lock().unwrap().posts.len(),
        1,
        "no new operation or re-assignment on404 or late receipt"
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn country_applied_pending_draft_refresh_preserves_operation_and_provenance_on_hold() {
    let f = Fixture::new().await;
    f.save(Some("SG")).await;
    {
        let mut s = f.remote.lock().unwrap();
        s.fail_post = true;
        s.commit_before_failure = true;
        s.draft_refresh_pending = true;
    }
    f.run().await;
    let op = f.state().await.pending_operation.unwrap();
    f.save(Some("US")).await;
    f.remote.lock().unwrap().country = "US".into();
    f.expire_retry().await;
    f.run().await;
    let held = f.state().await;
    assert_eq!(held.status, Status::TaxConfigConflict);
    assert_eq!(held.pending_operation, Some(op.clone()));
    assert_eq!(held.managed_country.as_deref(), Some("SG"));
    assert!(matches!(f.reverify().await, Err(AppError::Conflict(_))));
    f.claim_released().await;
    assert_eq!(f.state().await.pending_operation, Some(op));
    assert_eq!(f.state().await.status, Status::TaxConfigConflict);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn country_capability_unsupported_and_transient_errors_have_distinct_readiness() {
    for (status, supported, expected) in [
        (503, false, Status::TaxAssignmentUnsupported),
        (502, true, Status::ProviderRetryPending),
        (503, true, Status::ProviderRetryPending),
        (404, true, Status::TaxAssignmentUnsupported),
    ] {
        let f = Fixture::new().await;
        f.save(Some("SG")).await;
        {
            let mut s = f.remote.lock().unwrap();
            s.capability_status = Some(status);
            s.capability_supported = Some(supported);
        }
        let result =
            country_tax::reconcile_owner(&f.db, &f.lago, &f.owner, &f.policy, &f.key, 900).await;
        assert_eq!(f.state().await.status, expected);
        if expected == Status::ProviderRetryPending {
            assert!(matches!(
                result,
                Err(AppError::BillingProviderUnavailable(_))
            ));
        } else {
            result.unwrap();
        }
        assert!(f.remote.lock().unwrap().posts.is_empty());
        assert!(f.state().await.pending_operation.is_none());
        f.claim_released().await;
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn country_org_default_definition_refuses_before_any_write_ahead_or_post() {
    let f = Fixture::new().await;
    f.save(Some("SG")).await;
    f.remote.lock().unwrap().definition_org_default = true;
    f.run().await;
    assert_eq!(f.state().await.status, Status::TaxConfigConflict);
    assert!(f.state().await.pending_operation.is_none());
    assert!(f.remote.lock().unwrap().posts.is_empty());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn country_managed_rate_drift_holds_until_provider_policy_is_corrected() {
    let f = Fixture::new().await;
    f.save(Some("SG")).await;
    f.run().await;
    f.remote.lock().unwrap().customer_taxes[0]["rate"] = json!("10");
    f.expire_retry().await;
    f.run().await;
    assert_eq!(f.state().await.status, Status::TaxConfigConflict);
    assert_eq!(
        f.state().await.managed_tax_code.as_deref(),
        Some("sg_gst_9")
    );
    assert!(matches!(f.reverify().await, Err(AppError::Conflict(_))));
    f.claim_released().await;
    assert_eq!(f.remote.lock().unwrap().posts.len(), 1);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn country_admin_reverify_accepts_qualified_sg_entity_default_without_assignment() {
    let f = Fixture::new().await;
    f.save(Some("SG")).await;
    f.run().await;
    f.remote.lock().unwrap().customer_taxes.clear();
    f.expire_retry().await;
    f.run().await;
    assert_eq!(f.state().await.status, Status::TaxConfigConflict);
    f.remote.lock().unwrap().entity_taxes =
        vec![json!({"code":"sg_gst_9","name":"SG GST","rate":"9"})];
    f.reverify().await.unwrap();
    assert_eq!(f.state().await.status, Status::Ready);
    assert_eq!(
        f.state().await.reason,
        "sg_entity_default_already_effective"
    );
    assert!(f.state().await.managed_tax_code.is_none());
    assert_eq!(f.remote.lock().unwrap().posts.len(), 1);
    f.claim_released().await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn country_admin_read_error_paths_always_release_common_claim() {
    for mode in [
        "subscription",
        "transport",
        "customer_tax_shape",
        "plan_shape",
        "receipt_transport",
    ] {
        let f = Fixture::new().await;
        f.save(Some("SG")).await;
        if mode == "receipt_transport" {
            f.remote.lock().unwrap().fail_post = true;
            f.run().await;
            f.expire_retry().await;
            f.hold(Status::TaxConfigConflict).await;
            f.remote.lock().unwrap().receipt_status = Some(503);
        } else {
            f.run().await;
            f.hold(Status::TaxConfigConflict).await;
        }
        match mode {
            "subscription" => {
                f.db.collection::<bson::Document>(BILLING_WALLET)
                    .update_one(
                        doc! {"owner_id":&f.owner},
                        doc! {"$set":{"lago_subscription_id":null}},
                    )
                    .await
                    .unwrap();
            }
            "transport" => f.remote.lock().unwrap().customer_status = Some(503),
            "customer_tax_shape" => f.remote.lock().unwrap().malformed_customer_taxes = true,
            "plan_shape" => {
                let mut remote = f.remote.lock().unwrap();
                remote.customer_taxes.clear();
                remote.malformed_plan = true;
            }
            _ => {}
        }
        for _ in 0..2 {
            let error = f.reverify().await.unwrap_err();
            if matches!(mode, "customer_tax_shape" | "plan_shape") {
                // Malformed policy is a failed qualified baseline, not a
                // transport failure. Require its exact controlled refusal.
                assert!(
                    matches!(error, AppError::Conflict(ref reason)
                    if reason == "Verify or correct the provider tax policy before reverify"),
                    "{mode}: {error:?}"
                );
            } else {
                assert!(
                    matches!(error, AppError::BillingProviderUnavailable(_)),
                    "{mode} must return the intended provider read error, not leaked claim contention: {error:?}"
                );
            }
            f.claim_released().await;
            assert_eq!(f.state().await.status, Status::TaxConfigConflict);
        }
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn country_due_queue_prioritizes_actionable_rows_over_large_inactive_and_ready_prefixes() {
    for actionable in [Status::PendingEvaluation, Status::ProviderRetryPending] {
        let f = Fixture::new().await;
        f.save(Some("SG")).await;
        let template = f.state().await;
        let mut rows = Vec::new();
        for (tier, status) in [
            Status::MissingBillingCountry,
            Status::NonSgReviewRequired,
            Status::Ready,
        ]
        .into_iter()
        .enumerate()
        {
            for index in 0..65 {
                let mut row = template.clone();
                row.id = format!("0000-{tier}-{index:03}");
                row.owner_id = format!("inactive-{tier}-{index:03}");
                row.status = status;
                row.reason = "queue_fixture".into();
                // All sort before the actionable row in the old mixed queue.
                row.next_retry_at = Some(chrono::DateTime::<Utc>::UNIX_EPOCH);
                rows.push(row);
            }
        }
        f.db.collection::<TaxState>("billing_country_tax_states")
            .insert_many(&rows)
            .await
            .unwrap();
        f.db.collection::<bson::Document>("billing_country_tax_states")
            .update_one(
                doc! {"owner_id":&f.owner},
                doc! {"$set":{"status":bson::to_bson(&actionable).unwrap(),"next_retry_at":null}},
            )
            .await
            .unwrap();
        country_tax::reconcile_due(&f.db, &f.lago, &f.policy, &f.key, 900)
            .await
            .unwrap();
        assert_eq!(
            f.state().await.status,
            Status::Ready,
            "actionable {actionable:?} starved behind 195 rows"
        );
        assert_eq!(f.remote.lock().unwrap().posts.len(), 1);
        assert_eq!(
            f.db.collection::<TaxState>("billing_country_tax_states")
                .count_documents(doc! {"reason":"queue_fixture"})
                .await
                .unwrap(),
            195
        );
        f.claim_released().await;
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn country_periodic_ready_and_excluded_rows_emit_no_noop_audits_or_revisions() {
    let f = Fixture::new().await;
    f.save(Some("SG")).await;
    f.run().await;
    let before = f.state().await;
    let audits = f.audit_count().await;
    for status in [Status::MissingBillingCountry, Status::NonSgReviewRequired] {
        let mut row = before.clone();
        row.id = Uuid::new_v4().to_string();
        row.owner_id = Uuid::new_v4().to_string();
        row.status = status;
        row.reason = "excluded_noop_fixture".into();
        row.next_retry_at = Some(chrono::DateTime::<Utc>::UNIX_EPOCH);
        f.db.collection::<TaxState>("billing_country_tax_states")
            .insert_one(row)
            .await
            .unwrap();
    }
    for _ in 0..2 {
        f.expire_retry().await;
        let reads = f.remote.lock().unwrap().reads.len();
        assert_eq!(
            country_tax::reconcile_due(&f.db, &f.lago, &f.policy, &f.key, 900)
                .await
                .unwrap(),
            1
        );
        assert!(
            f.remote.lock().unwrap().reads.len() > reads,
            "Ready must still verify live provider policy"
        );
        let after = f.state().await;
        assert_eq!(after.status, Status::Ready);
        assert_eq!(after.reason, before.reason);
        assert_eq!(after.revision, before.revision);
        assert_eq!(
            after.effective_tax_fingerprint,
            before.effective_tax_fingerprint
        );
        assert!(after.next_retry_at.unwrap() >= Utc::now() + Duration::seconds(895));
        assert_eq!(f.audit_count().await, audits);
        assert_eq!(
            f.db.collection::<TaxState>("billing_country_tax_states")
                .count_documents(doc! {"reason":"excluded_noop_fixture","revision":before.revision})
                .await
                .unwrap(),
            2
        );
        f.claim_released().await;
    }
    assert_eq!(f.remote.lock().unwrap().posts.len(), 1);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn country_concurrent_human_hold_wins_over_read_only_provider_error() {
    let f = Fixture::new().await;
    f.save(Some("SG")).await;
    f.run().await;
    f.expire_retry().await;
    let entered = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    let on_enter = entered.clone();
    let on_resume = resume.clone();
    let app = Router::new().fallback(move || {
        let entered = on_enter.clone();
        let resume = on_resume.clone();
        async move {
            entered.notify_one();
            resume.notified().await;
            StatusCode::SERVICE_UNAVAILABLE
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let gated = LagoClient::new(
        format!("http://{address}"),
        "synthetic-read-only-key".into(),
    )
    .unwrap();
    let (result, ()) = tokio::join!(
        country_tax::reconcile_owner(&f.db, &gated, &f.owner, &f.policy, &f.key, 900),
        async {
            tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
                .await
                .unwrap();
            f.save(Some("US")).await;
            assert_eq!(f.state().await.status, Status::CountryChangeReviewRequired);
            resume.notify_one();
        }
    );
    assert!(matches!(
        result,
        Err(AppError::BillingProviderUnavailable(_))
    ));
    let held = f.state().await;
    assert_eq!(held.status, Status::CountryChangeReviewRequired);
    assert_eq!(held.country.as_deref(), Some("US"));
    assert_eq!(held.managed_country.as_deref(), Some("SG"));
    f.claim_released().await;
    server.abort();
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn country_definitive_receipt_readback_error_keeps_provenance_without_quiet_lock() {
    let f = Fixture::new().await;
    f.save(Some("SG")).await;
    {
        let mut s = f.remote.lock().unwrap();
        s.fail_post = true;
        s.commit_before_failure = true;
    }
    f.run().await;
    let op = f.state().await.pending_operation.unwrap();
    f.expire_retry().await;
    f.remote.lock().unwrap().customer_status = Some(503);
    assert!(matches!(
        country_tax::reconcile_owner(&f.db, &f.lago, &f.owner, &f.policy, &f.key, 900).await,
        Err(AppError::BillingProviderUnavailable(_))
    ));
    let after = f.state().await;
    assert_eq!(after.status, Status::ProviderRetryPending);
    assert_eq!(after.pending_operation, Some(op.clone()));
    assert_eq!(after.managed_country.as_deref(), Some("SG"));
    assert_eq!(after.managed_tax_code.as_deref(), Some("sg_gst_9"));
    f.claim_released().await;
    // A later acquisition (or process restart) must retain the durable
    // matching-receipt knowledge even if receipt GET itself is now unavailable.
    f.remote.lock().unwrap().receipt_status = Some(503);
    f.expire_retry().await;
    assert!(matches!(
        country_tax::reconcile_owner(&f.db, &f.lago, &f.owner, &f.policy, &f.key, 900).await,
        Err(AppError::BillingProviderUnavailable(_))
    ));
    let repeated = f.state().await;
    assert_eq!(repeated.pending_operation, Some(op));
    assert_eq!(repeated.managed_country.as_deref(), Some("SG"));
    assert!(repeated.next_retry_at.unwrap() < Utc::now() + Duration::seconds(70));
    f.claim_released().await;
    {
        let mut remote = f.remote.lock().unwrap();
        remote.customer_status = None;
        remote.receipt_status = None;
    }
    f.expire_retry().await;
    f.run().await;
    assert_eq!(f.state().await.status, Status::Ready);
    assert_eq!(f.remote.lock().unwrap().posts.len(), 1);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn country_committed_refresh_replay_error_has_no_new_uncertain_tax_write_fence() {
    let f = Fixture::new().await;
    f.save(Some("SG")).await;
    {
        let mut s = f.remote.lock().unwrap();
        s.fail_post = true;
        s.commit_before_failure = true;
        s.draft_refresh_pending = true;
    }
    f.run().await;
    let op = f.state().await.pending_operation.unwrap();
    f.expire_retry().await;
    Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path(
            "/api/v1/nyxid/customer_tax_assignments",
        ))
        .respond_with(ResponseTemplate::new(503))
        .with_priority(1)
        .mount(&f.provider)
        .await;
    f.run().await;
    let after = f.state().await;
    assert_eq!(after.status, Status::ProviderRetryPending);
    assert_eq!(after.pending_operation, Some(op));
    assert_eq!(after.managed_country.as_deref(), Some("SG"));
    assert_eq!(after.managed_tax_code.as_deref(), Some("sg_gst_9"));
    assert!(after.next_retry_at.unwrap() < Utc::now() + Duration::seconds(70));
    f.claim_released().await;
    let requests = f.provider.received_requests().await.unwrap();
    assert_eq!(
        requests.iter().filter(|r| r.method == "POST").count(),
        2,
        "unknown original write and exactly one committed refresh replay"
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn country_admin404_same_eligible_context_replays_only_original_operation() {
    let f = Fixture::new().await;
    f.save(Some("SG")).await;
    f.remote.lock().unwrap().fail_post = true;
    f.run().await;
    let op = f.state().await.pending_operation.unwrap();
    f.expire_retry().await;
    f.hold(Status::TaxConfigConflict).await;
    f.remote.lock().unwrap().fail_post = false;
    f.reverify().await.unwrap();
    let after = f.state().await;
    assert_eq!(after.status, Status::Ready);
    assert!(after.pending_operation.is_none());
    assert_eq!(after.managed_country.as_deref(), Some("SG"));
    {
        let remote = f.remote.lock().unwrap();
        assert_eq!(remote.posts.len(), 2);
        assert_eq!(remote.posts[0], serde_json::to_value(&op).unwrap());
        assert_eq!(
            remote.posts[1], remote.posts[0],
            "admin404 must preserve exact ID and body"
        );
    }
    f.claim_released().await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn country_cold_owner_transient_failure_persists_retry_and_due_converges() {
    for failure in ["tax_config", "capability"] {
        let f = Fixture::new().await;
        // Real flag-off profile writer models a pre-rollout owner: no country
        // state has ever been created, while profile and wallet are legitimate.
        profile::save(
            &f.db,
            &f.owner,
            ProfileUpdate {
                customer_type: BillingCustomerType::Individual,
                legal_name: None,
                registration_number: None,
                tax_id: None,
                address: Some(BillingAddress {
                    line1: None,
                    line2: None,
                    city: None,
                    state: None,
                    postal_code: None,
                    country: "SG".into(),
                }),
            },
            &f.actor,
            &f.key,
        )
        .await
        .unwrap();
        assert_eq!(
            f.db.collection::<TaxState>("billing_country_tax_states")
                .count_documents(doc! {"owner_id":&f.owner})
                .await
                .unwrap(),
            0
        );
        if failure == "tax_config" {
            f.remote.lock().unwrap().customer_status = Some(503);
        } else {
            f.remote.lock().unwrap().capability_status = Some(503);
        }
        assert!(matches!(
            country_tax::reconcile_owner(&f.db, &f.lago, &f.owner, &f.policy, &f.key, 900).await,
            Err(AppError::BillingProviderUnavailable(_))
        ));
        let retry = f.state().await;
        assert_eq!(retry.status, Status::ProviderRetryPending);
        assert_eq!(retry.revision, 1);
        assert!(retry.next_retry_at.is_some());
        assert!(retry.pending_operation.is_none());
        f.claim_released().await;
        {
            let mut remote = f.remote.lock().unwrap();
            remote.customer_status = None;
            remote.capability_status = None;
        }
        f.expire_retry().await;
        assert_eq!(
            country_tax::reconcile_due(&f.db, &f.lago, &f.policy, &f.key, 900)
                .await
                .unwrap(),
            1
        );
        assert_eq!(f.state().await.status, Status::Ready);
        assert_eq!(f.remote.lock().unwrap().posts.len(), 1);
        f.claim_released().await;
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn country_receipt404_replay_refuses_policy_drift_and_full_coverage_in_both_paths() {
    for change in [
        "tax_code",
        "tax_rate",
        "plan_coverage",
        "all_charge_coverage",
    ] {
        for path in ["ordinary", "admin"] {
            let mut f = Fixture::new().await;
            f.save(Some("SG")).await;
            f.remote.lock().unwrap().fail_post = true;
            f.run().await;
            let op = f.state().await.pending_operation.unwrap();
            f.expire_retry().await;
            match change {
                "tax_code" => f.policy.tax_code = Some("sg_gst_new".into()),
                "tax_rate" => {
                    f.policy.expected_rate_percent = Some("10".parse().unwrap());
                    f.remote.lock().unwrap().definition_rate = Some("10".into());
                }
                "plan_coverage" => {
                    f.remote.lock().unwrap().plan_taxes =
                        vec![json!({"code":"operator_plan_0","name":"Full plan policy","rate":"0"})]
                }
                "all_charge_coverage" => {
                    f.remote.lock().unwrap().charges = vec![
                        json!({"billable_metric_code":"metric","taxes":[{"code":"operator_charge_0","name":"Full charge policy","rate":"0"}]}),
                    ]
                }
                _ => unreachable!(),
            }
            f.remote.lock().unwrap().fail_post = false;
            if path == "admin" {
                f.hold(Status::TaxConfigConflict).await;
                let error = f.reverify().await.unwrap_err();
                assert!(
                    matches!(error,AppError::Conflict(ref reason) if reason.contains("pending_operation_receipt_not_definitive")),
                    "{change}: {error:?}"
                );
            } else {
                f.run().await;
            }
            let held = f.state().await;
            assert_eq!(held.status, Status::TaxConfigConflict, "{change}/{path}");
            assert_eq!(held.pending_operation, Some(op.clone()));
            assert!(held.managed_country.is_none());
            let requests = f.provider.received_requests().await.unwrap();
            assert_eq!(
                requests.iter().filter(|r| r.method == "POST").count(),
                1,
                "{change}/{path}: no second POST is eligible"
            );
            assert_eq!(
                f.remote.lock().unwrap().posts,
                vec![serde_json::to_value(op).unwrap()]
            );
            f.claim_released().await;
            f.db.drop().await.unwrap();
        }
    }
}

#[tokio::test]
async fn country_managed_country_change_holds_in_profile_transaction_before_ready() {
    for country in [None, Some("US")] {
        let f = Fixture::new().await;
        f.save(Some("SG")).await;
        {
            let mut remote = f.remote.lock().unwrap();
            remote.fail_post = true;
            remote.commit_before_failure = true;
        }
        f.run().await;
        f.expire_retry().await;
        f.remote.lock().unwrap().customer_status = Some(503);
        assert!(matches!(
            country_tax::reconcile_owner(&f.db, &f.lago, &f.owner, &f.policy, &f.key, 900).await,
            Err(AppError::BillingProviderUnavailable(_))
        ));
        let before = f.state().await;
        assert_eq!(before.status, Status::ProviderRetryPending);
        assert!(
            before.verified_country.is_none(),
            "fixture must never have reached Ready"
        );
        assert_eq!(before.managed_country.as_deref(), Some("SG"));
        assert!(before.pending_operation.is_some());
        let requests = f.remote.lock().unwrap().reads.len();
        for _ in 0..2 {
            f.save(country).await;
            let after = f.state().await;
            assert_eq!(after.status, Status::CountryChangeReviewRequired);
            assert_eq!(after.country.as_deref(), country);
            assert_eq!(after.managed_country, before.managed_country);
            assert_eq!(after.pending_operation, before.pending_operation);
            assert!(matches!(
                country_tax::require_ready(&f.db, &f.wallet).await,
                Err(AppError::BillingProviderUnavailable(_))
            ));
        }
        f.run().await;
        assert_eq!(
            f.remote.lock().unwrap().reads.len(),
            requests,
            "immediate hold cannot perform provider work"
        );
        f.claim_released().await;
        f.db.drop().await.unwrap();
    }
}

async fn reserve_country_wallet(
    db: &mongodb::Database,
    owner: &str,
) -> AppResult<Option<crate::services::billing::reservation::BillingReservation>> {
    let ctx = route_context(
        &CoverageCase {
            ingress: BillingIngress::Proxy,
            scenario: "country-regression",
            node_intent: NodeIntent::Direct,
            metric: BillingMetric::Requests,
        },
        &Uuid::new_v4().to_string(),
        owner,
    )
    // BillingService marks the authorized platform lane before calling this
    // lower-level gate. Exercise that funded lane rather than a metering-only
    // context, which intentionally returns no reservation.
    .with_platform_metering(true);
    crate::services::billing::reservation::gate_and_reserve_with_country(
        db,
        Some(&FakeLago::default()),
        &ctx,
        false,
        900,
        true,
    )
    .await
}

#[tokio::test]
async fn country_ready_replaces_fresh_zero_cache_with_exact_live_sg_gst_and_reserves_gross() {
    let f = Fixture::new().await;
    f.save(Some("SG")).await;
    create_usage_index(&f.db).await;
    insert_fresh_rates(&f.db).await;
    f.db.collection::<bson::Document>(BILLING_WALLET)
        .update_one(
            doc! {"owner_id":&f.owner},
            doc! {"$set":{"balance_credits":Credits::from_whole(100)}},
        )
        .await
        .unwrap();
    let zero_config = f
        .lago
        .tax_config(
            &f.wallet.lago_customer_id,
            f.wallet.lago_subscription_id.as_deref().unwrap(),
        )
        .await
        .unwrap();
    let zero = crate::services::billing::taxes::resolve_config(
        &f.owner,
        f.wallet.lago_subscription_id.as_deref().unwrap(),
        &zero_config,
    )
    .unwrap();
    // Replace the cold-provisioning fixture cache with an explicitly fresh
    // zero snapshot, independently of the country-save invalidation above.
    f.db.collection::<bson::Document>("billing_tax_profiles")
        .delete_one(doc! {"owner_id":&f.owner})
        .await
        .unwrap();
    f.db.collection::<crate::models::billing_tax_profile::BillingTaxProfile>(
        "billing_tax_profiles",
    )
    .insert_one(&zero)
    .await
    .unwrap();
    f.remote.lock().unwrap().entity_taxes =
        vec![json!({"code":"sg_gst_9","name":"Singapore GST","rate":"9"})];
    let before = f.remote.lock().unwrap().reads.len();
    f.run().await;
    let ready = f.state().await;
    assert_eq!(ready.status, Status::Ready);
    assert_eq!(ready.reason, "sg_entity_default_already_effective");
    let published = f
        .db
        .collection::<crate::models::billing_tax_profile::BillingTaxProfile>("billing_tax_profiles")
        .find_one(doc! {"owner_id":&f.owner})
        .await
        .unwrap()
        .unwrap();
    assert_ne!(published.fingerprint, zero.fingerprint);
    assert_eq!(
        ready.effective_tax_fingerprint.as_deref(),
        Some(published.fingerprint.as_str())
    );
    assert_eq!(
        f.remote.lock().unwrap().reads.len() - before,
        3,
        "certify the validated read, with no second unvalidated provider fetch"
    );
    let reservation = reserve_country_wallet(&f.db, &f.owner)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reservation.total_reserved_credits, "1.09".parse().unwrap());
    assert_eq!(
        wallet(&f.db, &f.owner).await.reserved_credits,
        "1.09".parse().unwrap()
    );
    assert_eq!(
        reservation.layers[0]
            .applied_tax
            .as_ref()
            .unwrap()
            .rate_percent,
        "9".parse().unwrap()
    );
    assert!(f.remote.lock().unwrap().posts.is_empty());
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn country_snapshot_invalidation_during_live_read_cannot_publish_ready_and_retry_converges() {
    for invalidation in ["owner", "plan"] {
        let f = Fixture::new().await;
        f.save(Some("SG")).await;
        f.remote.lock().unwrap().entity_taxes =
            vec![json!({"code":"sg_gst_9","name":"Singapore GST","rate":"9"})];
        // Warm same-plan cache exercises the mandatory wallet/epoch guards,
        // rather than only the existing cold-publication transaction.
        let config = f
            .lago
            .tax_config(
                &f.wallet.lago_customer_id,
                f.wallet.lago_subscription_id.as_deref().unwrap(),
            )
            .await
            .unwrap();
        let cached = crate::services::billing::taxes::resolve_config(
            &f.owner,
            f.wallet.lago_subscription_id.as_deref().unwrap(),
            &config,
        )
        .unwrap();
        f.db.collection::<bson::Document>("billing_tax_profiles")
            .delete_one(doc! {"owner_id":&f.owner})
            .await
            .unwrap();
        f.db.collection::<crate::models::billing_tax_profile::BillingTaxProfile>(
            "billing_tax_profiles",
        )
        .insert_one(&cached)
        .await
        .unwrap();
        let entered = Arc::new(tokio::sync::Notify::new());
        let resume = Arc::new(tokio::sync::Notify::new());
        let (on_enter, on_resume, upstream) = (entered.clone(), resume.clone(), f.provider.uri());
        let app = Router::new().fallback(move |uri: axum::http::Uri| {
            let (entered, resume, upstream) =
                (on_enter.clone(), on_resume.clone(), upstream.clone());
            async move {
                let response = reqwest::get(format!("{upstream}{uri}")).await.unwrap();
                let status = response.status();
                let body: Value = response.json().await.unwrap();
                if uri.path().ends_with("/billing_entities/seller_sg") {
                    entered.notify_one();
                    resume.notified().await;
                }
                (status, Json(body))
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let gated =
            LagoClient::new(format!("http://{address}"), "synthetic-gated-key".into()).unwrap();
        let (result, ()) = tokio::join!(
            country_tax::reconcile_owner(&f.db, &gated, &f.owner, &f.policy, &f.key, 900),
            async {
                tokio::time::timeout(std::time::Duration::from_secs(5), entered.notified())
                    .await
                    .unwrap();
                if invalidation == "owner" {
                    crate::services::billing::taxes::invalidate_owner(&f.db, &f.owner)
                        .await
                        .unwrap();
                } else {
                    crate::services::billing::taxes::invalidate_plan(&f.db, "usage")
                        .await
                        .unwrap();
                }
                // The in-flight body is already captured. A subsequent read
                // must see the operator's distinct policy, not reuse SG GST.
                f.remote.lock().unwrap().customer_taxes =
                    vec![json!({"code":"sg_zero_exempt","name":"Operator exemption","rate":"0"})];
                resume.notify_one();
            }
        );
        assert!(
            result.is_err(),
            "{invalidation}: ordering loss cannot certify Ready"
        );
        let pending = f.state().await;
        assert_eq!(pending.status, Status::ProviderRetryPending);
        assert!(pending.effective_tax_fingerprint.is_none());
        assert!(matches!(
            country_tax::require_ready(&f.db, &f.wallet).await,
            Err(AppError::BillingProviderUnavailable(_))
        ));
        f.claim_released().await;
        server.abort();
        let _ = server.await;
        f.expire_retry().await;
        f.run().await;
        let ready = f.state().await;
        assert_eq!(ready.status, Status::Ready);
        assert_eq!(ready.reason, "preserved_operator_customer_tax_override");
        let published =
            f.db.collection::<crate::models::billing_tax_profile::BillingTaxProfile>(
                "billing_tax_profiles",
            )
            .find_one(doc! {"owner_id":&f.owner})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            ready.effective_tax_fingerprint.as_deref(),
            Some(published.fingerprint.as_str())
        );
        assert_eq!(
            crate::services::billing::taxes::snapshot(&published, "metric")
                .unwrap()
                .rate_percent,
            Credits::ZERO
        );
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn country_configured_sg_wrong_rate_holds_initial_and_periodic_reads_but_preserves_overrides()
{
    for mode in ["initial", "periodic", "operator", "plan", "all_charges"] {
        let f = Fixture::new().await;
        f.save(Some("SG")).await;
        create_usage_index(&f.db).await;
        insert_fresh_rates(&f.db).await;
        let gst = |rate: &str| json!({"code":"sg_gst_9","name":"Singapore GST","rate":rate});
        f.remote.lock().unwrap().customer_taxes = vec![gst("9")];
        if mode == "periodic" {
            f.run().await;
            assert_eq!(f.state().await.status, Status::Ready);
            assert_eq!(f.state().await.reason, "sg_customer_already_assigned");
            assert!(f.state().await.managed_tax_code.is_none());
            f.expire_retry().await;
        }
        {
            let mut remote = f.remote.lock().unwrap();
            remote.customer_taxes = vec![gst("8")];
            let exemption = json!({"code":"sg_zero_exempt","name":"Operator exemption","rate":"0"});
            match mode {
                "operator" => remote.customer_taxes = vec![exemption],
                "plan" => remote.plan_taxes = vec![exemption],
                "all_charges" => {
                    remote.charges =
                        vec![json!({"billable_metric_code":"metric","taxes":[exemption]})]
                }
                _ => {}
            }
        }
        if mode == "periodic" {
            country_tax::reconcile_due(&f.db, &f.lago, &f.policy, &f.key, 900)
                .await
                .unwrap();
        } else {
            f.run().await;
        }
        let state = f.state().await;
        if matches!(mode, "initial" | "periodic") {
            assert_eq!(state.status, Status::TaxConfigConflict, "{mode}");
            assert_eq!(state.reason, "configured_tax_rate_mismatch");
            assert!(state.effective_tax_fingerprint.is_none());
            assert!(
                matches!(
                    reserve_country_wallet(&f.db, &f.owner).await,
                    Err(AppError::BillingProviderUnavailable(_))
                ),
                "{mode}: wallet admission must fail closed"
            );
        } else {
            assert_eq!(state.status, Status::Ready, "{mode}");
            country_tax::require_ready(&f.db, &f.wallet).await.unwrap();
        }
        assert!(f.remote.lock().unwrap().posts.is_empty());
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn country_due_discovers_legacy_personal_and_org_wallets_behind_inactive_and_erased_prefix() {
    let personal = Fixture::new().await;
    let org = Fixture::new().await;
    // Both wallets were provisioned with the default-off policy; save canonical
    // country with that same flag, without creating a readiness obligation.
    for f in [&personal, &org] {
        profile::save_with_country(
            &f.db,
            &f.owner,
            ProfileUpdate {
                customer_type: BillingCustomerType::Individual,
                legal_name: None,
                registration_number: None,
                tax_id: None,
                address: Some(BillingAddress {
                    line1: None,
                    line2: None,
                    city: None,
                    state: None,
                    postal_code: None,
                    country: "SG".into(),
                }),
            },
            &f.actor,
            &f.key,
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            f.db.collection::<TaxState>("billing_country_tax_states")
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
        f.remote.lock().unwrap().entity_taxes =
            vec![json!({"code":"sg_gst_9","name":"Singapore GST","rate":"9"})];
    }
    // Consolidate into one database so one bounded sweep must discover both.
    let mut org_wallet = org.wallet.clone();
    org_wallet.id = "zz-live-org-wallet".into();
    personal
        .db
        .collection::<BillingWallet>(BILLING_WALLET)
        .insert_one(&org_wallet)
        .await
        .unwrap();
    let mut org_user = crate::test_utils::test_user(&org.owner, crate::models::user::UserType::Org);
    org_user.is_active = true;
    personal
        .db
        .collection("users")
        .insert_one(org_user)
        .await
        .unwrap();
    let org_profile = profile::get(&org.db, &org.owner).await.unwrap().unwrap();
    personal
        .db
        .collection::<BillingProfile>("billing_profiles")
        .insert_one(&org_profile)
        .await
        .unwrap();
    for index in 0..70 {
        let owner = Uuid::new_v4().to_string();
        let mut invalid = personal.wallet.clone();
        invalid.id = format!("0000-{index:03}");
        invalid.owner_id = owner.clone();
        personal
            .db
            .collection::<BillingWallet>(BILLING_WALLET)
            .insert_one(&invalid)
            .await
            .unwrap();
        personal
            .db
            .collection("users")
            .insert_one(crate::test_utils::test_user(
                &owner,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        match index % 3 {
            0 => {
                personal
                    .db
                    .collection::<bson::Document>("users")
                    .update_one(doc! {"_id":&owner}, doc! {"$set":{"is_active":false}})
                    .await
                    .unwrap();
            }
            1 => {
                personal
                    .db
                    .collection::<bson::Document>("users")
                    .update_one(
                        doc! {"_id":&owner},
                        doc! {"$set":{"credit_funding_deleting":true}},
                    )
                    .await
                    .unwrap();
            }
            _ => {
                personal
                    .db
                    .collection::<bson::Document>(crate::services::erasure_admission::COLLECTION)
                    .insert_one(doc! {"_id":&owner,"erasure_accepted":true})
                    .await
                    .unwrap();
            }
        }
    }
    create_usage_index(&personal.db).await;
    insert_fresh_rates(&personal.db).await;
    personal
        .db
        .collection::<bson::Document>(BILLING_WALLET)
        .update_many(
            doc! {},
            doc! {"$set":{"balance_credits":Credits::from_whole(100)}},
        )
        .await
        .unwrap();
    for owner in [&personal.owner, &org.owner] {
        assert!(matches!(
            reserve_country_wallet(&personal.db, owner).await,
            Err(AppError::BillingProviderUnavailable(_))
        ));
    }
    // Route each live payer's real tax HTTP reads to its own provider fixture.
    let (personal_upstream, org_upstream, org_customer, org_subscription) = (
        personal.provider.uri(),
        org.provider.uri(),
        org.wallet.lago_customer_id.clone(),
        org.wallet.lago_subscription_id.clone().unwrap(),
    );
    let app = Router::new().fallback(move |uri: axum::http::Uri| {
        let upstream = if uri
            .path()
            .contains(&urlencoding::encode(&org_customer).to_string())
            || uri
                .path()
                .contains(&urlencoding::encode(&org_subscription).to_string())
        {
            org_upstream.clone()
        } else {
            personal_upstream.clone()
        };
        async move {
            let response = reqwest::get(format!("{upstream}{uri}")).await.unwrap();
            let status = response.status();
            (status, Json(response.json::<Value>().await.unwrap()))
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let lago = LagoClient::new(format!("http://{address}"), "synthetic-legacy-key".into()).unwrap();
    assert_eq!(
        country_tax::reconcile_due(&personal.db, &lago, &personal.policy, &personal.key, 900)
            .await
            .unwrap(),
        2
    );
    for owner in [&personal.owner, &org.owner] {
        let state = personal
            .db
            .collection::<TaxState>("billing_country_tax_states")
            .find_one(doc! {"owner_id":owner})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(state.status, Status::Ready);
        assert_eq!(state.reason, "sg_entity_default_already_effective");
        assert_eq!(
            reserve_country_wallet(&personal.db, owner)
                .await
                .unwrap()
                .unwrap()
                .total_reserved_credits,
            "1.09".parse().unwrap()
        );
    }
    assert_eq!(
        personal
            .db
            .collection::<TaxState>("billing_country_tax_states")
            .count_documents(doc! {})
            .await
            .unwrap(),
        2,
        "inactive/deleting/erased prefixes are filtered within the bounded raw page"
    );
    server.abort();
    let _ = server.await;
    personal.db.drop().await.unwrap();
    org.db.drop().await.unwrap();
}

#[tokio::test]
async fn country_due_timeout_and_filtered_raw_pages_preserve_lower_tier_and_progress_in_three_ticks()
 {
    use crate::models::billing_tax_profile::BillingTaxProfile;
    use country_tax::{SweepLimits, reconcile_due_with_limits};
    let mut f = Fixture::new().await;
    f.save(Some("SG")).await;
    f.remote.lock().unwrap().entity_taxes =
        vec![json!({"code":"sg_gst_9","name":"GST","rate":"9"})];
    f.run().await;
    create_usage_index(&f.db).await;
    insert_fresh_rates(&f.db).await;
    // Sorted raw IDs make the first full page entirely ineligible. Independent
    // local owners share this fixture's synthetic provider configuration.
    f.db.collection::<BillingWallet>(BILLING_WALLET)
        .delete_one(doc! {"_id":&f.wallet.id})
        .await
        .unwrap();
    f.wallet.id = "0000-000".into();
    f.wallet.balance_credits = Credits::from_whole(100);
    f.db.collection::<BillingWallet>(BILLING_WALLET)
        .insert_one(&f.wallet)
        .await
        .unwrap();
    let canonical = profile::get(&f.db, &f.owner).await.unwrap().unwrap();
    let certified =
        f.db.collection::<BillingTaxProfile>("billing_tax_profiles")
            .find_one(doc! {"owner_id":&f.owner})
            .await
            .unwrap()
            .unwrap();
    let baseline = f.state().await;
    let mut owners = Vec::new();
    for index in 1..=5 {
        let owner = insert_owner(&f.db).await;
        let mut wallet = f.wallet.clone();
        wallet.id = if index == 5 {
            "zzzz-ready".into()
        } else {
            format!("0000-{index:03}")
        };
        wallet.owner_id.clone_from(&owner);
        f.db.collection::<BillingWallet>(BILLING_WALLET)
            .insert_one(wallet)
            .await
            .unwrap();
        let mut saved = canonical.clone();
        saved.id = Uuid::new_v4().to_string();
        saved.owner_id.clone_from(&owner);
        f.db.collection::<BillingProfile>("billing_profiles")
            .insert_one(saved)
            .await
            .unwrap();
        owners.push(owner);
    }
    f.db.collection::<bson::Document>("users")
        .update_one(doc! {"_id":&owners[0]}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    f.db.collection::<bson::Document>("users")
        .update_one(
            doc! {"_id":&owners[1]},
            doc! {"$set":{"credit_funding_deleting":true}},
        )
        .await
        .unwrap();
    f.db.collection::<bson::Document>(crate::services::erasure_admission::COLLECTION)
        .insert_one(doc! {"_id":&owners[2],"erasure_accepted":true})
        .await
        .unwrap();
    let legacy = &owners[3];
    let lower = &owners[4];
    let mut lower_tax = certified;
    lower_tax.id = Uuid::new_v4().to_string();
    lower_tax.owner_id.clone_from(lower);
    f.db.collection::<BillingTaxProfile>("billing_tax_profiles")
        .insert_one(lower_tax)
        .await
        .unwrap();
    let mut lower_state = baseline;
    lower_state.id = "zzzz-ready".into();
    lower_state.owner_id.clone_from(lower);
    lower_state.next_retry_at = Some(chrono::DateTime::UNIX_EPOCH);
    f.db.collection::<TaxState>("billing_country_tax_states")
        .insert_one(lower_state)
        .await
        .unwrap();
    let limits = SweepLimits {
        legacy_page_size: 4,
        ..Default::default()
    };
    let states = f.db.collection::<TaxState>("billing_country_tax_states");
    let query_lower = || states.find_one(doc! {"owner_id":lower});
    let legacy_absent = || states.find_one(doc! {"owner_id":legacy});
    // Tick 1: no legacy query can run; lower-tier verification still commits.
    assert_eq!(
        reconcile_due_with_limits(
            &f.db,
            &f.lago,
            &f.policy,
            &f.key,
            900,
            SweepLimits {
                legacy_query_timeout: std::time::Duration::ZERO,
                ..limits
            }
        )
        .await
        .unwrap(),
        1
    );
    assert!(query_lower().await.unwrap().unwrap().next_retry_at.unwrap() > Utc::now());
    assert!(legacy_absent().await.unwrap().is_none());
    assert_eq!(country_tax::legacy_cursor(f.db.name()), None);
    f.db.collection::<bson::Document>("billing_country_tax_states")
        .update_one(
            doc! {"owner_id":lower},
            doc! {"$set":{"next_retry_at":bson::DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    // Tick 2: exactly four filtered raw rows advance the cursor, while the
    // reserved lower-tier budget verifies the existing Ready payer again.
    assert_eq!(
        reconcile_due_with_limits(&f.db, &f.lago, &f.policy, &f.key, 900, limits)
            .await
            .unwrap(),
        1
    );
    assert!(query_lower().await.unwrap().unwrap().next_retry_at.unwrap() > Utc::now());
    assert!(legacy_absent().await.unwrap().is_none());
    assert_eq!(
        country_tax::legacy_cursor(f.db.name()).as_deref(),
        Some("0000-003")
    );
    // Tick 3: the next short page discovers the live legacy payer and wraps.
    assert_eq!(
        reconcile_due_with_limits(&f.db, &f.lago, &f.policy, &f.key, 900, limits)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        legacy_absent().await.unwrap().unwrap().status,
        Status::Ready
    );
    assert_eq!(country_tax::legacy_cursor(f.db.name()), None);
    assert_eq!(
        reserve_country_wallet(&f.db, legacy)
            .await
            .unwrap()
            .unwrap()
            .total_reserved_credits,
        "1.09".parse().unwrap()
    );
    f.db.drop().await.unwrap();
}

fn country_gate(
    phase: country_tax::TestPhase,
) -> (
    country_tax::TestGate,
    Arc<tokio::sync::Notify>,
    Arc<tokio::sync::Notify>,
) {
    let entered = Arc::new(tokio::sync::Notify::new());
    let resume = Arc::new(tokio::sync::Notify::new());
    (
        country_tax::TestGate {
            phase,
            owner: None,
            entered: entered.clone(),
            resume: resume.clone(),
        },
        entered,
        resume,
    )
}

#[tokio::test]
async fn country_quote_and_machine_estimate_use_certified_snapshot_after_switch_and_refuse_invalidation()
 {
    use crate::{
        models::machine_runtime_billing::MachineRuntimeRate,
        services::billing::{bill, taxes},
    };
    for machine in [false, true] {
        for invalidate in [false, true] {
            let f = Fixture::new().await;
            f.save(Some("SG")).await;
            f.remote.lock().unwrap().customer_taxes =
                vec![json!({"code":"operator_zero","name":"Exempt","rate":"0"})];
            f.run().await;
            let initial = f.state().await;
            assert_eq!(initial.status, Status::Ready);
            f.db.collection::<bson::Document>(BILLING_WALLET)
                .update_one(
                    doc! {"owner_id":&f.owner},
                    doc! {"$set":{"balance_credits":Credits::from_whole(100)}},
                )
                .await
                .unwrap();
            {
                let mut remote = f.remote.lock().unwrap();
                remote.customer_taxes.clear();
                remote.entity_taxes = vec![json!({"code":"sg_gst_9","name":"GST","rate":"9"})];
            }
            let (gate, entered, resume) = country_gate(country_tax::TestPhase::AfterEnsureFresh);
            let db = f.db.clone();
            let owner = f.owner.clone();
            let quoted_wallet = f.wallet.clone();
            let lago = LagoClient::new(f.provider.uri(), "synthetic-quote-key".into()).unwrap();
            let mut config = test_app_config();
            config.billing_country_tax = f.policy.clone();
            let task = tokio::spawn(country_tax::TEST_GATE.scope(gate, async move {
                if machine {
                    let rate = MachineRuntimeRate {
                        id: Uuid::new_v4().to_string(),
                        profile_version: "remote-machine".into(),
                        metric: BillingMetric::MachineRunningSeconds,
                        lago_metric_code: "metric".into(),
                        plan_code: "usage".into(),
                        credits_per_second: Credits::from_whole(1),
                        sync_status: crate::models::service_billing::PricingSyncStatus::Synced,
                        retired: false,
                        verified_at: Some(Utc::now()),
                        created_at: Utc::now(),
                    };
                    BillingService::new_with_lago(db, Arc::new(config), Arc::new(lago))
                        .runtime_funds_estimate(&owner, &rate)
                        .await
                        .map(|value| value.estimated_seconds)
                } else {
                    bill::current_with_country(&db, &lago, &quoted_wallet, 900, true)
                        .await
                        .map(|value| {
                            assert!(value.tax_breakdown_available);
                            assert_eq!(value.taxes.len(), 1);
                            assert_eq!(value.taxes[0].amount, "0.09".parse().unwrap());
                            value.taxes[0].rate_percent.to_string()
                        })
                }
            }));
            tokio::time::timeout(std::time::Duration::from_secs(30), entered.notified())
                .await
                .unwrap();
            if invalidate {
                taxes::invalidate_owner(&f.db, &f.owner).await.unwrap();
            } else {
                f.db.collection::<bson::Document>("billing_country_tax_states")
                    .update_one(
                        doc! {"owner_id":&f.owner},
                        doc! {"$set":{"next_retry_at":bson::DateTime::from_millis(0)}},
                    )
                    .await
                    .unwrap();
                f.run().await;
                assert_ne!(
                    f.state().await.effective_tax_fingerprint,
                    initial.effective_tax_fingerprint
                );
            }
            resume.notify_one();
            let result = task.await.unwrap();
            if invalidate {
                assert!(
                    matches!(result, Err(AppError::BillingProviderUnavailable(_))),
                    "{result:?}"
                );
            } else {
                assert_eq!(result.unwrap(), if machine { "91" } else { "9" });
            }
            assert_eq!(
                wallet(&f.db, &f.owner).await.reserved_credits,
                Credits::ZERO
            );
            f.db.drop().await.unwrap();
        }
    }
}

#[tokio::test]
async fn country_ready_commit_refuses_post_publication_owner_and_plan_invalidation_initial_and_periodic()
 {
    use crate::services::billing::taxes;
    for periodic in [false, true] {
        for plan in [false, true] {
            let f = Fixture::new().await;
            f.save(Some("SG")).await;
            create_usage_index(&f.db).await;
            insert_fresh_rates(&f.db).await;
            f.db.collection::<bson::Document>(BILLING_WALLET)
                .update_one(
                    doc! {"owner_id":&f.owner},
                    doc! {"$set":{"balance_credits":Credits::from_whole(100)}},
                )
                .await
                .unwrap();
            f.remote.lock().unwrap().entity_taxes =
                vec![json!({"code":"sg_gst_9","name":"GST","rate":"9"})];
            if periodic {
                f.run().await;
                assert_eq!(f.state().await.status, Status::Ready);
                f.db.collection::<bson::Document>("billing_country_tax_states")
                    .update_one(
                        doc! {"owner_id":&f.owner},
                        doc! {"$set":{"next_retry_at":bson::DateTime::from_millis(0)}},
                    )
                    .await
                    .unwrap();
            } else {
                assert_eq!(f.state().await.status, Status::PendingEvaluation);
            }
            let (gate, entered, resume) =
                country_gate(country_tax::TestPhase::AfterTaxCachePublished);
            let db = f.db.clone();
            let owner = f.owner.clone();
            let key = f.key.clone();
            let policy = f.policy.clone();
            let lago = LagoClient::new(f.provider.uri(), "synthetic-ready-key".into()).unwrap();
            let task = tokio::spawn(country_tax::TEST_GATE.scope(gate, async move {
                country_tax::reconcile_owner(&db, &lago, &owner, &policy, &key, 900).await
            }));
            tokio::time::timeout(std::time::Duration::from_secs(30), entered.notified())
                .await
                .unwrap();
            if plan {
                taxes::invalidate_plan(&f.db, "usage").await.unwrap();
            } else {
                taxes::invalidate_owner(&f.db, &f.owner).await.unwrap();
            }
            resume.notify_one();
            assert!(matches!(
                task.await.unwrap(),
                Err(AppError::BillingProviderUnavailable(_))
            ));
            let retry = f.state().await;
            assert_eq!(retry.status, Status::ProviderRetryPending);
            assert_eq!(retry.effective_tax_fingerprint, None);
            assert!(matches!(
                country_tax::require_ready(&f.db, &f.wallet).await,
                Err(AppError::BillingProviderUnavailable(_))
            ));
            assert!(reserve_country_wallet(&f.db, &f.owner).await.is_err());
            assert_eq!(
                f.db.collection::<bson::Document>("billing_lago_customer_claims")
                    .count_documents(doc! {"claim_until":{"$gt":bson::DateTime::now()}})
                    .await
                    .unwrap(),
                0
            );
            f.db.collection::<bson::Document>("billing_country_tax_states")
                .update_one(
                    doc! {"owner_id":&f.owner},
                    doc! {"$set":{"next_retry_at":bson::DateTime::from_millis(0)}},
                )
                .await
                .unwrap();
            f.run().await;
            assert_eq!(f.state().await.status, Status::Ready);
            assert_eq!(
                reserve_country_wallet(&f.db, &f.owner)
                    .await
                    .unwrap()
                    .unwrap()
                    .total_reserved_credits,
                "1.09".parse().unwrap()
            );
            f.db.drop().await.unwrap();
        }
    }
}

#[tokio::test]
async fn country_full_billing_pass_releases_lease_and_runs_downstream_on_two_ticks() {
    use crate::services::billing::reconcile::BillingReconciler;
    let f = Fixture::new().await;
    f.save(Some("SG")).await;
    f.remote.lock().unwrap().entity_taxes =
        vec![json!({"code":"sg_gst_9","name":"GST","rate":"9"})];
    Mock::given(wiremock::matchers::path("/api/v1/plans/usage"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"plan":{
            "code":"usage","charges":[{"billable_metric_code":"metric","charge_model":"standard","properties":{"amount":"1"}}]
        }})))
        .with_priority(1).mount(&f.provider).await;
    Mock::given(wiremock::matchers::path("/api/v1/wallets"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"wallets":[{
            "lago_id":"full-pass-wallet","status":"active","credits_balance":"100"
        }]})))
        .with_priority(1)
        .mount(&f.provider)
        .await;
    Mock::given(wiremock::matchers::path(format!(
        "/api/v1/wallets/{}/wallet_transactions",
        urlencoding::encode(f.wallet.lago_wallet_id.as_deref().unwrap())
    )))
    .respond_with(ResponseTemplate::new(200).set_body_json(json!({
        "wallet_transactions":[],"meta":{"total_count":0,"total_pages":1}
    })))
    .with_priority(1)
    .mount(&f.provider)
    .await;
    let config = crate::config::AppConfig {
        billing_enabled: true,
        billing_country_tax: f.policy.clone(),
        lago_plan_code: "usage".into(),
        ..crate::test_utils::test_app_config()
    };
    assert!(crate::services::audit_service::audit_chain_hmac_key().is_some());
    let reconciler = BillingReconciler::new(
        f.db.clone(),
        Some(Arc::new(f.lago.clone())),
        Arc::new(config),
    );
    let mut previous_generation = 0;
    for tick in 1..=2 {
        let stats = reconciler.run_once().await.unwrap();
        assert_eq!(f.state().await.status, Status::Ready, "tick {tick}");
        assert!(
            stats.rate_cache_refreshes > 0,
            "downstream rates must run on tick {tick}"
        );
        let generation =
            f.db.collection::<bson::Document>("billing_rate_epoch")
                .find_one(doc! {})
                .await
                .unwrap()
                .unwrap()
                .get_i64("generation")
                .unwrap();
        assert!(
            generation > previous_generation,
            "full pass must advance downstream epoch"
        );
        previous_generation = generation;
        assert!(
            crate::services::billing::startup_diagnostics(&f.db)
                .await
                .unwrap()
                .iter()
                .all(|d| d.code != "billing_reconcile_steps")
        );
        let lease =
            f.db.collection::<bson::Document>("coordination_leases")
                .find_one(doc! {"_id":"billing:reconcile"})
                .await
                .unwrap()
                .unwrap();
        assert!(lease.get_datetime("expires_at").unwrap() <= &bson::DateTime::now());
        assert!(
            lease
                .get_document("checkpoint")
                .unwrap()
                .get_document("failures")
                .unwrap()
                .is_empty()
        );
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn country_due_slow_acquire_and_recovery_preserve_lower_tier_deadline_and_retry() {
    use country_tax::{SweepLimits, TestPhase, reconcile_due_with_limits};
    use std::time::Duration as StdDuration;
    for phase in [TestPhase::DuringAcquire, TestPhase::DuringRecovery] {
        let f = Fixture::new().await;
        f.save(Some("SG")).await;
        f.remote.lock().unwrap().entity_taxes =
            vec![json!({"code":"sg_gst_9","name":"GST","rate":"9"})];
        f.run().await;
        let lower = insert_owner(&f.db).await;
        let lower_customer = format!("lower-{lower}");
        let lower_subscription = format!("lower-sub-{lower}");
        let mut lower_wallet = f.wallet.clone();
        lower_wallet.id = "zzzz-ready".into();
        lower_wallet.owner_id.clone_from(&lower);
        lower_wallet.lago_customer_id.clone_from(&lower_customer);
        lower_wallet.lago_subscription_id = Some(lower_subscription.clone());
        f.db.collection::<BillingWallet>(BILLING_WALLET)
            .insert_one(&lower_wallet)
            .await
            .unwrap();
        let mut lower_profile = profile::get(&f.db, &f.owner).await.unwrap().unwrap();
        lower_profile.id = Uuid::new_v4().to_string();
        lower_profile.owner_id.clone_from(&lower);
        f.db.collection::<BillingProfile>("billing_profiles")
            .insert_one(lower_profile)
            .await
            .unwrap();
        Mock::given(wiremock::matchers::path(format!("/api/v1/customers/{lower_customer}")))
                        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"customer":{
                "external_id":lower_customer,"lago_id":Uuid::new_v4().to_string(),
                "billing_entity_code":"seller_sg","country":"SG","currency":"USD","timezone":"UTC","taxes":[]
            }}))).with_priority(1).mount(&f.provider).await;
        Mock::given(wiremock::matchers::path(format!("/api/v1/subscriptions/{lower_subscription}")))
                        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"subscription":{
                "external_id":lower_subscription,"external_customer_id":lower_customer,
                "plan":{"code":"usage","taxes":[],"charges":[{"billable_metric_code":"metric","taxes":[]}]}
            }}))).with_priority(1).mount(&f.provider).await;
        country_tax::reconcile_owner(&f.db, &f.lago, &lower, &f.policy, &f.key, 900)
            .await
            .unwrap();
        f.db.collection::<TaxState>("billing_country_tax_states")
            .delete_one(doc! {"owner_id":&f.owner})
            .await
            .unwrap();
        f.db.collection::<bson::Document>("billing_country_tax_states")
            .update_one(
                doc! {"owner_id":&lower},
                doc! {"$set":{"next_retry_at":bson::DateTime::from_millis(0)}},
            )
            .await
            .unwrap();
        if phase == TestPhase::DuringRecovery {
            // Only the legacy owner's read fails; the lower tier's loopback
            // customer response remains healthy throughout the same tick.
            f.remote.lock().unwrap().customer_status = Some(503);
        }
        let limits = SweepLimits {
            total_budget: StdDuration::from_secs(10),
            lower_tier_time_reserve: StdDuration::from_secs(5),
            legacy_max_time: StdDuration::from_millis(250),
            legacy_query_timeout: StdDuration::from_millis(250),
            ..Default::default()
        };
        let (mut gate, entered, _resume) = country_gate(phase);
        gate.owner = Some(f.owner.clone());
        let started = tokio::time::Instant::now();
        let sweep = country_tax::TEST_GATE.scope(
            gate,
            reconcile_due_with_limits(&f.db, &f.lago, &f.policy, &f.key, 900, limits),
        );
        let (result, ()) = tokio::time::timeout(StdDuration::from_secs(2), async {
            tokio::join!(sweep, entered.notified())
        })
        .await
        .unwrap();
        assert_eq!(result.unwrap(), 1);
        assert!(started.elapsed() < StdDuration::from_secs(2));
        let lower_state =
            f.db.collection::<TaxState>("billing_country_tax_states")
                .find_one(doc! {"owner_id":&lower})
                .await
                .unwrap()
                .unwrap();
        assert_eq!(lower_state.status, Status::Ready);
        assert!(lower_state.next_retry_at.unwrap() > Utc::now());
        assert!(country_tax::require_ready(&f.db, &f.wallet).await.is_err());
        let claims =
            f.db.collection::<bson::Document>("billing_lago_customer_claims");
        let claim = claims
            .find_one(doc! {"_id":&f.owner})
            .await
            .unwrap()
            .unwrap();
        if phase == TestPhase::DuringRecovery {
            assert!(claim.get_str("token").is_ok());
            let until = claim.get_datetime("claim_until").unwrap().to_chrono();
            assert!(until > Utc::now() && until <= Utc::now() + chrono::Duration::seconds(120));
            // Advance only the persisted TTL boundary; no sleeps or weakened
            // provider readback are used to admit the subsequent clean tick.
            f.expire_retry().await;
            f.remote.lock().unwrap().customer_status = None;
        } else {
            f.claim_released().await;
        }
        assert_eq!(
            reconcile_due_with_limits(
                &f.db,
                &f.lago,
                &f.policy,
                &f.key,
                900,
                SweepLimits::default()
            )
            .await
            .unwrap(),
            1
        );
        assert_eq!(f.state().await.status, Status::Ready);
        f.claim_released().await;
        f.db.drop().await.unwrap();
    }
}
