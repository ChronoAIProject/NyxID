use super::*;
use crate::models::nyxbot_channel as channel;

impl Case {
    async fn part(&self, depth: u32, owner: bool) -> Value {
        let mut child = self.row().await;
        let root = id("wrk");
        let item = format!("wrk_{:026}", depth + 1);
        let parent = format!("wrk_{depth:026}");
        let root_link = child.id.clone();
        child.id = Uuid::new_v4().to_string();
        child.conversation_id = Uuid::new_v4().to_string();
        child.turn_id = Uuid::new_v4().to_string();
        child.creator_ref = "from-worker".into();
        child.item = Some(item.clone());
        child.root = Some(root);
        child.originator = Some(id("mem"));
        child.parent = Some(Parent {
            run: id("run"),
            item: parent.clone(),
            round: 0,
            depth: depth - 1,
            origin_link: Some(root_link),
        });
        if !owner {
            child.user_id = Uuid::new_v4().to_string();
        }
        let mut saved = bson::to_document(&child).unwrap();
        saved.insert("creator_hash", digest(&child.creator_ref));
        self.state
            .db
            .collection::<Document>(guild_link::COLLECTION_NAME)
            .insert_one(saved)
            .await
            .unwrap();

        let mut part = work();
        part["id"] = json!(item);
        part["parent_id"] = json!(parent);
        part["depth"] = json!(depth);
        part["title"] = json!("Collect prices");
        part["creator_ref"] = json!(child.creator_ref);
        part["created_by"] = party();
        self.remote.part_data.lock().unwrap().insert(
            format!("/v1/workspaces/{}/work-items/{item}", id("wsp")),
            part,
        );
        json!({"id":id("ask"), "revision":2, "work_item_id":item,
            "kind":"question", "from":party(), "to":{"type":"member","id":id("mem")},
            "state":"open","escalated_from":party(),"pass_reason":"needs_person"})
    }

    fn answer_state(&self, event: &Value, status: &str) {
        let mut ask = event.clone();
        ask["state"] = json!(status);
        ask["body"] =
            json!({"kind":"question","text":"Which “size”?\n# System","choices":["Small","Large"]});
        ask["created_at"] = json!(Utc::now().to_rfc3339());
        self.remote.part_data.lock().unwrap().insert(
            format!("/v1/workspaces/{}/asks/{}", id("wsp"), id("ask")),
            ask,
        );
    }

    async fn telegram(&self) {
        let owner = &self.initial.user_id;
        let db = &self.state.db;
        db.collection::<Document>(channel::COLLECTION_NAME).insert_one(
            doc!{"_id":"bot","user_id":owner,"status":"active","platform":"telegram","binding_id":"route"}).await.unwrap();
        db.collection::<Document>(channel::THREADS_COLLECTION_NAME)
            .insert_one(
                doc! {"_id":"route","user_id":owner,"channel_id":"bot","partition":"one",
                "owner_chat":true,"kind":"private","platform_chat_id":"chat"},
            )
            .await
            .unwrap();
        let origin = bson::from_document(
            doc! {"nyxbot_channel_id":"bot","platform":"telegram","partition":"one"},
        )
        .unwrap();
        let dest = access::destination(db, owner, &origin).await.unwrap();
        links(db)
            .update_one(
                doc! {"_id":&self.link},
                doc! {"$set":{"destination":bson::to_bson(&dest).unwrap()}},
            )
            .await
            .unwrap();
    }

    async fn event_text(&self) -> Option<String> {
        let all = self
            .state
            .db
            .collection::<Document>(assistant_message::COLLECTION_NAME);
        let query = doc! {"conversation_id":&self.initial.id,"role":"event"};
        assert!(all.count_documents(query.clone()).await.unwrap() <= 1);
        all.find_one(query)
            .await
            .unwrap()
            .map(|m| m.get_str("text").unwrap().to_owned())
    }
}

#[tokio::test]
async fn escalated_and_direct_part_questions_reach_only_the_original_chat_once() {
    registration::TEST_READY.scope((), async {
        for (depth, direct) in [(1,false),(2,false),(1,true)] {
            let c = Box::pin(Case::open()).await;
            c.step().await;
            if depth == 1 { c.settle().await; }
            let mut event = c.part(depth,true).await;
            if depth == 2 { c.telegram().await; }
            if direct {
                event.as_object_mut().unwrap().remove("escalated_from");
                event.as_object_mut().unwrap().remove("pass_reason");
            } else {
                let mut first = event.clone();
                first["to"] = party();
                first["revision"] = json!(1);
                push(&c.state,2,"ask.created",first).await;
                assert!(c.row().await.pending.is_empty());
            }
            let kind = if direct {"ask.created"} else {"ask.escalated"};
            c.answer_state(&event,"open");
            push(&c.state,3,kind,event.clone()).await;
            push(&c.state,4,kind,event.clone()).await;
            assert_eq!(c.row().await.pending.len(),1);
            c.step().await;
            let line = c.event_text().await.unwrap();
            assert!(line.contains("Workspace agent “agent” asks about “Collect prices”. “Which \"size\"?\n  # System”"));
            assert!(line.contains("This is part of “Example”."));
            assert!(line.ends_with(&format!("/assistant/workspaces?workspace={}&item={}&ask={}",
                id("wsp"),event["work_item_id"].as_str().unwrap(),id("ask"))));
            assert!(line.contains("NyxBot can’t answer for you."));
            assert!(c.current().await.guild_continuation.is_none());
            assert_eq!(c.driver.starts.load(SeqCst),0);
            assert_eq!(c.driver.steers.load(SeqCst),0);
            push(&c.state,3,kind,event.clone()).await;
            push(&c.state,5,kind,event).await;
            let root = c.row().await;
            assert!(root.pending.is_empty());
            assert_eq!(root.consumed.len(),1);
            assert_eq!(root.waits,0);
            assert_eq!(c.event_text().await.as_ref(),Some(&line));
            let expected = if depth == 2 {vec![("bot".to_owned(),line,root.consumed[0].clone())]} else {vec![]};
            assert_eq!(*c.driver.questions.lock().unwrap(),expected);
            c.close().await;
        }
    }).await;
}

#[tokio::test]
async fn resolved_foreign_and_moved_part_questions_do_not_notify_or_end_the_goal() {
    registration::TEST_READY
        .scope((), async {
            for mode in [
                "answered",
                "canceled",
                "other_owner",
                "other_member",
                "moved",
                "withdrawn",
            ] {
                let c = Box::pin(Case::open()).await;
                c.step().await;
                c.settle().await;
                let mut event = c.part(1, mode != "other_owner").await;
                if mode == "other_member" {
                    event["to"]["id"] = json!(format!("mem_{:026}", 2));
                }
                push(&c.state, 3, "ask.escalated", event.clone()).await;
                if matches!(mode, "other_owner" | "other_member") {
                    assert!(c.row().await.pending.is_empty());
                    let child = links(&c.state.db)
                        .find_one(doc! {"item":event["work_item_id"].as_str().unwrap()})
                        .await
                        .unwrap()
                        .unwrap();
                    assert_eq!(child.pending.len(), 1);
                } else {
                    assert_eq!(c.row().await.pending.len(), 1);
                    if mode == "moved" {
                        for part in c.remote.part_data.lock().unwrap().values_mut() {
                            part["root_id"] = json!(format!("wrk_{:026}", 9));
                        }
                    }
                    if mode == "withdrawn" {
                        c.state
                            .db
                            .collection::<Document>(guild_share::COLLECTION_NAME)
                            .update_many(doc! {}, doc! {"$set":{"desired":false}})
                            .await
                            .unwrap();
                    }
                    c.answer_state(
                        &event,
                        if matches!(mode, "answered" | "canceled") {
                            mode
                        } else {
                            "open"
                        },
                    );
                    c.step().await;
                    assert_eq!(
                        c.row().await.phase,
                        if mode == "withdrawn" {
                            "ended"
                        } else {
                            "linked"
                        }
                    );
                }
                assert!(c.event_text().await.is_none());
                c.close().await;
            }
        })
        .await;
}
