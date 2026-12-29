use super::*;
use crate::models::{assistant_message, nyxbot_channel};
use crate::services::assistant_authority_tests::{Fixture, chat_for_row};

const WORDS: &str = "My decision: accept part 1 ... If you can record that decision, do it.";
const DIRECTORY: &str = "/v1/people/workspaces";
pub(super) const ITEM: &str = "wrk_00000000000000000000000001";
const OTHER: &str = "wsp_00000000000000000000000002";
const SECOND: &str = "ask_00000000000000000000000002";

fn archive(n: usize) -> String {
    format!("wsp_0000000000000000000000001{n}")
}

pub(super) fn work(ws: &str, item: &str) -> Value {
    let now = Utc::now();
    json!({
    "id":item,"key":"APP-10","workspace_id":ws,"revision":42,
    "title":"Part 1","goal":"Private details","acceptance_criteria":[],"status":"waiting",
    "holds":[],"priority":"normal","labels":[],"root_id":item,"depth":0,"blocked_by":[],
    "originator":MEMBER,"created_by":{"type":"member","id":MEMBER},"review":{"type":"none"},
    "resources":[],"limits":{},"attempts":1,"revisions_requested":2,"returns":0,"handoffs":0,
    "usage":{},"created_at":now,"updated_at":now
    })
}

fn decision() -> Value {
    let mut a = ask();
    a["work_item_id"] = json!(ITEM);
    a["body"] = json!({"kind":"decision","reason":"revisions","options":["continue","reassign","cancel","accept"]});
    a
}

fn args() -> Value {
    json!({"workspace_id":WS,"ask_id":ASK,"revision":3,"kind":"decision","choice":"accept"})
}

async fn setup(
    text: &str,
    second: bool,
) -> (Fixture, Person, wiremock::MockServer, Arc<Mutex<Value>>) {
    let (mut f, person) = fixture().await;
    f.finish_turn(&f.row).await;
    f.row = f.begin_turn(TurnOrigin::User, text).await;
    f.chat = chat_for_row(&f.state, &f.owner, &f.row).await;
    let server = directory_fixture(&mut f).await;
    f.state.workspaces = Some(workspaces::Config::for_test(&server.uri()).with_answers());
    let subject = f.owner.clone();
    let current = Arc::new(Mutex::new(decision()));
    let live = current.clone();
    let respond = move |r: &wiremock::Request| {
        let ok = |body| ResponseTemplate::new(200).set_body_json(body);
        let path = r.url.path();
        if path == "/readyz" {
            return ResponseTemplate::new(200).insert_header("x-guild-version", "1.0.0-draft.10");
        }
        if path == "/v1/me" {
            let mut places = vec![
                json!({"workspace_id":WS,"workspace_name":"Studio","role":"member","member_id":MEMBER}),
            ];
            if second {
                places.push(json!({"workspace_id":OTHER,"workspace_name":"Writing","role":"owner","member_id":MEMBER}));
                places.extend((0..9).map(|n| json!({"workspace_id":archive(n),"workspace_name":"Old","role":"owner","member_id":MEMBER})));
            }
            return ok(json!({"subject":subject,"person_present":false,"memberships":places}));
        }
        if path == DIRECTORY {
            let place = |id: &str, name, role, state| {
                json!({"id":id,"name":name,"role":role,"state":state,
                "entered":true,"owner":{"type":"person","id":subject}})
            };
            let mut places = vec![place(WS, "Studio", "member", "active")];
            if second {
                places.push(place(OTHER, "Writing", "owner", "active"));
                places.extend((0..9).map(|n| place(&archive(n), "Old", "owner", "archived")));
            }
            return ok(json!({"workspaces":places,"can_create_for":[]}));
        }
        // An archived workspace is never opened: its path fails below.
        let mut a = live.lock().unwrap();
        let (ws, name) = if path.contains(OTHER) {
            (OTHER, "Writing")
        } else {
            (WS, "Studio")
        };
        let now = Utc::now();
        let suffix = path.strip_prefix(&format!("/v1/workspaces/{ws}")).unwrap();
        match suffix {
            "" => ok(
                json!({"id":ws,"revision":1,"name":name,"owner":{"type":"person","id":subject},"state":"active",
                "key_prefix":"APP","escalation_contact":MEMBER,"spend_unit":"credit","limits":{},"created_at":now,"updated_at":now}),
            ),
            "/asks" => {
                let q = r
                    .url
                    .query_pairs()
                    .collect::<std::collections::HashMap<_, _>>();
                assert_eq!(q["to_id"], MEMBER);
                assert_eq!(q["state"], "open");
                if ws == OTHER && q.contains_key("to_coordinator") {
                    let mut other = ask();
                    other["id"] = json!(SECOND);
                    return ok(json!({"items":[other]}));
                }
                if ws == OTHER {
                    let mut same_key = decision();
                    same_key["id"] = json!("ask_00000000000000000000000003");
                    same_key["work_item_id"] = json!("wrk_00000000000000000000000002");
                    return ok(json!({"items":[same_key]}));
                }
                if q.contains_key("to_coordinator") || a["state"] != "open" {
                    return ok(json!({"items":[]}));
                }
                if second && !q.contains_key("cursor") {
                    return ok(json!({"items":[],"next_cursor":"more"}));
                }
                ok(json!({"items":[*a]}))
            }
            _ if suffix.starts_with("/work-items/") => {
                ok(work(ws, suffix.trim_start_matches("/work-items/")))
            }
            _ if suffix == format!("/asks/{ASK}") && ws == WS => ok(a.clone()),
            _ if suffix == format!("/asks/{ASK}/answer") && ws == WS => {
                assert_eq!(r.method, "POST");
                assert_eq!(a["state"], "open");
                a["state"] = json!("answered");
                a["answered_by"] = a["to"].clone();
                a["answer"] = r.body_json::<Value>().unwrap()["answer"].clone();
                ok(a.clone())
            }
            _ => ResponseTemplate::new(404),
        }
    };
    Mock::given(any())
        .respond_with(respond)
        .mount(&server)
        .await;
    (f, person, server, current)
}

async fn call(f: &Fixture, args: Value) -> Value {
    let (result, failed) = Box::pin(crate::handlers::assistant_team::execute_tool(
        &f.state,
        &f.chat,
        "nyxid__workspace_answer",
        &args,
    ))
    .await;
    assert!(!failed, "{result}");
    result
}

#[tokio::test]
async fn accepting_the_named_part_reviews_the_owners_exact_words_once() {
    let (f, person, server, current) = Box::pin(setup(WORDS, false)).await;
    let result = call(&f, json!({})).await;
    assert_eq!(result["partial"], false);
    assert_eq!(result["waiting_for_you"].as_array().unwrap().len(), 1);
    let row = &result["waiting_for_you"][0];
    assert_eq!(row["options"], decision()["body"]["options"]);
    assert_eq!(row["key"], "APP-10");
    assert_eq!(row["title"], "Part 1");
    assert_eq!(row["revision"], 3);
    assert_eq!(row["reason"], "revisions");
    assert!(!result.to_string().contains("Private details"));
    let mut proposal = args();
    proposal["text"] = json!("model paraphrase");
    for _ in 0..2 {
        assert_eq!(
            call(&f, proposal.clone()).await["status"],
            "owner_confirmation_required"
        );
    }
    let shown = cards(&f.state, &f.owner, &f.row.id).await.unwrap();
    assert_eq!(shown.len(), 1);
    let text = shown[0]["text"].as_str().unwrap();
    for s in [
        "Studio",
        "APP-10",
        "Part 1",
        "Accept",
        "complete this work",
        WORDS,
    ] {
        assert!(text.contains(s), "{s}");
    }
    assert!(!text.contains("model paraphrase"));
    assert_eq!(current.lock().unwrap()["state"], "open");
    let code = shown[0]["code"].as_str().unwrap();
    assert_eq!(
        button(&f.state, person, &f.row.id, code).await.unwrap()["outcome"],
        "sent"
    );
    assert!(button(&f.state, person, &f.row.id, code).await.is_err());
    assert_eq!(
        current.lock().unwrap()["answer"],
        json!({"kind":"decision","choice":"accept","note":WORDS})
    );
    assert!(Box::pin(prepare(&f.state, &f.chat, &args())).await.is_err());
    assert_eq!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.method == "POST" && r.url.path() != DIRECTORY)
            .count(),
        1
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn two_workspaces_name_matching_decisions_after_an_empty_page_and_never_decide_on_ok() {
    let (f, _, _server, _) = Box::pin(setup("ok", true)).await;
    let first = call(&f, json!({})).await;
    assert_eq!(first["partial"], true);
    assert_eq!(first["waiting_for_you"], json!([]));
    let page = call(&f, json!({"cursor":first["next_cursor"]})).await;
    let rows = page["waiting_for_you"].as_array().unwrap();
    assert_eq!(page["partial"], false);
    assert_eq!(rows.len(), 3);
    assert!(page["selection"].as_str().unwrap().contains("ask which"));
    assert_eq!(rows[0]["workspace_name"], "Studio");
    assert_eq!(rows[1]["workspace_name"], "Writing");
    assert_eq!(rows[0]["key"], "APP-10");
    assert_eq!(rows[1]["key"], "APP-10");
    assert_ne!(rows[0]["ask_id"], rows[1]["ask_id"]);
    assert_eq!(rows[2]["workspace_name"], "Writing");
    assert_eq!(rows[2]["question"], "Which branch?");
    assert_eq!(rows[2]["choices"], json!(["main", "dev"]));
    assert!(
        rows[2]["answer_url"]
            .as_str()
            .unwrap()
            .ends_with(&format!("?workspace={OTHER}&ask={SECOND}"))
    );
    let mut wrong = args();
    wrong["workspace_id"] = json!(OTHER);
    assert!(Box::pin(prepare(&f.state, &f.chat, &wrong)).await.is_err());
    assert!(
        cards(&f.state, &f.owner, &f.row.id)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(parse("ok").is_none());
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn long_choices_stay_whole_and_the_cursor_reaches_the_next_workspace() {
    let (f, _, _server, current) = Box::pin(setup("What do you need from me?", true)).await;
    let choices = vec!["🌿".repeat(200); 10];
    current.lock().unwrap()["body"] = json!({"kind":"question","text":"Which?","choices":choices});
    let first = call(&f, json!({})).await;
    let page = call(&f, json!({"cursor":first["next_cursor"]})).await;
    assert_eq!(page["waiting_for_you"][0]["choices"], json!(choices));
    assert!(page.to_string().len() < 16 * 1024);
    assert_eq!(page["partial"], true);
    let last = call(&f, json!({"cursor":page["next_cursor"]})).await;
    assert_eq!(last["partial"], false);
    assert_eq!(last["waiting_for_you"][0]["workspace_id"], OTHER);
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn a_changed_revision_or_missing_client_never_creates_a_decision_card() {
    let (mut f, _, server, current) = Box::pin(setup("accept APP-10", false)).await;
    let listed = call(&f, json!({})).await;
    let mut unversioned = args();
    unversioned.as_object_mut().unwrap().remove("revision");
    assert_eq!(call(&f, unversioned).await["status"], "refresh_required");
    current.lock().unwrap()["revision"] = json!(4);
    assert_eq!(call(&f, args()).await["status"], "refresh_required");
    f.state.workspaces.as_mut().unwrap().answer_client = None;
    let page = call(&f, json!({})).await;
    assert_eq!(page["chat_answers"], false);
    let fallback = call(&f, args()).await;
    let url = format!(
        "{}/assistant/workspaces?workspace={WS}&item={ITEM}&ask={ASK}",
        f.state.config.frontend_url.trim_end_matches('/')
    );
    assert_eq!(listed["waiting_for_you"][0]["answer_url"], url);
    assert_eq!(fallback["answer_url"], url);
    assert_eq!(
        fallback["message"],
        format!("Chat answers are unavailable here, so please answer this question at {url}")
    );
    assert_eq!(
        f.state
            .db
            .collection::<Proposal>(COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        0
    );
    assert!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .all(|r| r.method == "GET" || r.url.path() == DIRECTORY)
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn guests_groups_automations_and_quoted_input_cannot_propose_a_decision() {
    let (mut f, _, server, _) = Box::pin(setup("> accept APP-10", false)).await;
    f.chat.guest = true;
    assert!(
        Box::pin(prepare(&f.state, &f.chat, &json!({})))
            .await
            .is_err()
    );
    f.chat.guest = false;
    let db = &f.state.db;
    let threads = db.collection::<Document>(assistant_conversation::COLLECTION_NAME);
    for change in [
        doc! {"active_turn.origin":"trigger"},
        doc! {"automation_thread":true},
        doc! {"group_id":"group"},
        doc! {"active_turn.origin":"event"},
    ] {
        threads
            .update_one(doc! {"_id":&f.row.id}, doc! {"$set":change})
            .await
            .unwrap();
        for input in [json!({}), args()] {
            assert!(Box::pin(prepare(&f.state, &f.chat, &input)).await.is_err());
        }
        threads
            .replace_one(doc! {"_id":&f.row.id}, bson::to_document(&f.row).unwrap())
            .await
            .unwrap();
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    assert!(Box::pin(prepare(&f.state, &f.chat, &args())).await.is_err());
    assert!(
        cards(&f.state, &f.owner, &f.row.id)
            .await
            .unwrap()
            .is_empty()
    );
    db.drop().await.unwrap();
}

async fn private_channel(f: &mut Fixture) -> ChannelOrigin {
    let db = &f.state.db;
    db.collection::<Document>(nyxbot_channel::COLLECTION_NAME)
        .insert_one(doc! {
            "_id":"bot", "user_id":&f.owner, "status":"active", "platform":"telegram", "binding_id":"route"
        }).await.unwrap();
    db.collection::<Document>(nyxbot_channel::THREADS_COLLECTION_NAME)
        .insert_one(doc! {
            "_id":"route", "user_id":&f.owner, "channel_id":"bot", "partition":"one",
            "owner_chat":true, "kind":"private", "platform_chat_id":"chat"
        })
        .await
        .unwrap();
    let origin =
        doc! {"nyxbot_channel_id":"bot","partition":"one","platform":"telegram","thread":null};
    let source = doc! {
        "channel_id":"bot","conversation_kind":"private","guest":false,"original_message":false,
        "source_event_id":"message","channel_bot_id":"owner-bot","sender_kind":"human","followed":false,
        "text_completeness":{"original_bytes":WORDS.len() as i64,"truncated":false}
    };
    let threads = db.collection::<Document>(assistant_conversation::COLLECTION_NAME);
    threads
        .update_one(
            doc! {"_id":&f.row.id},
            doc! {"$set":{
                "active_turn.origin":"channel","active_turn.channel_context":source,
                "active_turn.asked_from":&origin,"reply_channel":&origin
            }},
        )
        .await
        .unwrap();
    db.collection::<Document>(assistant_message::COLLECTION_NAME)
        .update_one(
            doc! {"turn_id":&f.chat.turn_id,"role":"user"},
            doc! {"$set":{"origin":"channel","via":"telegram"}},
        )
        .await
        .unwrap();
    f.chat = chat_for_row(&f.state, &f.owner, &f.row).await;
    assert!(Box::pin(prepare(&f.state, &f.chat, &args())).await.is_err());
    threads
        .update_one(
            doc! {"_id":&f.row.id},
            doc! {"$set":{"active_turn.channel_context.original_message":true}},
        )
        .await
        .unwrap();
    bson::from_document(origin).unwrap()
}

#[tokio::test]
async fn telegram_lists_only_the_live_question_code_for_this_destination_and_revision() {
    let (mut f, _, _server, current) = Box::pin(setup("What needs me?", false)).await;
    let origin = private_channel(&mut f).await;
    let mut question = ask();
    question["work_item_id"] = json!(ITEM);
    *current.lock().unwrap() = question;
    let binding = delegated::source(&f.state.db, &f.chat)
        .await
        .unwrap()
        .unwrap();
    let mut valid = String::new();
    for (hash, revision) in [
        (binding.as_str(), 3),
        ("another binding", 3),
        (binding.as_str(), 2),
    ] {
        let mut row = start(store::initial(&f.chat).unwrap(), false);
        let offer = Offer {
            deployment: deployment(&f.state).unwrap(),
            agent: f.chat.agent_id.clone(),
            channel: Some(Destination {
                origin: origin.clone(),
                binding_hash: hash.into(),
            }),
            workspace: WorkspaceId::try_from(WS.to_owned()).unwrap(),
            member: MemberId::try_from(MEMBER.to_owned()).unwrap(),
            ask: AskId::try_from(ASK.to_owned()).unwrap(),
            item: Some(WorkItemId::try_from(ITEM.to_owned()).unwrap()),
            revision: serde_json::from_value(json!(revision)).unwrap(),
            draft: None,
            body: None,
            decision: None,
        };
        offer.seal(&f.state, &mut row).await.unwrap();
        insert(&f.state, &row).await.unwrap();
        if hash == binding && revision == 3 {
            valid = code(&row).to_owned();
        }
    }
    let (page, delivery) = Box::pin(prepare(&f.state, &f.chat, &json!({})))
        .await
        .unwrap();
    assert!(delivery.is_none());
    assert_eq!(page["waiting_for_you"][0]["question_code"], valid);
    assert_eq!(page["waiting_for_you"][0]["sentence"], "Which branch?");
    current.lock().unwrap()["revision"] = json!(4);
    let (changed, _) = Box::pin(prepare(&f.state, &f.chat, &json!({})))
        .await
        .unwrap();
    assert!(changed["waiting_for_you"][0].get("question_code").is_none());
    assert_eq!(
        f.state
            .db
            .collection::<Proposal>(COLLECTION_NAME)
            .count_documents(doc! {})
            .await
            .unwrap(),
        3
    );
    f.state.db.drop().await.unwrap();
}

#[tokio::test]
async fn only_the_original_private_channel_can_confirm_the_review() {
    let (mut f, _, _server, current) = Box::pin(setup(WORDS, false)).await;
    private_channel(&mut f).await;
    let db = &f.state.db;
    let (_, delivery) = Box::pin(prepare(&f.state, &f.chat, &args())).await.unwrap();
    let (_, origin, text, _) = *delivery.unwrap();
    assert!(text.contains(WORDS));
    let id = text
        .split_once("reply yes ")
        .unwrap()
        .1
        .split_whitespace()
        .next()
        .unwrap();
    assert!(
        Box::pin(receive(
            &f.state,
            &f.owner,
            &f.row.id,
            None,
            id,
            Reply::Approve
        ))
        .await
        .is_err()
    );
    let confirmation = format!("yes {id}");
    let (id, reply) = parse(&confirmation).unwrap();
    assert_eq!(
        Box::pin(receive(
            &f.state,
            &f.owner,
            &f.row.id,
            Some(&origin),
            id,
            reply
        ))
        .await
        .unwrap(),
        Receipt::Answer(send::SENT)
    );
    assert_eq!(current.lock().unwrap()["answer"]["note"], WORDS);
    db.drop().await.unwrap();
}
