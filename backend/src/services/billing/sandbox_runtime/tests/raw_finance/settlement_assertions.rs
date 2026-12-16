use super::*;
use crate::models::{
    billing_ledger::{BillingLedgerEntry, BillingPosting, COLLECTION_NAME as LEDGER, PostingSide},
    billing_wallet::BillingWallet,
    sandbox_usage::{
        FactApplicationStatus,
        application::Application,
        fact_head::{COLLECTION_NAME as FACT_HEADS, FactHead},
    },
    usage_meter::UsageMeterRow,
};
use futures::TryStreamExt;

pub(in crate::services::billing::sandbox_runtime::tests) const FULL_QUANTITIES: [i64; 3] =
    [2_000, 512, 0];
pub(in crate::services::billing::sandbox_runtime::tests) const HALF_QUANTITIES: [i64; 3] =
    [1_000, 256, 0];

#[derive(Debug, PartialEq)]
pub(in crate::services::billing::sandbox_runtime::tests) struct SettlementState {
    pub(super) meter: Vec<Document>,
    pub(super) ledger: Vec<Document>,
    pub(in crate::services::billing::sandbox_runtime::tests) wallet: Document,
    pub(in crate::services::billing::sandbox_runtime::tests) floor: Option<Document>,
    pub(super) applications: Vec<Document>,
    heads: Vec<Document>,
}

impl SettlementState {
    pub(in crate::services::billing::sandbox_runtime::tests) async fn capture(f: &Fixture) -> Self {
        async fn rows(f: &Fixture, collection: &str) -> Vec<Document> {
            f.db.collection::<Document>(collection)
                .find(doc! {})
                .sort(doc! {"_id":1})
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap()
        }
        Self {
            meter: rows(f, USAGE).await,
            ledger: rows(f, LEDGER).await,
            wallet: f
                .db
                .collection::<Document>(WALLETS)
                .find_one(doc! {"owner_id":&f.owner})
                .await
                .unwrap()
                .unwrap(),
            floor: f
                .db
                .collection::<Document>(crate::db::SCHEMA_MIGRATIONS)
                .find_one(doc! {"_id":sandbox_usage::fleet::FINANCIAL_FLOOR})
                .await
                .unwrap(),
            applications: rows(f, APPLICATIONS).await,
            heads: rows(f, FACT_HEADS).await,
        }
    }

    pub(in crate::services::billing::sandbox_runtime::tests) async fn assert_unchanged(
        &self,
        f: &Fixture,
    ) {
        assert_eq!(&Self::capture(f).await, self);
    }

    pub(in crate::services::billing::sandbox_runtime::tests) fn assert_receipt_held(
        before: &EventRecord,
        after: &EventRecord,
    ) {
        Self::assert_receipt_held_at(before, after, before.next_application_fact);
    }

    pub(super) fn assert_receipt_held_at(before: &EventRecord, after: &EventRecord, cursor: u32) {
        assert_eq!(after.financial_status, FinancialStatus::Held);
        assert_eq!(after.next_application_fact, cursor);
        assert_eq!(after.payload_digest, before.payload_digest);
        assert_eq!(after.receipt_id, before.receipt_id);
        assert_eq!(after.has_applied_facts, before.has_applied_facts);
    }
}

pub(in crate::services::billing::sandbox_runtime::tests) enum Outcome {
    Applied([i64; 3]),
    Shadow,
}

pub(in crate::services::billing::sandbox_runtime::tests) async fn assert_settled(
    f: &Fixture,
    before: &SettlementState,
    event: &Value,
    fact_index: usize,
    epoch: &str,
    outcome: Outcome,
) -> SettlementState {
    let after = SettlementState::capture(f).await;
    let (status, quantities) = match outcome {
        Outcome::Applied(quantities) => (FactApplicationStatus::Applied, quantities),
        Outcome::Shadow => (FactApplicationStatus::Shadow, [0; 3]),
    };
    let price = Credits::from_pico(10_000).unwrap();
    let exposure = price.checked_mul(quantities.iter().sum()).unwrap();
    if status == FactApplicationStatus::Shadow {
        assert_eq!(after.wallet, before.wallet);
        assert_eq!(after.floor, before.floor);
    } else {
        let wallet_before: BillingWallet = bson::from_document(before.wallet.clone()).unwrap();
        let wallet_after: BillingWallet = bson::from_document(after.wallet.clone()).unwrap();
        assert_eq!(wallet_after.balance_credits, wallet_before.balance_credits);
        assert_eq!(
            wallet_after.pending_lago_debits,
            wallet_before
                .pending_lago_debits
                .checked_add(exposure)
                .unwrap()
        );
        if before.floor.is_some() {
            assert_eq!(after.floor, before.floor);
        } else {
            let floor = after
                .floor
                .as_ref()
                .expect("first application creates the floor");
            assert!(floor.get_datetime("created_at").is_ok());
        }
    }

    let fact = &event["facts"][fact_index];
    let fact_id = fact["fact_id"].as_str().unwrap();
    let revision = fact["evidence_revision"]
        .as_str()
        .unwrap()
        .parse::<i64>()
        .unwrap();
    let event_digest = digest(&serde_json::to_vec(event).unwrap());
    let applications = added_rows(&before.applications, &after.applications);
    assert_eq!(applications.len(), METRICS.len());
    let heads: Vec<_> = after
        .heads
        .iter()
        .filter(|head| head.get_str("fact_id").unwrap() == fact_id)
        .collect();
    assert_eq!(heads.len(), METRICS.len());
    let other_heads = |state: &SettlementState| {
        state
            .heads
            .iter()
            .filter(|head| head.get_str("fact_id").unwrap() != fact_id)
            .cloned()
            .collect::<Vec<_>>()
    };
    assert_eq!(other_heads(&after), other_heads(before));
    let meter = added_rows(&before.meter, &after.meter);
    let ledger = added_rows(&before.ledger, &after.ledger);
    let deliveries = quantities.iter().filter(|quantity| **quantity != 0).count();
    assert_eq!(meter.len(), deliveries);
    assert_eq!(ledger.len(), deliveries);
    for (metric, quantity) in METRICS.into_iter().zip(quantities) {
        let application: Application =
            bson::from_document(metric_row(&applications, metric).clone()).unwrap();
        let head: FactHead = bson::from_document(metric_row(&heads, metric).clone()).unwrap();
        assert_eq!(head.fact_id, fact_id);
        assert_eq!(head.evidence_revision, revision);
        assert_eq!(head.application_id, application.id);
        assert_eq!(head.owner_id, f.owner);
        assert_eq!(head.service_id, f.service.id);
        assert_eq!(head.status, status);
        assert_eq!(head.producer_namespace, application.producer_namespace);
        assert_eq!(application.fact_id, fact_id);
        assert_eq!(application.evidence_revision, revision);
        assert_eq!(application.event_digest, event_digest);
        assert_eq!(application.policy_epoch, epoch);
        assert_eq!(application.owner_id, head.owner_id);
        assert_eq!(application.service_id, head.service_id);
        assert_eq!(application.status, status);

        if status == FactApplicationStatus::Shadow {
            assert!(application.target.is_none());
            assert!(application.cumulative.is_empty());
        } else {
            assert!(application.target.is_some());
            assert_eq!(application.cumulative.len(), 1);
            assert_eq!(application.cumulative[0].price.rate, price);
        }
        if quantity == 0 {
            assert!(application.deliveries.is_empty());
        } else {
            let amount = price.checked_mul(quantity).unwrap();
            assert_delivery(&meter, &ledger, &application, quantity, amount);
        }
    }
    after
}

fn added_rows<'a>(before: &[Document], after: &'a [Document]) -> Vec<&'a Document> {
    for previous in before {
        assert!(
            after.contains(previous),
            "missing or changed row {previous:?}"
        );
    }
    after.iter().filter(|row| !before.contains(row)).collect()
}

fn metric_row<'a>(rows: &[&'a Document], metric: BillingMetric) -> &'a Document {
    rows.iter()
        .copied()
        .find(|row| row.get_str("metric").unwrap() == metric.as_str())
        .unwrap_or_else(|| panic!("missing {} row", metric.as_str()))
}

fn assert_delivery(
    meter: &[&Document],
    ledger: &[&Document],
    application: &Application,
    quantity: i64,
    amount: Credits,
) {
    assert_eq!(application.deliveries.len(), 1);
    let delivery = &application.deliveries[0];
    let row: UsageMeterRow =
        bson::from_document(metric_row(meter, application.metric).clone()).unwrap();
    let entry: BillingLedgerEntry =
        bson::from_document(metric_row(ledger, application.metric).clone()).unwrap();
    assert_eq!(row.id, delivery.row_id);
    assert_eq!(row.transaction_id, row.id);
    assert_eq!(row.billing_request_id, application.id);
    assert_eq!(row.billing_owner_id, application.owner_id);
    assert_eq!(row.quantity, Some(quantity));
    assert_eq!(delivery.quantity, quantity);
    assert_eq!(delivery.base, amount);
    assert_eq!(delivery.tax, Credits::ZERO);
    let funding = row.funding.unwrap();
    assert_eq!(funding.wallet_charge_credits, Some(amount));
    assert_eq!(funding.wallet_tax_credits, Some(Credits::ZERO));

    assert_eq!(entry.owner_id, row.billing_owner_id);
    assert_eq!(entry.reference_id, row.id);
    assert_eq!(
        entry.transaction_id.as_deref(),
        Some(row.transaction_id.as_str())
    );
    assert_eq!(entry.quantity, Some(quantity));
    assert_eq!(entry.movement.as_deref(), Some("usage_settled"));
    let usage = format!("usage:{}", row.id);
    let wallet = format!("wallet:{}", row.billing_owner_id);
    let (debit, credit, posted) = if amount < Credits::ZERO {
        (wallet, usage, -amount)
    } else {
        (usage, wallet, amount)
    };
    assert_eq!(
        entry.postings,
        [
            BillingPosting {
                account: debit,
                side: PostingSide::Debit,
                amount: posted,
            },
            BillingPosting {
                account: credit,
                side: PostingSide::Credit,
                amount: posted,
            },
        ]
    );
}
