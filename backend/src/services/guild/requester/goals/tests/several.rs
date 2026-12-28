use super::*;

fn goal(template: &Value, number: u32) -> Value {
    json!({"workspace":template["workspace"],"title":format!("Issue {number}"),"goal":format!("Fix issue {number}")})
}

#[tokio::test]
async fn several_goals_have_independent_links_and_a_shared_message_limit() {
    scenario(async |c| {
        let args = c.goal().await;
        let first = goal(&args, 12);
        let second = goal(&args, 15);
        let (one, two) = tokio::join!(c.ok(CREATE, &first), c.ok(CREATE, &second));
        for (reply, request) in [(&one, &first), (&two, &second)] {
            assert_eq!(reply["title"], request["title"]);
            assert!(
                reply["map_url"]
                    .as_str()
                    .unwrap()
                    .ends_with(&format!("item={}", reply["id"].as_str().unwrap()))
            );
            let item = c
                .remote
                .stored
                .lock()
                .unwrap()
                .values()
                .find(|w| w["id"] == reply["id"])
                .unwrap()
                .clone();
            c.set(
                &format!("work-items/{}", reply["id"].as_str().unwrap()),
                item,
            );
        }
        assert_ne!(one["key"], two["key"]);
        assert_ne!(one["map_url"], two["map_url"]);
        for n in 18..25 {
            assert_eq!(c.ok(CREATE, &goal(&args, n)).await["created"], true);
        }
        let a = goal(&args, 25);
        let b = goal(&args, 26);
        // Both calls cleared the preflight. Only one may reserve the last place.
        let left = Box::pin(prepare(&c.state, &c.chat, CREATE, &a))
            .await
            .unwrap();
        let right = Box::pin(prepare(&c.state, &c.chat, CREATE, &b))
            .await
            .unwrap();
        let (a, b) = tokio::join!(
            Box::pin(left.execute(&c.state, &c.chat, CREATE, &a, false)),
            Box::pin(right.execute(&c.state, &c.chat, CREATE, &b, false))
        );
        let (Ok((result, false)), Err(AppError::ValidationError(message))) = (match (a, b) {
            (a, b) if a.is_ok() => (a, b),
            (a, b) => (b, a),
        }) else {
            panic!("expected one accepted goal and one limit refusal")
        };
        assert_eq!(result["created"], true);
        assert!(message.contains("10 goals"));
        assert_eq!(c.ok(CREATE, &second).await["id"], two["id"]);
        assert_eq!(c.ok(CREATE, &first).await["id"], one["id"]);
        c.mode("ask_every_time").await;
        let (refusal, error) = c.call(CREATE, &goal(&args, 27)).await;
        assert!(
            error && refusal["message"].as_str().unwrap().contains("10 goals"),
            "{refusal}"
        );
        assert_eq!(c.remote.created.lock().unwrap().len(), 10);
        assert_eq!(
            links(&c.state.db)
                .count_documents(doc! {"parent":null})
                .await
                .unwrap(),
            10
        );
    })
    .await;
}

#[tokio::test]
async fn separate_goals_need_separate_reviews_even_on_an_approval_turn() {
    scenario_with("Fix two issues", async |c| {
        c.mode("ask_every_time").await;
        let args = c.goal().await;
        let original = c.chat.turn_id.clone();
        let mut first = goal(&args, 12);
        let mut second = goal(&args, 15);
        let a = c.pending(CREATE, &first).await;
        c.resume(&a, true, false).await;
        first["acknowledgement_id"] = json!(a);
        let reply = c.ok(CREATE, &first).await;
        second["acknowledgement_id"] = json!(a);
        assert!(c.call(CREATE, &second).await.1);
        second.as_object_mut().unwrap().remove("acknowledgement_id");
        let b = c.pending(CREATE, &second).await;
        assert_ne!(a, b);
        assert_eq!(c.remote.created.lock().unwrap().len(), 1);
        c.resume(&b, true, false).await;
        second["acknowledgement_id"] = json!(b);
        assert_ne!(c.ok(CREATE, &second).await["id"], reply["id"]);
        assert!(c.call(CREATE, &second).await.1);
        c.mode("autopilot").await;
        first.as_object_mut().unwrap().remove("acknowledgement_id");
        assert_eq!(c.ok(CREATE, &first).await["id"], reply["id"]);
        assert_eq!(c.remote.created.lock().unwrap().len(), 2);
        assert_eq!(
            links(&c.state.db)
                .count_documents(doc! {"request_turn":original})
                .await
                .unwrap(),
            2
        );
    })
    .await;
}

#[tokio::test]
async fn claim_and_edit_do_not_steer_the_owner_away_from_the_next_goal() {
    scenario(async |c| {
        let args = c.goal().await;
        c.ok(CREATE, &args).await;
        let db = &c.state.db;
        guild::worker::tests::response(db, &c.thread).await;
        let mut item = c.remote.returned.lock().unwrap().clone().unwrap();
        let driver = Driver::default();
        item["status"] = json!("working");
        for revision in [3, 4] {
            item["revision"] = json!(revision);
            *c.remote.returned.lock().unwrap() = Some(item.clone());
            if revision == 3 {
                push(
                    &c.state,
                    revision,
                    "work_item.moved",
                    json!({"work_item":item,"from":"queued","cause":"claim"}),
                )
                .await;
            } else {
                push(
                    &c.state,
                    revision,
                    "work_item.updated",
                    json!({"work_item":item,"fields":["title"]}),
                )
                .await;
            }
            c.drain_returns(&driver).await;
            let row = links(db).find_one(doc! {}).await.unwrap().unwrap();
            assert!(row.pending.is_empty());
            assert_eq!(row.revision, revision as i64);
        }
        let thread = chat::get(db, &c.chat.user_id, &c.thread.id).await.unwrap();
        assert!(thread.guild_continuation.is_none());
        assert!(driver.guidance.lock().unwrap().is_empty());
        assert_eq!(
            db.collection::<Document>(crate::models::assistant_message::COLLECTION_NAME)
                .count_documents(doc! {"conversation_id":&c.thread.id,"role":"event"})
                .await
                .unwrap(),
            0
        );
        assert_eq!(c.ok(CREATE, &goal(&args, 15)).await["key"], "T-2");
        assert!(c.remote.created.lock().unwrap()[1].1["follows_id"].is_null());
    })
    .await;
}

#[tokio::test]
async fn two_results_keep_separate_sources_and_stop_only_closes_one() {
    scenario(async |c| {
        let args = c.goal().await;
        let first = c.ok(CREATE, &args).await;
        let second = c.ok(CREATE, &goal(&args, 15)).await;
        let db = &c.state.db;
        let driver = Driver::default();
        guild::worker::tests::response(db, &c.thread).await;
        for (reply, n, summary) in [(&first, 3, "First result"), (&second, 4, "Second result")] {
            let mut item = c
                .remote
                .stored
                .lock()
                .unwrap()
                .values()
                .find(|w| w["id"] == reply["id"])
                .unwrap()
                .clone();
            item["status"] = json!("completed");
            item["revision"] = json!(n);
            item["result"] = json!({"summary":summary});
            c.set(
                &format!("work-items/{}", reply["id"].as_str().unwrap()),
                item.clone(),
            );
            push(
                &c.state,
                n,
                "work_item.moved",
                json!({"work_item":item,"from":"working","cause":"submit"}),
            )
            .await;
            c.drain_returns(&driver).await;
        }
        assert_eq!(driver.guidance.lock().unwrap().len(), 1);
        assert!(driver.guidance.lock().unwrap()[0].contains("First result"));
        let turn = chat::get(db, &c.chat.user_id, &c.thread.id).await.unwrap();
        assert_eq!(
            access::cause(&turn).unwrap().unwrap().work_item_id,
            first["id"]
        );
        c.finish(&turn).await;
        let second_id = second["id"].as_str().unwrap();
        links(db)
            .update_one(
                doc! {"item":second_id},
                doc! {"$currentDate":{"due_at":true}},
            )
            .await
            .unwrap();
        c.drain_returns(&driver).await;
        assert_eq!(driver.reports.lock().unwrap().len(), 1);
        assert!(driver.reports.lock().unwrap()[0].contains("Second result"));
        let report = chat::get(db, &c.chat.user_id, &c.thread.id).await.unwrap();
        assert_eq!(
            access::cause(&report).unwrap().unwrap().work_item_id,
            second_id
        );
        chat::request_stop_row_target(db, &report)
            .await
            .unwrap()
            .unwrap();
        assert!(
            Box::pin(chat::force_stop(
                db,
                &report.user_id,
                &report.id,
                &report.active_turn.as_ref().unwrap().turn_id
            ))
            .await
            .unwrap()
        );
        assert_eq!(
            links(db)
                .count_documents(doc! {"reason":"stopped"})
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            links(db)
                .find_one(doc! {"item":second_id})
                .await
                .unwrap()
                .unwrap()
                .reason
                .as_deref(),
            Some("stopped")
        );
    })
    .await;
}
