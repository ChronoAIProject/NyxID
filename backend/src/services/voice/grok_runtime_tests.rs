use super::{grok, grok_runtime, session};
use crate::models::assistant_voice_session::{COLLECTION_NAME, VoiceSession};
use futures::FutureExt;
use mongodb::{bson::doc, event::command::CommandEvent};
use std::{panic::AssertUnwindSafe, sync::Arc, time::Duration};

#[tokio::test]
async fn grok_output_eof_waits_for_delayed_terminal_publication() {
    let _guard = crate::tests::BROKER_FAILPOINT.lock().await;
    let fixture = crate::test_utils::connect_transaction_test_database("voice_eof_order").await;
    let terminal_write = Arc::new(tokio::sync::Notify::new());
    let observed = terminal_write.clone();
    let mut options =
        mongodb::options::ClientOptions::parse(crate::test_utils::selected_test_database_uri())
            .await
            .unwrap();
    options.app_name = Some(fixture.name().to_owned());
    options.command_event_handler = Some(mongodb::event::EventHandler::callback(move |event| {
        if let CommandEvent::Started(command) = event
            && command.command_name == "findAndModify"
            && command.command.get_str("findAndModify") == Ok(COLLECTION_NAME)
            && command
                .command
                .get_document("update")
                .ok()
                .and_then(|update| update.get_document("$set").ok())
                .and_then(|set| set.get_str("state").ok())
                == Some("closed")
        {
            observed.notify_one();
        }
    }));
    let client = mongodb::Client::with_options(options).unwrap();
    let (state, _, call) = super::tests::setup_in_db(client.database(fixture.name())).await;
    let socket_id = uuid::Uuid::new_v4().to_string();
    session::claim_stream(&state.db, &call, &socket_id)
        .await
        .unwrap();
    let admin = fixture.client().database("admin");
    admin
        .run_command(doc! {
            "configureFailPoint": "failCommand", "mode": "alwaysOn",
            "data": {"failCommands": ["commitTransaction"], "appName": fixture.name(),
                "blockConnection": true, "blockTimeMS": 1000},
        })
        .await
        .unwrap();
    let (input, receive) = tokio::sync::mpsc::channel(8);
    let (output, mut events) = tokio::sync::mpsc::channel(8);
    // Missing fixture credentials take the real startup-failure close path,
    // without contacting a provider. The retained output sender also spans run().
    let worker = tokio::spawn(grok_runtime::serve(
        state.clone(),
        call.clone(),
        socket_id,
        receive,
        output,
    ));
    let result = AssertUnwindSafe(async {
        assert!(matches!(
            tokio::time::timeout(Duration::from_secs(10), events.recv())
                .await
                .unwrap(),
            Some(grok::Output::StartFailed(_))
        ));
        tokio::time::timeout(Duration::from_secs(10), terminal_write.notified())
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(200), events.recv())
                .await
                .is_err(),
            "relay EOF must not precede the terminal transaction commit"
        );
        let pending = state
            .db
            .collection::<VoiceSession>(COLLECTION_NAME)
            .find_one(doc! {"_id": &call.id})
            .await
            .unwrap()
            .unwrap();
        assert!(
            pending.live_slot,
            "terminal publication is deliberately delayed"
        );
        assert!(
            tokio::time::timeout(Duration::from_secs(10), events.recv())
                .await
                .unwrap()
                .is_none()
        );
        let terminal = state
            .db
            .collection::<VoiceSession>(COLLECTION_NAME)
            .find_one(doc! {"_id": &call.id})
            .await
            .unwrap()
            .unwrap();
        assert!(!terminal.live_slot);
    })
    .catch_unwind()
    .await;
    admin
        .run_command(doc! {"configureFailPoint": "failCommand", "mode": "off"})
        .await
        .unwrap();
    worker.abort();
    drop(input);
    fixture.drop().await.unwrap();
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
