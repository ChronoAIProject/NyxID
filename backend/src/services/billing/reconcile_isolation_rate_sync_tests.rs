use super::*;

#[tokio::test]
async fn billing_pass_rate_sync_disabled_omits_rate_card_claim() {
    use mongodb::event::{EventHandler, command::CommandEvent};

    let seen = Arc::new(Mutex::new(Vec::new()));
    let observed = seen.clone();
    let db = crate::test_utils::connect_transaction_test_database_with_command_handler(
        "billing_pass_sync_disabled",
        EventHandler::callback(move |e| {
            if let CommandEvent::Started(e) = e {
                observed.lock().unwrap().push((e.command_name, e.command));
            }
        }),
    )
    .await;
    flags::set_platform_override(
        &db,
        CMA_SANDBOX_RATE_SYNC_FLAG_KEY,
        &FlagTarget::Global,
        false,
        "admin",
    )
    .await
    .unwrap();
    assert!(!flags::cma_sandbox_rate_sync_enabled(&db).await.unwrap());
    let reconciler = BillingReconciler::new(
        db.clone(),
        Some(Arc::new(Provider::default())),
        Arc::new(billing_enabled_config()),
    );
    reconciler.run_once().await.unwrap();
    seen.lock().unwrap().clear();

    reconciler.run_once().await.unwrap();
    {
        let commands = seen.lock().unwrap();
        assert_grant_clock_read(&commands);
        assert_eq!(commands.len(), 54, "explicitly disabled rate sync");
        assert!(!commands.iter().any(|(kind, command)| {
            kind == "findAndModify" && command.get_str(kind).ok() == Some(CARDS)
        }));
    }
    db.drop().await.unwrap();
}

#[tokio::test]
async fn billing_pass_default_rate_sync_retries_pending_and_repair_with_raw_off() {
    let f = Fixture::new("billing_pass_default_rate_sync", SUCCESS).await;
    assert!(flags::cma_sandbox_rate_sync_enabled(&f.db).await.unwrap());

    let pending = sandbox_rates::effective(&f.db, Utc::now()).await.unwrap();
    assert_eq!(pending.sync_status, PricingSyncStatus::Pending);
    assert_eq!(
        f.reconciler.run_once().await.unwrap().service_price_syncs,
        1
    );
    let synced = sandbox_rates::effective(&f.db, Utc::now()).await.unwrap();
    assert_eq!(synced.sync_status, PricingSyncStatus::Synced);

    sandbox_rates::request_resync(&f.db, &synced.id)
        .await
        .unwrap();
    f.set_sync_enabled(false).await;
    assert_eq!(
        f.reconciler.run_once().await.unwrap().service_price_syncs,
        0
    );
    let held = sandbox_rates::effective(&f.db, Utc::now()).await.unwrap();
    assert_eq!(held.sync_status, PricingSyncStatus::Failed);

    f.set_sync_enabled(true).await;
    assert_eq!(
        f.reconciler.run_once().await.unwrap().service_price_syncs,
        1
    );
    let repaired = sandbox_rates::effective(&f.db, Utc::now()).await.unwrap();
    assert_eq!(repaired.id, synced.id);
    assert_eq!(repaired.sync_status, PricingSyncStatus::Synced);
    f.db.drop().await.unwrap();
}
