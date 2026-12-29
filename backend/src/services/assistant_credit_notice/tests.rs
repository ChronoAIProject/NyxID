use super::*;

fn balance(amount: Credits) -> Observation {
    let now = Utc::now();
    Observation {
        version: 1,
        owner_id: "owner".into(),
        freshness: "current",
        observed_at: now,
        balance_synced_at: Some(now),
        maximum_age_seconds: 300,
        available: Some(amount),
        unit: "credits",
        fractional_digits: 12,
        wallet_status: if amount == Credits::ZERO {
            "exhausted"
        } else {
            "available"
        },
        allowances: vec![],
    }
}

fn model() -> Charge {
    Charge {
        service: "model".into(),
        slug: "model".into(),
        metrics: vec![BillingMetric::Tokens],
    }
}

#[test]
fn exact_wallet_plus_grants_and_confirmed_exhaustion() {
    let empty = balance(Credits::ZERO);
    assert_eq!(
        level(&empty, Credits::ZERO, &model()),
        Some(("exhausted", None))
    );
    let one = Credits::from_whole(1);
    assert_eq!(
        level(&empty, one, &model()),
        Some(("low", Some("1".into())))
    );
    assert_eq!(
        level(&balance(one), one, &model()),
        Some(("sufficient", None))
    );
    let almost = LOW_CREDITS
        .checked_sub(Credits::from_pico(1).unwrap())
        .unwrap();
    assert_eq!(
        level(&balance(almost), Credits::ZERO, &model()).unwrap().0,
        "low"
    );
}

#[test]
fn unknown_stale_and_unconfigured_are_silent() {
    let mut obs = balance(Credits::ZERO);
    for freshness in ["stale", "unavailable"] {
        obs.freshness = freshness;
        assert!(level(&obs, Credits::ZERO, &model()).is_none());
    }
    obs.freshness = "current";
    for wallet in ["suspended", "unconfigured"] {
        obs.wallet_status = wallet;
        assert!(level(&obs, Credits::ZERO, &model()).is_none());
    }
    obs.wallet_status = "exhausted";
    obs.available = None;
    assert!(level(&obs, Credits::ZERO, &model()).is_none());
}

#[test]
fn an_old_snapshot_proves_credits_but_never_their_absence() {
    let one = Credits::from_whole(1);
    let mut obs = balance(Credits::ZERO);
    assert_eq!(can_pay(&obs, Credits::ZERO), Some(false));
    assert_eq!(can_pay(&obs, one), Some(true));
    obs.freshness = "stale";
    assert_eq!(can_pay(&obs, Credits::ZERO), None);
    assert_eq!(can_pay(&obs, one), Some(true));
    assert!(level(&obs, one, &model()).is_none());
    for wallet in ["suspended", "unconfigured"] {
        obs.wallet_status = wallet;
        assert_eq!(can_pay(&obs, one), None);
    }
}

#[test]
fn only_available_matching_allowances_cover_the_model() {
    let mut obs = balance(Credits::ZERO);
    obs.allowances.push(account_credit_status::Allowance {
        id: "benefit".into(),
        service_id: "model".into(),
        metric: BillingMetric::Tokens,
        available_quantity: 1,
        period_start: Utc::now(),
        resets_at: Some(Utc::now() + Duration::days(1)),
    });
    assert!(level(&obs, Credits::ZERO, &model()).is_none());
    obs.allowances[0].available_quantity = 0;
    assert!(level(&obs, Credits::ZERO, &model()).is_some());
    obs.allowances[0].available_quantity = 1;
    obs.allowances[0].metric = BillingMetric::Requests;
    assert!(level(&obs, Credits::ZERO, &model()).is_some());
    obs.allowances[0].metric = BillingMetric::Tokens;
    obs.allowances[0].service_id = "another".into();
    assert!(level(&obs, Credits::ZERO, &model()).is_some());
}

#[test]
fn channel_failure_links_and_own_key_gate() {
    for own in [false, true] {
        let text = line(
            "https://example.test",
            "There aren't enough credits to run this turn.",
            own,
        );
        assert!(text.contains("[Add credits](https://example.test/assistant?panel=billing&panelTab=billing&panelSection=billing%2Ftopup)"));
        assert_eq!(text.contains("agent=nyxbot&details=overview"), own);
        assert_eq!(append("", &text), text);
        assert_eq!(append("Reply", &text), format!("Reply\n\n{text}"));
    }
}

#[tokio::test]
async fn own_keys_and_disabled_billing_never_show_a_notice() {
    let db = crate::test_utils::connect_transaction_test_database("credit_notice_lanes").await;
    let actor = uuid::Uuid::new_v4().to_string();
    let agent = assistant_team_service::ensure_nyxbot(&db, &actor)
        .await
        .unwrap();
    let state = crate::test_utils::test_app_state(db);
    assert!(
        charge(&state, &agent, "nyxid/own-test", None)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        charge(&state, &agent, engine::DEFAULT_MODEL, None)
            .await
            .unwrap()
            .is_none()
    );
    assert!(!state.billing.billing_enabled());
    assert!(
        observe(&state, &actor, &agent.id, None, Some(engine::DEFAULT_MODEL))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn channel_claim_is_atomic_across_chats_and_expires_after_a_day() {
    let db = crate::test_utils::connect_transaction_test_database("credit_notice").await;
    let now = Utc::now();
    let (a, b) = tokio::join!(claim(&db, "person", now), claim(&db, "person", now));
    assert_ne!(a, b);
    assert!(claim(&db, "someone_else", now).await);
    assert!(!claim(&db, "person", now + Duration::hours(23)).await);
    assert!(claim(&db, "person", now + Duration::days(1)).await);
    super::super::assistant_settings_service::get(&db, "person")
        .await
        .unwrap();
}
