use super::*;

const FUTURE: i64 = 4_102_444_800_000;

#[tokio::test]
async fn selected_raw_epoch_without_matching_authority_holds_without_fallback() {
    let f = fixture("sandbox_epoch_authority").await;
    let stream = Stream::open(&f).await;
    let other_stream = Stream::open(&f).await;
    stream.first_epoch(&f).await;
    stream
        .epoch(&f, BOUNDARY, NAMESPACE, vec![other_stream.opening_fence()])
        .await;
    let event = stream.fact(&f, BOUNDARY);
    submit_fact(&f, &stream, &event, None).await;
    assert_held(&f, &stream, &event).await;
    let omitted = event_row(&f, &event).await;

    let later = other_stream.fact(&f, BOUNDARY + 2_000);
    submit_fact(&f, &other_stream, &later, None).await;
    retry_raw_event(&f, later["event_id"].as_str().unwrap()).await;
    let before = SettlementState::capture(&f).await;
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    assert_settled(
        &f,
        &before,
        &later,
        0,
        SECOND_EPOCH,
        Outcome::Applied(FULL_QUANTITIES),
    )
    .await;
    SettlementState::assert_receipt_held(&omitted, &event_row(&f, &event).await);

    let epochs = f.db.collection::<Document>(POLICY_EPOCHS);
    let bad_fence = doc! {"stream_id":&stream.id,"sequence":FIRST_FENCE,"digest":"b".repeat(64)};
    for (namespace, fences) in [
        ("another-producer", vec![stream.opening_fence()]),
        (NAMESPACE, vec![bad_fence]),
        (
            NAMESPACE,
            vec![stream.opening_fence(), stream.opening_fence()],
        ),
    ] {
        epochs
            .update_one(
                doc! {"policy_epoch":SECOND_EPOCH},
                doc! {"$set":{"producer_namespace":namespace,"stream_fences":fences}},
            )
            .await
            .unwrap();
        retry_raw_event(&f, event["event_id"].as_str().unwrap()).await;
        assert_held(&f, &stream, &event).await;
    }

    for (label, time) in [(FIRST_EPOCH, FUTURE), (SECOND_EPOCH, FUTURE + 1000)] {
        epochs
            .update_one(
                doc! {"policy_epoch":label},
                doc! {"$set":{"effective_at_ms":time,"producer_namespace":NAMESPACE,
                "stream_fences":[stream.opening_fence()]}},
            )
            .await
            .unwrap();
    }
    retry_raw_event(&f, event["event_id"].as_str().unwrap()).await;
    assert_held(&f, &stream, &event).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_first_cutoff_prices_only_the_suffix_and_selected_fence_can_shadow() {
    let f = fixture("sandbox_epoch_cutoff_and_fence").await;
    let stream = Stream::open(&f).await;
    stream.first_epoch(&f).await;
    let earlier = stream.fact(&f, 0);
    let (previous, _) = submit_fact(&f, &stream, &earlier, None).await;
    let before = SettlementState::capture(&f).await;
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    assert_settled(
        &f,
        &before,
        &earlier,
        0,
        FIRST_EPOCH,
        Outcome::Applied(HALF_QUANTITIES),
    )
    .await;
    for row in applications(&f, &earlier).await {
        let slice = &row.cumulative[0].price;
        assert_eq!((slice.start_ms, slice.end_ms), (1_000, 2_000));
    }
    assert_eq!(wallet(&f).await.pending_lago_debits.pico(), FULL_CHARGE / 2);

    let mut fenced = stream.fact(&f, BOUNDARY);
    fenced["sequence"] = number(3);
    fenced["previous_event_digest"] = json!(previous);
    fenced["source_refs"][0]["revision"] = number(2);
    let (fenced_digest, _) = submit_fact(&f, &stream, &fenced, None).await;
    stream
        .epoch(
            &f,
            BOUNDARY,
            NAMESPACE,
            vec![doc! {
                "stream_id":&stream.id,"sequence":3_i64,"digest":fenced_digest,
            }],
        )
        .await;
    let before = SettlementState::capture(&f).await;
    assert!(before.floor.is_some());
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    assert_settled(&f, &before, &fenced, 0, SECOND_EPOCH, Outcome::Shadow).await;
    assert_eq!(
        event_row(&f, &fenced).await.financial_status,
        FinancialStatus::Shadow
    );
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn held_raw_fact_retries_against_its_start_epoch_after_rotation() {
    let f = fixture("sandbox_epoch_held_retry").await;
    let stream = Stream::open(&f).await;
    stream.first_epoch(&f).await;
    set_balance(&f, Credits::ZERO).await;
    let wallets = f.db.collection::<Document>(WALLETS);
    wallets
        .update_one(doc! {"owner_id":&f.owner}, doc! {"$set":{"suspended":true}})
        .await
        .unwrap();
    let event = stream.fact(&f, 58_000);
    submit_fact(&f, &stream, &event, None).await;
    assert_held(&f, &stream, &event).await;
    stream
        .epoch(&f, BOUNDARY, NAMESPACE, vec![stream.opening_fence()])
        .await;
    wallets
        .update_one(
            doc! {"owner_id":&f.owner},
            doc! {"$set":{"suspended":false}},
        )
        .await
        .unwrap();
    retry_raw_event(&f, event["event_id"].as_str().unwrap()).await;
    let before = SettlementState::capture(&f).await;
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    assert_settled(
        &f,
        &before,
        &event,
        0,
        FIRST_EPOCH,
        Outcome::Applied(FULL_QUANTITIES),
    )
    .await;
    assert_eq!(wallet(&f).await.pending_lago_debits.pico(), FULL_CHARGE);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn duplicate_epoch_cutoff_is_rejected_and_raw_worker_holds_ambiguous_prepaid_cutoff() {
    let f = fixture("sandbox_epoch_ties").await;
    let stream = Stream::open(&f).await;
    stream.first_epoch(&f).await;
    stream
        .epoch(&f, BOUNDARY, NAMESPACE, vec![stream.opening_fence()])
        .await;
    let event = stream.fact(&f, BOUNDARY);
    submit_fact(&f, &stream, &event, None).await;

    let epochs = f.db.collection::<Document>(POLICY_EPOCHS);
    let mut duplicate = epochs
        .find_one(doc! {"policy_epoch":SECOND_EPOCH})
        .await
        .unwrap()
        .unwrap();
    duplicate.remove("_id");
    duplicate.insert("policy_epoch", "duplicate-cutoff");
    let error = epochs.insert_one(duplicate).await.unwrap_err();
    assert!(
        crate::services::billing::ledger::is_duplicate_key_error(&error),
        "{error}"
    );

    let policies = f.db.collection::<Document>(PREPAID_POLICIES);
    let mut duplicate = policies
        .find_one(doc! {"revision":2_i64})
        .await
        .unwrap()
        .unwrap();
    duplicate.remove("_id");
    duplicate.insert("policy_version", "duplicate-limit");
    let duplicate_id = policies.insert_one(duplicate).await.unwrap().inserted_id;
    retry_raw_event(&f, event["event_id"].as_str().unwrap()).await;
    assert_held(&f, &stream, &event).await;
    policies
        .delete_one(doc! {"_id":duplicate_id})
        .await
        .unwrap();
    retry_raw_event(&f, event["event_id"].as_str().unwrap()).await;
    let before = SettlementState::capture(&f).await;
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    assert_settled(
        &f,
        &before,
        &event,
        0,
        SECOND_EPOCH,
        Outcome::Applied(FULL_QUANTITIES),
    )
    .await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_debit_startup_samples_the_latest_effective_epoch_and_prepaid_policy() {
    let f = fixture("sandbox_epoch_startup").await;
    let stream = Stream::open(&f).await;
    raw_readiness::set_activation_lead(&f, 600_000).await;
    stream.first_epoch(&f).await;
    let epochs = f.db.collection::<Document>(POLICY_EPOCHS);
    let account_without_wallet = "ffffffff-ffff-4fff-bfff-ffffffffffff";
    assert!(f.owner.as_str() < account_without_wallet);
    for (label, effective) in [("earlier", 0), ("tie", BOUNDARY), ("future", FUTURE)] {
        epochs
            .insert_one(doc! {
                "account_ref":account_without_wallet,"service_id":&f.service.id,
                "producer_namespace":NAMESPACE,"policy_epoch":label,
                "effective_at_ms":effective,"stream_fences":[stream.opening_fence()],
            })
            .await
            .unwrap();
    }
    stream
        .epoch(&f, BOUNDARY, NAMESPACE, vec![stream.opening_fence()])
        .await;
    let policies = f.db.collection::<Document>(PREPAID_POLICIES);
    let modern = doc! {"revision":2_i64};
    policies
        .update_one(modern.clone(), doc! {"$set":{"schema_version":2_i32}})
        .await
        .unwrap();
    let before = SettlementState::capture(&f).await;
    assert_eq!(
        stream.billing.check_sandbox_usage_debit().await,
        Err(sandbox_usage::DebitCheck::Retry(
            "effective policy or payer"
        ))
    );
    before.assert_unchanged(&f).await;
    policies
        .update_one(modern, doc! {"$set":{"schema_version":1_i32}})
        .await
        .unwrap();
    stream.billing.check_sandbox_usage_debit().await.unwrap();
    before.assert_unchanged(&f).await;
    f.db.drop().await.unwrap();
}
