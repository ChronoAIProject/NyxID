use super::*;
use crate::models::user::UserType;
use crate::test_utils::{connect_transaction_test_database, test_user};
use futures::TryStreamExt;

async fn fixture() -> (Database, String, String, String) {
    let db = connect_transaction_test_database("org_credit_transfer").await;
    let actor = Uuid::new_v4().to_string();
    let org = Uuid::new_v4().to_string();
    let grant = Uuid::new_v4().to_string();
    db.collection::<User>(USERS)
        .insert_many([
            test_user(&actor, UserType::Person),
            test_user(&org, UserType::Org),
        ])
        .await
        .unwrap();
    crate::services::org_service::create_membership(
        &db,
        &org,
        &actor,
        OrgRole::Admin,
        crate::models::org_membership::MemberScopeSource::Inherit,
        None,
    )
    .await
    .unwrap();
    let now = bson::DateTime::now();
    db.collection::<Document>(WALLETS)
        .insert_one(doc! {
            "_id":Uuid::new_v4().to_string(),"owner_id":&org,"lago_customer_id":&org,
            "lago_wallet_id":"wallet","lago_subscription_id":"subscription","plan_kind":"prepaid",
            "collection_state":"good","balance_credits":Credits::ZERO,
            "reserved_credits":Credits::ZERO,"pending_lago_debits":Credits::ZERO,
            "overdraft_cap_credits":Credits::ZERO,"has_payment_instrument":false,
            "exact_accounting_version":2,"balance_synced_at":now,"created_at":now,"updated_at":now,
        })
        .await
        .unwrap();
    db.collection::<Document>(GRANTS).insert_one(doc! {
        "_id":&grant,"batch_id":Uuid::new_v4().to_string(),"recipient_user_id":&actor,
        "allow_org_transfer":true,"target_kind":"selected_users","amount_credits":10_i64,
        "amount":Credits::from_whole(10),"remaining":Credits::from_whole(10),
        "reserved":Credits::ZERO,"scope":{"all_services":true,"service_ids":[],"service_slugs":[]},
        "granted_by":"issuer","status":"active","issued_ledgered_at":now,
        "created_at":now,"updated_at":now
    }).await.unwrap();
    assert!(
        super::super::ledger::record_grant_event(
            &db,
            crate::models::billing_ledger::BillingLedgerEventType::GrantIssued,
            &actor,
            &grant,
            Credits::from_whole(10),
            None,
            format!("grant-issued:{grant}")
        )
        .await
    );
    (db, actor, org, grant)
}

fn input(org: &str, grant: &str, amount: &str, key: &str) -> TransferInput {
    TransferInput {
        destination_org_id: org.into(),
        source_kind: CreditTransferSourceKind::Grant,
        source_grant_id: Some(grant.into()),
        amount: amount.parse().unwrap(),
        idempotency_key: key.into(),
        note: None,
    }
}

#[tokio::test]
async fn concurrent_replays_conserve_exact_value_and_parent_reclaim_reaches_child() {
    let (db, actor, org, grant) = fixture().await;
    let request = input(&org, &grant, "2.000000000001", "test-key-uuid");
    let (a, b) = tokio::join!(
        submit_grant(&db, &actor, request.clone(), true),
        submit_grant(&db, &actor, request.clone(), true)
    );
    let (a, ar) = a.unwrap();
    let (b, br) = b.unwrap();
    assert_eq!(a.id, b.id);
    assert_ne!(ar, br);
    let grants = db.collection::<CreditGrant>(GRANTS);
    let parent = grants.find_one(doc! {"_id":&grant}).await.unwrap().unwrap();
    let child = grants
        .find_one(doc! {"_id":a.destination_grant_id.as_ref().unwrap()})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        parent.remaining.checked_add(child.remaining).unwrap(),
        Credits::from_whole(10)
    );
    assert_eq!(parent.transferred_out, request.amount);
    assert_eq!(parent.scope, child.scope);
    assert!(!child.allow_org_transfer);
    let mut changed = request;
    changed.amount = Credits::from_whole(1);
    assert!(matches!(
        submit_grant(&db, &actor, changed, true).await,
        Err(AppError::Conflict(_))
    ));
    super::super::grants::request_revoke_grant(&db, &grant, Some("issuer"))
        .await
        .unwrap();
    let child = grants
        .find_one(doc! {"_id":child.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(child.remaining, Credits::ZERO);
    assert_eq!(child.status, CreditGrantStatus::Revoked);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn unrelated_person_and_non_opted_grant_are_rejected_and_no_value_moves() {
    let (db, actor, org, grant) = fixture().await;
    let request = input(&org, &grant, "1", "test-reject");
    let other = Uuid::new_v4().to_string();
    db.collection::<User>(USERS)
        .insert_one(test_user(&other, UserType::Person))
        .await
        .unwrap();
    assert!(
        submit_grant(&db, &other, request.clone(), true)
            .await
            .is_err()
    );
    db.collection::<Document>(GRANTS)
        .update_one(
            doc! {"_id":&grant},
            doc! {"$set":{"allow_org_transfer":false}},
        )
        .await
        .unwrap();
    assert!(submit_grant(&db, &actor, request, true).await.is_err());
    assert_eq!(
        db.collection::<Document>(TRANSFERS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn capped_scheduled_grant_transfer_preserves_ceilings_and_root_reclaim() {
    let (db, actor, org, grant) = fixture().await;
    let grants = db.collection::<Document>(GRANTS);
    let now = bson::DateTime::now();
    let rule = |reserved: Credits, consumed: Credits| doc! {"key":"service","service_ids":["service"],"service_slugs":["service"],"limit":Credits::from_whole(10),"reserved":reserved,"consumed":consumed};
    grants.update_one(doc! {"_id":&grant},doc! {"$set":{"schedule_origin":{"schedule_id":"scheduled","period_start":now},
        "scope":{"all_services":false,"service_ids":["service"],"service_slugs":["service"]},"service_limits":[rule(Credits::from_whole(1),Credits::ZERO)]}}).await.unwrap();
    let request = input(&org, &grant, "10", "capped-fully");
    assert!(
        submit_grant(&db, &actor, request.clone(), true)
            .await
            .is_err()
    );
    grants
        .update_one(
            doc! {"_id":&grant},
            doc! {"$set":{"service_limits":[rule(Credits::ZERO,Credits::from_whole(10))]}},
        )
        .await
        .unwrap();
    assert!(
        submit_grant(&db, &actor, request.clone(), true)
            .await
            .is_err()
    );
    grants
        .update_one(
            doc! {"_id":&grant},
            doc! {"$set":{"service_limits":[rule(Credits::ZERO,Credits::ZERO)]}},
        )
        .await
        .unwrap();
    assert!(
        submit_grant(&db, &actor, request.clone(), false)
            .await
            .is_err()
    );
    assert!(
        submit_grant(
            &db,
            &actor,
            input(&org, &grant, "5", "partial-capped"),
            true
        )
        .await
        .is_err()
    );
    let (row, _) = submit_grant(&db, &actor, request, true).await.unwrap();
    let child = db
        .collection::<CreditGrant>(GRANTS)
        .find_one(doc! {"_id":row.destination_grant_id.unwrap()})
        .await
        .unwrap()
        .unwrap();
    assert!(child.schedule_origin.is_none());
    assert_eq!(child.batch_id, row.id);
    assert_eq!(child.service_limits[0].limit, Credits::from_whole(10));
    assert_eq!(
        grants
            .count_documents(doc! {"schedule_origin.schedule_id":"scheduled"})
            .await
            .unwrap(),
        1
    );
    let (reclaimed, changed) =
        super::super::grants::request_revoke_grant(&db, &grant, Some("issuer"))
            .await
            .unwrap();
    assert!(changed);
    let root_before_replay = grants.find_one(doc! {"_id":&grant}).await.unwrap().unwrap();
    assert_eq!(root_before_replay.get_i64("reclaim_revision").unwrap(), 1);
    assert_eq!(
        super::super::grants::request_revoke_grant(&db, &grant, Some("other"))
            .await
            .unwrap(),
        (reclaimed, false)
    );
    assert_eq!(
        grants.find_one(doc! {"_id":&grant}).await.unwrap().unwrap(),
        root_before_replay
    );
    assert!(
        super::super::grants::revoke_grant_immediate(&db, &grant)
            .await
            .is_err()
    );
    let root = db
        .collection::<CreditGrant>(GRANTS)
        .find_one(doc! {"_id":&grant})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(root.status, CreditGrantStatus::Consumed);
    assert!(root.revoke_requested_at.is_none());
    assert_eq!(
        db.collection::<CreditGrant>(GRANTS)
            .find_one(doc! {"_id":child.id})
            .await
            .unwrap()
            .unwrap()
            .status,
        CreditGrantStatus::Revoked
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn immediate_reclaim_of_consumed_parent_revokes_active_transferred_child() {
    let (db, actor, org, grant) = fixture().await;
    let (transfer, _) = submit_grant(
        &db,
        &actor,
        input(&org, &grant, "10", "immediate-cascade"),
        true,
    )
    .await
    .unwrap();
    let (root, changed) = super::super::grants::revoke_grant_immediate(&db, &grant)
        .await
        .unwrap();
    assert!(changed);
    assert_eq!(root.status, CreditGrantStatus::Consumed);
    assert!(root.revoke_requested_at.is_none());
    let root_before_replay = db
        .collection::<Document>(GRANTS)
        .find_one(doc! {"_id":&grant})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(root_before_replay.get_i64("reclaim_revision").unwrap(), 1);
    let child = db
        .collection::<CreditGrant>(GRANTS)
        .find_one(doc! {"_id":transfer.destination_grant_id.unwrap()})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(child.status, CreditGrantStatus::Revoked);
    assert_eq!(child.remaining, Credits::ZERO);
    assert!(child.terminal_ledgered_at.is_some());
    assert!(
        super::super::grants::revoke_grant_immediate(&db, &grant)
            .await
            .is_err()
    );
    assert_eq!(
        super::super::grants::request_revoke_grant(&db, &grant, Some("other"))
            .await
            .unwrap(),
        (root, false)
    );
    assert_eq!(
        db.collection::<Document>(GRANTS)
            .find_one(doc! {"_id":&grant})
            .await
            .unwrap()
            .unwrap(),
        root_before_replay
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn reclaim_includes_a_child_finalized_on_retry() {
    let (db, actor, org, grant) = fixture().await;
    let (transfer, _) = submit_grant(
        &db,
        &actor,
        input(&org, &grant, "10", "held-child-reclaim"),
        true,
    )
    .await
    .unwrap();
    let child = transfer.destination_grant_id.unwrap();
    let grants = db.collection::<CreditGrant>(GRANTS);
    grants
        .update_one(
            doc! {"_id": &child},
            doc! {"$set":{"reserved":Credits::from_whole(1)}},
        )
        .await
        .unwrap();
    let request = || super::super::grants::request_revoke_grant(&db, &grant, Some("issuer"));
    let (root, changed) = request().await.unwrap();
    assert!(changed);
    assert_eq!(root.status, CreditGrantStatus::Consumed);
    assert_eq!(request().await.unwrap(), (root.clone(), false));
    grants
        .update_one(
            doc! {"_id": &child},
            doc! {"$set":{"reserved":Credits::ZERO}},
        )
        .await
        .unwrap();
    assert_eq!(request().await.unwrap(), (root.clone(), true));
    assert_eq!(request().await.unwrap(), (root, false));
    let child = grants.find_one(doc! {"_id":child}).await.unwrap().unwrap();
    assert_eq!(child.status, CreditGrantStatus::Revoked);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn deferred_reclaim_of_terminal_grants_is_unchanged_and_missing_grants_are_not_found() {
    for status in [
        CreditGrantStatus::Revoked,
        CreditGrantStatus::Consumed,
        CreditGrantStatus::Expired,
    ] {
        let (db, _, _, grant) = fixture().await;
        let grants = db.collection::<Document>(GRANTS);
        grants
            .update_one(
                doc! {"_id":&grant},
                doc! {"$set":{
                    "status":bson::to_bson(&status).unwrap(),"remaining":Credits::ZERO,
                    "reclaim_revision":7_i64,
                }},
            )
            .await
            .unwrap();
        let before = grants.find_one(doc! {"_id":&grant}).await.unwrap().unwrap();
        let expected = db
            .collection::<CreditGrant>(GRANTS)
            .find_one(doc! {"_id":&grant})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            super::super::grants::request_revoke_grant(&db, &grant, Some("other"))
                .await
                .unwrap(),
            (expected, false)
        );
        assert_eq!(
            grants.find_one(doc! {"_id":&grant}).await.unwrap().unwrap(),
            before
        );
        assert!(
            super::super::grants::revoke_grant_immediate(&db, &grant)
                .await
                .is_err()
        );
        assert!(matches!(
            super::super::grants::request_revoke_grant(&db, "missing-grant", Some("other")).await,
            Err(AppError::NotFound(_))
        ));
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn issuer_transfer_policy_rejects_nonpersonal_schedule_targets_and_retained_opt_in() {
    use super::super::schedules::{self, CreateScheduleInput, UpdateScheduleInput};
    use crate::models::credit_schedule::{CreditExpiryPolicy, ScheduleRecurrence};
    let (db, actor, org, _) = fixture().await;
    crate::services::security_readiness_service::ready_test_replica(&db).await;
    let input = CreateScheduleInput {
        allow_org_transfer: true,
        amount_credits: 10,
        recurrence: ScheduleRecurrence::Monthly,
        timing: crate::models::credit_schedule::ScheduleTiming::Calendar,
        expiry: CreditExpiryPolicy::EndOfPeriod,
        target_kind: BillingTargetKind::SelectedUsers,
        target_user_ids: vec![actor],
        target_org_ids: vec![],
        target_group_ids: vec![],
        all_services: true,
        service_refs: vec![],
        reason: None,
        created_by: "issuer".into(),
        amount: None,
        service_limits: vec![],
        request_id: None,
    };
    for kind in [
        BillingTargetKind::AllUsers,
        BillingTargetKind::Groups,
        BillingTargetKind::OrgMembers,
    ] {
        let mut invalid = input.clone();
        invalid.target_kind = kind;
        assert!(schedules::create_schedule(&db, invalid).await.is_err());
    }
    let mut invalid = input.clone();
    invalid.target_user_ids = vec![org.clone()];
    assert!(schedules::create_schedule(&db, invalid).await.is_err());
    let schedule = schedules::create_schedule(&db, input).await.unwrap();
    assert!(
        schedules::update_schedule(
            &db,
            &schedule.id,
            UpdateScheduleInput {
                target_kind: Some(BillingTargetKind::AllUsers),
                ..Default::default()
            }
        )
        .await
        .is_err()
    );
    assert!(
        schedules::update_schedule(
            &db,
            &schedule.id,
            UpdateScheduleInput {
                target_user_ids: Some(vec![org]),
                ..Default::default()
            }
        )
        .await
        .is_err()
    );
    let updated = schedules::update_schedule(
        &db,
        &schedule.id,
        UpdateScheduleInput {
            allow_org_transfer: Some(false),
            target_kind: Some(BillingTargetKind::AllUsers),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(!updated.allow_org_transfer);
    db.drop().await.unwrap();
}

use crate::services::billing::lago_client::{
    Entitlement, LagoAck, LagoApi, LagoError, LagoEvent, LagoUsage, LagoWalletTransaction,
    OwnerProvisionInput, WalletTransferInput, WalletTransferReceipt, WalletTransferReceiptLot,
};
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Clone, Copy)]
enum ProviderOutcome {
    CommitThenLoseResponse,
    TimeoutBeforeCommit,
    Rejected,
    ConflictingReceipt,
}
struct AtomicLago {
    outcome: ProviderOutcome,
    enabled: bool,
    calls: AtomicUsize,
    receipts: Mutex<Option<WalletTransferReceipt>>,
    reads: AtomicUsize,
    hold_on_eligibility: Mutex<Option<(Database, String)>>,
    old: DateTime<Utc>,
    recent: DateTime<Utc>,
}
#[async_trait::async_trait]
impl LagoApi for AtomicLago {
    fn supports_wallet_transfers(&self) -> bool {
        self.enabled
    }
    async fn wallet_transfer_eligible(&self, _: &str) -> AppResult<bool> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let race = self.hold_on_eligibility.lock().unwrap().take();
        if let Some((db, owner)) = race {
            set_payment_review(&db, &owner, true).await;
        }
        Ok(self.enabled)
    }
    async fn ensure_customer(&self, owner: &OwnerProvisionInput) -> AppResult<String> {
        Ok(owner.external_customer_id.clone())
    }
    async fn ensure_subscription(&self, owner: &str, _: &str) -> AppResult<String> {
        Ok(owner.into())
    }
    async fn record_event(&self, _: &LagoEvent) -> Result<LagoAck, LagoError> {
        unreachable!()
    }
    async fn record_events_batch(&self, _: &[LagoEvent]) -> Result<Vec<LagoAck>, LagoError> {
        unreachable!()
    }
    async fn current_usage(&self, customer: &str, subscription: &str) -> AppResult<LagoUsage> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(LagoUsage {
            customer_id: customer.into(),
            subscription_id: subscription.into(),
            raw: serde_json::json!({"customer_usage":{"amount_cents":2000,"total_amount_cents":2000,"currency":"USD"}}),
        })
    }
    async fn wallet_balance(&self, _: &str) -> AppResult<i64> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(100)
    }
    async fn entitlements(&self, _: &str) -> AppResult<Vec<Entitlement>> {
        Ok(vec![])
    }
    async fn wallet_transactions(&self, _: &str) -> AppResult<Vec<LagoWalletTransaction>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok([("old", self.old), ("recent", self.recent)]
            .into_iter()
            .map(|(id, settled)| LagoWalletTransaction {
                id: id.into(),
                status: "settled".into(),
                transaction_status: "purchased".into(),
                transaction_type: "inbound".into(),
                credit_amount: Credits::from_whole(50),
                remaining_credit: Some(Credits::from_whole(50)),
                reversed_purchase_transaction_id: None,
                name: None,
                settled_at: Some(settled),
                created_at: settled,
            })
            .collect())
    }
    async fn create_wallet_transfer(
        &self,
        input: &WalletTransferInput,
    ) -> AppResult<WalletTransferReceipt> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        match self.outcome {
            ProviderOutcome::Rejected => {
                return Err(AppError::ValidationError("immutable rejection".into()));
            }
            ProviderOutcome::ConflictingReceipt => {
                return Err(AppError::Conflict(
                    "immutable provider identity conflict".into(),
                ));
            }
            ProviderOutcome::TimeoutBeforeCommit if call == 0 => {
                return Err(AppError::BillingProviderUnavailable(
                    "simulated request lost".into(),
                ));
            }
            _ => {}
        }
        let mut saved = self.receipts.lock().unwrap();
        let receipt = WalletTransferReceipt {
            lago_id: "provider-transfer".into(),
            operation_id: input.operation_id.clone(),
            status: "committed".into(),
            currency: input.currency.clone(),
            rate_amount: input.rate_amount.clone(),
            amount_credits: input.amount_credits,
            source_wallet_id: input.source_wallet_id.clone(),
            destination_wallet_id: input.destination_wallet_id.clone(),
            source_transaction_id: "provider-source".into(),
            source_balance_credits: Credits::from_whole(40),
            destination_balance_credits: input.amount_credits,
            allocated_lots: input
                .source_lot_allocations
                .iter()
                .map(|lot| WalletTransferReceiptLot {
                    source_transaction_id: lot.source_transaction_id.clone(),
                    destination_transaction_id: format!("dest-{}", lot.source_transaction_id),
                    original_settled_at: if lot.source_transaction_id == "old" {
                        self.old
                    } else {
                        self.recent
                    },
                    amount_credits: lot.amount_credits,
                })
                .collect(),
            committed_at: Utc::now(),
        };
        *saved = Some(receipt.clone());
        if matches!(self.outcome, ProviderOutcome::TimeoutBeforeCommit) {
            return Ok(receipt);
        }
        // The provider committed, then the connection failed before receipt
        // delivery. The worker must read back without performing a new debit.
        Err(AppError::BillingProviderUnavailable(
            "simulated response loss".into(),
        ))
    }
    async fn wallet_transfer_receipt(&self, _: &str) -> AppResult<Option<WalletTransferReceipt>> {
        Ok(self.receipts.lock().unwrap().clone())
    }
}

async fn wallet_fixture(db: &Database, owner: &str) -> BillingWallet {
    let now = bson::DateTime::now();
    let id = Uuid::new_v4().to_string();
    let row = doc! {"_id":&id,"owner_id":owner,"lago_customer_id":owner,"lago_wallet_id":"personal",
    "lago_subscription_id":"subscription","plan_kind":"prepaid","collection_state":"good",
    "balance_credits":Credits::from_whole(80),"reserved_credits":Credits::ZERO,"pending_lago_debits":Credits::ZERO,
    "overdraft_cap_credits":Credits::ZERO,"has_payment_instrument":false,"exact_accounting_version":2,"balance_synced_at":now,"created_at":now,"updated_at":now};
    db.collection::<Document>(WALLETS)
        .insert_one(row)
        .await
        .unwrap();
    use crate::services::billing::ledger;
    ledger::append_chained_entry(
        db,
        ledger::exact_entry(
            owner,
            &id,
            "opening_balance",
            format!("wallet-opening:{id}"),
            ledger::transfer(
                format!("wallet:{owner}"),
                "external:lago".into(),
                Credits::from_whole(80),
            ),
            None,
        ),
        &ledger::TEST_BILLING_LEDGER_HMAC_KEY,
    )
    .await
    .unwrap();
    db.collection::<BillingWallet>(WALLETS)
        .find_one(doc! {"_id":id})
        .await
        .unwrap()
        .unwrap()
}

async fn set_payment_review(db: &Database, owner: &str, held: bool) {
    let wallet = db
        .collection::<BillingWallet>(WALLETS)
        .find_one(doc! {"owner_id": owner})
        .await
        .unwrap()
        .unwrap();
    let enrollment = crate::models::billing_wallet::StripeWalletEnrollment {
        stripe_account_id: "acct_test".into(),
        livemode: false,
        stripe_customer_id: "cus_test".into(),
        lago_wallet_id: wallet.lago_wallet_id.unwrap(),
        lago_subscription_id: wallet.lago_subscription_id.unwrap(),
        plan_code: "prepaid".into(),
        usage_verified_until: None,
        activated_at: None,
        reversal_holds: if held {
            vec!["disputed-purchase".into()]
        } else {
            vec![]
        },
    };
    db.collection::<Document>(WALLETS)
        .update_one(
            doc! {"owner_id":owner},
            doc! {"$set":{"stripe_enrollment":bson::to_bson(&enrollment).unwrap()}},
        )
        .await
        .unwrap();
}

fn payment_review_lago() -> AtomicLago {
    let now = bson::DateTime::now().to_chrono();
    AtomicLago {
        outcome: ProviderOutcome::CommitThenLoseResponse,
        enabled: true,
        calls: AtomicUsize::new(0),
        receipts: Mutex::new(None),
        reads: AtomicUsize::new(0),
        hold_on_eligibility: Mutex::new(None),
        old: now - chrono::Duration::days(364),
        recent: now - chrono::Duration::days(2),
    }
}

async fn money_snapshot(db: &Database) -> Vec<Vec<Document>> {
    let mut snapshot = Vec::new();
    for collection in [
        WALLETS,
        TRANSFERS,
        crate::models::billing_ledger::COLLECTION_NAME,
        crate::models::billing_transferred_purchase_lot::COLLECTION_NAME,
    ] {
        snapshot.push(
            db.collection::<Document>(collection)
                .find(doc! {})
                .sort(doc! {"_id":1})
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap(),
        );
    }
    snapshot
}

#[tokio::test]
async fn payment_review_refuses_source_before_provider_and_clear_retries_same_key() {
    let (db, actor, org, _) = fixture().await;
    wallet_fixture(&db, &actor).await;
    set_payment_review(&db, &actor, true).await;
    // Receiving value does not release the destination's independent hold.
    set_payment_review(&db, &org, true).await;
    let lago = payment_review_lago();
    let request = TransferInput {
        destination_org_id: org.clone(),
        source_kind: CreditTransferSourceKind::Wallet,
        source_grant_id: None,
        amount: Credits::from_whole(3),
        idempotency_key: "payment-review-retry".into(),
        note: None,
    };
    let before = money_snapshot(&db).await;
    let error = wallet::submit(&db, &lago, &actor, request.clone())
        .await
        .unwrap_err();
    assert!(matches!(error, AppError::WalletPaymentReview));
    assert_eq!(error.error_code(), 11308);
    assert_eq!(money_snapshot(&db).await, before);
    assert_eq!(lago.calls.load(Ordering::SeqCst), 0);
    assert_eq!(lago.reads.load(Ordering::SeqCst), 0);
    set_payment_review(&db, &actor, false).await;
    let (row, reused) = wallet::submit(&db, &lago, &actor, request.clone())
        .await
        .unwrap();
    assert!(!reused);
    // A later hold cannot strand an already-admitted provider operation.
    set_payment_review(&db, &actor, true).await;
    assert!(wallet::submit(&db, &lago, &actor, request).await.unwrap().1);
    wallet::recover(&db, &lago, Utc::now() + chrono::Duration::minutes(3))
        .await
        .unwrap();
    let saved = db
        .collection::<BillingCreditTransfer>(TRANSFERS)
        .find_one(doc! {"_id":row.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.status, CreditTransferStatus::Completed);
    assert_eq!(lago.calls.load(Ordering::SeqCst), 1);
    let destination = db
        .collection::<BillingWallet>(WALLETS)
        .find_one(doc! {"owner_id":org})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(destination.balance_credits, Credits::from_whole(3));
    assert_eq!(
        destination.stripe_enrollment.unwrap().reversal_holds,
        ["disputed-purchase"]
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn payment_review_race_aborts_manual_and_linked_prepare_without_movement() {
    for linked in [false, true] {
        let (db, actor, org, _, link) =
            funding_fixture(vec![CreditTransferSourceKind::Wallet]).await;
        wallet_fixture(&db, &actor).await;
        let lago = payment_review_lago();
        *lago.hold_on_eligibility.lock().unwrap() = Some((db.clone(), actor.clone()));
        let before = money_snapshot(&db).await;
        let budget_before = super::super::funding_links::get(&db, &link.id)
            .await
            .unwrap();
        let result = if linked {
            wallet::submit_linked(&db, &lago, &link, Credits::from_whole(3))
                .await
                .map(|_| ())
        } else {
            wallet::submit(
                &db,
                &lago,
                &actor,
                TransferInput {
                    destination_org_id: org,
                    source_kind: CreditTransferSourceKind::Wallet,
                    source_grant_id: None,
                    amount: Credits::from_whole(3),
                    idempotency_key: "payment-review-race".into(),
                    note: None,
                },
            )
            .await
            .map(|_| ())
        };
        assert!(matches!(result, Err(AppError::Conflict(_))));
        assert_eq!(lago.calls.load(Ordering::SeqCst), 0);
        // Only the concurrent hold writer changed financial state.
        db.collection::<Document>(WALLETS)
            .update_one(
                doc! {"owner_id":actor},
                doc! {"$unset":{"stripe_enrollment":""}},
            )
            .await
            .unwrap();
        assert_eq!(money_snapshot(&db).await, before);
        assert_eq!(
            bson::to_document(
                &super::super::funding_links::get(&db, &link.id)
                    .await
                    .unwrap()
            )
            .unwrap(),
            bson::to_document(&budget_before).unwrap()
        );
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn payment_review_linked_wallet_skips_lago_until_cleared_and_preserves_grant_fallback() {
    use crate::services::billing::funding_links;
    for allow_grant in [false, true] {
        let sources = if allow_grant {
            vec![
                CreditTransferSourceKind::Wallet,
                CreditTransferSourceKind::Grant,
            ]
        } else {
            vec![CreditTransferSourceKind::Wallet]
        };
        let (db, donor, _, _, link) = funding_fixture(sources).await;
        wallet_fixture(&db, &donor).await;
        set_payment_review(&db, &donor, true).await;
        let lago = payment_review_lago();
        let before = money_snapshot(&db).await;
        assert!(matches!(
            wallet::submit_linked(&db, &lago, &link, Credits::from_whole(3)).await,
            Err(AppError::WalletPaymentReview)
        ));
        assert_eq!(money_snapshot(&db).await, before);
        let now = Utc::now();
        funding_links::reconcile(&db, Some(&lago), now)
            .await
            .unwrap();
        assert_eq!(lago.calls.load(Ordering::SeqCst), 0);
        assert_eq!(lago.reads.load(Ordering::SeqCst), 0);
        let live = funding_links::get(&db, &link.id).await.unwrap();
        assert_eq!(live.total_reserved, Credits::ZERO);
        assert!(live.active_replenishment_transfer_id.is_none());
        if allow_grant {
            let row = db
                .collection::<BillingCreditTransfer>(TRANSFERS)
                .find_one(doc! {})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(row.source_kind, CreditTransferSourceKind::Grant);
            assert_eq!(row.status, CreditTransferStatus::Completed);
            assert_eq!(live.total_transferred, Credits::from_whole(3));
        } else {
            assert_eq!(money_snapshot(&db).await, before);
            assert_eq!(live.total_transferred, Credits::ZERO);
            set_payment_review(&db, &donor, false).await;
            // Admission rechecks cooldown against real UTC inside its transaction.
            db.collection::<Document>(crate::models::billing_funding_link::COLLECTION_NAME)
                .update_one(
                    doc! {"_id":&link.id},
                    doc! {"$set":{"last_attempt_at":bson::DateTime::from_chrono(now - chrono::Duration::minutes(2))}},
                )
                .await
                .unwrap();
            funding_links::reconcile(&db, Some(&lago), Utc::now())
                .await
                .unwrap();
            wallet::recover(&db, &lago, now + chrono::Duration::minutes(5))
                .await
                .unwrap();
            let live = funding_links::get(&db, &link.id).await.unwrap();
            assert_eq!(live.total_transferred, Credits::from_whole(3));
            assert_eq!(live.total_reserved, Credits::ZERO);
            assert_eq!(lago.calls.load(Ordering::SeqCst), 1);
        }
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn paid_transfer_readback_recovers_without_double_debit_and_preserves_ages() {
    let (db, actor, org, _) = fixture().await;
    let source = wallet_fixture(&db, &actor).await;
    // External-purchase lots are ordinary purchased inbounds. Their Stripe
    // receipt stays on the source order while the transferred lot keeps age.
    db.collection::<Document>(crate::models::billing_topup_session::COLLECTION_NAME)
        .insert_one(doc! {"_id":"stripe-topup", "owner_id": &actor,
            "lago_wallet_transaction_id":"old", "stripe_purchase": {"checkout_session_id":"cs_test_external", "subtotal_minor":5000_i64, "total_minor":5000_i64}})
        .await.unwrap();
    // Persisted purchased-lot timestamps use BSON millisecond precision.
    let now = bson::DateTime::now().to_chrono();
    let lago = AtomicLago {
        outcome: ProviderOutcome::CommitThenLoseResponse,
        enabled: true,
        calls: AtomicUsize::new(0),
        receipts: Mutex::new(None),
        reads: AtomicUsize::new(0),
        hold_on_eligibility: Mutex::new(None),
        old: now - chrono::Duration::days(364),
        recent: now - chrono::Duration::days(2),
    };
    let request = TransferInput {
        destination_org_id: org.clone(),
        source_kind: CreditTransferSourceKind::Wallet,
        source_grant_id: None,
        amount: Credits::from_whole(60),
        idempotency_key: "paid-transfer-01".into(),
        note: None,
    };
    let disabled = AtomicLago {
        outcome: ProviderOutcome::CommitThenLoseResponse,
        enabled: false,
        calls: AtomicUsize::new(0),
        receipts: Mutex::new(None),
        reads: AtomicUsize::new(0),
        hold_on_eligibility: Mutex::new(None),
        old: lago.old,
        recent: lago.recent,
    };
    assert!(matches!(
        wallet::submit(&db, &disabled, &actor, request.clone()).await,
        Err(AppError::CreditTransferUnsupported(_))
    ));
    assert_eq!(disabled.calls.load(Ordering::SeqCst), 0);
    let (held, reused) = wallet::submit(&db, &lago, &actor, request.clone())
        .await
        .unwrap();
    assert!(!reused);
    assert_eq!(held.status, CreditTransferStatus::SourceHeld);
    let saved = db
        .collection::<BillingWallet>(WALLETS)
        .find_one(doc! {"_id":&source.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.available_credits().unwrap(), Credits::from_whole(20));
    let (same, reused) = wallet::submit(&db, &lago, &actor, request).await.unwrap();
    assert_eq!(same.id, held.id);
    assert!(reused);
    use crate::services::billing::sandbox_standing::pair_fixture;
    pair_fixture::seed(&db, &[&actor, &org]).await;
    wallet::recover(&db, &lago, now + chrono::Duration::minutes(3))
        .await
        .unwrap();
    let final_row = db
        .collection::<BillingCreditTransfer>(TRANSFERS)
        .find_one(doc! {"_id":held.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(final_row.status, CreditTransferStatus::Completed);
    pair_fixture::assert_removed(&db, &[&actor, &org]).await;
    assert_eq!(lago.calls.load(Ordering::SeqCst), 1);
    let source = db
        .collection::<BillingWallet>(WALLETS)
        .find_one(doc! {"owner_id":&actor})
        .await
        .unwrap()
        .unwrap();
    let dest = db
        .collection::<BillingWallet>(WALLETS)
        .find_one(doc! {"owner_id":&org})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        source
            .balance_credits
            .checked_add(dest.balance_credits)
            .unwrap(),
        Credits::from_whole(80)
    );
    assert_eq!(dest.balance_credits, Credits::from_whole(60));
    assert!(source.active_wallet_transfer.is_none() && dest.active_wallet_transfer.is_none());
    let receipt: WalletTransferReceipt =
        serde_json::from_str(final_row.provider_receipt.as_deref().unwrap()).unwrap();
    assert_eq!(
        receipt.allocated_lots[0].amount_credits,
        Credits::from_whole(30)
    );
    assert_eq!(
        receipt.allocated_lots[1].amount_credits,
        Credits::from_whole(30)
    );
    assert_eq!(receipt.allocated_lots[0].original_settled_at, lago.old);
    let topup = db
        .collection::<Document>(crate::models::billing_topup_session::COLLECTION_NAME)
        .find_one(doc! {"_id":"stripe-topup"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        Credits::from_bson(
            topup.get("transferred_out_credits").unwrap().clone(),
            1_000_000_000_000
        )
        .unwrap(),
        Credits::from_whole(30)
    );
    assert_eq!(
        topup
            .get_document("stripe_purchase")
            .unwrap()
            .get_str("checkout_session_id")
            .unwrap(),
        "cs_test_external"
    );
    let lot = db.collection::<crate::models::billing_transferred_purchase_lot::BillingTransferredPurchaseLot>(crate::models::billing_transferred_purchase_lot::COLLECTION_NAME)
        .find_one(doc! {"owner_id": &org, "source_lago_purchase_txn_id":"old"}).await.unwrap().unwrap();
    assert_eq!(lot.original_settled_at, lago.old);
    assert_eq!(lot.expires_at, lago.old + chrono::Duration::days(365));

    let report = super::super::ledger::verify_chain(
        &db,
        &super::super::ledger::TEST_BILLING_LEDGER_HMAC_KEY,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(report.status, super::super::ledger::BillingLedgerStatus::Ok);
    super::super::account_reconciliation::run_once(&db)
        .await
        .unwrap();
    let status = db
        .collection::<crate::models::chain_verify_status::ChainVerifyStatus>(
            crate::models::chain_verify_status::COLLECTION_NAME,
        )
        .find_one(doc! {"_id":super::super::account_reconciliation::CHECK_ID})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        status.outcome,
        crate::models::chain_verify_status::ChainVerifyOutcome::Ok
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn paid_transfer_recovers_missing_receipt_rejects_subcent_and_releases_definitive_rejection()
{
    for outcome in [
        ProviderOutcome::TimeoutBeforeCommit,
        ProviderOutcome::Rejected,
        ProviderOutcome::ConflictingReceipt,
    ] {
        let (db, actor, org, _) = fixture().await;
        let source = wallet_fixture(&db, &actor).await;
        let now = Utc::now();
        let lago = AtomicLago {
            outcome,
            enabled: true,
            calls: AtomicUsize::new(0),
            receipts: Mutex::new(None),
            reads: AtomicUsize::new(0),
            hold_on_eligibility: Mutex::new(None),
            old: now - chrono::Duration::days(364),
            recent: now - chrono::Duration::days(2),
        };
        let mut input = TransferInput {
            destination_org_id: org.clone(),
            source_kind: CreditTransferSourceKind::Wallet,
            source_grant_id: None,
            amount: "1.001".parse().unwrap(),
            idempotency_key: "provider-outcome".into(),
            note: None,
        };
        assert!(matches!(
            wallet::submit(&db, &lago, &actor, input.clone()).await,
            Err(AppError::ValidationError(_))
        ));
        assert_eq!(lago.calls.load(Ordering::SeqCst), 0);
        input.amount = Credits::from_whole(20);
        let (row, _) = wallet::submit(&db, &lago, &actor, input).await.unwrap();
        match outcome {
            ProviderOutcome::TimeoutBeforeCommit => {
                assert_eq!(row.status, CreditTransferStatus::SourceHeld);
                assert!(lago.receipts.lock().unwrap().is_none());
                wallet::recover(&db, &lago, now + chrono::Duration::seconds(10))
                    .await
                    .unwrap();
                let live = db
                    .collection::<BillingCreditTransfer>(TRANSFERS)
                    .find_one(doc! {"_id":row.id})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(live.status, CreditTransferStatus::Completed);
                assert_eq!(lago.calls.load(Ordering::SeqCst), 2);
            }
            ProviderOutcome::Rejected => {
                assert_eq!(row.status, CreditTransferStatus::Failed);
                let live = db
                    .collection::<BillingWallet>(WALLETS)
                    .find_one(doc! {"_id":source.id})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(live.pending_transfer_out_credits, Credits::ZERO);
                assert!(live.active_wallet_transfer.is_none());
                assert_eq!(live.balance_credits, Credits::from_whole(80));
            }
            ProviderOutcome::ConflictingReceipt => {
                assert_eq!(row.status, CreditTransferStatus::ManualReviewRequired);
                let diagnostics = super::super::startup_diagnostics(&db).await.unwrap();
                assert!(
                    diagnostics
                        .iter()
                        .any(|item| item.code == "billing_credit_transfer_recovery")
                );
                let live = db
                    .collection::<BillingWallet>(WALLETS)
                    .find_one(doc! {"_id":source.id})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(live.pending_transfer_out_credits, Credits::from_whole(20));
            }
            _ => unreachable!(),
        }
        db.drop().await.unwrap();
    }
}

#[derive(Default)]
struct FundingLago {
    calls: AtomicUsize,
    selections: AtomicUsize,
    posted: AtomicUsize,
    purchases: bool,
    deposit: Option<(Database, String)>,
}

#[async_trait::async_trait]
impl LagoApi for FundingLago {
    fn supports_wallet_transfers(&self) -> bool {
        true
    }
    async fn wallet_transfer_eligible(&self, _: &str) -> AppResult<bool> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(true)
    }
    async fn wallet_transactions(&self, _: &str) -> AppResult<Vec<LagoWalletTransaction>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.selections.fetch_add(1, Ordering::SeqCst) == 1
            && let Some((db, org)) = &self.deposit
        {
            db.collection::<Document>(WALLETS)
                .update_one(
                    doc! {"owner_id":org},
                    doc! {"$set":{"balance_credits":Credits::from_whole(10)}},
                )
                .await?;
        }
        let now = Utc::now();
        Ok(if self.purchases {
            vec![LagoWalletTransaction {
                id: "funding-purchase".into(),
                reversed_purchase_transaction_id: None,
                status: "settled".into(),
                transaction_status: "purchased".into(),
                transaction_type: "inbound".into(),
                credit_amount: Credits::from_whole(80),
                remaining_credit: Some(Credits::from_whole(80)),
                name: None,
                settled_at: Some(now),
                created_at: now,
            }]
        } else {
            vec![]
        })
    }
    async fn wallet_balance(&self, _: &str) -> AppResult<i64> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(if self.purchases { 80 } else { 0 })
    }
    async fn current_usage(&self, customer: &str, subscription: &str) -> AppResult<LagoUsage> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(LagoUsage {
            customer_id: customer.into(),
            subscription_id: subscription.into(),
            raw: serde_json::json!({"customer_usage":{"amount_cents":0,"total_amount_cents":0,"currency":"USD"}}),
        })
    }
    async fn create_wallet_transfer(
        &self,
        _: &WalletTransferInput,
    ) -> AppResult<WalletTransferReceipt> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.posted.fetch_add(1, Ordering::SeqCst);
        Err(AppError::Internal("Unexpected provider transfer".into()))
    }
    async fn ensure_customer(&self, _: &OwnerProvisionInput) -> AppResult<String> {
        unreachable!("Funding must not provision a customer")
    }
    async fn ensure_subscription(&self, _: &str, _: &str) -> AppResult<String> {
        unreachable!("Funding must not provision a subscription")
    }
    async fn record_event(&self, _: &LagoEvent) -> Result<LagoAck, LagoError> {
        unreachable!("Funding must not emit usage")
    }
    async fn record_events_batch(&self, _: &[LagoEvent]) -> Result<Vec<LagoAck>, LagoError> {
        unreachable!("Funding must not emit usage")
    }
    async fn entitlements(&self, _: &str) -> AppResult<Vec<Entitlement>> {
        unreachable!("Funding must not read entitlements")
    }
}

async fn funding_fixture(
    sources: Vec<CreditTransferSourceKind>,
) -> (
    Database,
    String,
    String,
    String,
    crate::models::billing_funding_link::BillingFundingLink,
) {
    use crate::models::feature_flag_override::COLLECTION_NAME as FLAGS;
    use crate::services::billing::funding_links::{self, LinkTerms};
    let (db, donor, org, grant) = fixture().await;
    crate::services::security_readiness_service::ready_test_replica(&db).await;
    for flag in [
        FLAG,
        crate::services::feature_flag_service::BILLING_FLAG_KEY,
    ] {
        db.collection::<Document>(FLAGS)
            .insert_one(doc! {"_id":Uuid::new_v4().to_string(),"flag_key":flag,
            "target_kind":"global","enabled":true,"created_at":bson::DateTime::now(),
            "updated_at":bson::DateTime::now(),"updated_by":"fixture"})
            .await
            .unwrap();
    }
    let link = funding_links::create(
        &db,
        &donor,
        &org,
        LinkTerms {
            allowed_source_kinds: sources,
            threshold: Credits::from_whole(10),
            replenish_amount: Credits::from_whole(3),
            period_kind: None,
            period_limit: None,
            total_limit: Credits::from_whole(30),
            expires_at: None,
            cooldown_secs: 60,
        },
        true,
    )
    .await
    .unwrap();
    db.collection::<Document>(crate::models::billing_funding_link::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&link.id},
            doc! {"$set":{"last_failure_code":"funding_source_insufficient_or_unavailable"}},
        )
        .await
        .unwrap();
    (db, donor, org, grant, link)
}

#[tokio::test]
async fn linked_funding_above_threshold_skips_all_sources_and_clears_stale_failures() {
    use crate::services::billing::funding_links;
    use CreditTransferSourceKind::{Grant, Wallet};
    for (sources, balance, org_grant) in [
        (vec![Wallet], 10, false),
        (vec![Wallet, Grant], 12, false),
        (vec![Grant], 10, false),
        (vec![Wallet, Grant], -2, true),
    ] {
        let (db, donor, org, grant, link) = funding_fixture(sources).await;
        wallet_fixture(&db, &donor).await;
        db.collection::<Document>(WALLETS)
            .update_one(
                doc! {"owner_id":&org},
                doc! {"$set":{"balance_credits":Credits::from_whole(balance)}},
            )
            .await
            .unwrap();
        let grants = db.collection::<CreditGrant>(GRANTS);
        if org_grant {
            let mut award = grants.find_one(doc! {"_id":&grant}).await.unwrap().unwrap();
            award.id = Uuid::new_v4().to_string();
            award.recipient_user_id = org.clone();
            award.allow_org_transfer = false;
            award.amount = Credits::from_whole(12);
            award.amount_credits = 12;
            award.remaining = Credits::from_whole(12);
            award.reserved = Credits::from_whole(2);
            grants.insert_one(award).await.unwrap();
        }
        // A depleted donor must not turn an already-funded destination into a failure.
        db.collection::<Document>(GRANTS)
            .update_one(
                doc! {"_id":&grant},
                doc! {"$set":{"remaining":Credits::ZERO,"status":"consumed"}},
            )
            .await
            .unwrap();
        let lago = FundingLago {
            purchases: true,
            ..Default::default()
        };
        let now = Utc::now();
        funding_links::reconcile(&db, Some(&lago), now)
            .await
            .unwrap();
        let live = funding_links::get(&db, &link.id).await.unwrap();
        assert_eq!(lago.calls.load(Ordering::SeqCst), 0);
        assert_eq!(live.last_failure_code, None);
        assert_eq!(
            live.last_attempt_at.unwrap().timestamp_millis(),
            now.timestamp_millis()
        );
        assert_eq!(live.total_reserved, Credits::ZERO);
        assert_eq!(
            db.collection::<Document>(TRANSFERS)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn linked_funding_unavailable_destination_skips_provider_and_records_destination_failure() {
    use crate::services::billing::funding_links;
    for unavailable in 0..4 {
        let (db, _, org, _, link) = funding_fixture(vec![CreditTransferSourceKind::Wallet]).await;
        let wallets = db.collection::<Document>(WALLETS);
        if unavailable == 0 {
            wallets.delete_one(doc! {"owner_id":&org}).await.unwrap();
        } else {
            let set = match unavailable {
                1 => doc! {"suspended":true},
                2 => doc! {"lago_wallet_id":null},
                _ => doc! {"lago_subscription_id":null},
            };
            wallets
                .update_one(doc! {"owner_id":&org}, doc! {"$set":set})
                .await
                .unwrap();
        }
        let lago = FundingLago::default();
        let now = Utc::now();
        funding_links::reconcile(&db, Some(&lago), now)
            .await
            .unwrap();
        let live = funding_links::get(&db, &link.id).await.unwrap();
        assert_eq!(
            live.last_failure_code.as_deref(),
            Some("destination_unavailable")
        );
        assert_eq!(
            live.last_attempt_at.unwrap().timestamp_millis(),
            now.timestamp_millis()
        );
        assert_eq!(lago.calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            db.collection::<Document>(TRANSFERS)
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn linked_funding_empty_purchased_wallet_falls_back_to_eligible_grant() {
    use crate::services::billing::funding_links;
    let (db, donor, _, grant, link) = funding_fixture(vec![
        CreditTransferSourceKind::Wallet,
        CreditTransferSourceKind::Grant,
    ])
    .await;
    wallet_fixture(&db, &donor).await;
    let lago = FundingLago::default();
    funding_links::reconcile(&db, Some(&lago), Utc::now())
        .await
        .unwrap();
    let live = funding_links::get(&db, &link.id).await.unwrap();
    assert!(lago.calls.load(Ordering::SeqCst) > 0);
    assert_eq!(lago.posted.load(Ordering::SeqCst), 0);
    assert_eq!(live.last_failure_code, None);
    assert_eq!(live.total_transferred, Credits::from_whole(3));
    assert_eq!(live.total_reserved, Credits::ZERO);
    let transfers: Vec<BillingCreditTransfer> = db
        .collection::<BillingCreditTransfer>(TRANSFERS)
        .find(doc! {})
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(transfers.len(), 1);
    assert_eq!(transfers[0].source_kind, CreditTransferSourceKind::Grant);
    assert_eq!(
        transfers[0].source_grant_id.as_deref(),
        Some(grant.as_str())
    );
    assert_eq!(transfers[0].status, CreditTransferStatus::Completed);
    assert_eq!(
        transfers[0].funding_link_id.as_deref(),
        Some(link.id.as_str())
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn linked_funding_concurrent_deposit_finishes_without_transfer_or_wallet_holds() {
    use crate::services::billing::funding_links;
    let (db, donor, org, _, link) = funding_fixture(vec![
        CreditTransferSourceKind::Wallet,
        CreditTransferSourceKind::Grant,
    ])
    .await;
    let source = wallet_fixture(&db, &donor).await;
    let lago = FundingLago {
        purchases: true,
        deposit: Some((db.clone(), org)),
        ..Default::default()
    };
    funding_links::reconcile(&db, Some(&lago), Utc::now())
        .await
        .unwrap();
    assert_eq!(lago.selections.load(Ordering::SeqCst), 2);
    assert_eq!(lago.posted.load(Ordering::SeqCst), 0);
    let live = funding_links::get(&db, &link.id).await.unwrap();
    assert_eq!(live.last_failure_code, None);
    assert!(live.last_attempt_at.is_some());
    assert_eq!(live.total_reserved, Credits::ZERO);
    assert_eq!(live.total_transferred, Credits::ZERO);
    assert_eq!(live.active_replenishment_transfer_id, None);
    let saved = db
        .collection::<BillingWallet>(WALLETS)
        .find_one(doc! {"_id":&source.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.balance_credits, source.balance_credits);
    assert_eq!(saved.pending_transfer_out_credits, Credits::ZERO);
    assert!(saved.active_wallet_transfer.is_none());
    assert_eq!(
        db.collection::<Document>(WALLETS)
            .count_documents(doc! {"active_wallet_transfer":{"$ne":null}})
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        db.collection::<Document>(TRANSFERS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn linked_offers_require_dual_consent_and_replenishment_conserves_lifetime_budget() {
    use crate::models::{
        billing_funding_link::{FundingLinkPeriodKind, FundingLinkStatus},
        feature_flag_override::COLLECTION_NAME as FLAGS,
        org_membership::MemberScopeSource,
    };
    use crate::services::billing::funding_links::{self, LinkTerms};

    let (db, donor, org, grant) = fixture().await;
    crate::services::security_readiness_service::ready_test_replica(&db).await;
    let now = Utc::now();
    for flag in [
        FLAG,
        crate::services::feature_flag_service::BILLING_FLAG_KEY,
    ] {
        db.collection::<Document>(FLAGS)
            .insert_one(doc! {"_id":Uuid::new_v4().to_string(),"flag_key":flag,
            "target_kind":"global","enabled":true,"created_at":bson::DateTime::now(),
            "updated_at":bson::DateTime::now(),"updated_by":"fixture"})
            .await
            .unwrap();
    }
    let admin = Uuid::new_v4().to_string();
    db.collection::<User>(USERS)
        .insert_one(test_user(&admin, UserType::Person))
        .await
        .unwrap();
    crate::services::org_service::create_membership(
        &db,
        &org,
        &admin,
        OrgRole::Admin,
        MemberScopeSource::Inherit,
        None,
    )
    .await
    .unwrap();
    let membership = crate::services::org_service::get_active_membership(&db, &org, &donor)
        .await
        .unwrap()
        .unwrap();
    crate::services::org_service::update_membership(
        &db,
        &membership.id,
        Some(OrgRole::Member),
        None,
        None,
    )
    .await
    .unwrap();
    let terms = LinkTerms {
        allowed_source_kinds: vec![CreditTransferSourceKind::Grant],
        threshold: Credits::from_whole(100),
        replenish_amount: Credits::from_whole(3),
        period_kind: Some(FundingLinkPeriodKind::Daily),
        period_limit: Some(Credits::from_whole(5)),
        total_limit: Credits::from_whole(6),
        expires_at: None,
        cooldown_secs: 60,
    };
    assert!(
        funding_links::create(&db, &donor, &org, terms.clone(), true)
            .await
            .is_err()
    );
    let offer = funding_links::create(&db, &donor, &org, terms.clone(), false)
        .await
        .unwrap();
    assert_eq!(offer.status, FundingLinkStatus::PendingOrgApproval);
    assert!(
        funding_links::create(&db, &donor, &org, terms.clone(), false)
            .await
            .is_err()
    );
    let admin_offer = funding_links::create(&db, &admin, &org, terms.clone(), false)
        .await
        .unwrap();
    assert_eq!(
        funding_links::list(&db, &donor, None).await.unwrap().len(),
        1
    );
    assert!(funding_links::list(&db, &donor, Some(&org)).await.is_err());
    assert_eq!(
        funding_links::list(&db, &admin, Some(&org))
            .await
            .unwrap()
            .len(),
        2
    );
    assert!(
        funding_links::attach(&db, &donor, &offer.id, offer.consent_revision)
            .await
            .is_err()
    );
    assert!(
        funding_links::update(&db, &admin, &offer.id, offer.revision, terms.clone(), false)
            .await
            .is_err()
    );
    funding_links::reconcile(&db, None, now).await.unwrap();
    assert_eq!(
        db.collection::<Document>(TRANSFERS)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    let edited =
        funding_links::update(&db, &donor, &offer.id, offer.revision, terms.clone(), false)
            .await
            .unwrap();
    assert!(
        funding_links::attach(&db, &admin, &offer.id, offer.consent_revision)
            .await
            .is_err()
    );
    let active = funding_links::attach(&db, &admin, &offer.id, edited.consent_revision)
        .await
        .unwrap();
    assert!(
        funding_links::attach(&db, &admin, &admin_offer.id, admin_offer.consent_revision)
            .await
            .is_err()
    );

    // Both transfers below belong to one UTC day.
    let mut now = Utc::now() + chrono::Duration::seconds(1);
    let next_transfer = now + chrono::Duration::seconds(61);
    if next_transfer.date_naive() != now.date_naive() {
        now = next_transfer;
    }
    let (first, second) = tokio::join!(
        funding_links::reconcile(&db, None, now),
        funding_links::reconcile(&db, None, now)
    );
    first.unwrap();
    second.unwrap();
    let current = funding_links::get(&db, &active.id).await.unwrap();
    assert_eq!(current.total_transferred, Credits::from_whole(3));
    funding_links::reconcile(&db, None, now + chrono::Duration::seconds(61))
        .await
        .unwrap();
    let current = funding_links::get(&db, &active.id).await.unwrap();
    assert_eq!(current.total_transferred, Credits::from_whole(5));
    let paused = funding_links::set_paused(&db, &donor, &offer.id, current.revision, true)
        .await
        .unwrap();
    assert_eq!(paused.status, FundingLinkStatus::Paused);
    funding_links::reconcile(&db, None, now + chrono::Duration::days(1))
        .await
        .unwrap();
    assert_eq!(
        funding_links::get(&db, &offer.id)
            .await
            .unwrap()
            .total_transferred,
        Credits::from_whole(5)
    );
    assert!(
        funding_links::set_paused(&db, &admin, &offer.id, paused.revision, false)
            .await
            .is_err()
    );
    let both = funding_links::set_paused(&db, &admin, &offer.id, paused.revision, true)
        .await
        .unwrap();
    assert!(both.paused_by_donor && both.paused_by_org);
    let donor_resumed = funding_links::set_paused(&db, &donor, &offer.id, both.revision, false)
        .await
        .unwrap();
    assert_eq!(donor_resumed.status, FundingLinkStatus::Paused);
    assert!(donor_resumed.paused_by_org && !donor_resumed.paused_by_donor);
    assert!(
        funding_links::set_paused(&db, &donor, &offer.id, donor_resumed.revision, false)
            .await
            .is_err()
    );
    db.collection::<Document>(FLAGS)
        .update_one(doc! {"flag_key":FLAG}, doc! {"$set":{"enabled":false}})
        .await
        .unwrap();
    assert!(
        funding_links::set_paused(&db, &admin, &offer.id, donor_resumed.revision, false)
            .await
            .is_err()
    );
    db.collection::<Document>(FLAGS)
        .update_one(doc! {"flag_key":FLAG}, doc! {"$set":{"enabled":true}})
        .await
        .unwrap();
    funding_links::set_paused(&db, &admin, &offer.id, donor_resumed.revision, false)
        .await
        .unwrap();
    funding_links::reconcile(&db, None, now + chrono::Duration::days(1))
        .await
        .unwrap();
    let current = funding_links::get(&db, &offer.id).await.unwrap();
    assert_eq!(current.total_transferred, Credits::from_whole(6));
    assert_eq!(current.current_period_transferred, Credits::from_whole(1));
    let parent = db
        .collection::<CreditGrant>(GRANTS)
        .find_one(doc! {"_id":&grant})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(parent.remaining, Credits::from_whole(4));
    crate::services::org_service::revoke_membership_as(
        &db,
        &org,
        &donor,
        &crate::services::audit_service::AuditActor {
            user_id: donor.clone(),
            ip_address: None,
            user_agent: None,
            api_key_id: None,
            api_key_name: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        funding_links::get(&db, &offer.id).await.unwrap().status,
        FundingLinkStatus::Revoked
    );
    assert_eq!(
        funding_links::list(&db, &donor, None).await.unwrap()[0].total_transferred,
        Credits::from_whole(6)
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn funding_http_requires_human_and_member_offer_admin_acceptance() {
    use crate::models::{
        feature_flag_override::COLLECTION_NAME as FLAGS, org_membership::MemberScopeSource,
    };
    use crate::test_utils::{test_app_config, test_app_state_with_config};
    use axum::{
        body::{Body, to_bytes},
        extract::ConnectInfo,
        http::{Request, StatusCode},
    };
    use serde_json::{Value, json};
    use tower::ServiceExt;

    let (db, admin, org, grant) = fixture().await;
    crate::services::role_service::seed_system_roles(&db)
        .await
        .unwrap();
    crate::services::security_readiness_service::ready_test_replica(&db).await;
    for flag in [
        FLAG,
        crate::services::feature_flag_service::BILLING_FLAG_KEY,
    ] {
        db.collection::<Document>(FLAGS).insert_one(doc! {"_id":Uuid::new_v4().to_string(),
           "flag_key":flag,"target_kind":"global","enabled":true,
           "created_at":bson::DateTime::now(),"updated_at":bson::DateTime::now(),"updated_by":"fixture"})
            .await.unwrap();
    }
    let member = Uuid::new_v4().to_string();
    let viewer = Uuid::new_v4().to_string();
    let stranger = Uuid::new_v4().to_string();
    for id in [&member, &viewer, &stranger] {
        db.collection::<User>(USERS)
            .insert_one(test_user(id, UserType::Person))
            .await
            .unwrap();
    }
    for (id, role) in [(&member, OrgRole::Member), (&viewer, OrgRole::Viewer)] {
        crate::services::org_service::create_membership(
            &db,
            &org,
            id,
            role,
            MemberScopeSource::Inherit,
            None,
        )
        .await
        .unwrap();
    }
    let mut config = test_app_config();
    config.billing_enabled = true;
    let state = test_app_state_with_config(db.clone(), config);
    let token = |id: &str| {
        crate::crypto::jwt::generate_access_token(
            &state.jwt_keys,
            &state.config,
            &Uuid::parse_str(id).unwrap(),
            "",
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap()
    };
    let admin_token = token(&admin);
    let member_token = token(&member);
    let viewer_token = token(&viewer);
    let outsider_token = token(&stranger);
    let (_, router) = crate::routes::build_router_with_state(state.clone());
    let router = router.with_state(state.clone());
    let request = |method: &'static str, path: String, token: Option<String>, body: Value| {
        let router = router.clone();
        let origin = state.config.frontend_url.clone();
        async move {
            let mut request = Request::builder()
                .method(method)
                .uri(path)
                .header("Content-Type", "application/json")
                .header("Origin", origin);
            if let Some(token) = token {
                request = request.header("Authorization", format!("Bearer {token}"));
            }
            let mut request = request.body(Body::from(body.to_string())).unwrap();
            request.extensions_mut().insert(ConnectInfo(
                "127.0.0.1:41000".parse::<std::net::SocketAddr>().unwrap(),
            ));
            let response = router.oneshot(request).await.unwrap();
            let status = response.status();
            let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
            let payload = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
            (status, payload)
        }
    };
    let base = "/api/v1/billing/funding-links";
    let body = json!({"org_id":org,"attach_now":false,"allowed_source_kinds":["grant"],"threshold":"10",
        "replenish_amount":"2","total_limit":"10","consent_confirmed":true});
    let (status, _) = request("POST", base.into(), None, body.clone()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    for token in [viewer_token, outsider_token] {
        let (status, _) = request("POST", base.into(), Some(token), body.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let (status, offer) = request(
        "POST",
        base.into(),
        Some(member_token.clone()),
        body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{offer}");
    assert_eq!(offer["status"], "pending_org_approval");
    let (status, offers) = request(
        "GET",
        format!("{base}?owner_id={org}"),
        Some(admin_token.clone()),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(offers["links"][0]["donor_user_id"], member);
    assert!(offers["links"][0]["donor_display_name"].as_str().is_some());
    let (status, _) = request(
        "GET",
        format!("{base}?owner_id={org}"),
        Some(member_token.clone()),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let attach = format!("{base}/{}/attach", offer["id"].as_str().unwrap());
    let (status, _) = request(
        "POST",
        attach.clone(),
        Some(member_token),
        json!({"expected_consent_revision":1}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, attached) = request(
        "POST",
        attach,
        Some(admin_token.clone()),
        json!({"expected_consent_revision":1}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{attached}");
    assert_eq!(attached["status"], "active");
    let (status, unsupported) = request(
        "POST",
        "/api/v1/billing/transfers".into(),
        Some(admin_token.clone()),
        json!({"destination_org_id":org,"source_kind":"wallet","amount":"1",
        "idempotency_key":Uuid::new_v4().to_string()}),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{unsupported}");
    assert_eq!(unsupported["error_code"], 13600);
    let (status, transfer) = request(
        "POST",
        "/api/v1/billing/transfers".into(),
        Some(admin_token),
        json!({"destination_org_id":org,"source_kind":"grant","source_grant_id":grant,
        "amount":"1.000000000001","idempotency_key":Uuid::new_v4().to_string()}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{transfer}");
    assert_eq!(transfer["status"], "completed");
    let member_membership = crate::services::org_service::get_active_membership(&db, &org, &member)
        .await
        .unwrap()
        .unwrap();
    crate::services::org_service::update_membership(
        &db,
        &member_membership.id,
        Some(OrgRole::Admin),
        None,
        None,
    )
    .await
    .unwrap();
    let (status, receipt) = request(
        "GET",
        format!(
            "/api/v1/billing/transfers/{}",
            transfer["id"].as_str().unwrap()
        ),
        Some(token(&member)),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(receipt["source_grant_id"].is_null());
    assert!(receipt["failure_message"].is_null());

    db.drop().await.unwrap();
}

#[tokio::test]
async fn transferable_schedule_policy_survives_calendar_seeding_and_recipient_cycles() {
    use super::super::schedules::{self, CreateScheduleInput};
    use crate::models::credit_schedule::{CreditExpiryPolicy, ScheduleRecurrence, ScheduleTiming};
    let (db, actor, org, _) = fixture().await;
    crate::services::security_readiness_service::ready_test_replica(&db).await;
    for timing in [ScheduleTiming::Calendar, ScheduleTiming::Recipient] {
        let schedule = schedules::create_schedule(
            &db,
            CreateScheduleInput {
                allow_org_transfer: true,
                amount_credits: 10,
                amount: None,
                service_limits: vec![],
                request_id: None,
                recurrence: ScheduleRecurrence::Monthly,
                timing,
                expiry: CreditExpiryPolicy::EndOfPeriod,
                target_kind: BillingTargetKind::SelectedUsers,
                target_user_ids: vec![actor.clone()],
                target_org_ids: vec![],
                target_group_ids: vec![],
                all_services: true,
                service_refs: vec![],
                reason: None,
                created_by: "issuer".into(),
            },
        )
        .await
        .unwrap();
        let now = Utc::now();
        if timing == ScheduleTiming::Calendar {
            schedules::seeding::seed_missing(&db, &schedule.id, Default::default(), now)
                .await
                .unwrap();
        } else {
            schedules::disburse_due(&db, now, 100).await.unwrap();
        }
        let grant = db
            .collection::<CreditGrant>(GRANTS)
            .find_one(doc! {"schedule_origin.schedule_id": &schedule.id})
            .await
            .unwrap()
            .expect("scheduled grant was issued");
        assert!(grant.allow_org_transfer);
        assert!(grant.issued_ledgered_at.is_some());
        let request = input(&org, &grant.id, "1", &Uuid::new_v4().to_string());
        let (receipt, _) = submit_grant(&db, &actor, request, true).await.unwrap();
        let child = db
            .collection::<CreditGrant>(GRANTS)
            .find_one(doc! {"_id": receipt.destination_grant_id.as_ref().unwrap()})
            .await
            .unwrap()
            .unwrap();
        assert!(!child.allow_org_transfer);
        assert!(child.schedule_origin.is_none());
        assert_eq!(child.expires_at, grant.expires_at);
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn transfer_completion_or_refusal_cannot_hide_a_raw_refund_from_partial_refresh() {
    use crate::{
        models::{
            service_billing::BillingMetric,
            usage_meter::{COLLECTION_NAME as METER, UsageFunding, UsageMeterRow, UsageStatus},
        },
        services::{
            billing::{
                meter, reconcile::mark_lago_acked, sandbox_financial_revision::REVISION_FIELD,
                sandbox_usage::delivery, webhook,
            },
            security_readiness_service::ready_test_replica,
        },
    };
    for committed in [true, false] {
        let (db, actor, org, _) = fixture().await;
        let source = wallet_fixture(&db, &actor).await;
        ready_test_replica(&db).await;
        let wallets = db.collection::<Document>(WALLETS);
        let key = doc! {"_id":&source.id};
        let balance = Credits::from_whole(if committed { 16 } else { 15 });
        wallets
            .update_one(
                key.clone(),
                doc! {"$set":{REVISION_FIELD:1_i64,"pending_lago_debits":Credits::from_whole(-2)}},
            )
            .await
            .unwrap();
        let rows = db.collection::<UsageMeterRow>(METER);
        let make_row = |metric| {
            let mut row = meter::new_meter_row(Utc::now());
            row.transaction_id = row.id.clone();
            row.billing_request_id = row.id.clone();
            row.billing_owner_id = actor.clone();
            row.actor_user_id = actor.clone();
            row.wallet_id = Some(source.id.clone());
            row.status = UsageStatus::Finalized;
            row.released = true;
            row.metric = metric;
            row
        };
        let mut refund = make_row(BillingMetric::SandboxCpuMillisSeconds);
        refund.operation = Some(delivery::RAW_ORIGIN.into());
        refund.quantity = Some(-2);
        refund.funding = Some(UsageFunding {
            settled: true,
            wallet_charge_credits: Some(Credits::from_whole(-2)),
            ..Default::default()
        });
        rows.insert_one(&refund).await.unwrap();
        let typed_wallets = db.collection::<BillingWallet>(WALLETS);
        let read = || typed_wallets.find_one(key.clone());
        let first = read().await.unwrap().unwrap();
        assert!(
            webhook::refresh_wallet_balance(&db, &first, balance)
                .await
                .unwrap()
                .is_some()
        );
        let mut ordinary = make_row(BillingMetric::Requests);
        ordinary.quantity = Some(1);
        rows.insert_one(&ordinary).await.unwrap();
        wallets
            .update_one(
                key.clone(),
                doc! {"$inc":{"pending_lago_debits":Credits::from_whole(1)}},
            )
            .await
            .unwrap();
        mark_lago_acked(&db, &refund.id).await.unwrap();
        let before = read().await.unwrap().unwrap();
        let mut lago = payment_review_lago();
        if !committed {
            lago.outcome = ProviderOutcome::Rejected;
        }
        let input = TransferInput {
            destination_org_id: org,
            source_kind: CreditTransferSourceKind::Wallet,
            source_grant_id: None,
            amount: Credits::from_whole(1),
            idempotency_key: "raw-refund-transfer".into(),
            note: None,
        };
        let (transfer, _) = wallet::submit(&db, &lago, &actor, input).await.unwrap();
        if committed {
            assert_eq!(transfer.status, CreditTransferStatus::SourceHeld);
            wallet::recover(&db, &lago, Utc::now() + chrono::Duration::minutes(3))
                .await
                .unwrap();
            let saved = db
                .collection::<BillingCreditTransfer>(TRANSFERS)
                .find_one(doc! {"_id":&transfer.id})
                .await
                .unwrap()
                .unwrap();
            assert_eq!(saved.status, CreditTransferStatus::Completed);
        } else {
            assert_eq!(transfer.status, CreditTransferStatus::Failed);
        }
        let after = read().await.unwrap().unwrap();
        assert!(after.balance_synced_at > before.balance_synced_at);
        assert_eq!(after.pending_lago_debits, Credits::from_whole(-1));
        assert_eq!(after.available_credits().unwrap(), Credits::from_whole(16));
        let partial = || webhook::refresh_wallet_balance(&db, &after, Credits::from_whole(17));
        assert!(partial().await.unwrap().is_none());
        // A clock on a different server can trail the last refresh. The meter
        // may also expire entirely before a successful full publication.
        rows.update_one(
            doc! {"_id":&refund.id},
            doc! {"$set":{"updated_at":bson::DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
        assert!(partial().await.unwrap().is_none());
        rows.delete_one(doc! {"_id":&refund.id}).await.unwrap();
        assert!(partial().await.unwrap().is_none());
        assert_eq!(
            read().await.unwrap().unwrap().available_credits().unwrap(),
            Credits::from_whole(16)
        );
        assert_eq!(
            wallets
                .find_one(key.clone())
                .await
                .unwrap()
                .unwrap()
                .get_bool(delivery::ACK_PENDING_REFRESH),
            Ok(true)
        );
        mark_lago_acked(&db, &ordinary.id).await.unwrap();
        let ready = read().await.unwrap().unwrap();
        assert!(
            webhook::refresh_wallet_balance(&db, &ready, Credits::from_whole(16))
                .await
                .unwrap()
                .is_some()
        );
        let refreshed = read().await.unwrap().unwrap();
        assert_eq!(refreshed.pending_lago_debits, Credits::ZERO);
        assert_eq!(
            refreshed.available_credits().unwrap(),
            Credits::from_whole(16)
        );
        assert_eq!(
            wallets
                .find_one(key)
                .await
                .unwrap()
                .unwrap()
                .get_bool(delivery::ACK_PENDING_REFRESH),
            Ok(false)
        );
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn credit_refill_legacy_reader_cannot_transfer_or_count_a_refill_as_scheduled() {
    let (db, actor, org, grant) = fixture().await;
    let raw = db.collection::<Document>(GRANTS);
    raw.update_one(doc! {"_id":&grant},doc! {"$set":{
        "allow_org_transfer":false, "refill_seq":1_i64,
        "refill_origin":{"base_grant_id":Uuid::new_v4().to_string(),"refill_id":Uuid::new_v4().to_string()}
    }}).await.unwrap();
    let mut old = raw.find_one(doc! {"_id":&grant}).await.unwrap().unwrap();
    let active = super::super::grants::list_active_for_user(&db, &actor, None)
        .await
        .unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].id, grant);
    old.remove("refill_seq");
    old.remove("refill_origin");
    let decoded: CreditGrant = bson::from_document(old).unwrap();
    assert_eq!(
        super::super::grants::available_grant(&decoded).unwrap(),
        Credits::from_whole(10)
    );
    assert!(decoded.schedule_origin.is_none());
    assert!(!grant_eligible(&decoded, Utc::now(), &org));
    assert!(
        submit_grant(
            &db,
            &actor,
            input(&org, &grant, "1", "refill-rejected"),
            true
        )
        .await
        .is_err()
    );
    assert_eq!(
        raw.count_documents(doc! {"schedule_origin.schedule_id":{"$exists":true}})
            .await
            .unwrap(),
        0
    );
    db.drop().await.unwrap();
}
