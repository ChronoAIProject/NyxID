use super::*;
use crate::services::assistant_authority_tests::{Fixture, orchestrator_fixture};
use mongodb::event::{EventHandler, command::CommandEvent};
use std::sync::{Arc, Mutex as StdMutex};
use tokio::sync::Barrier;

#[derive(Default, Clone)]
struct Commands(Arc<StdMutex<Log>>);

#[derive(Default)]
struct Log {
    names: Vec<String>,
    pair: Option<([&'static str; 2], Arc<Barrier>)>,
}

impl Commands {
    // Hold the first matching command until the other starts. This checks
    // overlap on the real path without measuring elapsed time.
    fn pair(&self, first: &'static str, second: &'static str) {
        self.0.lock().unwrap().pair = Some(([first, second], Arc::new(Barrier::new(2))));
    }

    fn take(&self) -> Vec<String> {
        let mut log = self.0.lock().unwrap();
        assert!(log.pair.is_none(), "missing pair in {:?}", log.names);
        std::mem::take(&mut log.names)
    }

    fn started(&self, name: String) -> Option<Arc<Barrier>> {
        let mut log = self.0.lock().unwrap();
        log.names.push(name.clone());
        let (names, barrier) = log.pair.as_mut()?;
        let index = names.iter().position(|n| *n == name)?;
        names[index] = "";
        let wait = barrier.clone();
        if names == &["", ""] {
            log.pair = None;
        }
        Some(wait)
    }
}

async fn observed() -> (Fixture, Commands) {
    let mut f = orchestrator_fixture("turn_start").await;
    let commands = Commands::default();
    let events = commands.clone();
    let db = crate::test_utils::connect_transaction_test_database_with_command_handler(
        "turn_start_monitor",
        EventHandler::async_callback(move |event| {
            let events = events.clone();
            Box::pin(async move {
                if let CommandEvent::Started(e) = event {
                    let collection = e.command.get_str(&e.command_name).unwrap_or("");
                    if let Some(wait) = events.started(format!("{}:{collection}", e.command_name)) {
                        tokio::time::timeout(Duration::from_secs(10), wait.wait())
                            .await
                            .expect("expected overlapping reads");
                    }
                }
            })
        }),
    )
    .await;
    f.state.db = db.client().database(f.state.db.name());
    db.drop().await.unwrap();
    commands.take();
    (f, commands)
}

#[tokio::test]
async fn empty_requests_skip_archived_agent_mapping() {
    let (f, commands) = observed().await;
    turn_notes(&f.state, &f.row, None, None).await;
    assert_eq!(
        commands.take(),
        [
            "find:assistant_agents",
            "find:org_memberships",
            "find:assistant_agents",
            "find:assistant_acknowledgements",
        ]
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn empty_prompt_roster_keeps_discovery_and_skips_activity() {
    let (f, commands) = observed().await;
    let note = crate::services::assistant_model_policy::with_request_cohort(
        f.owner.clone(),
        false,
        team::roster_note(&f.state.db, &f.owner),
    )
    .await
    .unwrap();
    assert!(note.is_empty());
    assert_eq!(
        commands.take(),
        [
            "find:assistant_agents",
            "find:org_memberships",
            "find:assistant_agents"
        ]
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn optional_guidance_reuses_one_snapshot_and_excludes_guests() {
    use crate::models::feature_flag_override::{
        COLLECTION_NAME, FeatureFlagOverride, FlagTargetKind,
    };
    use crate::services::assistant_system_skills_service::guidance_flags;
    let (mut f, commands) = observed().await;
    let db = &f.state.db;
    let owner = &f.row.user_id;
    let agent = team::agent_for_conversation(db, &f.row).await.unwrap();
    commands.take();
    let snapshot = guidance_flags(db, owner, false).await.unwrap();
    assert_eq!(
        optional_guidance(&snapshot, db, &f.row, Some(&agent)).await,
        (false, false, false)
    );
    assert_eq!(commands.take(), ["aggregate:feature_flag_overrides"]);

    let key = crate::services::skill_outline::FLAG_KEY;
    db.collection::<FeatureFlagOverride>(COLLECTION_NAME)
        .insert_one(FeatureFlagOverride {
            id: Uuid::new_v4().to_string(),
            org_user_id: None,
            flag_key: key.into(),
            definition_id: None,
            target_kind: FlagTargetKind::User,
            target_key: Some(owner.clone()),
            enabled: true,
            created_at: Utc::now(),
            updated_at: Utc::now(),
            updated_by: owner.clone(),
        })
        .await
        .unwrap();
    assert!(!snapshot.contains(key));
    let next = guidance_flags(db, owner, false).await.unwrap();
    assert!(optional_guidance(&next, db, &f.row, Some(&agent)).await.0);
    assert!(
        !guidance_flags(db, "another-person", false)
            .await
            .unwrap()
            .contains(key)
    );
    commands.take();
    assert!(
        guidance_flags(db, owner, true)
            .await
            .unwrap()
            .keys
            .is_empty()
    );
    f.row.guest_turn = true;
    assert_eq!(
        optional_guidance(&next, db, &f.row, Some(&agent)).await,
        (false, false, false)
    );
    assert!(commands.take().is_empty());
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn private_owner_notes_overlap_before_the_pending_query() {
    let (f, commands) = observed().await;
    let agent = team::agent_for_conversation(&f.state.db, &f.row)
        .await
        .unwrap();
    commands.take();
    commands.pair("find:assistant_conversations", "find:assistant_agents");
    let since = Utc::now();
    let joined = turn_notes(&f.state, &f.row, Some(&agent), Some(since)).await;
    let mut reads = commands.take();
    assert_eq!(
        reads.pop().as_deref(),
        Some("find:assistant_acknowledgements")
    );
    reads.sort();
    assert_eq!(
        reads,
        [
            "find:assistant_agents",
            "find:assistant_agents",
            "find:assistant_agents",
            "find:assistant_conversations",
            "find:assistant_voice_requests",
            "find:org_memberships",
            "find:org_memberships",
        ]
    );
    let mut serial = f.row.clone();
    serial.active_turn.as_mut().unwrap().stop_requested = true;
    assert_eq!(
        turn_notes(&f.state, &serial, Some(&agent), Some(since)).await,
        joined
    );
    assert_eq!(commands.take().len(), 8);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn prompt_settings_overlap_the_authoring_flags() {
    let (f, commands) = observed().await;
    commands.pair(
        "aggregate:feature_flag_overrides",
        "find:assistant_settings",
    );
    prompt_settings(&f.state.db, &f.row).await.unwrap();
    let mut reads = commands.take();
    reads.sort();
    assert_eq!(
        reads,
        [
            "aggregate:feature_flag_overrides",
            "find:assistant_settings"
        ]
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn history_authorizes_before_both_reads_and_keeps_the_initiating_anchor() {
    let (f, commands) = observed().await;
    let first = engine::messages(&f.state.db, &f.owner, &f.row.id, 20, None)
        .await
        .unwrap()
        .remove(0);
    f.finish_turn(&f.row).await;
    let mut row = f.begin_turn(TurnOrigin::User, "second").await;
    let db = &f.state.db;
    let messages =
        db.collection::<AssistantMessage>(crate::models::assistant_message::COLLECTION_NAME);
    let mut queued = first.clone();
    queued.id = Uuid::new_v4().to_string();
    queued.seq = row.message_count + 1;
    queued.execution_pending = true;
    queued.created_at = Utc::now();
    messages.insert_one(&queued).await.unwrap();
    let mut steer = queued.clone();
    steer.id = Uuid::new_v4().to_string();
    steer.seq += 1;
    steer.execution_pending = false;
    steer.steering = Some(Box::new(crate::models::assistant_message::Steering {
        finalized: true,
        client_request_id: Uuid::new_v4().to_string(),
        response_id: "response".into(),
        session_id: "session".into(),
        outcome: "applied".into(),
        code: None,
        http_status: 200,
    }));
    messages.insert_one(&steer).await.unwrap();
    row.message_count = steer.seq;
    commands.take();
    commands.pair("find:assistant_messages", "find:assistant_messages");
    let (page, previous) = engine::turn_history(db, &row).await.unwrap();
    assert_eq!(
        commands.take(),
        [
            "find:assistant_conversations",
            "find:assistant_messages",
            "find:assistant_messages"
        ]
    );
    assert_eq!(page.last().unwrap().id, steer.id);
    assert_eq!(previous, Some(first.created_at));
    row.user_id = Uuid::new_v4().to_string();
    assert!(engine::turn_history(db, &row).await.is_err());
    assert_eq!(commands.take(), ["find:assistant_conversations"]);
    db.drop().await.unwrap();
}
