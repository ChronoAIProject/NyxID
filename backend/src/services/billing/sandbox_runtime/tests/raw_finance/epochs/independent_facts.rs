use super::*;

mod corrupt_rows;
mod diagnostics;

fn event_with_minutes(f: &Fixture, stream: &Stream, starts: &[i64]) -> Value {
    let mut event = stream.fact(f, *starts.iter().max().unwrap());
    event["facts"] = Value::Array(
        starts
            .iter()
            .enumerate()
            .map(|(index, &start)| {
                let mut fact = stream.fact(f, start)["facts"][0].clone();
                fact["fact_id"] = json!(format!("00000000-0000-4000-8000-{index:012}"));
                fact
            })
            .collect(),
    );
    event
}

fn correction(event: &Value, sequence: i64, revision: i64) -> Value {
    let mut corrected = event.clone();
    corrected["event_id"] = json!(Uuid::new_v4().to_string());
    corrected["sequence"] = number(sequence);
    corrected["previous_event_digest"] = json!(digest(&serde_json::to_vec(event).unwrap()));
    for fact in corrected["facts"].as_array_mut().unwrap() {
        fact["evidence_revision"] = number(revision);
    }
    corrected
}

fn set_cpu(event: &mut Value, index: usize, units: i64) {
    let fact = &mut event["facts"][index];
    fact["allocation"]["cpu_millis"] = number(units / 2);
    fact["quantities"]["sandbox_cpu_millis_seconds"] = number(units);
}

#[tokio::test]
async fn missing_middle_minute_allows_tail() {
    let f = fixture("sandbox_fact_missing_minute").await;
    let stream = Stream::open(&f).await;
    stream.first_epoch(&f).await;
    let event = event_with_minutes(&f, &stream, &[47_280_000, 47_340_000, 47_278_000]);
    let bytes = submit_event(&f, &stream.producer, &event).await;
    for index in [0, 2] {
        submit_fact_statement(&f, &stream, &event, &bytes, index, None).await;
    }
    let before = SettlementState::capture(&f).await;
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    let first = assert_settled(
        &f,
        &before,
        &event,
        0,
        FIRST_EPOCH,
        Outcome::Applied(FULL_QUANTITIES),
    )
    .await;
    assert!(matches!(
        stream.billing.apply_sandbox_usage().await,
        Err(Error::Unavailable)
    ));
    first.assert_unchanged(&f).await;
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    let tail = assert_settled(
        &f,
        &first,
        &event,
        2,
        FIRST_EPOCH,
        Outcome::Applied(FULL_QUANTITIES),
    )
    .await;
    let held = event_row(&f, &event).await;
    assert_eq!(held.financial_status, FinancialStatus::Held);
    assert_eq!(held.hold_reason.as_deref(), Some("evidence_unproven"));

    submit_fact_statement(&f, &stream, &event, &bytes, 1, None).await;
    retry_raw_event(&f, &held.event_id).await;
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    assert_settled(
        &f,
        &tail,
        &event,
        1,
        FIRST_EPOCH,
        Outcome::Applied(FULL_QUANTITIES),
    )
    .await;
    assert_eq!(
        event_row(&f, &event).await.financial_status,
        FinancialStatus::Applied
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn held_debit_allows_correction_refund() {
    let f = fixture("sandbox_fact_correction_refund").await;
    let stream = Stream::open(&f).await;
    stream.first_epoch(&f).await;
    stream
        .epoch(&f, BOUNDARY, NAMESPACE, vec![stream.opening_fence()])
        .await;
    let mut original = event_with_minutes(&f, &stream, &[BOUNDARY, 120_000]);
    const UNITS: i64 = 100_000_000;
    set_cpu(&mut original, 1, 4 * UNITS);
    let bytes = submit_event(&f, &stream.producer, &original).await;
    let mut statements = Vec::new();
    for index in 0..2 {
        statements.push(submit_fact_statement(&f, &stream, &original, &bytes, index, None).await);
        assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    }
    let pending = wallet(&f).await.pending_lago_debits;
    set_balance(&f, pending.checked_sub(Credits::from_whole(4)).unwrap()).await;
    let mut corrected = correction(&original, 3, 2);
    set_cpu(&mut corrected, 0, 2_000 + UNITS);
    set_cpu(&mut corrected, 1, UNITS);
    let bytes = submit_event(&f, &stream.producer, &corrected).await;
    for (index, statement) in statements.into_iter().enumerate() {
        submit_fact_statement(&f, &stream, &corrected, &bytes, index, Some(statement)).await;
    }

    let before = SettlementState::capture(&f).await;
    assert!(matches!(
        stream.billing.apply_sandbox_usage().await,
        Err(Error::Unavailable)
    ));
    before.assert_unchanged(&f).await;
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    let refunded = assert_settled(
        &f,
        &before,
        &corrected,
        1,
        SECOND_EPOCH,
        Outcome::Applied([-3 * UNITS, 0, 0]),
    )
    .await;
    assert_eq!(
        wallet(&f).await.pending_lago_debits,
        pending.checked_sub(Credits::from_whole(3)).unwrap()
    );
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    assert_settled(
        &f,
        &refunded,
        &corrected,
        0,
        SECOND_EPOCH,
        Outcome::Applied([UNITS, 0, 0]),
    )
    .await;
    assert_eq!(
        wallet(&f).await.pending_lago_debits,
        pending.checked_sub(Credits::from_whole(2)).unwrap()
    );
    assert_eq!(
        event_row(&f, &corrected).await.financial_status,
        FinancialStatus::Applied
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn parallel_events_for_one_payer_settle_once_each() {
    let f = fixture("sandbox_parallel_events").await;
    let stream = Stream::open(&f).await;
    stream.first_epoch(&f).await;
    let first = stream.fact(&f, 0);
    let (previous, _) = submit_fact(&f, &stream, &first, None).await;
    let mut second = stream.fact(&f, 60_000);
    second["sequence"] = number(3);
    second["previous_event_digest"] = json!(previous);
    second["source_refs"][0]["revision"] = number(2);
    submit_fact(&f, &stream, &second, None).await;

    // Give each worker a different due event for the same wallet.
    let mut other = sandbox_usage::ApplicationPass::default();
    let oldest = other.next(&f.db.collection(EVENTS)).await.unwrap().unwrap();
    other.skip(&oldest);
    let (a, b) = tokio::join!(
        stream.billing.apply_sandbox_usage(),
        stream.billing.apply_sandbox_usage_in_pass(&mut other),
    );
    assert!(matches!(a, Ok(true)) || matches!(b, Ok(true)));
    let rows = [event_row(&f, &first).await, event_row(&f, &second).await];
    assert!(
        rows.iter()
            .any(|r| r.financial_status == FinancialStatus::Applied)
    );
    for row in rows {
        if row.financial_status == FinancialStatus::Held {
            assert!(row.hold_reason.is_some());
            retry_raw_event(&f, &row.event_id).await;
            assert!(stream.billing.apply_sandbox_usage().await.unwrap());
        }
    }
    for event in [&first, &second] {
        let row = event_row(&f, event).await;
        assert_eq!(row.financial_status, FinancialStatus::Applied);
        assert!(
            row.hold_reason.is_none()
                && row.hold_delay_ms.is_none()
                && row.untried_siblings.is_none()
        );
        assert_eq!(applications(&f, event).await.len(), 3);
    }
    assert_eq!(
        wallet(&f).await.pending_lago_debits.pico(),
        FULL_CHARGE / 2 + FULL_CHARGE
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn restart_between_facts_and_replay() {
    for starts in [[0, 60_000], [60_000, 0]] {
        verify_restart_order(starts).await;
    }
}

async fn verify_restart_order(starts: [i64; 2]) {
    let f = fixture("sandbox_fact_restart").await;
    let stream = Stream::open(&f).await;
    stream.first_epoch(&f).await;
    let event = event_with_minutes(&f, &stream, &starts);
    let epochs = f.db.collection::<Document>(POLICY_EPOCHS);
    epochs
        .update_one(
            doc! {"policy_epoch":FIRST_EPOCH},
            doc! {"$set":{"effective_at_ms":2_000_i64}},
        )
        .await
        .unwrap();
    let bytes = submit_event(&f, &stream.producer, &event).await;
    for index in 0..2 {
        submit_fact_statement(&f, &stream, &event, &bytes, index, None).await;
    }
    let before = SettlementState::capture(&f).await;
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    let outcome = |index: usize| {
        if starts[index] == 0 {
            Outcome::Shadow
        } else {
            Outcome::Applied(FULL_QUANTITIES)
        }
    };
    let partial = assert_settled(&f, &before, &event, 0, FIRST_EPOCH, outcome(0)).await;
    let restart = || {
        BillingService::new_with_lago(
            f.db.clone(),
            stream.billing.config.clone(),
            f.provider.clone(),
        )
    };
    use crate::services::security_readiness_service::refresh_test_replica_heartbeat;
    refresh_test_replica_heartbeat(&f.db).await;
    let restarted = restart();
    if starts[1] != 0 {
        let entered = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let probe = EntitlementProbe::new(
            &f,
            EntitlementProof::WaitForCommit {
                entered: entered.clone(),
                release: release.clone(),
            },
        );
        let stale_worker =
            BillingService::new_with_lago(f.db.clone(), stream.billing.config.clone(), probe);
        let mut stale = Box::pin(stale_worker.apply_sandbox_usage());
        tokio::select! {
            () = entered.notified() => {},
            result = &mut stale => panic!("stale worker finished before provider proof paused: {result:?}"),
        }
        assert!(restarted.apply_sandbox_usage().await.unwrap());
        release.notify_one();
        assert!(stale.await.unwrap());
    } else {
        assert!(restarted.apply_sandbox_usage().await.unwrap());
    }
    let settled = assert_settled(&f, &partial, &event, 1, FIRST_EPOCH, outcome(1)).await;
    let row = event_row(&f, &event).await;
    assert_eq!(row.financial_status, FinancialStatus::Applied);
    assert_eq!(row.next_application_fact, 2);
    assert!(row.hold_reason.is_none());
    assert!(row.has_applied_facts);
    assert!(
        !sandbox_usage::custody::accept(&f.db, &stream.producer, &bytes)
            .await
            .unwrap()
            .0
    );
    assert!(!restart().apply_sandbox_usage().await.unwrap());
    f.db.collection::<Document>(EVENTS)
        .update_one(
            doc! {"_id":row.receipt_id},
            doc! {"$set":{
                "financial_status":"held",
                "next_application_fact":0_i64,
                "has_applied_facts":false,
                "hold_reason":"internal_retry",
                "next_attempt_at":bson::DateTime::from_millis(0),
            }},
        )
        .await
        .unwrap();
    assert!(restart().apply_sandbox_usage().await.unwrap());
    let recovered = event_row(&f, &event).await;
    assert_eq!(recovered.financial_status, FinancialStatus::Applied);
    assert_eq!(recovered.next_application_fact, 2);
    assert!(recovered.has_applied_facts);
    assert!(recovered.hold_reason.is_none());
    settled.assert_unchanged(&f).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn legacy_partial_event_resumes() {
    let f = fixture("sandbox_fact_legacy_partial").await;
    let stream = Stream::open(&f).await;
    stream.first_epoch(&f).await;
    let original = event_with_minutes(&f, &stream, &[60_000, 120_000, 180_000]);
    let bytes = submit_event(&f, &stream.producer, &original).await;
    let mut statements = Vec::new();
    for index in 0..3 {
        statements.push(submit_fact_statement(&f, &stream, &original, &bytes, index, None).await);
    }
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    let events = f.db.collection::<Document>(EVENTS);
    events
        .update_one(
            doc! {"event_id":&event_row(&f, &original).await.event_id},
            doc! {"$set":{"next_application_fact":1_i64,"has_applied_facts":false}},
        )
        .await
        .unwrap();
    for _ in 0..2 {
        assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    }
    assert!(event_row(&f, &original).await.has_applied_facts);
    let originals = f.db.collection::<Document>(APPLICATIONS);
    assert_eq!(
        originals
            .count_documents(doc! {"event_digest":digest(&bytes)})
            .await
            .unwrap(),
        9
    );
    assert_eq!(wallet(&f).await.pending_lago_debits.pico(), 3 * FULL_CHARGE);

    let mut second = correction(&original, 3, 2);
    set_cpu(&mut second, 1, 2_200);
    let bytes = submit_event(&f, &stream.producer, &second).await;
    let b2 =
        submit_fact_statement(&f, &stream, &second, &bytes, 1, Some(statements[1].clone())).await;
    assert!(stream.billing.apply_sandbox_usage().await.is_err());
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    let row = event_row(&f, &second).await;
    events
        .update_one(
            doc! {"_id":&row.receipt_id},
            doc! {"$set":{"next_attempt_at":bson::DateTime::from_millis(i64::MAX)}},
        )
        .await
        .unwrap();
    let mut third = correction(&second, 4, 3);
    third["facts"] = json!([third["facts"][1].clone()]);
    set_cpu(&mut third, 0, 2_400);
    let third_bytes = submit_event(&f, &stream.producer, &third).await;
    submit_fact_statement(&f, &stream, &third, &third_bytes, 0, Some(b2)).await;
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(
        event_row(&f, &third).await.financial_status,
        FinancialStatus::Applied
    );

    for index in [0, 2] {
        submit_fact_statement(
            &f,
            &stream,
            &second,
            &bytes,
            index,
            Some(statements[index].clone()),
        )
        .await;
    }
    events
        .update_one(
            doc! {"_id":&row.receipt_id},
            doc! {"$set":{"next_application_fact":0_i64}},
        )
        .await
        .unwrap();
    retry_raw_event(&f, &row.event_id).await;
    let before = SettlementState::capture(&f).await;
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    let a2 = assert_settled(
        &f,
        &before,
        &second,
        0,
        FIRST_EPOCH,
        Outcome::Applied([0, 0, 0]),
    )
    .await;
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    assert_settled(
        &f,
        &a2,
        &second,
        2,
        FIRST_EPOCH,
        Outcome::Applied([0, 0, 0]),
    )
    .await;
    assert_eq!(
        event_row(&f, &second).await.financial_status,
        FinancialStatus::Applied
    );
    assert_eq!(
        wallet(&f).await.pending_lago_debits.pico(),
        3 * FULL_CHARGE + 4_000_000
    );
    f.db.drop().await.unwrap();
}
