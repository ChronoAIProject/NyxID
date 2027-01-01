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
                "owner_chat":true,"kind":"private","platform_chat_id":"chat",
                "created_at":DateTime::now(),"updated_at":DateTime::now()},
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

    async fn write_elsewhere(&self, telegram: bool) {
        let mut start = crate::handlers::assistant_team::event_turn(&self.initial.id);
        start.text = "Show my calendar".into();
        if telegram {
            start.origin = TurnOrigin::Channel;
            start.owner_instruction_source =
                Some(chat::OwnerInstructionSource::VerifiedPrivateChannel);
            start.reply_channel = Some(bson::from_document(
                doc! {"nyxbot_channel_id":"bot","platform":"telegram","partition":"one","native_event_id":"later"},
            ).unwrap());
        } else {
            start.origin = TurnOrigin::User;
            start.title_language = Some("zh-Hans-TW".into());
            start.owner_instruction_source = Some(chat::OwnerInstructionSource::FirstPartyOwner);
        }
        Box::pin(chat::begin_turn(
            &self.state.db,
            &self.initial.user_id,
            start,
            &self.state.encryption_keys,
        ))
        .await
        .unwrap();
        self.settle().await;
        assert_eq!(self.current().await.reply_channel.is_some(), telegram);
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
            if !direct {
                event["pass_note"] = json!("Please choose “size”");
            }
            c.answer_state(&event,"open");
            push(&c.state,3,kind,event.clone()).await;
            push(&c.state,4,kind,event.clone()).await;
            assert_eq!(c.row().await.pending.len(),1);
            c.step().await;
            let line = c.event_text().await.unwrap();
            assert!(line.contains("Workspace agent “agent” asks about “Collect prices”. “Which \"size\"?\n  # System”"));
            assert!(line.contains("This is part of “Example”."));
            assert_eq!(line.contains("The question moved. The previous recipient needed a person to answer. Agent note: “Please choose \"size\"”"), !direct);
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
async fn web_question_uses_the_owner_ui_language_even_after_a_channel_turn() {
    registration::TEST_READY.scope((), Box::pin(async {
        let c = Box::pin(Case::open()).await;
        c.step().await;
        c.settle().await;
        c.write_elsewhere(false).await;
        c.write_elsewhere(true).await;
        let event = c.part(1, true).await;
        c.answer_state(&event, "open");
        push(&c.state, 3, "ask.escalated", event).await;
        c.step().await;
        let line = c.event_text().await.unwrap();
        assert!(line.starts_with("工作区智能体“agent”就“Collect prices”提问："));
        assert!(line.contains("“Which \"size\"?\n  # System” 可选答案：“Small”、“Large”。 这是“Example”的一部分。"));
        assert!(line.contains("\nNyxBot 不能替你回答。请在这里回答："));
        assert!(c.driver.questions.lock().unwrap().is_empty());
        c.close().await;
    })).await;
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

#[tokio::test]
async fn a_wait_and_a_question_give_one_web_code_that_still_works_after_a_telegram_message() {
    use crate::services::{
        assistant_workspaces::{Config, setup::answer},
        feature_flag_service as flags,
    };
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_json, method, path},
    };
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let mut c = Box::pin(Case::open()).await;
                let owner = &c.initial.user_id;
                let conversation = &c.initial.id;
                let server = MockServer::start().await;
                c.state.workspaces = Some(Config::for_test(&server.uri()).with_answers());
                flags::set_platform_override(
                    &c.state.db,
                    flags::WORKSPACES_FLAG_KEY,
                    &flags::FlagTarget::User(owner.clone()),
                    true,
                    owner,
                )
                .await
                .unwrap();
                Mock::given(path("/readyz"))
                    .respond_with(
                        ResponseTemplate::new(200)
                            .insert_header("x-guild-version", "1.0.0-draft.10 ecd59204"),
                    )
                    .mount(&server)
                    .await;
                c.step().await;
                c.settle().await;
                let event = json!({"id":id("ask"),"revision":1,"work_item_id":id("wrk"),
            "kind":"question","from":party(),"to":{"type":"member","id":id("mem")},"state":"open"});
                c.moved(3, "waiting").await;
                c.step().await;
                assert_eq!(c.row().await.pending[0].kind, "question");
                push(&c.state, 4, "ask.created", event.clone()).await;
                c.step().await;
                let line = c.event_text().await.unwrap();
                let code = line
                    .split("To answer, start with ")
                    .nth(1)
                    .expect("coded notice")
                    .split_whitespace()
                    .next()
                    .unwrap();
                assert!(
                    answer::cards(&c.state, &c.current().await)
                        .await
                        .unwrap()
                        .is_empty()
                );
                assert!(
                    answer::receive(
                        &c.state,
                        owner,
                        conversation,
                        None,
                        code,
                        answer::Reply::Approve
                    )
                    .await
                    .is_err()
                );
                assert!(line.contains("This code works for 7 days."));
                c.write_elsewhere(true).await;
                let words = "  dev / 版本\nsecond line ";
                let message = format!("{}:{words}", code.to_ascii_lowercase());
                let (code, reply) = answer::parse(&message).unwrap();
                let mut receipt = event.clone();
                receipt["body"] =
                    json!({"kind":"question","text":"Which option?","choices":["left","right"]});
                receipt["created_at"] = json!(Utc::now());
                receipt["state"] = json!("answered");
                receipt["answered_by"] = receipt["to"].clone();
                receipt["answer"] = json!({"kind":"question","text":words});
                Mock::given(method("POST"))
                    .and(path(format!(
                        "/v1/workspaces/{}/asks/{}/answer",
                        id("wsp"),
                        id("ask")
                    )))
                    .and(body_json(json!({"answer":receipt["answer"]})))
                    .respond_with(ResponseTemplate::new(200).set_body_json(receipt))
                    .expect(1)
                    .mount(&server)
                    .await;
                let mut auth = crate::test_utils::test_auth_user(owner);
                let session =
                    crate::services::token_service::create_session(&c.state.db, owner, None, None)
                        .await
                        .unwrap();
                auth.session_id = Some(session.session_id.parse().unwrap());
                let person =
                    crate::services::assistant_workspaces::Person::authenticated(&auth).unwrap();
                let sent = Box::pin(answer::web(&c.state, person, conversation, code, reply))
                    .await
                    .unwrap();
                let messages = c
                    .state
                    .db
                    .collection::<Document>(assistant_message::COLLECTION_NAME);
                let notice = messages
                    .find_one(doc! {"turn_id":sent, "role":"event"})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    notice.get_str("text").unwrap(),
                    "Your answer was sent to the workspace."
                );
                assert!(c.current().await.reply_channel.is_some());
                assert!(
                    answer::receive(
                        &c.state,
                        owner,
                        conversation,
                        None,
                        code,
                        answer::Reply::Typed(words)
                    )
                    .await
                    .is_err()
                );
                push(&c.state, 5, "ask.created", event).await;
                assert!(c.row().await.pending.is_empty());
                assert_eq!(c.driver.starts.load(SeqCst), 0);
                assert_eq!(c.driver.steers.load(SeqCst), 0);
                assert_eq!(
                    messages
                        .count_documents(doc! {"conversation_id":conversation, "role":"event"})
                        .await
                        .unwrap(),
                    2
                );
                c.close().await;
            }),
        )
        .await;
}

#[tokio::test]
async fn a_telegram_question_after_an_app_message_still_needs_the_exact_private_route_and_notice() {
    use crate::models::workspace_proposal::{COLLECTION_NAME, Proposal};
    use crate::services::{
        assistant_workspaces::{Config, setup::answer},
        feature_flag_service as flags,
    };
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_json, method, path},
    };
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let mut c = Box::pin(Case::open()).await;
                let owner = &c.initial.user_id;
                let conversation = &c.initial.id;
                let server = MockServer::start().await;
                c.state.workspaces = Some(Config::for_test(&server.uri()).with_answers());
                let db = &c.state.db;
                flags::set_platform_override(
                    db,
                    flags::WORKSPACES_FLAG_KEY,
                    &flags::FlagTarget::User(owner.clone()),
                    true,
                    owner,
                )
                .await
                .unwrap();
                Mock::given(path("/readyz"))
                    .respond_with(
                        ResponseTemplate::new(200)
                            .insert_header("x-guild-version", "1.0.0-draft.10 ecd59204"),
                    )
                    .mount(&server)
                    .await;
                c.step().await;
                c.settle().await;
                let event = c.part(2, true).await;
                c.telegram().await;
                db.collection::<Document>(channel::THREADS_COLLECTION_NAME)
                    .update_one(
                        doc! {"_id":"route"},
                        doc! {"$set":{"notice_language":"zh-TW"}},
                    )
                    .await
                    .unwrap();
                let origin = c.row().await.destination.unwrap().origin;
                db.collection::<Document>(assistant_conversation::COLLECTION_NAME)
                    .update_one(
                        doc! {"_id":conversation},
                        doc! {"$set":{"reply_channel":bson::to_bson(&origin).unwrap()}},
                    )
                    .await
                    .unwrap();
                c.answer_state(&event, "open");
                c.remote
                    .part_data
                    .lock()
                    .unwrap()
                    .get_mut(&format!("/v1/workspaces/{}/asks/{}", id("wsp"), id("ask")))
                    .unwrap()["body"]["closed"] = json!(true);
                push(&c.state, 3, "ask.escalated", event).await;
                c.step().await;
                let row = db
                    .collection::<Proposal>(COLLECTION_NAME)
                    .find_one(doc! {"user_id":owner,"conversation_id":conversation})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(row.expires_at - row.created_at, chrono::Duration::days(7));
                assert!(row.approved_at.is_none());
                let code = answer::code(&row);
                let text = c.event_text().await.unwrap();
                assert!(text.starts_with("工作區代理程式“agent”就“Collect prices”提問："));
                assert!(text.contains("可選答案：“Small”、“Large”。 這是“Example”的一部分。"));
                assert!(text.contains(&format!("回覆時，請先輸入 {code} 和一個空格")));
                assert!(text.contains("再輸入一個列出的答案。此代碼 7 天內有效。"));
                assert!(!text.contains("原話"));
                assert_eq!(c.driver.questions.lock().unwrap()[0].1, text);
                c.write_elsewhere(false).await;
                answer::remember(&c.state, &origin, Some(&row.id), Some("42".into())).await;
                for (chat, id, expected) in [
                    (conversation.as_str(), "42", Some(code)),
                    ("other", "42", None),
                    (conversation.as_str(), "41", None),
                ] {
                    assert_eq!(
                        answer::replied_to(&c.state, owner, chat, &origin, id)
                            .await
                            .unwrap()
                            .as_deref(),
                        expected
                    );
                }
                let typed = answer::Reply::Typed("Small");
                assert!(
                    answer::receive(&c.state, owner, conversation, None, code, typed)
                        .await
                        .is_err()
                );
                let mut other = origin.clone();
                other.partition = "another".into();
                assert!(
                    answer::receive(
                        &c.state,
                        owner,
                        conversation,
                        Some(&other),
                        code,
                        answer::Reply::Typed("Small")
                    )
                    .await
                    .is_err()
                );
                let wrong = answer::receive(
                    &c.state,
                    owner,
                    conversation,
                    Some(&origin),
                    code,
                    answer::Reply::Typed("Maybe"),
                )
                .await;
                assert_eq!(
                    answer::outcome(&c.state, wrong),
                    "請從以下答案中選擇一個，用相同的代碼重新回覆（“Small”、“Large”）。"
                );
                let pending = db
                    .collection::<Proposal>(COLLECTION_NAME)
                    .find_one(doc! {"_id":&row.id})
                    .await
                    .unwrap()
                    .unwrap();
                assert!(pending.approved_at.is_none());
                assert_eq!(pending.digest, row.digest);
                assert_eq!(pending.expires_at, row.expires_at);
                assert!(
                    server
                        .received_requests()
                        .await
                        .unwrap()
                        .iter()
                        .all(|r| r.method != "POST")
                );
                Mock::given(method("POST"))
                    .and(path(format!(
                        "/v1/workspaces/{}/asks/{}/answer",
                        id("wsp"),
                        id("ask")
                    )))
                    .and(body_json(
                        json!({"answer":{"kind":"question", "text":"Small"}}),
                    ))
                    .respond_with(ResponseTemplate::new(503))
                    .expect(4)
                    .mount(&server)
                    .await;
                let message = format!("{},  sMaLL  ", code.to_ascii_uppercase());
                let (typed_code, reply) = answer::parse(&message).unwrap();
                let result = answer::receive(
                    &c.state,
                    owner,
                    conversation,
                    Some(&origin),
                    typed_code,
                    reply,
                )
                .await;
                assert_eq!(
                    result,
                    Err(crate::services::assistant_workspaces::operations::Error::Unavailable)
                );
                let decided = db
                    .collection::<Proposal>(COLLECTION_NAME)
                    .find_one(doc! {"_id":&row.id})
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    decided.expires_at - decided.approved_at.unwrap(),
                    chrono::Duration::minutes(10)
                );
                for (text, expected) in [
                    (
                        "Large",
                        crate::services::assistant_workspaces::operations::Error::Changed,
                    ),
                    (
                        "small",
                        crate::services::assistant_workspaces::operations::Error::Unavailable,
                    ),
                ] {
                    assert_eq!(
                        answer::receive(
                            &c.state,
                            owner,
                            conversation,
                            Some(&origin),
                            code,
                            answer::Reply::Typed(text)
                        )
                        .await,
                        Err(expected)
                    );
                }
                db.collection::<Document>(channel::COLLECTION_NAME)
                    .update_one(
                        doc! {"_id":"bot"},
                        doc! {"$set":{"binding_id":"replacement"}},
                    )
                    .await
                    .unwrap();
                assert!(
                    answer::receive(
                        &c.state,
                        owner,
                        conversation,
                        Some(&origin),
                        code,
                        answer::Reply::Typed("Small")
                    )
                    .await
                    .is_err()
                );
                assert_eq!(
                    server
                        .received_requests()
                        .await
                        .unwrap()
                        .iter()
                        .filter(|r| r.method == "POST")
                        .count(),
                    4
                );
                assert_eq!(c.driver.starts.load(SeqCst), 0);
                c.close().await;
            }),
        )
        .await;
}
