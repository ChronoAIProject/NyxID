use super::*;
use crate::{
    models::{
        billing_ledger::{BillingLedgerEntry, COLLECTION_NAME as LEDGER, PostingSide},
        credit_grant::{COLLECTION_NAME as GRANTS, CreditGrant, CreditGrantStatus},
    },
    services::billing::{grants, ledger},
};
use futures::TryStreamExt;
use std::collections::BTreeMap;

async fn issue(f: &Fixture, amount: Credits, cap: Credits) {
    let mut row = gift(f, cap);
    row.insert("amount", amount);
    row.insert("remaining", amount);
    let mut grant: CreditGrant = bson::from_document(row.clone()).unwrap();
    f.db.collection::<Document>(GRANTS)
        .insert_one(row)
        .await
        .unwrap();
    grants::journal_issuance(&f.db, &mut grant, Utc::now()).await;
}

async fn balances(f: &Fixture) -> BTreeMap<String, i128> {
    let report = ledger::verify_chain(
        &f.db,
        &ledger::TEST_BILLING_LEDGER_HMAC_KEY,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    assert_eq!(report.status, ledger::BillingLedgerStatus::Ok);
    let mut balances = BTreeMap::<String, i128>::new();
    let mut entries =
        f.db.collection::<BillingLedgerEntry>(LEDGER)
            .find(doc! {})
            .await
            .unwrap();
    while let Some(entry) = entries.try_next().await.unwrap() {
        for posting in entry.postings {
            *balances.entry(posting.account).or_default() += match posting.side {
                PostingSide::Debit => posting.amount.pico(),
                PostingSide::Credit => -posting.amount.pico(),
            };
        }
    }
    assert_eq!(balances.values().sum::<i128>(), 0);
    balances
}

#[tokio::test]
async fn returns_to_closed_allocations_balance_the_writeoff() {
    let cap = Credits::from_pico(10_000_000).unwrap();
    for (amount, status) in [
        (Credits::from_whole(1), CreditGrantStatus::Revoked),
        (cap, CreditGrantStatus::Consumed),
    ] {
        let f = fixture("sandbox_return_postings").await;
        let (producer, billing, mut event, bytes, statement) = ready_fact(&f).await;
        issue(&f, amount, cap).await;
        assert!(billing.apply_sandbox_usage().await.unwrap());
        let closed = grants::request_revoke_grant(&f.db, "gift", Some("admin"))
            .await
            .unwrap();
        assert_eq!(closed.status, status);
        assert_eq!(closed.remaining, Credits::ZERO);
        assert_eq!(closed.service_limits[0].consumed, cap);

        revise_event(&mut event, &bytes, 2, 800, 256);
        let correction = serde_json::to_vec(&event).unwrap();
        accept_event(&f, &producer, &correction).await;
        accept_statement(
            &f,
            &producer,
            &corrected_statement(&event, &correction, &statement, 2),
        )
        .await;
        assert!(billing.apply_sandbox_usage().await.unwrap());
        let after =
            f.db.collection::<CreditGrant>(GRANTS)
                .find_one(doc! {"_id":"gift"})
                .await
                .unwrap()
                .unwrap();
        assert_eq!(after.status, status);
        assert_eq!(after.remaining, Credits::ZERO);
        assert_eq!(after.service_limits[0].consumed.pico(), 8_000_000);
        assert_eq!(wallet(&f).await.pending_lago_debits.pico(), 2_560_000);
        let totals = balances(&f).await;
        assert_eq!(totals["grant:gift"], 0);
        assert_eq!(totals["writeoff:grant_revoked"], amount.pico() - 8_000_000);
        f.db.drop().await.unwrap();
    }
}
