use super::*;
use bson::doc;

fn wallet() -> BillingWallet {
    let now = bson::DateTime::now();
    bson::from_document(doc!{
        "_id":"wallet","owner_id":"payer","lago_customer_id":"payer",
        "lago_wallet_id":"wallet","lago_subscription_id":"plan","plan_kind":"prepaid",
        "balance_credits":Credits::from_whole(10),"has_payment_instrument":false,
        "suspended":false,"collection_state":"good","created_at":now,"updated_at":now,"balance_synced_at":now,
    }).unwrap()
}

fn grant(w: &BillingWallet, seconds: i64) -> CreditGrant {
    let now = bson::DateTime::from_chrono(w.balance_synced_at);
    bson::from_document(doc!{
        "_id":"grant","batch_id":"batch","recipient_user_id":"payer","target_kind":"selected_users",
        "amount_credits":10_i64,"amount":Credits::from_whole(10),"remaining":Credits::from_whole(10),
        "scope":{"all_services":false,"service_ids":["service"]},"status":"active","issued_ledgered_at":now,
        "expires_at":bson::DateTime::from_chrono(w.balance_synced_at+Duration::seconds(seconds)),
        "granted_by":"admin","created_at":now,"updated_at":now,
        "service_limits":[{"key":"rule","service_ids":["service"],"service_slugs":["cma"],
        "limit":Credits::from_whole(6),"consumed":Credits::from_whole(2),"reserved":Credits::from_whole(4)}]
    }).unwrap()
}

#[test]
fn settled_sources_ignore_holds_and_obey_caps_scope_and_expiry_order() {
    let mut w = wallet();
    let now = w.balance_synced_at;
    let mut early = grant(&w, 60);
    let late = grant(&w, 120);
    let mut other = early.clone();
    other.scope.service_ids = vec!["another".into()];
    other.scope.service_slugs = vec!["cma".into()];
    let mut pending = early.clone();
    pending.issued_ledgered_at = None;
    let mut reclaimed = early.clone();
    reclaimed.revoke_requested_at = Some(now);
    w.pending_lago_debits = Credits::from_whole(3);
    w.pending_topup_expiry_credits = Credits::from_whole(2);
    w.pending_transfer_out_credits = Credits::from_whole(1);
    let total = |w: &BillingWallet, early: &CreditGrant| {
        let grants = [
            late.clone(),
            other.clone(),
            early.clone(),
            pending.clone(),
            reclaimed.clone(),
        ];
        let plan = plan_cma(now, "service", w, &grants).unwrap();
        assert_eq!(plan.grants[0].0.expires_at, early.expires_at);
        plan.total().unwrap()
    };
    assert_eq!(total(&w, &early), Credits::from_whole(12));
    w.reserved_credits = w.balance_credits;
    early.reserved = early.remaining;
    assert_eq!(total(&w, &early), Credits::from_whole(12));
    w.balance_credits = Credits::ZERO;
    assert_eq!(total(&w, &early), Credits::from_whole(2));
}

#[test]
fn lease_ends_at_last_support_or_freshness_to_the_millisecond() {
    let mut w = wallet();
    let now = w.balance_synced_at;
    let grants = [grant(&w, 60), grant(&w, 120)];
    let ms = Duration::milliseconds(1);
    let sync_end = now + Duration::seconds(300);
    let expiry = now + Duration::seconds(120);
    let read = |t, w: &BillingWallet| {
        plan_cma(t, "service", w, &grants)
            .unwrap()
            .answer(t, Credits::ZERO, Credits::from_whole(1), None)
            .unwrap()
    };
    assert_eq!(read(now, &w).until, sync_end);
    assert_eq!(read(now, &w).threshold, None);
    w.balance_credits = Credits::ZERO;
    assert_eq!(read(now, &w).until, expiry);
    assert!(read(now, &w).threshold.is_some());
    assert_eq!(read(expiry - ms, &w).reason, Reason::Ok);
    for t in [expiry, expiry + ms] {
        assert_eq!(read(t, &w).reason, Reason::CreditsExhausted);
    }
    assert_eq!(read(sync_end - ms, &w).until, sync_end);
    for t in [now - ms, sync_end, sync_end + ms] {
        let plan = plan_cma(t, "service", &w, &grants).unwrap();
        assert!(
            plan.answer(t, Credits::ZERO, Credits::from_whole(1), None)
                .is_err()
        );
    }
    w.balance_synced_at = now;
    w.overdraft_cap_credits = Credits::from_whole(100);
    let near = grant(&w, 600);
    let far = grant(&w, 601);
    for (g, low) in [(near, true), (far, false)] {
        let a = plan_cma(now, "service", &w, &[g])
            .unwrap()
            .answer(now, Credits::ZERO, Credits::from_whole(1), None)
            .unwrap();
        assert_eq!(a.threshold.is_some(), low);
        assert_eq!(a.until, sync_end);
    }
}

#[test]
fn a_small_permanent_balance_does_not_hide_a_near_expiry() {
    let mut w = wallet();
    let now = w.balance_synced_at;
    let mut large = grant(&w, 180);
    large.service_limits.clear();
    large.remaining = Credits::from_whole(100);
    large.amount = large.remaining;
    let mut small = grant(&w, 3600);
    small.expires_at = None;
    small.remaining = Credits::from_micros(10_000);
    let expiry = large.expires_at.unwrap();
    let limit = Credits::from_whole(1);
    for (balance, grants) in [
        (Credits::ZERO, vec![small, large.clone()]),
        (Credits::from_micros(10_000), vec![large]),
    ] {
        w.balance_credits = balance;
        let a = plan_cma(now, "service", &w, &grants)
            .unwrap()
            .answer(now, Credits::ZERO, limit, None)
            .unwrap();
        assert_eq!(a.reason, Reason::Ok);
        assert_eq!(a.threshold, Some(limit));
        assert_eq!(a.until, expiry);
        let next = plan_cma(expiry, "service", &w, &grants)
            .unwrap()
            .answer(expiry, Credits::ZERO, limit, a.threshold)
            .unwrap();
        assert_eq!(next.reason, Reason::Ok);
        assert_eq!(next.threshold, Some(limit));
        assert_eq!(next.until, now + Duration::minutes(5));
    }
}

#[test]
fn successive_expiries_bound_low_then_exhaustion() {
    let mut w = wallet();
    w.balance_credits = Credits::ZERO;
    let now = w.balance_synced_at;
    let grants = [grant(&w, 240), grant(&w, 60), grant(&w, 180)];
    // Each contributes four. Losing the first still leaves eight.
    let spent = Credits::from_whole(4);
    let at = |seconds| now + Duration::seconds(seconds);
    let read = |t| {
        plan_cma(t, "service", &w, &grants)
            .unwrap()
            .answer(t, spent, Credits::from_whole(1), None)
            .unwrap()
    };
    assert_eq!(read(now).threshold, Some(spent));
    assert_eq!(read(now).until, at(180));
    assert_eq!(read(at(60)).until, at(180));
    assert_eq!(read(at(180)).until, at(240));
    assert_eq!(read(at(240)).reason, Reason::CreditsExhausted);
}

#[test]
fn low_freezes_entry_threshold_until_double_even_after_spend_ages_out() {
    let mut w = wallet();
    let now = w.balance_synced_at;
    let pico = |n| Credits::from_pico(n).unwrap();
    let mut low = |balance, spent, previous| {
        w.balance_credits = pico(balance);
        plan_cma(now, "service", &w, &[])
            .unwrap()
            .answer(now, pico(spent), pico(5), previous)
            .unwrap()
            .threshold
    };
    assert_eq!(low(6, 0, None), None);
    assert_eq!(low(5, 0, None), Some(pico(5)));
    assert_eq!(low(4, 0, None), Some(pico(5)));
    assert_eq!(low(11, 10, None), None);
    let threshold = low(10, 10, None);
    assert_eq!(threshold, Some(pico(10)));
    assert_eq!(low(19, 0, threshold), threshold);
    assert_eq!(low(20, 21, threshold), threshold);
    assert_eq!(low(20, 0, threshold), None);
}

#[test]
fn restriction_start_tracks_only_transitions_into_restriction() {
    use Reason::*;
    assert_eq!(
        restriction_start(Ok, None, CreditsExhausted, 2).unwrap(),
        Some(2)
    );
    assert_eq!(
        restriction_start(CreditsExhausted, Some(2), CreditsExhausted, 3).unwrap(),
        Some(2)
    );
    for normal in [NotBilled, Ok] {
        assert_eq!(
            restriction_start(CreditsExhausted, Some(2), normal, 4).unwrap(),
            None
        );
        assert_eq!(
            restriction_start(normal, None, CreditsExhausted, 5).unwrap(),
            Some(5)
        );
        // A lost start must not keep a person with credit restricted.
        assert_eq!(
            restriction_start(CreditsExhausted, None, normal, 4).unwrap(),
            None
        );
    }
    for lost in [None, Some(0), Some(4)] {
        assert!(restriction_start(CreditsExhausted, lost, CreditsExhausted, 3).is_err());
        assert!(restriction_start(WalletOnHold, lost, CreditsExhausted, 3).is_err());
        assert!(restriction_start(CreditsExhausted, lost, WalletOnHold, 3).is_err());
    }
}

#[test]
fn first_expiry_exposing_debt_sets_both_risk_and_lease() {
    let mut w = wallet();
    let now = w.balance_synced_at;
    let mut first = grant(&w, 120);
    first.remaining = Credits::from_whole(3);
    let mut perpetual = grant(&w, 3600);
    perpetual.remaining = Credits::from_whole(2);
    perpetual.expires_at = None;
    let expiry = first.expires_at.unwrap();
    let answer = |w: &BillingWallet, time, grants: &[CreditGrant]| {
        plan_cma(time, "service", w, grants)
            .unwrap()
            .answer(time, Credits::ZERO, Credits::ZERO, None)
            .unwrap()
    };
    w.balance_credits = Credits::from_whole(-4);
    let grants = [perpetual, first.clone()];
    let a = answer(&w, now, &grants);
    assert_eq!(a.reason, Reason::Ok);
    assert_eq!(a.until, expiry);
    assert_eq!(a.threshold, Some(Credits::ZERO));
    assert_eq!(answer(&w, expiry, &grants).reason, Reason::CreditsExhausted);
    w.balance_credits = Credits::from_whole(-5);
    assert_eq!(answer(&w, now, &grants).reason, Reason::CreditsExhausted);
    w.balance_credits = w
        .balance_credits
        .checked_add(Credits::from_pico(1).unwrap())
        .unwrap();
    assert_eq!(answer(&w, now, &grants).reason, Reason::Ok);
    w.balance_credits = Credits::from_whole(-1);
    assert_eq!(answer(&w, now, &grants).threshold, None);
    assert_eq!(answer(&w, now, &[first.clone(), first]).until, expiry);
}

#[test]
fn settlement_and_read_agree_on_current_credit_even_when_the_forecast_is_low() {
    use crate::models::billing_wallet::CollectionState::{Good, PastDue};
    let mut w = wallet();
    let now = w.balance_synced_at;
    let c = Credits::from_whole;
    w.balance_credits = c(-2);
    let mut gift = grant(&w, 120);
    gift.service_limits.clear();
    let expiry = gift.expires_at.unwrap();
    for (state, at, left, expected) in [
        (Good, now, 4, Reason::Ok),
        (Good, now, 2, Reason::CreditsExhausted),
        (Good, expiry, 3, Reason::CreditsExhausted),
        (PastDue, now, 4, Reason::WalletOnHold),
        (PastDue, expiry, 3, Reason::WalletOnHold),
    ] {
        w.collection_state = state;
        let mut plan = plan_cma(now, "service", &w, std::slice::from_ref(&gift)).unwrap();
        plan.grants[0].1 = c(left);
        assert_eq!(plan.reason_after(at, Credits::ZERO).unwrap(), expected);

        let mut updated = gift.clone();
        updated.remaining = c(left);
        let read = plan_cma(at, "service", &w, &[updated])
            .unwrap()
            .answer(at, Credits::ZERO, c(1), None)
            .unwrap();
        assert_eq!(read.reason, expected);
        assert_eq!(read.threshold, Some(c(1)));
    }
}

#[test]
fn positive_sum_pays_every_fact_inside_the_buffer() {
    let c = Credits::from_whole;
    for base in 1..=12 {
        let tax = |cost: i64| (cost + 5) / 10;
        let full = c(base + tax(base));
        assert!(!buffer_covers_fact(
            full,
            full.checked_sub(Credits::from_pico(1).unwrap()).unwrap()
        ));
        assert!(buffer_covers_fact(full, full));
        for gift in 0..=16 {
            for wallet in -15..=8 {
                let rest = base - gift.min(base);
                let debit = rest + tax(rest);
                if gift + wallet > 0 && debit > 0 {
                    assert!(c(wallet - debit) > c(-base - tax(base)));
                }
                if gift >= base {
                    assert_eq!(debit, 0);
                }
            }
        }
    }
}

#[test]
fn disk_before_during_after_boundary_and_late_disk() {
    let history = [
        Restriction {
            start_ms: 1000,
            end_ms: Some(3000),
        },
        Restriction {
            start_ms: 6000,
            end_ms: None,
        },
    ];
    let disk = |start, end| is_usage_waived([0, 0, 1], 0, start, end, &history, false);
    assert!(!disk(0, 1000));
    assert!(disk(0, 1001));
    assert!(disk(1500, 2500));
    assert!(disk(2999, 4000));
    assert!(!disk(3000, 6000));
    assert!(disk(7000, 8000));
    assert!(is_usage_waived([0, 0, 1], 0, 3000, 4000, &[], true));
    for (quantities, uptime) in [
        ([1, 0, 1], 0),
        ([0, 1, 1], 0),
        ([0, 0, 0], 0),
        ([0, 0, 1], 1),
    ] {
        assert!(!is_usage_waived(
            quantities, uptime, 1000, 2000, &history, true
        ));
    }
}
