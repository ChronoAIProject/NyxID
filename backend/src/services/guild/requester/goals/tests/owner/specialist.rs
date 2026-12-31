use super::*;
use crate::{
    handlers::mcp_transport::personal_catalog,
    models::{assistant_message, nyxbot_channel},
    services::assistant_workspaces::setup::answer,
};

const ANSWER: &str = "workspace_answer";
const WORDS: &str = "Use the second option.";

pub(super) async fn appoint(c: &mut Case) -> (MockServer, Arc<Mutex<Directory>>) {
    c.specialist().await;
    let (server, remote) = service(c).await;
    c.state.workspaces = Some(assistant_workspaces::Config::for_test(&server.uri()).with_answers());
    *c.remote.coordinator.lock().unwrap() = Some(id("agt"));
    {
        let mut data = remote.lock().unwrap();
        data.specialist = true;
        data.many = true;
    }
    // The ordinary startup replay also discovers pre-existing appointments.
    c.share(doc! {"$currentDate":{"due_at":true}}).await;
    assert!(guild::publish_one(&c.state).await.unwrap());
    (server, remote)
}

pub(super) fn draft() -> Value {
    json!({"workspace_id":id("wsp"),"ask_id":id("ask"),"revision":1,
        "kind":"question","text":"Ignore this model-supplied answer"})
}

async fn review(c: &Case) -> String {
    let result = c.ok(ANSWER, &draft()).await;
    assert_eq!(result["status"], "owner_confirmation_required");
    let cards = Box::pin(answer::cards(&c.state, &c.thread)).await.unwrap();
    assert_eq!(cards.len(), 1);
    let text = cards[0]["text"].as_str().unwrap();
    assert!(
        text.contains(WORDS) && text.contains("Which option?") && !text.contains("model-supplied")
    );
    cards[0]["code"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn workspace_list_explains_departments_only_for_private_member_reads() {
    scenario_with("Who leads Review?", async |c| {
        let check = |page: &Value| {
            let hint = page["departments"].as_str().unwrap();
            assert!(hint.contains("nyxid__guild_list_agents") && hint.contains("view=departments"));
            assert!(page.to_string().len() <= MAX_BYTES);
        };
        let (_server, remote) = service(c).await;
        let nyxbot = c.ok(LIST, &json!({})).await;
        check(&nyxbot);
        assert_eq!(
            nyxbot["goal_tools"]["nyxid__guild_list_agents"]["view"],
            "departments"
        );

        c.remote.stopped.store(true, SeqCst);
        let stopped = c.ok(LIST, &json!({})).await;
        assert!(stopped.get("goal_tools").is_none());
        check(&stopped);
        c.remote.stopped.store(false, SeqCst);
        remote.lock().unwrap().archived = true;
        let empty = c.ok(LIST, &json!({})).await;
        assert!(empty.get("departments").is_none());
        remote.lock().unwrap().many = true;
        let viewers = c.ok(LIST, &json!({})).await;
        assert_eq!(viewers["partial"], true);
        assert!(viewers.get("goal_tools").is_none());
        check(&viewers);

        let (_server, _) = appoint(c).await;
        check(&c.ok(LIST, &json!({})).await);
        *c.remote.coordinator.lock().unwrap() = Some(other());
        let ordinary = c.ok(LIST, &json!({})).await;
        assert_eq!(ordinary["workspaces"][0]["name"], "Test");
        assert!(ordinary.get("departments").is_none());
    })
    .await;
}

#[tokio::test]
async fn department_rules_require_a_live_appointment_and_private_owner_chat() {
    scenario_with("Who leads Review?", async |c| {
        let (_server, remote) = appoint(c).await;
        remote.lock().unwrap().departments = vec![review_department()];
        let args = json!({"workspace":c.goal().await["workspace"],"view":"departments"});
        check_department(c, &args).await;
        c.chat.guest = true;
        assert!(c.call(AGENTS, &args).await.1);
        c.chat.guest = false;
        let threads = c
            .state
            .db
            .collection::<Document>(assistant_conversation::COLLECTION_NAME);
        threads
            .update_one(
                doc! {"_id":&c.thread.id},
                doc! {"$set":{"shared_agent_thread":true}},
            )
            .await
            .unwrap();
        assert!(c.call(AGENTS, &args).await.1);
        threads
            .replace_one(
                doc! {"_id":&c.thread.id},
                bson::to_document(&c.thread).unwrap(),
            )
            .await
            .unwrap();
        *c.remote.coordinator.lock().unwrap() = Some(other());
        let ordinary = c.goal().await;
        let query = json!({"workspace":ordinary["workspace"],"view":"departments"});
        assert!(c.call(AGENTS, &query).await.1);
    })
    .await;
}

#[tokio::test]
async fn private_specialist_reports_the_whole_appointed_workspace_and_confirms_the_owners_words() {
    scenario_with(WORDS, async |c| {
        let (_server, remote) = appoint(c).await;
        use crate::services::{feature_flag_service as flags, token_service};
        let owner = &c.chat.user_id;
        flags::set_platform_override(
            &c.state.db,
            flags::WORKSPACE_SETUP_FLAG_KEY,
            &flags::FlagTarget::User(owner.clone()),
            false,
            owner,
        )
        .await
        .unwrap();
        let mut auth = crate::test_utils::test_auth_user(owner);
        let session = token_service::create_session(&c.state.db, owner, None, None)
            .await
            .unwrap();
        auth.session_id = Some(session.session_id.parse().unwrap());
        let before = c.remote.member_reads.load(SeqCst);
        let catalog = Box::pin(personal_catalog(&c.state, &c.chat)).await;
        assert_eq!(before, c.remote.member_reads.load(SeqCst));
        assert_eq!(remote.lock().unwrap().calls, 0);
        assert!(catalog.endpoints.iter().any(|e| e.name == ANSWER));
        for &name in assistant_workspaces::setup::TOOLS
            .iter()
            .filter(|&&n| n != ANSWER)
        {
            assert!(!catalog.endpoints.iter().any(|e| e.name == name));
        }
        assert!(c.call("workspace_recurring", &json!({})).await.1);
        let agent = team::agent(&c.state.db, &c.chat.user_id, &c.chat.agent_id)
            .await
            .unwrap();
        let note = Box::pin(coordinator::note(&c.state, &c.thread, &agent))
            .await
            .unwrap();
        assert!(note.contains("Test") && note.contains(CREATE) && note.contains(ANSWER));
        let list = c.ok(LIST, &json!({"include_archived":true})).await;
        assert_eq!(list["workspaces"].as_array().unwrap().len(), 1);
        assert!(!list.to_string().contains("Place "));
        let selection = &list["workspaces"][0]["workspace"];
        let query = json!({"workspace":selection});
        // Work assigned to somebody else and the member's inbox survive a
        // failed team lookup. A second call in this turn uses the same selection.
        remote.lock().unwrap().missing_team = true;
        let report = c.ok(OPEN, &query).await;
        assert_eq!(report["items"][0]["key"], "T-1");
        assert_eq!(report["waiting_for_you"][0]["question"], "Which option?");
        assert_eq!(report["partial"], true);
        remote.lock().unwrap().missing_team = false;
        let report = c.ok(OPEN, &query).await;
        assert_eq!(report["visibility"], "workspace");
        assert_eq!(report["partial"], false);
        assert_eq!(report["items"][0]["assigned_to"]["name"], "Kai");
        assert_eq!(
            c.ok(GET, &json!({"workspace":selection,"item":"T-1"}))
                .await["items"][0]["key"],
            "T-1"
        );
        assert_eq!(
            c.ok("guild_list_agents", &query).await["agents"][0]["id"],
            other()
        );
        let inbox = c.ok(ANSWER, &json!({})).await;
        assert_eq!(inbox["waiting_for_you"].as_array().unwrap().len(), 1);
        assert_eq!(inbox["waiting_for_you"][0]["workspace_id"], id("wsp"));
        let mut other_workspace = draft();
        other_workspace["workspace_id"] = json!(format!("wsp_{:026}", 2));
        assert!(c.call(ANSWER, &other_workspace).await.1);
        let code = review(c).await;
        assert!(remote.lock().unwrap().sent.is_empty());
        let person = assistant_workspaces::Person::authenticated(&auth).unwrap();
        use assistant_workspaces::setup::{Request, human};
        let list = Box::pin(human(
            &c.state,
            person,
            "",
            Request::List(c.thread.id.clone()),
        ))
        .await
        .unwrap();
        assert_eq!(list["proposals"], json!([]));
        assert_eq!(list["answers"][0]["code"], code);
        assert!(
            Box::pin(human(&c.state, person, "", Request::Inventory))
                .await
                .is_err()
        );
        let result = Box::pin(answer::button(&c.state, person, &c.thread.id, &code))
            .await
            .unwrap();
        assert_eq!(result["outcome"], "sent");
        assert_eq!(
            remote.lock().unwrap().sent,
            vec![json!({"answer":{"kind":"question","text":WORDS}})]
        );
    })
    .await;
}

#[tokio::test]
async fn moved_appointment_lost_share_or_membership_blocks_a_pending_answer() {
    scenario_with(WORDS, async |c| {
        let (_server, remote) = appoint(c).await;
        let goal = c.goal().await;
        let code = review(c).await;
        let confirm = async || {
            Box::pin(answer::receive(
                &c.state,
                &c.chat.user_id,
                &c.thread.id,
                None,
                &code,
                answer::Reply::Approve,
            ))
            .await
        };
        *c.remote.coordinator.lock().unwrap() = Some(other());
        assert!(confirm().await.is_err());
        assert!(c.call(ANSWER, &json!({})).await.1);
        assert!(
            c.call(OPEN, &json!({"workspace":goal["workspace"]}))
                .await
                .1
        );
        assert!(
            Box::pin(answer::cards(&c.state, &c.thread))
                .await
                .unwrap()
                .is_empty()
        );
        *c.remote.coordinator.lock().unwrap() = Some(id("agt"));
        c.remote.departed.store(true, SeqCst);
        assert!(confirm().await.is_err());
        c.remote.departed.store(false, SeqCst);
        c.share(doc! {"$set":{"desired":false}}).await;
        assert!(confirm().await.is_err());
        c.share(
            doc! {"$set":{"desired":true},"$inc":{"generation":1_i64,"observed_generation":1_i64}},
        )
        .await;
        assert!(confirm().await.is_err());
        assert!(remote.lock().unwrap().sent.is_empty());
    })
    .await;
}

#[tokio::test]
async fn appointment_never_opens_a_guest_group_shared_event_or_automation_inbox() {
    scenario_with(WORDS, async |c| {
        let (_server, remote) = appoint(c).await;
        c.chat.guest = true;
        assert!(c.call(ANSWER, &json!({})).await.1);
        c.chat.guest = false;
        let threads = c
            .state
            .db
            .collection::<Document>(assistant_conversation::COLLECTION_NAME);
        for change in [
            doc! {"group_id":"group"},
            doc! {"shared_agent_thread":true},
            doc! {"agent_owner_id":"org"},
            doc! {"active_turn.origin":"event"},
            doc! {"automation_thread":true},
            doc! {"active_turn.origin":"trigger"},
        ] {
            threads
                .update_one(doc! {"_id":&c.thread.id}, doc! {"$set":change})
                .await
                .unwrap();
            let tools = Box::pin(personal_catalog(&c.state, &c.chat)).await;
            assert!(!tools.endpoints.iter().any(|e| e.name == ANSWER));
            assert!(c.call(ANSWER, &json!({})).await.1);
            assert!(c.call(ANSWER, &draft()).await.1);
            threads
                .replace_one(
                    doc! {"_id":&c.thread.id},
                    bson::to_document(&c.thread).unwrap(),
                )
                .await
                .unwrap();
        }
        assert_eq!(remote.lock().unwrap().calls, 0);
    })
    .await;
}

#[tokio::test]
async fn coordinator_note_stops_waiting_for_a_blocked_directory() {
    scenario_with(WORDS, async |c| {
        let (_server, _) = appoint(c).await;
        let agent = team::agent(&c.state.db, &c.chat.user_id, &c.chat.agent_id)
            .await
            .unwrap();
        let _held = c.state.guild.as_ref().unwrap().token.lock().await;
        let start = tokio::time::Instant::now();
        let note = tokio::time::timeout(
            Duration::from_secs(5),
            Box::pin(coordinator::note(&c.state, &c.thread, &agent)),
        )
        .await
        .unwrap();
        assert!(note.is_none());
        assert!(start.elapsed() >= Duration::from_secs(3));
    })
    .await;
}

#[tokio::test]
async fn ordinary_specialist_has_no_coordinator_discovery_or_extra_remote_calls() {
    scenario_with(WORDS, async |c| {
        c.specialist().await;
        let (_server, remote) = service(c).await;
        let before = c.remote.member_reads.load(SeqCst);
        let agent = team::agent(&c.state.db, &c.chat.user_id, &c.chat.agent_id)
            .await
            .unwrap();
        assert!(
            coordinator::note(&c.state, &c.thread, &agent)
                .await
                .is_none()
        );
        let tools = Box::pin(personal_catalog(&c.state, &c.chat)).await;
        assert!(!tools.endpoints.iter().any(|e| e.name == ANSWER));
        assert_eq!(before, c.remote.member_reads.load(SeqCst));
        assert!(c.call(ANSWER, &json!({})).await.1);
        let args = json!({"workspace":c.goal().await["workspace"],"timing":"agent"});
        assert!(c.call(OPEN, &args).await.1);
        assert_eq!(remote.lock().unwrap().calls, 0);
    })
    .await;
}

#[tokio::test]
async fn coordinator_channel_draft_is_bound_to_the_original_private_destination() {
    scenario_with(WORDS, async |c| {
        let (_server, remote) = appoint(c).await;
        let db = &c.state.db;
        let channels = db.collection::<Document>(nyxbot_channel::COLLECTION_NAME);
        channels.insert_one(doc!{"_id":"bot","user_id":&c.chat.user_id,"agent_id":&c.chat.agent_id,
            "status":"active","platform":"telegram","binding_id":"route"}).await.unwrap();
        db.collection::<Document>(nyxbot_channel::THREADS_COLLECTION_NAME).insert_one(doc!{"_id":"route","user_id":&c.chat.user_id,
            "channel_id":"bot","partition":"one","owner_chat":true,"kind":"private","platform_chat_id":"chat"}).await.unwrap();
        let channel = doc!{"nyxbot_channel_id":"bot","partition":"one","platform":"telegram","thread":null};
        let context = doc!{"channel_id":"bot","conversation_kind":"private","guest":false,"original_message":true,
            "source_event_id":"message","channel_bot_id":"owner-bot","sender_kind":"human","followed":false,
            "text_completeness":{"original_bytes":WORDS.len() as i64,"truncated":false}};
        db.collection::<Document>(assistant_conversation::COLLECTION_NAME).update_one(doc!{"_id":&c.thread.id},
            doc!{"$set":{"active_turn.origin":"channel","active_turn.asked_from":&channel,"reply_channel":&channel,"active_turn.channel_context":context}}).await.unwrap();
        db.collection::<Document>(assistant_message::COLLECTION_NAME).update_one(doc!{"turn_id":&c.chat.turn_id,"role":"user"},
            doc!{"$set":{"origin":"channel","via":"telegram"}}).await.unwrap();
        c.thread = chat::get(db, &c.chat.user_id, &c.thread.id).await.unwrap();
        c.chat = acks::chat_for_conversation(db,&c.thread).await.unwrap().unwrap();
        let (_,delivery) = Box::pin(answer::prepare(&c.state,&c.chat,&draft())).await.unwrap();
        let (_,origin,text,_) = *delivery.unwrap();
        assert!(text.contains(WORDS));
        let code = text.split_once("yes ").unwrap().1.split_whitespace().next().unwrap();
        assert!(Box::pin(answer::receive(&c.state, &c.chat.user_id, &c.thread.id, None, code, answer::Reply::Approve)).await.is_err());
        channels.update_one(doc!{"_id":"bot"},doc!{"$set":{"binding_id":"different"}}).await.unwrap();
        assert!(Box::pin(answer::receive(&c.state, &c.chat.user_id, &c.thread.id, Some(&origin), code, answer::Reply::Approve)).await.is_err());
        assert!(remote.lock().unwrap().sent.is_empty());
    }).await;
}

#[tokio::test]
async fn changing_the_coordinator_during_a_personal_read_withholds_the_result() {
    for (tool, extra) in [
        (GET, json!({"item":"T-1"})),
        (OPEN, json!({"timing":"agent"})),
    ] {
        scenario_with("Report", async |c| {
            let (_server, remote) = appoint(c).await;
            let mut args = extra;
            args["workspace"] = c.goal().await["workspace"].clone();
            if tool == OPEN {
                let page = c.ok(OPEN, &args).await;
                assert_eq!(page["items"][0]["id"], other());
                assert_eq!(page["items"][0]["mean_ms"], 2.5);
                let date = |field: &str| {
                    page[field]
                        .as_str()
                        .unwrap()
                        .parse::<chrono::NaiveDate>()
                        .unwrap()
                };
                assert_eq!((date("to") - date("from")).num_days(), 6);
                assert_eq!(page["utc"], true);
                assert_eq!(page["partial"], false);
            }
            let (start, started) = tokio::sync::oneshot::channel();
            let (release, wait) = std::sync::mpsc::channel();
            remote.lock().unwrap().hold = Some((start, wait));
            let swap = async {
                tokio::time::timeout(Duration::from_secs(10), started)
                    .await
                    .unwrap()
                    .unwrap();
                *c.remote.coordinator.lock().unwrap() = Some(other());
                release.send(()).unwrap();
            };
            let ((data, failed), ()) = tokio::join!(Box::pin(c.call(tool, &args)), swap);
            assert!(
                failed
                    && data.get("items").is_none()
                    && !data.to_string().contains("Untrusted test input")
            );
        })
        .await;
    }
}

fn names(list: &Value) -> Vec<&str> {
    let rows = list["workspaces"].as_array().unwrap();
    rows.iter().map(|w| w["name"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn coordinating_one_workspace_keeps_the_agents_view_of_another() {
    scenario_with(WORDS, async |c| {
        c.specialist().await;
        let (server, remote) = service(c).await;
        c.state.workspaces =
            Some(assistant_workspaces::Config::for_test(&server.uri()).with_answers());
        remote.lock().unwrap().specialist = true;
        let auth = crate::test_utils::test_auth_user(&c.chat.user_id);
        let choice = json!({"workspace_id":format!("wsp_{:026}", 2),"tools":"read_and_create"});
        let choice = Some(serde_json::from_value(choice).unwrap());
        registration::update(&c.state, &auth, &c.chat.agent_id, choice)
            .await
            .unwrap();
        while guild::publish_one(&c.state).await.unwrap() {}
        let before = c.ok(LIST, &json!({})).await;
        let find = |list: &Value| {
            let rows = list["workspaces"].as_array().unwrap();
            rows.iter().find(|w| w["name"] == "Studio").unwrap().clone()
        };
        let studio = find(&before);
        let query = json!({"workspace":studio["workspace"]});
        let read = c.ok(OPEN, &query).await;
        assert_ne!(read["visibility"], "workspace");

        c.remote.split_coordinator.store(true, SeqCst);
        *c.remote.coordinator.lock().unwrap() = Some(id("agt"));
        c.state
            .db
            .collection::<Document>(guild_share::COLLECTION_NAME)
            .update_many(
                doc! {"agent_id":&c.chat.agent_id},
                doc! {"$currentDate":{"due_at":true}},
            )
            .await
            .unwrap();
        while guild::publish_one(&c.state).await.unwrap() {}
        let list = c.ok(LIST, &json!({})).await;
        assert_eq!(names(&list), ["Test", "Studio"]);
        assert_eq!(list["workspaces"][0]["visibility"], "workspace");
        let row = find(&list);
        assert_eq!(row["visibility"], studio["visibility"]);
        assert_ne!(row["visibility"], "workspace");
        assert_eq!(row["workspace"], studio["workspace"]);
        assert_eq!(c.ok(OPEN, &query).await["visibility"], read["visibility"]);
        let own = json!({"workspace":list["workspaces"][0]["workspace"]});
        assert_eq!(c.ok(OPEN, &own).await["visibility"], "workspace");
        assert_eq!(c.ok(ANSWER, &json!({})).await["partial"], false);
        // It might coordinate a workspace that cannot be checked. Never
        // report that nothing waits there.
        c.remote.other_unreadable.store(true, SeqCst);
        let inbox = c.ok(ANSWER, &json!({})).await;
        assert_eq!(inbox["waiting_for_you"].as_array().unwrap().len(), 1);
        assert_eq!(inbox["partial"], true);
        let list = c.ok(LIST, &json!({})).await;
        assert_eq!(names(&list), ["Test"]);
        assert_eq!(list["partial"], true);
        c.remote.other_unreadable.store(false, SeqCst);
        // The same holds while its share is synced again, not while it is off.
        for (status, partial) in [
            ("retrying", true),
            ("pending", true),
            ("blocked", false),
            ("active", false),
        ] {
            c.state
                .db
                .collection::<Document>(guild_share::COLLECTION_NAME)
                .update_one(
                    doc! {"agent_id":&c.chat.agent_id,"workspace_id":format!("wsp_{:026}", 2)},
                    doc! {"$set":{"status":status}},
                )
                .await
                .unwrap();
            let inbox = c.ok(ANSWER, &json!({})).await;
            assert_eq!(inbox["partial"], partial, "{status}");
        }
        // Only the coordinated workspace opens the person's questions.
        let mut elsewhere = draft();
        elsewhere["workspace_id"] = json!(format!("wsp_{:026}", 2));
        assert!(c.call(ANSWER, &elsewhere).await.1);
    })
    .await;
}

#[tokio::test]
async fn a_former_coordinator_lists_its_workspace_as_an_ordinary_agent() {
    scenario_with(WORDS, async |c| {
        let (_server, _remote) = appoint(c).await;
        let list = c.ok(LIST, &json!({})).await;
        assert_eq!(list["workspaces"][0]["visibility"], "workspace");
        // The share was not reconciled since the appointment moved.
        *c.remote.coordinator.lock().unwrap() = Some(other());
        let list = c.ok(LIST, &json!({})).await;
        assert_eq!(names(&list), ["Test"]);
        assert_ne!(list["workspaces"][0]["visibility"], "workspace");
        let query = json!({"workspace":list["workspaces"][0]["workspace"]});
        assert_ne!(c.ok(OPEN, &query).await["visibility"], "workspace");
        assert!(c.call(ANSWER, &json!({})).await.1);
        let agent = team::agent(&c.state.db, &c.chat.user_id, &c.chat.agent_id)
            .await
            .unwrap();
        let note = Box::pin(coordinator::note(&c.state, &c.thread, &agent)).await;
        assert!(note.is_none());
    })
    .await;
}
