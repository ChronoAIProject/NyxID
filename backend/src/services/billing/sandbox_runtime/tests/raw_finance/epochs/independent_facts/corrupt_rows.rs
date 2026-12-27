use super::*;

#[tokio::test]
async fn incomplete_or_conflicting_triple_holds_only_its_fact() {
    for foreign_disk in [false, true] {
        let f = fixture("sandbox_fact_corrupt_triple").await;
        let stream = Stream::open(&f).await;
        stream.first_epoch(&f).await;
        let event = event_with_minutes(&f, &stream, &[60_000, 120_000]);
        let bytes = submit_event(&f, &stream.producer, &event).await;
        for index in 0..2 {
            submit_fact_statement(&f, &stream, &event, &bytes, index, None).await;
        }
        let event_digest = digest(&bytes);
        let count = if foreign_disk { 3 } else { 2 };
        let rows = METRICS.into_iter().take(count).enumerate().map(|(offset, metric)| {
            let stored_digest = if offset == 2 { "b".repeat(64) } else { event_digest.clone() };
            doc! {
                "_id":Uuid::new_v4().to_string(),"producer_namespace":NAMESPACE,
                "fact_id":event["facts"][0]["fact_id"].as_str().unwrap(),"evidence_revision":1_i64,
                "metric":metric.as_str(),"event_digest":stored_digest,
                "owner_id":&f.owner,"service_id":&f.service.id,"policy_epoch":FIRST_EPOCH,
                "status":"shadow","completeness_digest":"fixture","cumulative":[],"deliveries":[],
            }
        });
        let applications = f.db.collection::<Document>(APPLICATIONS);
        applications.insert_many(rows).await.unwrap();

        let before = SettlementState::capture(&f).await;
        assert!(matches!(
            stream.billing.apply_sandbox_usage().await,
            Err(Error::Unavailable)
        ));
        let held = event_row(&f, &event).await;
        assert_eq!(held.next_application_fact, 1);
        assert_eq!(held.hold_reason.as_deref(), Some("lineage_invalid"));
        before.assert_unchanged(&f).await;

        assert!(stream.billing.apply_sandbox_usage().await.unwrap());
        assert_settled(
            &f,
            &before,
            &event,
            1,
            FIRST_EPOCH,
            Outcome::Applied(FULL_QUANTITIES),
        )
        .await;
        let still_held = event_row(&f, &event).await;
        assert_eq!(still_held.financial_status, FinancialStatus::Held);
        assert_eq!(still_held.hold_reason.as_deref(), Some("lineage_invalid"));
        assert_eq!(wallet(&f).await.pending_lago_debits.pico(), FULL_CHARGE);
        f.db.drop().await.unwrap();
    }
}
