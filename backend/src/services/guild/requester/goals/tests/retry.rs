//! Exercise the owner Retry admission and the workspace tools together.
use super::*;

impl Case {
    async fn fail_and_retry(&mut self, enrolled: bool) -> String {
        let db = &self.state.db;
        let user = &self.chat.user_id;
        let failed = self.chat.turn_id.clone().unwrap();
        let input = db
            .collection::<Document>(crate::models::assistant_message::COLLECTION_NAME)
            .find_one(
                doc! {"user_id":user,"conversation_id":&self.thread.id,"turn_id":&failed,
                "role":"user","author":"owner","steering":null},
            )
            .await
            .unwrap()
            .unwrap();
        let result = chat::TurnResult {
            text: String::new(),
            session_id: None,
            response_id: None,
            error: Some(chat::TurnError::internal("assistant_unavailable", "stream")),
        };
        Box::pin(chat::finish_turn(
            db,
            &self.thread,
            &self.chat.api_key_id,
            &Uuid::new_v4().to_string(),
            &result,
        ))
        .await
        .unwrap();
        let mut retry = chat::TurnStart::from(&chat::TurnRequest {
            conversation_id: Some(self.thread.id.clone()),
            acknowledgement_id: None,
            retry_of: Some(failed.clone()),
            text: input.get_str("text").unwrap().into(),
            attachment_ids: vec![],
            agent_id: None,
            model: None,
            access_mode: None,
        });
        retry.execution_enrollment = enrolled;
        self.thread = Box::pin(chat::begin_turn(
            db,
            user,
            retry,
            &self.state.encryption_keys,
        ))
        .await
        .unwrap();
        self.chat = Box::pin(acks::chat_for_conversation(db, &self.thread))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            self.chat
                .execution_task
                .as_ref()
                .and_then(|t| t.parent_turn_id.as_ref()),
            enrolled.then_some(&failed)
        );
        failed
    }

    async fn return_result(&mut self, steer: bool) {
        self.ok(CREATE, &self.goal().await).await;
        self.deliver_result(steer).await;
    }

    async fn deliver_result(&mut self, steer: bool) {
        let db = &self.state.db;
        if steer {
            guild::worker::tests::response(db, &self.thread).await;
        } else {
            self.settle().await;
        }
        self.deliver(3, true).await;
        assert_eq!(self.chat.workspace_report(), !steer);
        assert_eq!(
            self.thread.guild_continuation.as_ref().unwrap().starts,
            i32::from(!steer)
        );
    }

    async fn deliver(&mut self, n: u64, done: bool) {
        let db = &self.state.db;
        let mut item = self.remote.returned.lock().unwrap().clone().unwrap();
        item["revision"] = json!(n);
        if done {
            item["status"] = json!("completed");
            item["result"] = json!({"summary":"Findings"});
            item.as_object_mut().unwrap().remove("waiting_for");
        } else {
            item["status"] = json!("waiting");
            item["waiting_for"] = json!({"type":"authorization","reason":"Confirm access","url":"https://private.invalid/"});
        }
        *self.remote.returned.lock().unwrap() = Some(item.clone());
        self.set("work-items/T-1", item.clone());
        self.set("asks", json!({"items":[]}));
        push(
            &self.state,
            n,
            "work_item.moved",
            json!({"work_item":item,"from":"working","cause":if done {"submit"} else {"pause"}}),
        )
        .await;
        let runtime = &self.state.guild.as_ref().unwrap().runtime_id;
        let driver = Driver::default();
        // A previous terminal link can also be due for closure.
        for _ in 0..4 {
            let Some(job) = acquire(db, runtime).await.unwrap() else {
                break;
            };
            Box::pin(drive(&self.state, db, job, &driver)).await;
        }
        self.thread = chat::get(db, &self.chat.user_id, &self.thread.id)
            .await
            .unwrap();
        self.chat = acks::chat_for_conversation(db, &self.thread)
            .await
            .unwrap()
            .unwrap();
        let turn = self.thread.active_turn.as_ref().unwrap();
        assert_eq!(
            turn.events
                .last()
                .unwrap()
                .guild_input
                .as_ref()
                .unwrap()
                .event_id,
            format!("evt_{n:026}")
        );
    }
}

async fn retry_owner(enrolled: bool, steer: bool) {
    owner_scenario("Compare the plans", enrolled, async |c| {
        let mut args = c.goal().await;
        if steer {
            c.return_result(true).await;
        }
        c.fail_and_retry(enrolled).await;
        assert_eq!(c.goal().await["workspace"], args["workspace"]);
        assert_eq!(
            decision::private_setup(&c.state.db, &c.chat).await.unwrap(),
            !steer
        );
        args["goal"] = json!("Check the numbers");
        assert_eq!(c.ok(CREATE, &args).await["created"], true);
        let calls = c.remote.created.lock().unwrap();
        assert_eq!(calls.len(), 1 + usize::from(steer));
        assert_eq!(
            calls.last().unwrap().1["follows_id"].as_str(),
            steer.then(|| id("wrk")).as_deref()
        );
    })
    .await
}

#[tokio::test]
async fn owner_retry_keeps_private_workspace_tools() {
    retry_owner(false, false).await;
}

#[tokio::test]
async fn enrolled_owner_retry_keeps_private_workspace_tools() {
    retry_owner(true, false).await;
}

#[tokio::test]
async fn owner_retry_keeps_a_steered_workspace_line() {
    retry_owner(false, true).await;
}

#[tokio::test]
async fn enrolled_owner_retry_keeps_a_steered_workspace_line() {
    retry_owner(true, true).await;
}

async fn retry_allowed(enrolled: bool, report: bool) {
    owner_scenario("Follow up", enrolled, async |c| {
        if report {
            c.return_result(false).await;
        }
        c.mode("ask_every_time").await;
        let mut args = c.goal().await;
        let card = c.pending(CREATE, &args).await;
        c.resume(&card, true, enrolled).await;
        args["acknowledgement_id"] = json!(card);
        c.fail_and_retry(enrolled).await;
        c.fail_and_retry(enrolled).await;
        assert_eq!(c.goal().await["workspace"], args["workspace"]);
        assert_eq!(c.ok(CREATE, &args).await["created"], true);
        c.fail_and_retry(enrolled).await;
        assert_eq!(c.goal().await["workspace"], args["workspace"]);
        assert!(c.call(CREATE, &args).await.1);
        let calls = c.remote.created.lock().unwrap();
        assert_eq!(calls.len(), 1 + usize::from(report));
        assert_eq!(
            calls.last().unwrap().1["follows_id"].as_str(),
            report.then(|| id("wrk")).as_deref()
        );
    })
    .await
}

#[tokio::test]
async fn retry_of_an_approved_private_goal_preserves_one_use() {
    retry_allowed(true, false).await;
}

#[tokio::test]
async fn retry_of_an_approved_report_keeps_its_workspace_and_one_use() {
    retry_allowed(false, true).await;
}

#[tokio::test]
async fn enrolled_retry_of_an_approved_report_keeps_its_workspace_and_one_use() {
    retry_allowed(true, true).await;
}

#[tokio::test]
async fn a_retry_of_a_retry_still_refuses_a_completed_call() {
    owner_scenario("Follow up", true, async |c| {
        let db = c.state.db.clone();
        let owner = c.chat.user_id.clone();
        let conversation = c.thread.id.clone();
        let turn = c.chat.turn_id.as_deref().unwrap();
        let activity = chat::activity_started_with_digest(
            &db,
            &owner,
            &conversation,
            turn,
            "nyxid__guild_create_work",
            Some("digest-create"),
        )
        .await
        .unwrap()
        .unwrap();
        c.ok(CREATE, &c.goal().await).await;
        chat::activity_finished_for_turn(&db, &owner, &conversation, turn, &activity, true, None)
            .await
            .unwrap();
        for _ in 0..2 {
            c.fail_and_retry(true).await;
            c.goal().await;
            assert!(
                chat::retry_duplicate(
                    &db,
                    &owner,
                    &conversation,
                    c.chat.turn_id.as_deref().unwrap(),
                    "digest-create"
                )
                .await
                .unwrap()
            );
        }
        assert_eq!(c.remote.created.lock().unwrap().len(), 1);
    })
    .await
}

#[tokio::test]
async fn missing_or_unclaimed_retry_edges_never_become_a_fresh_request() {
    for enrolled in [false, true] {
        owner_scenario("Continue", enrolled, async |c| {
            let first = c.fail_and_retry(enrolled).await;
            let second = c.fail_and_retry(enrolled).await;
            c.goal().await;
            let db = &c.state.db;
            let messages =
                db.collection::<Document>(crate::models::assistant_message::COLLECTION_NAME);
            let claim = doc! {"turn_id":&first,"role":"assistant","retry_claimed_by":&second};
            let saved = messages
                .find_one_and_update(claim, doc! {"$unset":{"retry_claimed_by":""}})
                .await
                .unwrap()
                .unwrap();
            assert!(c.call(LIST, &json!({})).await.1);
            assert!(!decision::private_setup(db, &c.chat).await.unwrap());
            messages
                .replace_one(doc! {"_id":saved.get_str("_id").unwrap()}, &saved)
                .await
                .unwrap();
            messages
                .delete_one(doc! {"turn_id":&first,"role":"user"})
                .await
                .unwrap();
            assert!(c.call(LIST, &json!({})).await.1);
            assert!(!decision::private_setup(db, &c.chat).await.unwrap());
        })
        .await;
    }
}

#[tokio::test]
async fn retry_does_not_replace_a_steered_result_with_another_receipt() {
    scenario_with("Check findings", async |c| {
        c.return_result(true).await;
        c.fail_and_retry(false).await;
        c.goal().await;
        let db = &c.state.db;
        let conversations = db.collection::<Document>(assistant_conversation::COLLECTION_NAME);
        conversations
            .update_one(
                doc! {"_id":&c.thread.id},
                doc! {"$set":{"guild_continuation.receipt_id":"another"}},
            )
            .await
            .unwrap();
        assert!(c.call(LIST, &json!({})).await.1);
        conversations
            .update_one(
                doc! {"_id":&c.thread.id},
                doc! {"$unset":{"guild_continuation":""}},
            )
            .await
            .unwrap();
        assert!(c.call(LIST, &json!({})).await.1);
        assert!(!decision::private_setup(db, &c.chat).await.unwrap());
    })
    .await
}

#[tokio::test]
async fn retry_rechecks_the_decision_even_without_execution_permissions() {
    scenario_with("Follow up", async |c| {
        c.mode("ask_every_time").await;
        let mut args = c.goal().await;
        let card = c.pending(CREATE, &args).await;
        c.resume(&card, true, false).await;
        c.fail_and_retry(false).await;
        c.goal().await;
        let db = &c.state.db;
        db.collection::<Document>(crate::models::assistant_acknowledgement::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&card},
                doc! {"$set":{"expires_at":DateTime::now()}},
            )
            .await
            .unwrap();
        args["acknowledgement_id"] = json!(card);
        assert!(c.call(LIST, &json!({})).await.1);
        assert!(!decision::private_setup(db, &c.chat).await.unwrap());
        assert!(c.call(CREATE, &args).await.1);
        assert!(c.remote.created.lock().unwrap().is_empty());
    })
    .await
}

async fn steered_after_allow(enrolled: bool) {
    owner_scenario("Compare the plans", enrolled, async |c| {
        c.mode("ask_every_time").await;
        let mut args = c.goal().await;
        let card = c.pending(CREATE, &args).await;
        c.resume(&card, true, enrolled).await;
        args["acknowledgement_id"] = json!(card);
        let created = c.ok(CREATE, &args).await;
        assert_eq!(created["created"], true);
        let turn = c.chat.turn_id.clone();
        c.deliver_result(true).await;
        assert_eq!(turn, c.chat.turn_id);
        let read = json!({"workspace":args["workspace"],"item":created["key"]});
        let result = c.ok("guild_get_work", &read).await;
        assert_eq!(result["items"][0]["result"], "Findings");
        assert_eq!(c.goal().await["workspace"], args["workspace"]);
        assert!(c.call(CREATE, &args).await.1);
        assert_eq!(c.remote.created.lock().unwrap().len(), 1);
    })
    .await
}

#[tokio::test]
async fn steered_result_after_allow_keeps_workspace_reads() {
    steered_after_allow(false).await;
}

#[tokio::test]
async fn enrolled_steered_result_after_allow_keeps_workspace_reads() {
    steered_after_allow(true).await;
}

#[tokio::test]
async fn org_coordinator_result_during_the_allow_reply_keeps_the_owner_card_and_reads_work() {
    use crate::models::{assistant_acknowledgement as ack, guild_turn::CardOrigin};
    owner_scenario("Compare the plans", true, async |c| {
        assert!(c.chat.is_orchestrator());
        let member = c.chat.user_id.clone();
        c.organization_coordinator().await;
        c.team();
        c.mode("ask_every_time").await;
        let mut args = c.goal().await;
        let card = c.pending(CREATE, &args).await;
        let cards = c
            .state
            .db
            .collection::<ack::AssistantAcknowledgement>(ack::COLLECTION_NAME);
        let reviewed = cards.find_one(doc! {"_id":&card}).await.unwrap().unwrap();
        assert_eq!(reviewed.user_id, member);
        assert!(matches!(
            reviewed.workspace_origin.as_deref(),
            Some(CardOrigin::Owner)
        ));
        assert!(reviewed.summary.contains("the organization pays"));

        c.resume(&card, true, true).await;
        let turn = c.chat.turn_id.clone().unwrap();
        args["acknowledgement_id"] = json!(card);
        let created = c.ok(CREATE, &args).await;
        assert_eq!(created["created"], true);
        c.deliver_result(true).await;
        assert_eq!(c.chat.turn_id.as_ref(), Some(&turn));
        assert_eq!(c.chat.user_id, member);
        assert!(c.chat.org_agent_access.is_none() && c.chat.guild.is_none());
        let read = json!({"workspace":args["workspace"],"item":created["key"]});
        assert_eq!(
            c.ok("guild_get_work", &read).await["items"][0]["result"],
            "Findings"
        );

        let used = cards
            .find_one(doc! {"_id":&card,"status":"used"})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(used.user_id, member);
        assert!(matches!(
            used.workspace_origin.as_deref(),
            Some(CardOrigin::Owner)
        ));
        assert_eq!(used.summary, reviewed.summary);
        let link = links(&c.state.db)
            .find_one(doc! {"conversation_id":&c.thread.id,"turn_id":&turn})
            .await
            .unwrap()
            .unwrap();
        assert!(link.owner_kind.is_person() && link.parent.is_none() && link.follows_id.is_none());
        assert_eq!(link.user_id, member);
        assert_eq!(link.target, other());
        let input = access::cause(&c.thread).unwrap().unwrap();
        assert_eq!(input.source_id, link.id);
        assert_eq!(Some(&input.work_item_id), link.item.as_ref());
        // The used card stays personal. New calls follow the verified result.
        let current = Box::pin(decision::capture(&c.state.db, &c.chat, &c.thread, None)).await;
        assert!(matches!(current.as_deref(),
            Some(CardOrigin::Return { source_id, receipt_id })
            if source_id == &link.id && receipt_id == &input.receipt_id));
        assert!(c.call(CREATE, &args).await.1);
        assert_eq!(c.remote.created.lock().unwrap().len(), 1);
    })
    .await;
}

#[tokio::test]
async fn retry_after_allow_and_steering_keeps_the_latest_receipt_and_line() {
    owner_scenario("Check the options", true, async |c| {
        c.mode("ask_every_time").await;
        let mut args = c.goal().await;
        let card = c.pending(CREATE, &args).await;
        c.resume(&card, true, true).await;
        args["acknowledgement_id"] = json!(card);
        c.ok(CREATE, &args).await;
        guild::worker::tests::response(&c.state.db, &c.thread).await;
        c.deliver(3, false).await;
        c.goal().await;
        let first = c
            .thread
            .guild_continuation
            .as_ref()
            .unwrap()
            .receipt_id
            .clone();
        c.deliver(4, true).await;
        let mark = c.thread.guild_continuation.as_ref().unwrap();
        assert_ne!(mark.receipt_id, first);
        assert_eq!(mark.starts, 0);
        assert_eq!(c.thread.active_turn.as_ref().unwrap().events.len(), 2);
        c.goal().await;
        let conversations = c
            .state
            .db
            .collection::<Document>(assistant_conversation::COLLECTION_NAME);
        for change in [
            doc! {"guild_continuation.receipt_id":&first},
            doc! {"active_turn.events.0.guild_input.work_item_id":"another"},
            doc! {"active_turn.events.0.guild_input.source_id":"another"},
        ] {
            let saved = conversations
                .find_one_and_update(doc! {"_id":&c.thread.id}, doc! {"$set":change})
                .await
                .unwrap()
                .unwrap();
            assert!(c.call(LIST, &json!({})).await.1);
            conversations
                .replace_one(doc! {"_id":&c.thread.id}, saved)
                .await
                .unwrap();
        }
        c.fail_and_retry(true).await;
        let mut next = c.goal().await;
        assert!(!decision::private_setup(&c.state.db, &c.chat).await.unwrap());
        assert!(c.call(CREATE, &args).await.1);
        next["goal"] = json!("Check the evidence");
        c.mode("autopilot").await;
        c.ok(CREATE, &next).await;
        let calls = c.remote.created.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].1["follows_id"], id("wrk"));
        assert_eq!(calls[1].1["limits"]["max_follow_ups"], limits::FOLLOW_UPS);
    })
    .await
}

#[tokio::test]
async fn the_result_of_an_approved_return_becomes_the_source_for_the_next_card() {
    scenario_with("Follow up", async |c| {
        c.return_result(false).await;
        c.mode("ask_every_time").await;
        let mut args = c.goal().await;
        let card = c.pending(CREATE, &args).await;
        c.resume(&card, true, false).await;
        args["acknowledgement_id"] = json!(card);
        c.ok(CREATE, &args).await;
        let key = c.remote.created.lock().unwrap()[1].0.clone();
        let follow = c.remote.stored.lock().unwrap()[&key].clone();
        assert_eq!(follow["follows_id"], id("wrk"));
        *c.remote.returned.lock().unwrap() = Some(follow.clone());
        guild::worker::tests::response(&c.state.db, &c.thread).await;
        c.deliver(4, true).await;
        assert_eq!(c.thread.guild_continuation.as_ref().unwrap().starts, 1);
        let mut next = c.goal().await;
        next["goal"] = json!("Check the evidence");
        let card = c.pending(CREATE, &next).await;
        c.resume(&card, true, false).await;
        next["acknowledgement_id"] = json!(card);
        c.ok(CREATE, &next).await;
        let calls = c.remote.created.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert_eq!(calls[2].1["follows_id"], follow["id"]);
    })
    .await
}

#[tokio::test]
async fn a_result_before_use_leaves_only_the_exact_approved_action_on_its_original_scope() {
    scenario_with("Compare both", async |c| {
        let mut args = c.goal().await;
        c.ok(CREATE, &args).await;
        let auth = crate::test_utils::test_auth_user(&c.chat.user_id);
        let second = format!("wsp_{:026}", 2);
        let choice = serde_json::from_value(json!({"workspace_id":second})).unwrap();
        registration::update(&c.state, &auth, &c.chat.agent_id, Some(choice))
            .await
            .unwrap();
        assert!(guild::publish_one(&c.state).await.unwrap());
        let all = c.ok(LIST, &json!({})).await;
        args["workspace"] = all["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == "Studio")
            .unwrap()["workspace"]
            .clone();
        args["goal"] = json!("Prepare a report");
        c.mode("ask_every_time").await;
        let card = c.pending(CREATE, &args).await;
        c.resume(&card, true, false).await;
        args["acknowledgement_id"] = json!(card);
        // Represent a prior delivery still addressed to this exact turn.
        // The new terminal event goes through normal push and steering.
        let delivery = doc! {"item":id("wrk"),"event":"earlier","receipt":"earlier",
        "kind":"wait","turn":&c.chat.turn_id};
        links(&c.state.db)
            .update_one(
                doc! {"item":id("wrk")},
                doc! {"$set":{"in_flight":delivery}},
            )
            .await
            .unwrap();
        c.deliver_result(true).await;
        let listed = c.ok(LIST, &json!({})).await;
        assert_eq!(listed["workspaces"].as_array().unwrap().len(), 1);
        assert_eq!(listed["workspaces"][0]["name"], "Test");
        let mut altered = args.clone();
        altered["title"] = json!("Different");
        assert!(prepare(&c.state, &c.chat, CREATE, &altered).await.is_err());
        assert!(c.call(CREATE, &altered).await.1);
        let mut read = args.clone();
        read["item"] = json!("T-1");
        assert!(c.call("guild_get_work", &read).await.1);
        c.mode("autopilot").await;
        let result = c.ok(CREATE, &args).await;
        assert!(
            result["map_url"]
                .as_str()
                .unwrap()
                .contains(&format!("workspace={second}&"))
        );
        assert!(c.call(CREATE, &args).await.1);
        assert_eq!(
            c.ok(LIST, &json!({})).await["workspaces"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let calls = c.remote.created.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert!(calls[1].1["follows_id"].is_null());
    })
    .await
}

#[tokio::test]
async fn an_owner_channel_reply_can_read_its_result_until_the_binding_changes() {
    use crate::{models::nyxbot_channel as channel, services::assistant_platform_reply_decision};
    scenario_with("Channel request", async |c| {
        let db = c.state.db.clone();
        let channels = db.collection::<Document>(channel::COLLECTION_NAME);
        let now = DateTime::now();
        let private = doc! {"_id":"bot","user_id":&c.chat.user_id,"status":"active",
        "channel_bot_id":"owner-bot","bot_label":"Bot","transport":"gateway",
        "route_api_key_id":&c.chat.api_key_id,"platform":"private","binding_id":"route",
        "created_at":now,"updated_at":now};
        channels.insert_one(private).await.unwrap();
        let binding = doc! {"_id":"route","user_id":&c.chat.user_id,"channel_id":"bot",
        "partition":"one","owner_chat":true,"kind":"private","platform_chat_id":"chat",
        "conversation_id":&c.thread.id,"created_at":now,"updated_at":now};
        db.collection::<Document>(channel::THREADS_COLLECTION_NAME)
            .insert_one(binding)
            .await
            .unwrap();
        c.settle().await;
        async fn channel_turn(c: &mut Case, text: String, event: &str) {
            let mut start = assistant_team::event_turn(&c.thread.id);
            start.origin = TurnOrigin::Channel;
            start.text = text;
            start.owner_instruction_source =
                Some(chat::OwnerInstructionSource::VerifiedPrivateChannel);
            let route = doc! {"nyxbot_channel_id":"bot","partition":"one",
            "platform":"private","native_event_id":event};
            start.reply_channel = Some(bson::from_document(route).unwrap());
            let db = &c.state.db;
            c.thread = Box::pin(chat::begin_turn(
                db,
                &c.chat.user_id,
                start,
                &c.state.encryption_keys,
            ))
            .await
            .unwrap();
            c.chat = acks::chat_for_conversation(db, &c.thread)
                .await
                .unwrap()
                .unwrap();
        }
        channel_turn(c, "Check prices".into(), "request").await;
        c.mode("ask_every_time").await;
        let mut args = c.goal().await;
        let card = c.pending(CREATE, &args).await;
        c.settle().await;
        let text = format!("yes {}", acks::confirm_code(&card));
        let decision = assistant_platform_reply_decision::decide_owner_reply(
            &db,
            &c.chat.user_id,
            &c.thread.id,
            &text,
            None,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(decision.id, card);
        channel_turn(c, text, "approval").await;
        args["acknowledgement_id"] = json!(card);
        c.ok(CREATE, &args).await;
        c.deliver_result(true).await;
        let read = json!({"workspace":args["workspace"],"item":"T-1"});
        assert_eq!(
            c.ok("guild_get_work", &read).await["items"][0]["result"],
            "Findings"
        );
        assert!(c.call(CREATE, &args).await.1);
        channels
            .update_one(doc! {"_id":"bot"}, doc! {"$set":{"binding_id":"new"}})
            .await
            .unwrap();
        assert!(c.call(LIST, &json!({})).await.1);
    })
    .await
}

#[tokio::test]
async fn retry_of_a_retry_reuses_the_goals_and_the_original_allowance() {
    owner_scenario("Fix the issues", true, async |c| {
        let args = c.goal().await;
        let first = c.ok(CREATE, &args).await;
        c.fail_and_retry(true).await;
        let mut next = args.clone();
        next["goal"] = json!("Check the docs");
        let second = c.ok(CREATE, &next).await;
        c.set(
            &format!("work-items/{}", second["id"].as_str().unwrap()),
            c.remote
                .stored
                .lock()
                .unwrap()
                .values()
                .find(|v| v["id"] == second["id"])
                .unwrap()
                .clone(),
        );
        c.fail_and_retry(true).await;
        assert_eq!(c.ok(CREATE, &args).await["id"], first["id"]);
        assert_eq!(c.ok(CREATE, &next).await["id"], second["id"]);
        for i in 2..10 {
            next["goal"] = json!(format!("Fix issue {i}"));
            c.ok(CREATE, &next).await;
        }
        next["goal"] = json!("Add another page");
        let (error, failed) = c.call(CREATE, &next).await;
        assert!(
            failed && error["message"].as_str().unwrap().contains("10 goals"),
            "{error}"
        );
        assert_eq!(c.remote.created.lock().unwrap().len(), 10);
    })
    .await;
}
