use super::*;

async fn root(c: &Case) -> Value {
    *c.remote.coordinator.lock().unwrap() = Some(id("agt"));
    let args = c.goal().await;
    c.ok(CREATE, &args).await;
    c.drain_returns(&Driver::default()).await;
    json!({"workspace":args["workspace"]})
}

// The parent runs in an independent automation thread and may already
// have released its lease by the time the owner speaks again.
async fn child(c: &Case, depth: u32) -> Value {
    let mut link = links(&c.state.db)
        .find_one(doc! {"item":id("wrk")})
        .await
        .unwrap()
        .unwrap();
    let n = depth + 1;
    let item = format!("wrk_{n:026}");
    let parent = format!("wrk_{depth:026}");
    link.parent = Some(Parent {
        run: format!("run_{depth:026}"),
        item: parent.clone(),
        depth: depth - 1,
        round: 0,
        origin_link: Some(link.id.clone()),
    });
    link.target = other();
    link.item = Some(item.clone());
    link.id = Uuid::new_v4().to_string();
    link.creator_ref = Uuid::new_v4().to_string();
    link.conversation_id = Uuid::new_v4().to_string();
    link.credential_id = Uuid::new_v4().to_string();
    link.turn_id = Uuid::new_v4().to_string();
    link.originator = Some(link.member_id.clone());
    let mut saved = bson::to_document(&link).unwrap();
    saved.insert("creator_hash", digest(&link.creator_ref));
    c.state
        .db
        .collection::<Document>(guild_link::COLLECTION_NAME)
        .insert_one(saved)
        .await
        .unwrap();
    let mut data = work();
    data["id"] = json!(item);
    data["parent_id"] = json!(parent);
    data["depth"] = json!(depth);
    data["key"] = json!(format!("T-{n}"));
    data["title"] = json!(format!("Fix issue {n}"));
    data["assignee"]["id"] = json!(other());
    data["created_by"] = party();
    data["creator_ref"] = json!(link.creator_ref);
    data["run_id"] = json!(format!("run_{n:026}"));
    c.set(&format!("work-items/{item}"), data.clone());
    data
}

async fn later(c: &mut Case, text: &str) {
    c.settle().await;
    let next = chat::TurnRequest {
        conversation_id: Some(c.thread.id.clone()),
        acknowledgement_id: None,
        retry_of: None,
        attachment_ids: vec![],
        agent_id: None,
        text: text.into(),
        model: None,
        access_mode: None,
    };
    c.thread = Box::pin(chat::begin_turn(
        &c.state.db,
        &c.chat.user_id,
        &next,
        &c.state.encryption_keys,
    ))
    .await
    .unwrap();
    c.chat = Box::pin(acks::chat_for_conversation(&c.state.db, &c.thread))
        .await
        .unwrap()
        .unwrap();
}

fn send(query: &Value, contact: &Value, text: &str) -> Value {
    json!({"workspace":query["workspace"],"contact":contact["contact"],"text":text})
}

#[tokio::test]
async fn later_owner_instruction_reaches_the_selected_worker_at_any_depth() {
    scenario_with("Give the agent the issue.", async |c| {
        let query = root(c).await;
        child(c, 1).await;
        child(c, 2).await;
        child(c, 3).await;
        let text = "You may merge after the reviewer says Right.\nKeep  both spaces.";
        let prior = c.ok(CONTACTS, &query).await;
        assert_eq!(prior["contacts"].as_array().unwrap().len(), 3);
        later(c, text).await;
        assert!(
            c.call(SEND, &send(&query, &prior["contacts"][0], text))
                .await
                .1
        );
        let listed = c.ok(CONTACTS, &query).await;
        let targets = listed["contacts"].as_array().unwrap();
        assert_eq!(targets.len(), 3);
        for (n, mode) in [(2, "nyxmode"), (4, "autopilot")] {
            c.mode(mode).await;
            let contact = targets
                .iter()
                .find(|v| v["title"] == format!("Fix issue {n}"))
                .unwrap();
            assert_eq!(contact["name"], format!("agent · T-{n}"));
            c.remote.contact_reads.store(0, SeqCst);
            let args = send(&query, contact, text);
            assert_eq!(c.ok(SEND, &args).await["sent"], true);
            assert_eq!(c.remote.contact_reads.load(SeqCst), 1);
            assert_eq!(c.ok(SEND, &args).await["sent"], true);
            let calls = c.remote.messages.lock().unwrap();
            let body = &calls.last().unwrap().1;
            assert_eq!(body["item"], format!("wrk_{n:026}"));
            assert!(body["text"] == text && body["held"].is_null());
            assert_eq!(body["to"], "worker");
            assert_eq!(body["restart"], false);
        }
        assert_eq!(c.remote.messages.lock().unwrap().len(), 2);
        assert_eq!(c.remote.created.lock().unwrap().len(), 1);
    })
    .await
}

#[tokio::test]
async fn coordinator_gets_guidance_before_delegation_without_starting_a_run() {
    scenario(async |c| {
        let query = root(c).await;
        c.remote.returned.lock().unwrap().as_mut().unwrap()["run_id"] = Value::Null;
        let listed = c.ok(CONTACTS, &query).await;
        assert_eq!(listed["contacts"].as_array().unwrap().len(), 1);
        let args = send(&query, &listed["contacts"][0], "Include the date.");
        c.remote.returned.lock().unwrap().as_mut().unwrap()["run_id"] = json!(id("run"));
        assert_eq!(c.ok(SEND, &args).await["sent"], true);
        child(c, 1).await;
        assert!(c.call(SEND, &args).await.1);
        let calls = c.remote.messages.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1["item"], id("wrk"));
        assert_eq!(calls[0].1["restart"], false);
    })
    .await
}

#[tokio::test]
async fn part_card_binds_the_worker_and_exact_instruction_across_turns() {
    for changed in [false, true] {
        scenario_with("Give the agent the issue.", async |c| {
            let query = root(c).await;
            let mut part = child(c, 1).await;
            c.mode("ask_every_time").await;
            let listed = c.ok(CONTACTS, &query).await;
            let text = "Please wait for review.\nDo not merge.";
            let mut args = send(&query, &listed["contacts"][0], text);
            let id = c.pending(SEND, &args).await;
            let card = c
                .state
                .db
                .collection::<crate::models::assistant_acknowledgement::AssistantAcknowledgement>(
                    crate::models::assistant_acknowledgement::COLLECTION_NAME,
                )
                .find_one(doc! {"_id":&id})
                .await
                .unwrap()
                .unwrap();
            assert!(card.summary.contains("agent · T-2") && !card.summary.contains(text));
            assert!(card.confirmation.unwrap().workspace_message.unwrap().text == text);
            assert!(c.remote.messages.lock().unwrap().is_empty());
            c.resume(&id, true, false).await;
            args["acknowledgement_id"] = json!(id);
            let mut wrong = args.clone();
            wrong["text"] = json!("Something else");
            assert!(c.call(SEND, &wrong).await.1);
            if changed {
                part["run_id"] = json!(format!("run_{:026}", 42));
                c.set(
                    &format!("work-items/{}", part["id"].as_str().unwrap()),
                    part,
                );
            }
            let (result, err) = c.call(SEND, &args).await;
            assert_eq!(err, changed);
            if changed {
                assert_eq!(result["error"], "run_ended");
                assert!(
                    result["message"]
                        .as_str()
                        .unwrap()
                        .contains("start the work again")
                );
                assert!(c.remote.messages.lock().unwrap().is_empty());
            } else {
                assert_eq!(result["sent"], true);
                assert!(c.call(SEND, &args).await.1);
                let calls = c.remote.messages.lock().unwrap();
                assert_eq!(calls.len(), 1);
                assert!(calls[0].1["text"] == text);
            }
        })
        .await;
    }
}

#[tokio::test]
async fn worker_finishing_between_read_and_send_does_not_restart() {
    scenario(async |c| {
        let query = root(c).await;
        child(c, 1).await;
        let listed = c.ok(CONTACTS, &query).await;
        let args = send(&query, &listed["contacts"][0], "Include test results.");
        c.remote.closed_guidance.store(true, SeqCst);
        let (result, error) = c.call(SEND, &args).await;
        assert!(error && result["error"] == "run_ended");
        assert_eq!(c.remote.created.lock().unwrap().len(), 1);
        let calls = c.remote.messages.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].1["restart"], false);
    })
    .await
}

#[tokio::test]
async fn personal_part_contact_excludes_guest_group_event_and_closed_work() {
    scenario_with("Start work", async |c| {
        let query = root(c).await;
        let part = child(c, 1).await;
        let listed = c.ok(CONTACTS, &query).await;
        let args = send(&query, &listed["contacts"][0], "Include tests.");
        c.chat.guest = true;
        assert!(c.call(CONTACTS, &query).await.1 && c.call(SEND, &args).await.1);
        c.chat.guest = false;
        c.chat.execution_group_id = Some("group".into());
        assert!(c.call(CONTACTS, &query).await.1 && c.call(SEND, &args).await.1);
        c.chat.execution_group_id = None;
        let chats = c
            .state
            .db
            .collection::<Document>(assistant_conversation::COLLECTION_NAME);
        for origin in ["event", "trigger", "group"] {
            chats
                .update_one(
                    doc! {"_id":&c.thread.id},
                    doc! {"$set":{"active_turn.origin":origin}},
                )
                .await
                .unwrap();
            assert!(c.call(CONTACTS, &query).await.1 && c.call(SEND, &args).await.1);
        }
        chats
            .update_one(
                doc! {"_id":&c.thread.id},
                doc! {"$set":{"active_turn.origin":"user"}},
            )
            .await
            .unwrap();
        links(&c.state.db)
            .update_one(
                doc! {"item":part["id"].as_str().unwrap()},
                doc! {"$set":{"terminal":true}},
            )
            .await
            .unwrap();
        let (result, error) = c.call(SEND, &args).await;
        assert!(
            error
                && result["message"]
                    .as_str()
                    .unwrap()
                    .contains("run has ended")
        );
        assert!(c.remote.messages.lock().unwrap().is_empty());
    })
    .await
}

#[tokio::test]
async fn unrelated_or_replaced_parts_cannot_be_selected_from_chat() {
    scenario(async |c| {
        let query = root(c).await;
        let part = child(c, 1).await;
        let listed = c.ok(CONTACTS, &query).await;
        let args = send(&query, &listed["contacts"][0], "Please stop here.");
        let parts = links(&c.state.db);
        let child = doc! {"item":part["id"].as_str().unwrap()};
        let root = doc! {"item":id("wrk")};
        let original =
            bson::to_document(&parts.find_one(child.clone()).await.unwrap().unwrap()).unwrap();
        for change in [
            doc! {"generation":999_i64},
            doc! {"agent_id":"other"},
            doc! {"member_id":"other"},
            doc! {"remote_id":"other"},
            doc! {"workspace_id":"other"},
            doc! {"runtime_id":"other"},
            doc! {"originator":"other"},
            doc! {"root":"other"},
            doc! {"parent.origin_link":"other"},
            doc! {"parent.depth":9},
            doc! {"user_id":"other"},
            doc! {"creator_ref":"other"},
            doc! {"parent.item":"other"},
            doc! {"owner_kind":"organization"},
        ] {
            parts
                .update_one(child.clone(), doc! {"$set":&change})
                .await
                .unwrap();
            let next = c.ok(CONTACTS, &query).await;
            assert!(
                !next["contacts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|v| v["title"] == "Fix issue 2")
            );
            assert!(c.call(SEND, &args).await.1);
            let mut revert = original.clone();
            revert.remove("_id");
            parts
                .update_one(
                    child.clone(),
                    doc! {"$set":revert,"$unset":{"owner_kind":""}},
                )
                .await
                .unwrap();
        }
        parts
            .update_one(root, doc! {"$set":{"conversation_id":"another"}})
            .await
            .unwrap();
        assert!(
            c.ok(CONTACTS, &query).await["contacts"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(c.call(SEND, &args).await.1);
        assert!(c.remote.messages.lock().unwrap().is_empty());
    })
    .await
}
