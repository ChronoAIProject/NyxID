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
        let db = &self.state.db;
        self.ok(CREATE, &self.goal().await).await;
        if steer {
            guild::worker::tests::response(db, &self.thread).await;
        } else {
            self.settle().await;
        }
        let mut item = self.remote.returned.lock().unwrap().clone().unwrap();
        item["status"] = json!("completed");
        item["revision"] = json!(3);
        item["result"] = json!({"summary":"Findings"});
        *self.remote.returned.lock().unwrap() = Some(item.clone());
        push(
            &self.state,
            3,
            "work_item.moved",
            json!({"work_item":item,"from":"working","cause":"submit"}),
        )
        .await;
        let runtime = &self.state.guild.as_ref().unwrap().runtime_id;
        let job = acquire(db, runtime).await.unwrap().unwrap();
        Box::pin(drive(&self.state, db, job, &Driver::default())).await;
        self.thread = chat::get(db, &self.chat.user_id, &self.thread.id)
            .await
            .unwrap();
        self.chat = acks::chat_for_conversation(db, &self.thread)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(self.chat.workspace_report(), !steer);
        assert_eq!(
            self.thread.guild_continuation.as_ref().unwrap().starts,
            i32::from(!steer)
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
