use super::*;
use crate::models::{
    assistant_skill_card::{
        AssistantSkillCard, AttachAttempt, CardRole, CardStatus, Outline, OutlineStep, StartKind,
    },
    catalog_skill_revision::SkillReference,
};
use mongodb::bson;

async fn next_change(
    stream: &mut mongodb::change_stream::ChangeStream<ChangeStreamEvent<Document>>,
) -> Option<ChangeStreamEvent<Document>> {
    tokio::time::timeout(Duration::from_secs(3), stream.next())
        .await
        .ok()
        .map(|change| change.expect("open").expect("valid"))
}

fn card(owner: &str) -> AssistantSkillCard {
    AssistantSkillCard {
        id: uuid::Uuid::new_v4().to_string(),
        user_id: owner.into(),
        conversation_id: "nyxa-1".into(),
        agent_id: "agent".into(),
        turn_id: "turn-1".into(),
        proposal_id: "proposal".into(),
        role: CardRole::Main,
        position: 0,
        skill: SkillReference {
            source: "ornn".into(),
            skill_id: uuid::Uuid::new_v4().to_string(),
            name: "must-never-leave-mongodb".into(),
            version: "1.0".into(),
            sha256: "a".repeat(64),
            dependencies: Vec::new(),
            disabled: false,
        },
        attached_at_proposal: true,
        inherited_pin: false,
        outline: Outline {
            overview: "must-never-leave-mongodb".into(),
            steps: vec![OutlineStep {
                id: "step-1".into(),
                title: "must-never-leave-mongodb".into(),
                text: "must-never-leave-mongodb".into(),
                uses: None,
                asks_you: false,
            }],
            needs: None,
            produces: None,
        },
        reason: "must-never-leave-mongodb".into(),
        status: CardStatus::Open,
        active: false,
        start_kind: None,
        action_event_id: None,
        run_id: None,
        attach_turn_id: None,
        attach_acknowledgement_id: None,
        attach_attempt: AttachAttempt::None,
        attach_check_at: None,
        refresh_pending: false,
        receipts: Vec::new(),
        outcome: None,
        revision: 1,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
    }
}

#[tokio::test]
async fn skill_changes_stream_identifiers_and_revisions_only() {
    let db = crate::test_utils::connect_transaction_test_database("skill_live").await;
    let mut stream = db
        .watch()
        .pipeline(pipeline())
        .full_document(FullDocumentType::UpdateLookup)
        .await
        .unwrap();
    let owner = uuid::Uuid::new_v4().to_string();
    let shown = card(&owner);
    db.collection::<Document>(SKILL_CARDS)
        .insert_one(bson::to_document(&shown).unwrap())
        .await
        .unwrap();
    let change = next_change(&mut stream).await.expect("card insert");
    let full = change.full_document.as_ref().unwrap();
    for field in ["reason", "outline", "skill"] {
        assert!(
            !full.contains_key(field),
            "{field} never reaches the process"
        );
    }
    assert_eq!(
        decode(&change),
        Some(LiveEvent::Skill {
            user_id: owner.clone(),
            conversation_id: "nyxa-1".into(),
            kind: "card",
            id: shown.id.clone(),
            revision: 1,
        })
    );
    let run = crate::services::skill_runs::runs::new_run(
        &shown,
        &uuid::Uuid::new_v4().to_string(),
        "turn-1",
        StartKind::Button,
        chrono::Utc::now(),
    );
    let runs = db.collection::<Document>(SKILL_RUNS);
    runs.insert_one(bson::to_document(&run).unwrap())
        .await
        .unwrap();
    let change = next_change(&mut stream).await.expect("run insert");
    assert!(!change.full_document.as_ref().unwrap().contains_key("steps"));
    assert!(matches!(
        decode(&change),
        Some(LiveEvent::Skill {
            kind: "run",
            revision: 1,
            ..
        })
    ));
    // A write that changes nothing visible (turn binding, a coalesced detail)
    // does not advance the revision and stays invisible.
    runs.update_one(doc! {"_id": &run.id}, doc! {"$set": {"turn_id": "turn-2"}})
        .await
        .unwrap();
    runs.update_one(
        doc! {"_id": &run.id},
        doc! {"$set": {"steps.0.state": "done", "revision": 2_i64}},
    )
    .await
    .unwrap();
    let change = next_change(&mut stream).await.expect("revision change");
    assert!(matches!(
        decode(&change),
        Some(LiveEvent::Skill {
            kind: "run",
            revision: 2,
            ..
        })
    ));
    db.drop().await.unwrap();
}
