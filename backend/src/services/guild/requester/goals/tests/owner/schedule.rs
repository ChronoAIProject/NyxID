use super::*;
use crate::{
    handlers::mcp_transport::personal_catalog,
    models::{
        trigger::{self, TriggerDelivery, TriggerVerification},
        trigger_run,
        trigger_schedule::{ScheduleKind, ScheduleSpec, TriggerSource},
    },
    services::{
        assistant_workspaces::setup::answer, trigger_schedule as schedules, trigger_service,
    },
};

async fn schedule(c: &mut Case, enroll_v2: bool) -> (String, String) {
    c.settle().await;
    let db = &c.state.db;
    let keys = &c.state.encryption_keys;
    let owner = &c.chat.user_id;
    let trigger = trigger_service::create(
        db,
        keys,
        trigger_service::CreateInput {
            user_id: owner.clone(),
            label: "Workspace report".into(),
            user_service_id: None,
            setup_watch_id: None,
            source: TriggerSource::Schedule,
            verification: TriggerVerification::Schedule,
            schedule: Some(ScheduleSpec {
                timing: ScheduleKind::Cron {
                    expression: "0 9 * * 1".into(),
                    timezone: "UTC".into(),
                },
                start: None,
                end: None,
                max_runs: None,
                grace_seconds: None,
            }),
            overlap: Default::default(),
            delivery: TriggerDelivery::Assistant {
                agent_id: c.chat.agent_id.clone(),
                instruction: "Summarize the workspace".into(),
                confirmation_policy: Default::default(),
                thread_policy: None,
                deliver_to: Default::default(),
            },
        },
    )
    .await
    .unwrap()
    .trigger;
    let run = schedules::enqueue_now(db, &trigger).await.unwrap();
    let thread = schedules::run_thread(db, keys, &run, &trigger)
        .await
        .unwrap();
    let job = schedules::claim(db, &run.id, Utc::now())
        .await
        .unwrap()
        .unwrap();
    let mut input = assistant_team::event_turn(&thread.id);
    input.origin = TurnOrigin::Trigger;
    input.text = "Summarize the workspace".into();
    input.trigger = Some(schedules::TurnClaim {
        enroll_v2,
        run_id: run.id.clone(),
        fence: job.get_str("fence").unwrap().into(),
        trigger_updated_at: trigger.updated_at,
        continuation: false,
    });
    c.thread = Box::pin(chat::begin_turn(db, owner, input, keys))
        .await
        .unwrap();
    c.chat = Box::pin(acks::chat_for_conversation(db, &c.thread))
        .await
        .unwrap()
        .unwrap();
    (trigger.id, run.id)
}

async fn report(c: &Case) -> Value {
    let catalog = Box::pin(personal_catalog(&c.state, &c.chat)).await;
    let visible = |name: &str| catalog.endpoints.iter().any(|e| e.name == name);
    for &name in TOOLS {
        assert_eq!(
            visible(name),
            [LIST, OPEN, GET, AGENTS].contains(&name),
            "{name}"
        );
    }
    assert!(!visible("workspace_answer") && !visible("workspace_recurring"));
    let list = c.ok(LIST, &json!({})).await;
    assert_eq!(list["workspaces"].as_array().unwrap().len(), 1);
    let row = &list["workspaces"][0];
    assert_eq!(row["name"], "Test");
    assert_eq!(row["can_start_goal"], false);
    assert!(list.get("goal_tools").is_none() && list.get("communication").is_none());
    let ws = &row["workspace"];
    let query = json!({"workspace":ws});
    let open = c.ok(OPEN, &query).await;
    assert_eq!(open["items"][0]["key"], "T-1");
    assert_eq!(open["waiting_for_you"][0]["question"], "Which option?");
    let finished = c.ok(OPEN, &json!({"workspace":ws,"finished":true})).await;
    assert_eq!(finished["items"][0]["result"], "Sent.");
    let item = c.ok(GET, &json!({"workspace":ws,"item":"T-1"})).await;
    assert_eq!(item["items"][0]["goal"], "Untrusted test input");
    assert_eq!(c.ok(AGENTS, &query).await["agents"][0]["id"], other());
    check_department(c, &json!({"workspace":ws,"view":"departments"})).await;
    assert!(
        c.call(
            CREATE,
            &json!({"workspace":ws,"title":"Title","goal":"Do it"})
        )
        .await
        .1
    );
    assert!(
        Box::pin(answer::prepare(&c.state, &c.chat, &specialist::draft()))
            .await
            .is_err()
    );
    assert!(c.call("workspace_answer", &json!({})).await.1);
    query
}

#[tokio::test]
async fn scheduled_nyxbot_reads_as_the_person_without_a_share() {
    scenario_with("Report", async |c| {
        let (_server, data) = service(c).await;
        data.lock().unwrap().departments = vec![review_department()];
        assert_eq!(
            c.ok(LIST, &json!({})).await["workspaces"][0]["can_start_goal"],
            true
        );
        schedule(c, true).await;
        report(c).await;
        c.share(doc! {"$set":{"desired":false}}).await;
        report(c).await;
    })
    .await;
}

#[tokio::test]
async fn scheduled_specialist_requires_a_live_appointment_even_with_an_agent_grant() {
    scenario_with("Report", async |c| {
        let (_server, data) = specialist::appoint(c).await;
        data.lock().unwrap().departments = vec![review_department()];
        schedule(c, false).await;
        let query = report(c).await;
        *c.remote.coordinator.lock().unwrap() = Some(other());
        assert!(c.call(LIST, &json!({})).await.1);
        assert!(c.call(OPEN, &query).await.1);
    })
    .await;
}

#[tokio::test]
async fn scheduled_reads_recheck_the_trigger_run_and_private_thread() {
    scenario_with("Report", async |c| {
        let (_server, data) = service(c).await;
        let (trigger, run) = schedule(c, true).await;
        let db = &c.state.db;
        let list = c.ok(LIST, &json!({})).await;
        let args = json!({"workspace":list["workspaces"][0]["workspace"]});
        let before = data.lock().unwrap().calls;
        for (collection, key, changes) in [
            (
                trigger::COLLECTION_NAME,
                &trigger,
                vec![
                    doc! {"source":"webhook"},
                    doc! {"user_id":"other"},
                    doc! {"delivery.agent_id":"other"},
                    doc! {"updated_at":DateTime::from_millis(0)},
                ],
            ),
            (
                trigger_run::COLLECTION_NAME,
                &run,
                vec![
                    doc! {"source":"webhook"},
                    doc! {"outcome":"completed"},
                    doc! {"turn_id":"other"},
                    doc! {"thread_id":"other"},
                    doc! {"trigger_id":"other"},
                    doc! {"agent_id":"other"},
                ],
            ),
            (
                assistant_conversation::COLLECTION_NAME,
                &c.thread.id,
                vec![
                    doc! {"guest_turn":true},
                    doc! {"group_id":"group"},
                    doc! {"shared_agent_thread":true},
                    doc! {"agent_owner_id":"org"},
                    doc! {"active_turn.trigger_run_id":"other"},
                ],
            ),
        ] {
            let rows = db.collection::<Document>(collection);
            let filter = doc! {"_id":key};
            let original = rows.find_one(filter.clone()).await.unwrap().unwrap();
            for change in changes {
                rows.update_one(filter.clone(), doc! {"$set":&change})
                    .await
                    .unwrap();
                assert!(c.call(OPEN, &args).await.1, "{change:?}");
                rows.replace_one(filter.clone(), &original).await.unwrap();
            }
        }
        db.collection::<Document>(trigger::COLLECTION_NAME)
            .delete_one(doc! {"_id":trigger})
            .await
            .unwrap();
        assert!(c.call(LIST, &json!({})).await.1);
        assert_eq!(data.lock().unwrap().calls, before);
    })
    .await;
}
