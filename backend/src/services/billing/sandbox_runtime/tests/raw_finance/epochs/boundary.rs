use super::*;

const FUTURE: i64 = 4_102_444_800_000;

#[tokio::test]
async fn selected_raw_epoch_without_matching_authority_holds_without_fallback() {
    let f = fixture("sandbox_epoch_authority").await;
    let stream = Stream::open(&f).await;
    stream.first_epoch(&f).await;
    stream
        .epoch(&f, BOUNDARY, NAMESPACE, vec![stream.opening_fence()])
        .await;
    let event = stream.fact(&f, BOUNDARY);
    submit_fact(&f, &stream, &event, None).await;
    let epochs = f.db.collection::<Document>(POLICY_EPOCHS);
    let other_fence = doc! {"stream_id":Uuid::new_v4().to_string(),"sequence":FIRST_FENCE,"digest":&stream.opening_digest};
    let bad_fence = doc! {"stream_id":&stream.id,"sequence":FIRST_FENCE,"digest":"b".repeat(64)};
    for (namespace, fences) in [
        (NAMESPACE, vec![other_fence]),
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
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    assert_epoch(&f, &earlier, FIRST_EPOCH, FactApplicationStatus::Applied).await;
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
    let before = FinancialState::capture(&f).await;
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    assert_epoch(&f, &fenced, SECOND_EPOCH, FactApplicationStatus::Shadow).await;
    assert_eq!(
        event_row(&f, &fenced).await.financial_status,
        FinancialStatus::Shadow
    );
    assert_eq!(FinancialState::capture(&f).await, before);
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
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    assert_epoch(&f, &event, FIRST_EPOCH, FactApplicationStatus::Applied).await;
    assert_eq!(wallet(&f).await.pending_lago_debits.pico(), FULL_CHARGE);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_worker_holds_ambiguous_epoch_and_prepaid_cutoffs() {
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
    assert!(epochs.insert_one(duplicate.clone()).await.is_err());
    epochs.drop_index("account_effective").await.unwrap();
    let duplicate_id = epochs.insert_one(duplicate).await.unwrap().inserted_id;
    assert_held(&f, &stream, &event).await;
    epochs.delete_one(doc! {"_id":duplicate_id}).await.unwrap();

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
    assert!(stream.billing.apply_sandbox_usage().await.unwrap());
    assert_epoch(&f, &event, SECOND_EPOCH, FactApplicationStatus::Applied).await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn raw_debit_startup_samples_the_latest_effective_epoch_and_prepaid_policy() {
    let f = fixture("sandbox_epoch_startup").await;
    let stream = Stream::open(&f).await;
    stream.first_epoch(&f).await;
    stream
        .epoch(&f, BOUNDARY, NAMESPACE, vec![stream.opening_fence()])
        .await;
    let epochs = f.db.collection::<Document>(POLICY_EPOCHS);
    let mut future = epochs
        .find_one(doc! {"policy_epoch":SECOND_EPOCH})
        .await
        .unwrap()
        .unwrap();
    future.remove("_id");
    future.insert("policy_epoch", "future");
    future.insert("effective_at_ms", FUTURE);
    future.insert("account_ref", "missing-future-wallet");
    epochs.insert_one(future).await.unwrap();
    let policies = f.db.collection::<Document>(PREPAID_POLICIES);
    let modern = doc! {"revision":2_i64};
    policies
        .update_one(modern.clone(), doc! {"$set":{"schema_version":2_i32}})
        .await
        .unwrap();
    assert!(matches!(
        stream.billing.prepare_sandbox_usage_debit().await,
        Err(Error::Unavailable)
    ));
    policies
        .update_one(modern, doc! {"$set":{"schema_version":1_i32}})
        .await
        .unwrap();
    stream.billing.prepare_sandbox_usage_debit().await.unwrap();
    f.db.drop().await.unwrap();
}
