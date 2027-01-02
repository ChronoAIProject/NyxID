use super::super::tests::{directory_fixture, fixture};
use super::*;
use crate::models::{assistant_agent, assistant_settings::AccessMode};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};
use wiremock::{Mock, ResponseTemplate, matchers::any};
use workspaces::tests::WS;

const ASK: &str = "ask_00000000000000000000000001";
const MEMBER: &str = "mem_00000000000000000000000001";
const CLIENT: &str = "nyxid-workspaces-answers";

fn ask() -> Value {
    json!({"id":ASK,"revision":3,"from":{"type":"system"},"to":{"type":"member","id":MEMBER},
    "body":{"kind":"question","text":"Which branch?","choices":["main","dev"]},"state":"open","created_at":Utc::now()})
}

#[test]
fn closed_choices_keep_the_original_spelling_and_never_guess_between_matches() {
    let choices = [
        " Yes ".to_owned(),
        "Été".to_owned(),
        "GO".to_owned(),
        "Go".to_owned(),
    ];
    assert_eq!(match_choice(&choices, "yes"), Some(" Yes "));
    assert_eq!(match_choice(&choices, "  ÉTÉ "), Some("Été"));
    assert_eq!(match_choice(&choices, "go"), None);
    assert_eq!(match_choice(&choices, "Go"), Some("Go"));
    assert_eq!(match_choice(&choices, "Maybe"), None);
}

#[test]
fn closed_choice_accepts_the_quotes_shown_in_the_notice() {
    let original = "Keep “Draft”";
    let choices = [original.to_owned()];
    let prompt = guild::requester::choice_prompt(
        &choices,
        crate::models::nyxbot_channel::NoticeLanguage::English,
    );
    let shown = prompt.split_once('“').unwrap().1.split_once('”').unwrap().0;
    assert_eq!(shown, r#"Keep "Draft""#);
    assert_eq!(match_choice(&choices, shown), Some(original));
    let ambiguous = [original.to_owned(), shown.to_owned()];
    assert_eq!(match_choice(&ambiguous, &shown.to_lowercase()), None);
    assert_eq!(match_choice(&ambiguous, original), Some(original));
}

#[test]
fn only_an_exact_draft_confirmation_or_a_question_code_is_an_answer() {
    for s in [
        "yes",
        "ok",
        "yes Q0123456789",
        "yes D0123456789 extra",
        "D0123456789 yes",
        "Q0123456789",
        "yes D012345678g",
        "YES",
        "yes  D0123456789",
        "Yes D0123456789:",
        "yes D0123456789\nmore",
        "🌿0123456789:answer",
        "ok d0123456789",
        "Q0123456789;answer",
    ] {
        assert!(parse(s).is_none())
    }
    for yes in ["Yes D1a2b3c4d5e", "yEs d1A2B3c4D5E   ", "YES D1A2B3C4D5E"] {
        assert!(matches!(parse(yes), Some((_, Reply::Approve))));
    }
    for separator in [":", ",", " ", "\n"] {
        let message = format!("q1A2B3c4D5E{separator} 中\nagain ");
        assert!(matches!(
            parse(&message),
            Some((_, Reply::Typed(" 中\nagain ")))
        ));
    }
    assert!(matches!(
        parse("yes D0123456789"),
        Some(("D0123456789", Reply::Approve))
    ));
    assert!(matches!(
        parse("Q0123456789  中\nagain "),
        Some(("Q0123456789", Reply::Typed(" 中\nagain ")))
    ));
}

#[tokio::test]
async fn routed_nyxbot_answers_store_the_expired_line_without_sending() {
    let (mut f, person) = fixture().await;
    let server = directory_fixture(&mut f).await;
    f.state.workspaces.as_mut().unwrap().answer_client = Some(CLIENT.into());
    let db = &f.state.db;
    let threads = db.collection::<Document>(assistant_conversation::COLLECTION_NAME);
    let messages = db.collection::<Document>(crate::models::assistant_message::COLLECTION_NAME);
    let mut auth = crate::test_utils::test_auth_user(&f.owner);
    auth.session_id = Some(person.sid);
    let mut row = start(store::initial(&f.chat).unwrap(), false);
    let offer = Offer {
        deployment: deployment(&f.state).unwrap(),
        agent: f.chat.agent_id.clone(),
        channel: None,
        workspace: WorkspaceId::try_from(WS.to_owned()).unwrap(),
        member: MemberId::try_from(MEMBER.to_owned()).unwrap(),
        ask: AskId::try_from(ASK.to_owned()).unwrap(),
        item: None,
        revision: Revision(3),
        closed_choices: None,
        draft: None,
        body: None,
        decision: None,
    };
    offer.seal(&f.state, &mut row).await.unwrap();
    insert(&f.state, &row).await.unwrap();
    for change in [
        doc! {"report_to":"parent"},
        doc! {"deliver_also":[{"nyxbot_channel_id":"bot","partition":"chat","platform":"channel"}]},
        doc! {"guild_run_id":"run"},
    ] {
        threads
            .update_one(doc! {"_id":&f.row.id}, doc! {"$set":change.clone()})
            .await
            .unwrap();
        let input =
            json!({"conversation_id":f.row.id,"text":format!("{} private-value",code(&row))});
        let response = Box::pin(crate::handlers::assistant_nyxagent::turns(
            axum::extract::State(f.state.clone()),
            auth.clone(),
            axum::http::Request::new(axum::body::Body::from(input.to_string())),
        ))
        .await
        .unwrap();
        let frames = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let stream = std::str::from_utf8(&frames).unwrap();
        assert!(stream.contains("turn.completed"));
        let frame: Value = serde_json::from_str(
            stream
                .lines()
                .find_map(|line| line.strip_prefix("data: "))
                .unwrap(),
        )
        .unwrap();
        let turn = frame["turn_id"].as_str().unwrap();
        let event = messages
            .find_one(doc! {"turn_id":turn,"conversation_id":&f.row.id,"role":"event"})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            event.get_str("text").unwrap(),
            "This confirmation is expired, changed or unavailable. Check the current question in Workspaces."
        );
        threads
            .update_one(doc! {"_id":&f.row.id}, doc! {"$unset":change})
            .await
            .unwrap();
    }
    threads
        .update_one(
            doc! {"_id":&f.row.id},
            doc! {"$set":{"guild_run_id":"run","automation_thread":true}},
        )
        .await
        .unwrap();
    assert!(
        Box::pin(web(
            &f.state,
            person,
            &f.row.id,
            code(&row),
            Reply::Typed("private-value")
        ))
        .await
        .is_err()
    );
    assert!(server.received_requests().await.unwrap().is_empty());
    assert!(
        db.collection::<Proposal>(COLLECTION_NAME)
            .find_one(doc! {"_id":&row.id})
            .await
            .unwrap()
            .unwrap()
            .approved_at
            .is_none()
    );
}

#[tokio::test]
async fn an_expired_code_links_to_its_question_until_the_row_is_gone_and_never_sends() {
    let (mut f, _) = fixture().await;
    let server = directory_fixture(&mut f).await;
    f.state.workspaces.as_mut().unwrap().answer_client = Some(CLIENT.into());
    let state = &f.state;
    let rows = state.db.collection::<Proposal>(COLLECTION_NAME);
    // Model the interval before TTL deletion without racing Mongo's sweep.
    rows.drop_index("expires_at_1").await.unwrap();
    let item = "wrk_00000000000000000000000001";
    let mut data = ask();
    data["work_item_id"] = json!(item);
    let ask: Ask = serde_json::from_value(data).unwrap();
    for draft in [false, true] {
        let mut row = store::initial(&f.chat).unwrap();
        row.created_at -= chrono::Duration::days(8);
        let mut row = start(row, draft);
        let offer = Offer {
            deployment: deployment(state).unwrap(),
            agent: f.chat.agent_id.clone(),
            channel: None,
            workspace: WorkspaceId::try_from(WS.to_owned()).unwrap(),
            member: MemberId::try_from(MEMBER.to_owned()).unwrap(),
            ask: ask.id.clone(),
            item: ask.work_item_id.clone(),
            revision: ask.revision,
            closed_choices: None,
            draft: draft.then(|| "Use main".into()),
            body: draft.then(|| {
                bytes(Answer::Question {
                    note: None,
                    text: "main".into(),
                })
                .unwrap()
            }),
            decision: None,
        };
        offer.seal(state, &mut row).await.unwrap();
        insert(state, &row).await.unwrap();
        assert!(Offer::open(state, &row).await.is_err());
        let reply = || {
            if draft {
                Reply::Approve
            } else {
                Reply::Typed("main")
            }
        };
        let result = receive(state, &f.owner, &f.row.id, None, code(&row), reply()).await;
        assert_eq!(
            outcome(state, result),
            format!(
                "This code expired, so open the question in Workspaces at {}/assistant/workspaces?workspace={WS}&item={item}&ask={ASK}",
                state.config.frontend_url.trim_end_matches('/')
            )
        );
        let removed = rows
            .find_one_and_delete(doc! {"_id":&row.id})
            .await
            .unwrap()
            .unwrap();
        assert!(removed.approved_at.is_none());
        let missing = receive(state, &f.owner, &f.row.id, None, code(&row), reply()).await;
        assert_eq!(
            outcome(state, missing),
            format!(
                "This code is no longer available, so open Workspaces at {}/assistant/workspaces",
                state.config.frontend_url.trim_end_matches('/')
            )
        );
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn chat_answers_require_the_person_in_every_mode_and_retry_only_the_same_body() {
    for mode in [
        AccessMode::Nyxmode,
        AccessMode::Autopilot,
        AccessMode::AskEveryTime,
    ] {
        let (mut f, person) = fixture().await;
        let server = directory_fixture(&mut f).await;
        f.state.workspaces.as_mut().unwrap().answer_client = Some(CLIENT.into());
        let state = &f.state;
        let db = &state.db;
        db.collection::<Document>(assistant_agent::COLLECTION_NAME)
            .update_one(
                doc! {"_id":&f.chat.agent_id},
                doc! {"$set":{"access_mode_override":bson::to_bson(&mode).unwrap()}},
            )
            .await
            .unwrap();
        let subject = f.owner.clone();
        let posts = Arc::new(Mutex::new(Vec::new()));
        let seen = posts.clone();
        Mock::given(any()).respond_with(move |r: &wiremock::Request| {
            let path = r.url.path();
            let ok = |v: Value| ResponseTemplate::new(200).set_body_json(v);
            if path == "/readyz" {
                return ResponseTemplate::new(200).insert_header("x-guild-version","1.0.0-draft.10");
            }
            if path == "/v1/me" {
                return ok(json!({"subject":subject,"person_present":false,"memberships":[{
                    "member_id":MEMBER,"role":"member","workspace_id":WS,"workspace_name":"Studio"}]}));
            }
            if path == format!("/v1/workspaces/{WS}") {
                return ok(json!({"id":WS,"name":"Studio","owner":{"type":"person","id":subject},
                    "state":"active","key_prefix":"ST","revision":7,"escalation_contact":MEMBER,
                    "spend_unit":"credit","limits":{"max_runs_per_period":200,"period_seconds":86400},
                    "created_at":Utc::now(),"updated_at":Utc::now()}));
            }
            if path == format!("/v1/workspaces/{WS}/asks/{ASK}") {
                return ok(ask());
            }
            assert_eq!(path, format!("/v1/workspaces/{WS}/asks/{ASK}/answer"));
            assert!(!r.headers.contains_key("acting-as"));
            assert_eq!(r.method, "POST");
            let mut sent = seen.lock().unwrap();
            sent.push((r.headers["authorization"].to_str().unwrap()[7..].to_owned(),
                r.headers["idempotency-key"].to_str().unwrap().to_owned(), r.body.clone()));
            if sent.len() == 1 { return ResponseTemplate::new(401); }
            if sent.len() == 2 { return ResponseTemplate::new(200).set_body_string("{"); }
            let mut reply = ask();
            reply["state"] = json!("answered");
            reply["answered_by"] = reply["to"].clone();
            reply["answer"] = r.body_json::<Value>().unwrap()["answer"].clone();
            ok(reply)
        }).mount(&server).await;
        let args =
            json!({"workspace_id":WS,"ask_id":ASK,"kind":"question","text":"Use \"dev\".\n中文"});
        let (result, error) = Box::pin(crate::handlers::assistant_team::execute_tool(
            state,
            &f.chat,
            "nyxid__workspace_answer",
            &args,
        ))
        .await;
        assert!(!error, "{}", result["error"]);
        assert_eq!(result["status"], "owner_confirmation_required");
        assert!(posts.lock().unwrap().is_empty());
        let cards = cards(state, &f.row).await.unwrap();
        let card = &cards[0];
        let code = card["code"].as_str().unwrap();
        assert!(
            card["text"]
                .as_str()
                .unwrap()
                .contains("Use \"dev\".\n  中文")
        );
        assert_eq!(
            card["question_path"],
            format!("/assistant/workspaces?workspace={WS}")
        );
        let drafts = db.collection::<Proposal>(COLLECTION_NAME);
        let draft = drafts
            .find_one(doc! {"proposal_id":format!("{PREFIX}{code}")})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            draft.expires_at - draft.created_at,
            chrono::Duration::minutes(10)
        );
        assert!(!result.to_string().contains(code));
        assert!(button(state, person, "another", code).await.is_err());
        assert!(
            receive(state, "another", &f.row.id, None, code, Reply::Approve)
                .await
                .is_err()
        );
        assert!(
            receive(state, &f.owner, &f.row.id, None, code, Reply::Typed("main"))
                .await
                .is_err()
        );
        assert!(posts.lock().unwrap().is_empty());
        let (caller, _) = workspaces::tests::client(state, "receiver").await.unwrap();
        assert_eq!(
            button(state, person, &f.row.id, code).await,
            Err(Error::Unavailable)
        );
        let approved = drafts
            .find_one(doc! {"_id":&draft.id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(approved.expires_at, draft.expires_at);
        let sent = posts.lock().unwrap().clone();
        assert_eq!(sent.len(), 2);
        assert_ne!(sent[0].0, sent[1].0);
        assert_eq!(sent[0].1, sent[1].1);
        assert_eq!(sent[0].2, sent[1].2);
        assert_eq!(
            serde_json::from_slice::<Value>(&sent[0].2).unwrap(),
            json!({"answer":{"kind":"question","text":args["text"]}})
        );
        let token = &sent[1].0;
        let claims = workspaces::introspect(state, &caller, token)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(claims.exp - claims.iat, 60);
        assert_eq!(claims.client_id, CLIENT);
        let [detail] = claims.authorization_details.unwrap();
        let detail = json!(detail);
        assert_eq!(detail["confirmation_id"], sent[0].1);
        assert_eq!(detail["ask_revision"], 3);
        assert_eq!(
            detail["body_sha256"],
            hex::encode(Sha256::digest(&sent[0].2))
        );
        let message = format!("Yes {}  ", code.to_ascii_uppercase());
        let (id, reply) = parse(&message).unwrap();
        let result = receive(state, &f.owner, &f.row.id, None, id, reply)
            .await
            .unwrap();
        assert_eq!(result, Receipt::Answer(send::SENT));
        assert_eq!(posts.lock().unwrap()[2].1, sent[0].1);
        assert!(
            workspaces::introspect(state, &caller, token)
                .await
                .unwrap()
                .is_none()
        );
        assert!(button(state, person, &f.row.id, code).await.is_err());
        assert_eq!(posts.lock().unwrap().len(), 3);
        // Compare with the kit on this stand-in, after the real decision
        // has ended. Use an inert credential for the reference request.
        let reference = AnswerToConfirm::new(
            &WorkspaceId::try_from(WS.to_owned()).unwrap(),
            &serde_json::from_value(ask()).unwrap(),
            Answer::Question {
                note: None,
                text: args["text"].as_str().unwrap().into(),
            },
        );
        let cfg = state.workspaces.as_ref().unwrap();
        let kit = guild_client::Client::new(
            cfg.http.clone(),
            &cfg.base,
            Some(guild_client::Credential::Bearer("reference".into())),
        );
        kit.send_confirmed(&reference, &sent[0].1).await.unwrap();
        let reference = posts.lock().unwrap()[3].clone();
        assert_eq!(reference.1, sent[0].1);
        assert_eq!(reference.2, sent[0].2);
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn review_routing_and_decision_need_the_exact_choice_and_current_revision() {
    let (mut f, person) = fixture().await;
    let server = directory_fixture(&mut f).await;
    f.state.workspaces = Some(workspaces::Config::for_test(&server.uri()).with_answers());
    let subject = f.owner.clone();
    let target = "agt_00000000000000000000000001";
    let mut on_work = ask();
    on_work["work_item_id"] = json!(decisions::ITEM);
    let current = Arc::new(Mutex::new(on_work));
    let live = current.clone();
    Mock::given(any()).respond_with(move |r: &wiremock::Request| {
        let ok = |body| ResponseTemplate::new(200).set_body_json(body);
        let path = r.url.path();
        if path == "/readyz" {
            return ResponseTemplate::new(200).insert_header("x-guild-version","1.0.0-draft.10 test")
        }
        if path == "/v1/me" {
            return ok(json!({"subject":subject,"person_present":false,"memberships":[{
                "member_id":MEMBER,"role":"member","workspace_id":WS,"workspace_name":"Studio"}]}));
        }
        if path.ends_with("/team") {
            return ok(json!({"departments":[],"agents":[{"id":target,"name":"Ada","revision":1,
                "runtime_id":"rtm_00000000000000000000000001","runtime_name":"local","external_id":"one",
                "state":"active","enabled":true,"connected":true,"department_count":0,"department_ids":[],
                "capabilities":[],"active_runs":0,"max_concurrent_runs":1}],"as_of":"0000000000000000001","partial":false}));
        }
        if path == format!("/v1/workspaces/{WS}") {
            return ok(json!({"id":WS,"name":"Studio","owner":{"type":"person","id":subject},"state":"active",
                "key_prefix":"ST","revision":7,"escalation_contact":MEMBER,"spend_unit":"credit","limits":{},
                "created_at":Utc::now(),"updated_at":Utc::now()}));
        }
        if path.ends_with(decisions::ITEM) {
            return ok(decisions::work(WS, decisions::ITEM));
        }
        if path.ends_with("/answer") {
            if live.lock().unwrap()["body"]["closed"] == true {
                return ResponseTemplate::new(403).set_body_json(json!({"code":"person_required"}));
            }
            return ResponseTemplate::new(412).set_body_json(json!({"code":"revision_mismatch"}))
        }
        assert!(path.ends_with(ASK));
        ok(live.lock().unwrap().clone())
    }).mount(&server).await;

    f.state
        .db
        .collection::<Document>(crate::models::assistant_conversation::COLLECTION_NAME)
        .update_one(
            doc! {"_id":&f.row.id},
            doc! {"$set":{"workspace_notice_language":"zh-TW"}},
        )
        .await
        .unwrap();
    let closed = json!({"kind":"question","text":"Go ahead?","choices":["Yes","No"],"closed":true});
    current.lock().unwrap()["body"] = closed.clone();
    let invalid =
        json!({"kind":"question","text":"yes","ask_id":ASK,"workspace_id":WS,"revision":3});
    assert!(matches!(
        Box::pin(prepare(&f.state, &f.chat, &invalid)).await,
        Err(Error::Invalid)
    ));
    for (body, mut args, words) in [
        (closed, json!({"text":"Yes"}), "Yes"),
        (
            json!({"kind":"question","text":"Go ahead?","choices":["Yes","No"]}),
            json!({"text":"Later"}),
            "Later",
        ),
        (
            json!({"kind":"review","round":2,"run_id":"run_00000000000000000000000001"}),
            json!({"verdict":"request_changes","text":"Fix the tests."}),
            "Fix the tests.",
        ),
        (
            json!({"kind":"routing","unclaimed":true}),
            json!({"agent_id":target}),
            "Ada",
        ),
        (
            json!({"kind":"decision","reason":"attempts","options":["cancel","continue"]}),
            json!({"choice":"cancel"}),
            "Cancel and end this work.",
        ),
        (
            json!({"kind":"decision","reason":"attempts","options":["cancel","continue"]}),
            json!({"choice":"continue"}),
            "允許這項工作這次超出限制，繼續執行。目前無法查看這項工作的費用。",
        ),
    ] {
        args["kind"] = body["kind"].clone();
        args["ask_id"] = json!(ASK);
        args["revision"] = json!(3);
        args["workspace_id"] = json!(WS);
        current.lock().unwrap()["body"] = body;
        let (result, _) = Box::pin(prepare(&f.state, &f.chat, &args)).await.unwrap();
        assert_eq!(result["status"], "owner_confirmation_required");
        let shown = cards(&f.state, &f.row).await.unwrap();
        assert_eq!(shown.len(), 1);
        let text = shown[0]["text"].as_str().unwrap();
        assert!(text.contains(words));
        if args["choice"] == "continue" {
            assert!(text.contains("已達嘗試次數上限。接下來怎麼做？"));
            assert!(!text.contains("Workspace") && !text.contains("proposed answer"));
        }
        let id = shown[0]["code"].as_str().unwrap();
        let status = button(&f.state, person, &f.row.id, id).await.unwrap();
        if args["text"] == "Yes" {
            assert_eq!(
                status,
                json!({"outcome":"refused","reason":"person_required"})
            );
        } else {
            assert_eq!(status["outcome"], "changed");
        }
        assert!(button(&f.state, person, &f.row.id, id).await.is_err());
    }
    let invalid =
        json!({"kind":"decision","choice":"accept","ask_id":ASK,"workspace_id":WS,"revision":3});
    assert!(matches!(
        Box::pin(prepare(&f.state, &f.chat, &invalid)).await,
        Err(Error::Invalid)
    ));
    let posts = server
        .received_requests()
        .await
        .unwrap()
        .into_iter()
        .filter(|r| r.method == "POST")
        .count();
    assert_eq!(posts, 6);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn the_inbox_is_private_and_discoverable_even_without_an_answer_client() {
    use crate::handlers::mcp_transport::personal_catalog;
    let (mut f, _) = fixture().await;
    for (enabled, guest, visible) in [
        (false, false, true),
        (true, false, true),
        (true, true, false),
    ] {
        f.state.workspaces.as_mut().unwrap().answer_client = enabled.then(|| CLIENT.to_owned());
        f.chat.guest = guest;
        let service = Box::pin(personal_catalog(&f.state, &f.chat)).await;
        assert_eq!(
            service
                .endpoints
                .iter()
                .any(|e| e.name == "workspace_answer"),
            visible
        );
    }
    f.state.db.drop().await.unwrap();
}

mod decisions;
mod needs;
