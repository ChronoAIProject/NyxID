//! Observe the startup commands, including generated names, helper calls and
//! indexes that another startup step might later replace.
use super::{Arc, CommandEvent, EventHandler, Mutex};
use std::collections::BTreeSet;

const LARGE: &[&str] = &[
    "audit_log",
    "usage_meter",
    "assistant_messages",
    "approval_requests",
    "channel_messages",
    "billing_ledger",
    "billing_usage_deliveries",
    "refresh_tokens",
    "trigger_deliveries",
    "nyxbot_events",
];

#[tokio::test]
async fn large_collection_startup_indexes_stay_within_inventory() {
    let commands = Arc::new(Mutex::new(BTreeSet::new()));
    let captured = commands.clone();
    let db = crate::test_utils::connect_transaction_test_database_with_command_handler(
        "startup_index_inventory",
        EventHandler::callback(move |event| {
            if let CommandEvent::Started(event) = event
                && let Ok(collection) = event.command.get_str("createIndexes")
                && LARGE.contains(&collection)
            {
                for index in event.command.get_array("indexes").unwrap() {
                    let name = index.as_document().unwrap().get_str("name").unwrap();
                    captured
                        .lock()
                        .unwrap()
                        .insert(format!("{collection} {name}"));
                }
            }
        }),
    )
    .await;
    Box::pin(crate::db::ensure_indexes(&db)).await.unwrap();
    Box::pin(crate::services::personal_erasure_service::ensure_startup_indexes(&db))
        .await
        .unwrap();
    db.drop().await.unwrap();

    let allowed = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/db/index_tests/startup_indexes.txt"
    ))
    .unwrap();
    let allowed: BTreeSet<_> = allowed.lines().map(str::to_owned).collect();
    let observed = commands.lock().unwrap();
    let added = observed.difference(&allowed).cloned().collect::<Vec<_>>();
    assert!(
        added.is_empty(),
        "Register new indexes in the background list in db/background_indexes.rs instead of startup.\n{}",
        added.join("\n")
    );
    assert_eq!(
        *observed, allowed,
        "Remove retired index names from the startup inventory"
    );
    for collection in LARGE {
        assert!(
            observed
                .iter()
                .any(|line| line.starts_with(&format!("{collection} "))),
            "Missing startup commands for {collection}"
        );
    }
}
