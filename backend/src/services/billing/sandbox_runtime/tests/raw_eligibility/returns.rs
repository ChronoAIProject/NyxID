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

#[tokio::test]
async fn correction_authority_follows_wallet_tax_on_retained_shares() {
    use crate::services::billing::taxes;

    let rates = super::super::rates::approved();
    for (cpu, initial, revised) in [(1001, 277_631_i128, 277_632_i128), (1000, 266_744, 266_744)] {
        let db = crate::test_utils::connect_transaction_test_database("sandbox_wallet_tax").await;
        let f = fixture_with_rates(db, |metric| rates[metric.as_str()].parse().unwrap()).await;
        let (producer, billing, mut event, mut bytes, mut statement) =
            ready_fact_with_allocation(&f, cpu, 240).await;
        *f.provider.tax_percent.lock().unwrap() = "8.875".parse().unwrap();
        taxes::invalidate_owner(&f.db, &f.owner)
            .await
            .unwrap()
            .unwrap();
        issue(
            &f,
            Credits::from_whole(1),
            Credits::from_pico(9_995_000).unwrap(),
        )
        .await;
        assert!(billing.apply_sandbox_usage().await.unwrap());
        assert_eq!(wallet(&f).await.pending_lago_debits.pico(), initial);
        let grants = f.db.collection::<Document>(GRANTS);
        let retained = grants.find_one(doc! {"_id":"gift"}).await.unwrap().unwrap();
        let checks = f.provider.wallet_checks.load(Ordering::SeqCst);
        let needs_proof = revised > initial;
        let disable_at = if needs_proof { 3 } else { 2 };
        for (revision, cpu, memory, expected) in
            [(2, cpu + 1, 230, revised), (3, 1000, 200, 223_194)]
        {
            if revision == disable_at {
                set_rollout(&f, CMA_SANDBOX_BILLING_FLAG_KEY, false).await;
            }
            revise_event(&mut event, &bytes, revision, cpu, memory);
            bytes = serde_json::to_vec(&event).unwrap();
            accept_event(&f, &producer, &bytes).await;
            statement = accept_statement(
                &f,
                &producer,
                &corrected_statement(&event, &bytes, &statement, revision),
            )
            .await;
            assert!(billing.apply_sandbox_usage().await.unwrap());
            assert_eq!(
                raw_status(&f, event["event_id"].as_str().unwrap()).await,
                FinancialStatus::Applied
            );
            assert_eq!(wallet(&f).await.pending_lago_debits.pico(), expected);
            assert_eq!(
                f.provider.wallet_checks.load(Ordering::SeqCst),
                checks + usize::from(needs_proof)
            );
            assert_eq!(
                grants.find_one(doc! {"_id":"gift"}).await.unwrap().unwrap(),
                retained
            );
            assert_eq!(
                balances(&f).await[&format!("wallet:{}", f.owner)],
                -expected
            );
            let booked = SettlementState::capture(&f).await;
            assert!(
                !sandbox_usage::custody::accept(&f.db, &producer, &bytes)
                    .await
                    .unwrap()
                    .0
            );
            assert!(!billing.apply_sandbox_usage().await.unwrap());
            booked.assert_unchanged(&f).await;
        }
        f.db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn taxed_fractional_delivery_agrees_with_the_ledger_after_a_repeated_return() {
    use crate::models::billing_usage_delivery::COLLECTION_NAME as DELIVERIES;
    use crate::services::billing::{
        sandbox_runtime::tests::raw_finance::isolate_wallet_readback, taxes,
    };

    let f = fixture("sandbox_taxed_return").await;
    let (producer, billing, mut event, bytes, statement) = ready_fact(&f).await;
    isolate_wallet_readback(&f.db).await;
    *f.provider.tax_percent.lock().unwrap() = "9.01".parse().unwrap();
    taxes::invalidate_owner(&f.db, &f.owner)
        .await
        .unwrap()
        .unwrap();
    issue(
        &f,
        Credits::from_whole(1),
        Credits::from_pico(9_995_000).unwrap(),
    )
    .await;
    let initial = wallet(&f).await;
    assert!(billing.apply_sandbox_usage().await.unwrap());
    let first = Credits::from_pico(2_796_107).unwrap();
    assert_eq!(wallet(&f).await.pending_lago_debits, first);
    let rows = f.db.collection::<Document>(USAGE);
    let age =
        doc! {"$set":{"updated_at":bson::DateTime::from_chrono(Utc::now() - Duration::minutes(1))}};
    let reconciler = billing.reconciler();
    f.provider.balance_readback.store(true, Ordering::SeqCst);
    rows.update_many(doc! {}, age.clone()).await.unwrap();
    let charged = reconciler.run_once().await.unwrap();
    assert_eq!((charged.pushed, charged.wallet_balance_refreshes), (2, 1));
    let paid = wallet(&f).await;
    assert_eq!(
        paid.balance_credits,
        initial.balance_credits.checked_sub(first).unwrap()
    );
    assert_eq!(paid.pending_lago_debits, Credits::ZERO);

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
    assert_eq!(wallet(&f).await.pending_lago_debits.pico(), -5_451);
    f.provider.lost_ack.store(true, Ordering::SeqCst);
    rows.update_many(doc! {"lago_acked":false}, age.clone())
        .await
        .unwrap();
    let lost = reconciler.run_once_failing_for_test(&["usage_push"]).await;
    assert_eq!((lost.retried, lost.wallet_balance_refreshes), (1, 0));
    let pending = wallet(&f).await;
    assert_eq!(pending.balance_credits, paid.balance_credits);
    assert_eq!(pending.pending_lago_debits.pico(), -5_451);
    let before = balances(&f).await;
    rows.update_many(doc! {"lago_acked":false}, age)
        .await
        .unwrap();
    let replay = reconciler.run_once().await.unwrap();
    assert_eq!((replay.pushed, replay.wallet_balance_refreshes), (1, 1));
    assert_eq!(f.provider.attempts.load(Ordering::SeqCst), 4);
    {
        let events = f.provider.events.lock().unwrap();
        assert_eq!(events.len(), 3);
        for units in [json!("0.500000"), json!("-0.500000"), json!(256)] {
            assert!(events.values().any(|e| e.properties.quantity == units));
        }
    }
    assert_eq!(f.db.collection::<Document>(DELIVERIES).count_documents(doc! {
        "state":"acknowledged","duplicate_acknowledgement":true,"properties.quantity":"-0.500000"
    }).await.unwrap(), 1);
    assert_eq!(
        rows.count_documents(doc! {"lago_acked":true})
            .await
            .unwrap(),
        3
    );
    let usage = f
        .provider
        .current_usage(&f.owner, "test-subscription")
        .await
        .unwrap();
    let accrued = extract_current_usage_credits(&usage.raw).unwrap();
    assert_eq!(accrued.pico(), 2_790_656);
    let settled = wallet(&f).await;
    assert_eq!(settled.pending_lago_debits, Credits::ZERO);
    assert_eq!(
        settled.balance_credits,
        initial.balance_credits.checked_sub(accrued).unwrap()
    );
    let grant =
        f.db.collection::<CreditGrant>(GRANTS)
            .find_one(doc! {"_id":"gift"})
            .await
            .unwrap()
            .unwrap();
    assert_eq!(grant.service_limits[0].consumed.pico(), 8_000_000);
    assert_eq!(
        grant.amount.checked_sub(grant.remaining).unwrap().pico(),
        8_000_000
    );
    let totals = balances(&f).await;
    assert_eq!(totals, before);
    assert_eq!(totals["grant:gift"], grant.remaining.pico());
    assert_eq!(totals[&format!("wallet:{}", f.owner)], -accrued.pico());
    assert_eq!(totals[&format!("tax:usage:{}", f.owner)], 230_656);
    assert_eq!(
        totals
            .iter()
            .filter(|(k, _)| k.starts_with("usage:"))
            .map(|(_, n)| *n)
            .sum::<i128>(),
        10_560_000
    );
    f.db.drop().await.unwrap();
}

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
        (Credits::from_whole(1), CreditGrantStatus::Expired),
        (cap, CreditGrantStatus::Consumed),
    ] {
        let f = fixture("sandbox_return_postings").await;
        let (producer, billing, mut event, bytes, statement) = ready_fact(&f).await;
        issue(&f, amount, cap).await;
        assert!(billing.apply_sandbox_usage().await.unwrap());
        let gifts = f.db.collection::<CreditGrant>(GRANTS);
        let closed = if status == CreditGrantStatus::Expired {
            gifts
                .update_one(
                    doc! {"_id":"gift"},
                    doc! {"$set":{"expires_at":bson::DateTime::now()}},
                )
                .await
                .unwrap();
            assert_eq!(
                grants::expire_due_grants(&f.db, Utc::now()).await.unwrap(),
                1
            );
            gifts.find_one(doc! {"_id":"gift"}).await.unwrap().unwrap()
        } else {
            let (closed, changed) = grants::request_revoke_grant(&f.db, "gift", Some("admin"))
                .await
                .unwrap();
            assert!(changed);
            closed
        };
        assert_eq!(closed.status, status);
        assert_eq!(closed.remaining, Credits::ZERO);
        assert_eq!(closed.service_limits[0].consumed, cap);
        assert_eq!(closed.net_consumption().unwrap(), cap);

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
        let after = gifts.find_one(doc! {"_id":"gift"}).await.unwrap().unwrap();
        assert_eq!(after.terminal_amount, closed.terminal_amount);
        assert_eq!(after.written_off_returns.pico(), 2_000_000);
        assert_eq!(after.net_consumption().unwrap().pico(), 8_000_000);
        assert_eq!(after.status, status);
        assert_eq!(after.remaining, Credits::ZERO);
        assert_eq!(after.service_limits[0].consumed.pico(), 8_000_000);
        assert_eq!(wallet(&f).await.pending_lago_debits.pico(), 2_560_000);
        let totals = balances(&f).await;
        assert_eq!(totals["grant:gift"], 0);
        let account = if status == CreditGrantStatus::Expired {
            "writeoff:grant_expired"
        } else {
            "writeoff:grant_revoked"
        };
        assert_eq!(totals[account], amount.pico() - 8_000_000);
        f.db.drop().await.unwrap();
    }
}
