//! Skill-card routes end to end: first-party human routes, the real Ornn
//! proxy (a mock Ornn behind the `ornn-api` catalog row), turns run by a
//! NyxAgent stand-in, history and the loop-guard exemption.

use super::*;
use crate::{
    models::{
        assistant_acknowledgement::COLLECTION_NAME as ACKS,
        assistant_skill_card::{COLLECTION_NAME as CARDS, CardOutcome, OwnerActionKind},
        assistant_skill_run::COLLECTION_NAME as RUNS,
        downstream_service::{COLLECTION_NAME as SERVICES, DownstreamService},
        user::{COLLECTION_NAME as USERS, UserType},
    },
    services::{
        agent_skill_service::{self as skills, Selection},
        assistant_acknowledgement_service as acks,
        coordination_service::RateWindowStore,
        feature_flag_service::{FlagTarget, SKILL_RUNS_FLAG_KEY, set_platform_override},
        skill_runs::events,
    },
    test_utils::{connect_transaction_test_database, test_app_state, test_auth_user, test_user},
};
use axum::{
    Router,
    extract::Query,
    http::HeaderMap,
    response::{IntoResponse, Sse, sse::Event},
    routing::post,
};
use mongodb::bson::{self, doc};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{convert::Infallible, io::Write, sync::Arc, time::Duration};
use tokio::sync::Mutex;
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

#[path = "assistant_skill_runs_stop_tests.rs"]
mod stop;

#[path = "assistant_skill_runs_marker_tests.rs"]
mod marker;

#[path = "assistant_skill_runs_version_tests.rs"]
mod version;

#[path = "assistant_skill_runs_receipt_tests.rs"]
mod receipt;

const OWNER: &str = "22345678-1234-4123-8123-123456789abc";
const SKILL: &str = "6f4c1d3e-1111-4222-8333-944455556666";
const SKILL_MD: &str = "---\nname: research-to-github-issue\ndescription: d\n---\n## Overview\nGive me a topic and a repository; you get one GitHub issue.\n\n## Approach\n1. **Agree the question.** I restate the topic.\n   Asks you\n2. **Research it.** I read the most relevant pages.\n3. **Open the issue.** I create it and send you the link.\n\n## Needs and produces\nNeeds: GitHub.\nProduces: one GitHub issue link.\n";

type Inputs = Arc<Mutex<Vec<Value>>>;

struct Harness {
    state: AppState,
    inputs: Inputs,
    server: tokio::task::JoinHandle<()>,
    _ornn: MockServer,
    zip: Vec<u8>,
}

impl Harness {
    fn pin(&self) -> SkillReference {
        SkillReference {
            source: "ornn".into(),
            skill_id: SKILL.into(),
            name: "research-to-github-issue".into(),
            version: "1.0".into(),
            sha256: hex::encode(Sha256::digest(&self.zip)),
            dependencies: Vec::new(),
            disabled: false,
        }
    }

    async fn finish(self) {
        self.server.abort();
        self.state.db.drop().await.unwrap();
    }
}

fn package(skill_md: &str) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    zip.start_file("SKILL.md", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(skill_md.as_bytes()).unwrap();
    zip.finish().unwrap().into_inner()
}

/// A NyxAgent stand-in answering every turn, an Ornn registry with one
/// templated skill, the flag on for OWNER and every replica ready.
async fn setup(name: &str, mode: crate::models::assistant_settings::AccessMode) -> Harness {
    setup_with_upstream(name, mode, Router::new()).await
}

async fn setup_with_upstream(
    name: &str,
    mode: crate::models::assistant_settings::AccessMode,
    upstream: Router,
) -> Harness {
    let db = connect_transaction_test_database(name).await;
    engine::ensure_indexes(&db).await.unwrap();
    skill_runs::ensure_indexes(&db).await.unwrap();
    crate::services::security_readiness_service::ready_test_replica(&db).await;
    db.collection(USERS)
        .insert_one(test_user(OWNER, UserType::Person))
        .await
        .unwrap();
    db.collection(crate::models::assistant_settings::COLLECTION_NAME)
        .insert_one(crate::models::assistant_settings::AssistantSettings {
            access_mode: mode,
            ..crate::models::assistant_settings::AssistantSettings::defaults(OWNER)
        })
        .await
        .unwrap();
    let inputs: Inputs = Arc::new(Mutex::new(Vec::new()));
    let sink = inputs.clone();
    let upstream = upstream.route(
        "/v1/responses",
        post(move |_: HeaderMap, Json(body): Json<Value>| {
            let sink = sink.clone();
            async move {
                sink.lock().await.push(body);
                let session = format!("conv_{}", uuid::Uuid::new_v4().simple());
                let response = format!("resp_{}_{}", &session[5..], uuid::Uuid::new_v4().simple());
                let stream = async_stream::stream! {
                    let completed = json!({
                        "type": "response.completed", "sequence_number": 1,
                        "response": {"id": response, "conversation": {"id": session},
                            "status": "completed",
                            "output": [{"type": "message", "role": "assistant",
                                "content": [{"type": "output_text", "text": "Work finished"}]}]},
                    });
                    yield Ok::<_, Infallible>(Event::default().data(completed.to_string()));
                };
                Sse::new(stream).into_response()
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, upstream).await.unwrap();
    });
    let mut row = crate::models::downstream_service::test_helpers::dummy_service();
    row.id = uuid::Uuid::new_v4().to_string();
    row.slug = engine::SERVICE_SLUG.into();
    row.base_url = format!("http://{address}");
    row.service_category = "internal".into();
    row.auth_method = "none".into();
    row.requires_user_credential = false;
    row.forward_access_token = true;
    row.inject_delegation_token = false;
    row.credential_encrypted.clear();
    db.collection::<DownstreamService>(SERVICES)
        .insert_one(row)
        .await
        .unwrap();
    let ornn = MockServer::start().await;
    let mut catalog = crate::test_utils::test_auto_connected_catalog_service();
    catalog.slug = "ornn-api".into();
    catalog.base_url = ornn.uri();
    catalog.identity_propagation_mode = "jwt".into();
    db.collection::<DownstreamService>(SERVICES)
        .insert_one(catalog)
        .await
        .unwrap();
    let zip = package(SKILL_MD);
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/skills/{SKILL}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {
            "guid": SKILL, "name": "research-to-github-issue", "version": "1.0",
            "skillHash": hex::encode(Sha256::digest(&zip)), "description": "Research to issue",
        }})))
        .mount(&ornn)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/skills/{SKILL}/closure")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data": {"items": []}})))
        .mount(&ornn)
        .await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/api/v1/skills/{SKILL}/versions/1.0/download"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(zip.clone()))
        .mount(&ornn)
        .await;
    let state = test_app_state(db);
    set_platform_override(
        &state.db,
        SKILL_RUNS_FLAG_KEY,
        &FlagTarget::User(OWNER.into()),
        true,
        OWNER,
    )
    .await
    .unwrap();
    Harness {
        state,
        inputs,
        server,
        _ornn: ornn,
        zip,
    }
}

/// A NyxBot thread with a live owner turn held open (no worker), as while
/// NyxBot is working.
async fn live_thread(h: &Harness) -> AssistantConversation {
    let request = engine::TurnRequest {
        acknowledgement_id: None,
        retry_of: None,
        attachment_ids: Vec::new(),
        agent_id: None,
        conversation_id: None,
        text: "research the topic and open a GitHub issue".into(),
        model: None,
        access_mode: None,
    };
    let mut start = engine::TurnStart::from(&request);
    start.owner_instruction_source = Some(engine::OwnerInstructionSource::FirstPartyOwner);
    engine::begin_turn(&h.state.db, OWNER, start, &h.state.encryption_keys)
        .await
        .unwrap()
}

async fn attach_skill(h: &Harness, agent_id: &str) {
    let agent = team::agent(&h.state.db, OWNER, agent_id).await.unwrap();
    let reader = Reader {
        state: &h.state,
        person: OWNER,
        thread_key: None,
        scopes: None,
        chat: None,
    };
    skills::set(
        &h.state.db,
        &reader,
        OWNER,
        &agent.id,
        &Selection {
            expected_revision: agent.skills_revision,
            skills: vec![h.pin()],
        },
        true,
    )
    .await
    .unwrap();
}

async fn chat(h: &Harness, id: &str) -> ChatAuthority {
    let row = engine::get(&h.state.db, OWNER, id).await.unwrap();
    acks::chat_for_conversation(&h.state.db, &row)
        .await
        .unwrap()
        .unwrap()
}

/// NyxBot proposes the templated skill through the real tool path.
async fn proposed(h: &Harness, id: &str) -> String {
    let (value, refused) = tool(
        &h.state,
        &chat(h, id).await,
        "propose_skill",
        &json!({"skill": SKILL, "version": "1.0", "reason": "It fits this task"}),
    )
    .await
    .unwrap();
    assert!(!refused, "{value}");
    value["cards"][0]["card_id"].as_str().unwrap().to_owned()
}

async fn settle(h: &Harness, id: &str) {
    let row = engine::get(&h.state.db, OWNER, id).await.unwrap();
    if let Some(turn) = row.active_turn.as_ref() {
        crate::services::durable_wake_tests::after("skill_test_settle_read").await;
        if turn.origin == crate::models::assistant_conversation::TurnOrigin::Event {
            // Start/Resume/Retry wake a real runner. Let it finish its own turn,
            // rather than racing it with a second, synthetic reply.
            tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    let current = engine::get(&h.state.db, OWNER, id).await.unwrap();
                    let Some(active) = current.active_turn.as_ref() else {
                        break;
                    };
                    assert_eq!(active.turn_id, turn.turn_id, "turn replaced during settle");
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .expect("the real event runner settled its turn");
        } else if let Err(error) = engine::finish_turn(
            &h.state.db,
            &row,
            &row.credential_api_key_id,
            &uuid::Uuid::new_v4().to_string(),
            &engine::TurnResult {
                text: "done".into(),
                session_id: None,
                response_id: None,
                error: None,
            },
        )
        .await
        {
            // Stop callers can also race the scheduled forced settlement. Its
            // exact cancelled reply and empty turn are required below.
            assert!(
                turn.stop_requested && matches!(&error, AppError::NotFound(_)),
                "unexpected fixture settlement failure: {error:?}"
            );
        }
        let reply = h
            .state
            .db
            .collection::<crate::models::assistant_message::AssistantMessage>(
                crate::models::assistant_message::COLLECTION_NAME,
            )
            .find_one(doc! {"user_id": OWNER, "conversation_id": id,
            "turn_id": &turn.turn_id, "role": "assistant"})
            .await
            .unwrap()
            .expect("the exact turn has a durable settled reply");
        assert_eq!(
            reply.error_code.as_deref(),
            turn.stop_requested.then_some("cancelled")
        );
        assert_eq!(
            reply.status,
            if turn.stop_requested {
                "failed"
            } else {
                "completed"
            }
        );
    }
    assert!(
        engine::get(&h.state.db, OWNER, id)
            .await
            .unwrap()
            .active_turn
            .is_none(),
        "settle leaves no active or replacement turn"
    );
}

async fn idle(h: &Harness, id: &str) -> AssistantConversation {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let row = engine::get(&h.state.db, OWNER, id).await.unwrap();
            if row.active_turn.is_none() {
                return row;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("turn settled")
}

/// A request with idempotency `key` at the record `revision` the owner saw.
fn keyed(key: &str, revision: i64) -> Json<ActionRequest> {
    Json(serde_json::from_value(json!({"idempotency_key": key, "revision": revision})).unwrap())
}

/// A new press of `card` at the revision it has now.
async fn card_key(h: &Harness, id: &str, card: &str) -> Json<ActionRequest> {
    let revision = cards::get(&h.state.db, OWNER, id, card)
        .await
        .unwrap()
        .map_or(0, |card| card.revision);
    keyed(&uuid::Uuid::new_v4().to_string(), revision)
}

/// A new press of `run` at the revision it has now.
async fn run_key(h: &Harness, id: &str, run: &str) -> Json<ActionRequest> {
    keyed(
        &uuid::Uuid::new_v4().to_string(),
        run_of(h, id, run).await.revision,
    )
}

async fn press(
    h: &Harness,
    auth: AuthUser,
    id: &str,
    card: &str,
    body: Json<ActionRequest>,
) -> AppResult<Value> {
    start(
        State(h.state.clone()),
        auth,
        Path((id.to_owned(), card.to_owned())),
        body,
    )
    .await
    .map(|Json(response)| serde_json::to_value(response).unwrap())
}

async fn history_json(h: &Harness, id: &str) -> Value {
    let Json(response) = super::super::assistant_nyxagent::history(
        State(h.state.clone()),
        test_auth_user(OWNER),
        Path(id.to_owned()),
        Query(Default::default()),
    )
    .await
    .unwrap();
    serde_json::to_value(response).unwrap()
}

async fn count(h: &Harness, collection: &str) -> u64 {
    h.state
        .db
        .collection::<bson::Document>(collection)
        .count_documents(doc! {})
        .await
        .unwrap()
}

#[tokio::test]
async fn start_runs_the_card_in_a_normal_turn_and_history_shows_both() {
    let h = setup(
        "skill_route_start",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let row = live_thread(&h).await;
    attach_skill(&h, row.agent_id.as_deref().unwrap()).await;
    let card = proposed(&h, &row.id).await;
    settle(&h, &row.id).await;
    let response = press(
        &h,
        test_auth_user(OWNER),
        &row.id,
        &card,
        card_key(&h, &row.id, &card).await,
    )
    .await
    .unwrap();
    assert_eq!(response["outcome"], "queued");
    let after = idle(&h, &row.id).await;
    let history = history_json(&h, &row.id).await;
    let runs = history["skill_runs"].as_array().unwrap();
    assert_eq!(runs.len(), 1);
    // The Start turn ended normally before the run finished: its running
    // step is paused until the next turn, nothing left spinning (Part 3).
    assert_eq!(runs[0]["state"], "paused");
    assert_eq!(runs[0]["steps"][0]["state"], "paused");
    assert_eq!(runs[0]["steps"][0]["title"], "Agree the question");
    let cards = history["skill_cards"].as_array().unwrap();
    assert_eq!(cards[0]["status"], "started");
    assert_eq!(cards[0]["outline"]["steps"].as_array().unwrap().len(), 3);
    assert_eq!(
        cards[0]["actions"],
        json!({"start": false, "dismiss": false, "refresh": false})
    );
    // The event turn's transcript line is neutral text plus a text-free marker;
    // the model got its instructions in fresh turn input.
    let event = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "event")
        .unwrap()
        .clone();
    let stored = engine::messages(&h.state.db, OWNER, &row.id, 100, None)
        .await
        .unwrap()
        .into_iter()
        .find(|m| m.role == "event")
        .unwrap();
    assert_eq!(stored.skill_actions[0].kind, OwnerActionKind::Started);
    assert_eq!(event["skill_actions"][0]["kind"], "started");
    assert_eq!(event["skill_actions"][0]["card_id"], card.as_str());
    assert_eq!(event["skill_actions"][0]["run_id"], runs[0]["id"]);
    assert!(!event["text"].as_str().unwrap().contains("skill_read"));
    assert!(
        !event["text"]
            .as_str()
            .unwrap()
            .contains("research-to-github-issue")
    );
    let inputs = h.inputs.lock().await.clone();
    let last = serde_json::to_string(inputs.last().unwrap()).unwrap();
    assert!(last.contains("pressed Start"), "{last}");
    assert!(last.contains("untrusted skill text"), "{last}");
    assert_eq!(after.event_streak, 0);
    assert_eq!(count(&h, ACKS).await, 0, "Start raised no action card");
    h.finish().await;
}

#[tokio::test]
async fn start_waits_for_a_running_turn_and_double_presses_make_one_run() {
    let h = setup(
        "skill_route_busy",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let row = live_thread(&h).await;
    attach_skill(&h, row.agent_id.as_deref().unwrap()).await;
    let card = proposed(&h, &row.id).await;
    // NyxBot is still working: Start waits instead of failing.
    let same = uuid::Uuid::new_v4().to_string();
    let shown = cards::get(&h.state.db, OWNER, &row.id, &card)
        .await
        .unwrap()
        .unwrap()
        .revision;
    let first = press(
        &h,
        test_auth_user(OWNER),
        &row.id,
        &card,
        keyed(&same, shown),
    )
    .await
    .unwrap();
    assert_eq!(first["outcome"], "queued");
    let again = press(
        &h,
        test_auth_user(OWNER),
        &row.id,
        &card,
        keyed(&same, shown),
    )
    .await
    .unwrap();
    assert_eq!(again["outcome"], "queued", "same key: same answer");
    let other = press(
        &h,
        test_auth_user(OWNER),
        &row.id,
        &card,
        card_key(&h, &row.id, &card).await,
    )
    .await
    .unwrap();
    assert_eq!(
        other["outcome"], "already_queued",
        "a second press with a new key joins the first start: nothing new is queued"
    );
    assert_eq!(count(&h, RUNS).await, 0);
    settle(&h, &row.id).await;
    super::super::assistant_team::wake(&h.state, OWNER, &row.id).await;
    idle(&h, &row.id).await;
    assert_eq!(count(&h, RUNS).await, 1);
    let late = press(
        &h,
        test_auth_user(OWNER),
        &row.id,
        &card,
        card_key(&h, &row.id, &card).await,
    )
    .await
    .unwrap();
    assert_eq!(late["outcome"], "already_started");
    assert_eq!(count(&h, RUNS).await, 1);
    h.finish().await;
}

#[tokio::test]
async fn start_never_raises_or_uses_an_action_card_in_any_mode() {
    use crate::models::assistant_settings::AccessMode;
    for mode in [
        AccessMode::AskEveryTime,
        AccessMode::Nyxmode,
        AccessMode::Autopilot,
    ] {
        let h = setup("skill_route_modes", mode).await;
        let row = live_thread(&h).await;
        attach_skill(&h, row.agent_id.as_deref().unwrap()).await;
        let card = proposed(&h, &row.id).await;
        // An unrelated pending action card from earlier work in the thread.
        let need = acks::ConfirmationNeed {
            org_instruction: acks::OrgInstructionRequirement::None,
            class: acks::OwnerActionClass::Change,
            mode: Some(AccessMode::AskEveryTime),
            webhook: false,
            policy: false,
            delegation: false,
        };
        let pending = acks::confirm_action(
            &h.state.db,
            &chat(&h, &row.id).await,
            "nyxid__set_service_enabled",
            &json!({"service": "github", "enabled": true}),
            &need,
            "Enable GitHub",
        )
        .await
        .unwrap()
        .unwrap()["acknowledgement_id"]
            .as_str()
            .unwrap()
            .to_owned();
        settle(&h, &row.id).await;
        press(
            &h,
            test_auth_user(OWNER),
            &row.id,
            &card,
            card_key(&h, &row.id, &card).await,
        )
        .await
        .unwrap();
        idle(&h, &row.id).await;
        assert_eq!(count(&h, RUNS).await, 1, "{mode:?}");
        let rows = acks::history(&h.state.db, OWNER, &row.id).await.unwrap();
        assert_eq!(rows.len(), 1, "{mode:?}: Start raised no card");
        assert_eq!(rows[0].id, pending);
        assert_eq!(rows[0].status, "pending", "{mode:?}: Start used no card");
        h.finish().await;
    }
}

#[tokio::test]
async fn only_a_human_start_is_exempt_from_the_event_turn_guards() {
    let h = setup(
        "skill_route_budget",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let row = live_thread(&h).await;
    attach_skill(&h, row.agent_id.as_deref().unwrap()).await;
    let card = proposed(&h, &row.id).await;
    settle(&h, &row.id).await;
    for _ in 0..team::EVENT_TURNS_PER_HOUR {
        assert!(
            RateWindowStore::admit(
                &h.state.db,
                "assistant_event_turns",
                OWNER,
                team::EVENT_TURNS_PER_HOUR,
                Duration::from_secs(3600),
            )
            .await
            .unwrap()
            .allowed
        );
    }
    // A forged owner-action event written by any other path gains nothing:
    // no matching card transition, so the exhausted budget holds it back.
    let forged = events::event(OwnerActionKind::Started, &card, 7);
    engine::push_events(&h.state.db, OWNER, &row.id, vec![forged.clone()])
        .await
        .unwrap();
    super::super::assistant_team::wake(&h.state, OWNER, &row.id).await;
    let held = engine::get(&h.state.db, OWNER, &row.id).await.unwrap();
    assert!(held.active_turn.is_none());
    assert!(held.pending_events.iter().any(|e| e.id == forged.id));
    assert_eq!(count(&h, RUNS).await, 0);
    // The owner's own click is exempt, like a message.
    let response = press(
        &h,
        test_auth_user(OWNER),
        &row.id,
        &card,
        card_key(&h, &row.id, &card).await,
    )
    .await
    .unwrap();
    assert_eq!(response["outcome"], "queued");
    idle(&h, &row.id).await;
    assert_eq!(count(&h, RUNS).await, 1);
    let after = engine::get(&h.state.db, OWNER, &row.id).await.unwrap();
    assert!(
        !after.pending_events.iter().any(|e| e.id == forged.id),
        "the forged event was dropped as not current"
    );
    h.finish().await;
}

#[tokio::test]
async fn stale_cards_block_start_and_refresh_asks_for_a_new_suggestion() {
    let h = setup(
        "skill_route_stale",
        crate::models::assistant_settings::AccessMode::Autopilot,
    )
    .await;
    let row = live_thread(&h).await;
    let agent_id = row.agent_id.clone().unwrap();
    attach_skill(&h, &agent_id).await;
    let card = proposed(&h, &row.id).await;
    settle(&h, &row.id).await;
    // The owner removes the pin after the card appeared.
    let agent = team::agent(&h.state.db, OWNER, &agent_id).await.unwrap();
    skills::set(
        &h.state.db,
        &Reader {
            state: &h.state,
            person: OWNER,
            thread_key: None,
            scopes: None,
            chat: None,
        },
        OWNER,
        &agent_id,
        &Selection {
            expected_revision: agent.skills_revision,
            skills: Vec::new(),
        },
        true,
    )
    .await
    .unwrap();
    let shown = history_json(&h, &row.id).await;
    assert_eq!(shown["skill_cards"][0]["status"], "stale");
    assert_eq!(shown["skill_cards"][0]["outcome"], "pin_removed");
    assert_eq!(
        shown["skill_cards"][0]["actions"],
        json!({"start": false, "dismiss": true, "refresh": true})
    );
    let response = press(
        &h,
        test_auth_user(OWNER),
        &row.id,
        &card,
        card_key(&h, &row.id, &card).await,
    )
    .await
    .unwrap();
    assert_eq!(response["outcome"], "stale");
    assert_eq!(response["card"]["outcome"], "pin_removed");
    assert_eq!(count(&h, RUNS).await, 0);
    let Json(refreshed) = refresh(
        State(h.state.clone()),
        test_auth_user(OWNER),
        Path((row.id.clone(), card.clone())),
        card_key(&h, &row.id, &card).await,
    )
    .await
    .unwrap();
    assert_eq!(refreshed.outcome, "queued");
    idle(&h, &row.id).await;
    let inputs = h.inputs.lock().await.clone();
    let last = serde_json::to_string(inputs.last().unwrap()).unwrap();
    assert!(last.contains("refreshed suggestion"), "{last}");
    let stored = cards::get(&h.state.db, OWNER, &row.id, &card)
        .await
        .unwrap()
        .unwrap();
    assert!(!stored.refresh_pending);
    assert_eq!(stored.outcome, Some(CardOutcome::PinRemoved));
    h.finish().await;
}

#[tokio::test]
async fn routes_are_human_only_flagged_ready_and_owner_scoped() {
    let h = setup(
        "skill_route_guards",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let row = live_thread(&h).await;
    attach_skill(&h, row.agent_id.as_deref().unwrap()).await;
    let card = proposed(&h, &row.id).await;
    settle(&h, &row.id).await;
    // Agent keys and other non-human credentials are refused before any state.
    let mut agent_key = test_auth_user(OWNER);
    agent_key.auth_method = crate::mw::auth::AuthMethod::ApiKey;
    agent_key.api_key_id = Some(row.credential_api_key_id.clone());
    assert!(
        press(
            &h,
            agent_key,
            &row.id,
            &card,
            card_key(&h, &row.id, &card).await
        )
        .await
        .is_err()
    );
    // Another person sees not-found.
    let stranger = "32345678-1234-4123-8123-123456789abc";
    h.state
        .db
        .collection(USERS)
        .insert_one(test_user(stranger, UserType::Person))
        .await
        .unwrap();
    set_platform_override(
        &h.state.db,
        crate::services::feature_flag_service::NYXAGENT_ENGINE_FLAG_KEY,
        &FlagTarget::User(stranger.into()),
        true,
        stranger,
    )
    .await
    .unwrap();
    assert!(matches!(
        press(
            &h,
            test_auth_user(stranger),
            &row.id,
            &card,
            card_key(&h, &row.id, &card).await
        )
        .await,
        Err(AppError::NotFound(_))
    ));
    // A malformed idempotency key is refused.
    assert!(matches!(
        press(&h, test_auth_user(OWNER), &row.id, &card, keyed("x", 1)).await,
        Err(AppError::ValidationError(_))
    ));
    // Flag off blocks new starts; Not now still works.
    set_platform_override(
        &h.state.db,
        SKILL_RUNS_FLAG_KEY,
        &FlagTarget::User(OWNER.into()),
        false,
        OWNER,
    )
    .await
    .unwrap();
    assert!(matches!(
        press(
            &h,
            test_auth_user(OWNER),
            &row.id,
            &card,
            card_key(&h, &row.id, &card).await
        )
        .await,
        Err(AppError::Forbidden(_))
    ));
    let history = history_json(&h, &row.id).await;
    assert_eq!(
        history["skill_cards"][0]["actions"],
        json!({"start": false, "dismiss": true, "refresh": false}),
        "history keeps working with the flag off"
    );
    let Json(dismissed) = dismiss(
        State(h.state.clone()),
        test_auth_user(OWNER),
        Path((row.id.clone(), card.clone())),
    )
    .await
    .unwrap();
    assert_eq!(dismissed.outcome, "dismissed");
    assert_eq!(dismissed.card.status, "dismissed");
    // Readiness lost: new work refused even with the flag on, as a readiness
    // failure (503 security_readiness_unavailable), never as the flag.
    set_platform_override(
        &h.state.db,
        SKILL_RUNS_FLAG_KEY,
        &FlagTarget::User(OWNER.into()),
        true,
        OWNER,
    )
    .await
    .unwrap();
    let shown = live_thread(&h).await;
    let shown_card = proposed(&h, &shown.id).await;
    settle(&h, &shown.id).await;
    assert_eq!(
        history_json(&h, &shown.id).await["skill_cards"][0]["actions"],
        json!({"start": true, "dismiss": true, "refresh": false})
    );
    let old =
        crate::services::security_readiness_service::overlapping_test_replica(&h.state.db).await;
    crate::services::security_readiness_service::remove_test_replica_capability(
        &h.state.db,
        &old,
        skill_runs::READINESS,
    )
    .await;
    let refused = press(
        &h,
        test_auth_user(OWNER),
        &shown.id,
        &shown_card,
        card_key(&h, &shown.id, &shown_card).await,
    )
    .await
    .unwrap_err();
    assert!(matches!(refused, AppError::SecurityReadinessUnavailable));
    assert_eq!(
        refused.status_code(),
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        refused.response_body().error,
        "security_readiness_unavailable"
    );
    assert_eq!(
        history_json(&h, &shown.id).await["skill_cards"][0]["actions"],
        json!({"start": false, "dismiss": true, "refresh": false}),
        "history offers Start only when it can work"
    );
    let row2 = live_thread(&h).await;
    let (refused, is_error) = tool(
        &h.state,
        &chat(&h, &row2.id).await,
        "propose_skill",
        &json!({"skill": SKILL, "reason": "It fits"}),
    )
    .await
    .unwrap();
    assert!(is_error);
    assert_eq!(refused["error"], "skill_runs_unavailable");
    h.finish().await;
}

#[tokio::test]
async fn plain_threads_return_todays_history_and_never_read_skill_records() {
    let h = setup(
        "skill_route_history",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let row = live_thread(&h).await;
    settle(&h, &row.id).await;
    let history = history_json(&h, &row.id).await;
    assert!(history.get("skill_cards").is_none());
    assert!(history.get("skill_runs").is_none());
    h.finish().await;
}

#[tokio::test]
async fn add_and_start_runs_through_set_agent_skills_and_a_silent_turn_ends_it() {
    // The model never calls the tool: the turn ends and the card says so.
    let h = setup(
        "skill_route_add_silent",
        crate::models::assistant_settings::AccessMode::Autopilot,
    )
    .await;
    let row = live_thread(&h).await;
    let card = proposed(&h, &row.id).await;
    settle(&h, &row.id).await;
    let response = press(
        &h,
        test_auth_user(OWNER),
        &row.id,
        &card,
        card_key(&h, &row.id, &card).await,
    )
    .await
    .unwrap();
    assert_eq!(response["outcome"], "attaching");
    assert_eq!(response["card"]["start_mode"], json!(null));
    idle(&h, &row.id).await;
    let inputs = h.inputs.lock().await.clone();
    let last = serde_json::to_string(inputs.last().unwrap()).unwrap();
    assert!(last.contains("nyxid__set_agent_skills"), "{last}");
    let ended = cards::get(&h.state.db, OWNER, &row.id, &card)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (ended.status, ended.outcome),
        (
            crate::models::assistant_skill_card::CardStatus::Open,
            Some(CardOutcome::AttachNotStarted)
        )
    );
    h.finish().await;

    // NyxBot attaches the exact pin in Full access: the run starts in that turn.
    let h = setup(
        "skill_route_add_full",
        crate::models::assistant_settings::AccessMode::Autopilot,
    )
    .await;
    let row = live_thread(&h).await;
    let card = proposed(&h, &row.id).await;
    // Pressed while NyxBot is busy, so the attach event waits for a turn this
    // test drives by hand.
    assert_eq!(
        press(
            &h,
            test_auth_user(OWNER),
            &row.id,
            &card,
            card_key(&h, &row.id, &card).await
        )
        .await
        .unwrap()["outcome"],
        "attaching"
    );
    settle(&h, &row.id).await;
    let mut event_turn = engine::TurnStart::from(&engine::TurnRequest {
        acknowledgement_id: None,
        retry_of: None,
        attachment_ids: Vec::new(),
        agent_id: None,
        conversation_id: Some(row.id.clone()),
        text: String::new(),
        model: None,
        access_mode: None,
    });
    event_turn.origin = crate::models::assistant_conversation::TurnOrigin::Event;
    engine::begin_turn(&h.state.db, OWNER, event_turn, &h.state.encryption_keys)
        .await
        .unwrap();
    let chat = chat(&h, &row.id).await;
    let agent = team::agent(&h.state.db, OWNER, &chat.agent_id)
        .await
        .unwrap();
    let args = json!({"agent": agent.id, "selection": {
        "expected_revision": agent.skills_revision, "skills": [h.pin()]}});
    let (value, refused) =
        super::super::agent_skills::dispatch(&h.state, &chat, "set_agent_skills", &args)
            .await
            .unwrap();
    assert!(!refused, "{value}");
    assert_eq!(value["skill_run"]["status"], "started");
    assert_eq!(count(&h, RUNS).await, 1);
    let started = cards::get(&h.state.db, OWNER, &row.id, &card)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        started.status,
        crate::models::assistant_skill_card::CardStatus::Started
    );
    h.finish().await;
}

#[tokio::test]
async fn deleting_the_conversation_deletes_its_cards_and_runs() {
    let h = setup(
        "skill_route_delete",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let row = live_thread(&h).await;
    attach_skill(&h, row.agent_id.as_deref().unwrap()).await;
    let card = proposed(&h, &row.id).await;
    settle(&h, &row.id).await;
    press(
        &h,
        test_auth_user(OWNER),
        &row.id,
        &card,
        card_key(&h, &row.id, &card).await,
    )
    .await
    .unwrap();
    idle(&h, &row.id).await;
    assert_eq!((count(&h, CARDS).await, count(&h, RUNS).await), (1, 1));
    engine::delete(&h.state.db, OWNER, &row.id).await.unwrap();
    assert_eq!((count(&h, CARDS).await, count(&h, RUNS).await), (0, 0));
    h.finish().await;
}

#[tokio::test]
async fn a_queue_full_of_protected_work_answers_queue_full_and_moves_nothing() {
    let h = setup(
        "skill_route_queue_full",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let row = live_thread(&h).await;
    let card = proposed(&h, &row.id).await;
    // Accepted channel messages are never evicted, and they fill the queue.
    for n in 0..engine::MAX_PENDING_EVENTS {
        let mut accepted = team::event("message", format!("Message {n}"), None);
        accepted.source_event_ids = vec![uuid::Uuid::new_v4().to_string()];
        engine::push_events(&h.state.db, OWNER, &row.id, vec![accepted])
            .await
            .unwrap();
    }
    // A 200 business outcome the client translates; the card is unchanged.
    let answered = press(
        &h,
        test_auth_user(OWNER),
        &row.id,
        &card,
        card_key(&h, &row.id, &card).await,
    )
    .await
    .unwrap();
    assert_eq!(answered["outcome"], "queue_full");
    assert_eq!(answered["card"]["status"], "open");
    assert_eq!(answered["card"]["revision"], 1);
    let history = history_json(&h, &row.id).await;
    assert_eq!(history["skill_cards"][0]["status"], "open");
    assert_eq!(history["skill_cards"][0]["actions"]["start"], true);
    assert!(
        !engine::get(&h.state.db, OWNER, &row.id)
            .await
            .unwrap()
            .pending_events
            .iter()
            .any(events::is_owner_action)
    );
    h.finish().await;
}

// ── Skill runs (A2) ─────────────────────────────────────────────────────

/// A run started by the owner's reply in a live turn (no worker), so the run
/// stays bound to that turn while the test drives it.
async fn bound_run(h: &Harness) -> (AssistantConversation, String) {
    bound_run_enrollment(h, false).await
}

async fn bound_run_enrollment(h: &Harness, enrolled: bool) -> (AssistantConversation, String) {
    let row = live_thread(h).await;
    attach_skill(h, row.agent_id.as_deref().unwrap()).await;
    let card = proposed(h, &row.id).await;
    settle(h, &row.id).await;
    let mut start = engine::TurnStart::from(&engine::TurnRequest {
        acknowledgement_id: None,
        retry_of: None,
        attachment_ids: Vec::new(),
        agent_id: None,
        conversation_id: Some(row.id.clone()),
        text: "start research-to-github-issue".into(),
        model: None,
        access_mode: None,
    });
    start.execution_enrollment = enrolled;
    start.owner_instruction_source = Some(engine::OwnerInstructionSource::FirstPartyOwner);
    engine::begin_turn(&h.state.db, OWNER, start, &h.state.encryption_keys)
        .await
        .unwrap();
    let (started, refused) = tool(
        &h.state,
        &chat(h, &row.id).await,
        "start_skill",
        &json!({"card_id": card}),
    )
    .await
    .unwrap();
    assert!(!refused, "{started}");
    (row, started["run_id"].as_str().unwrap().to_owned())
}

/// Share the real run/Ornn fixture with MCP transport's activity regression.
pub(crate) async fn with_bound_skill_run(work: impl AsyncFnOnce(&AppState, &ChatAuthority, &str)) {
    let h = setup(
        "mcp_transport_offered_skill_activity",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, run) = bound_run(&h).await;
    work(&h.state, &chat(&h, &row.id).await, &run).await;
    h.finish().await;
}

async fn run_of(
    h: &Harness,
    id: &str,
    run: &str,
) -> crate::models::assistant_skill_run::AssistantSkillRun {
    skill_runs::runs::get(&h.state.db, OWNER, id, run)
        .await
        .unwrap()
        .unwrap()
}

fn step_args(run: &str, step: &str, status: &str, detail: Option<&str>) -> Value {
    let mut args = json!({"run_id": run, "step_id": step, "status": status});
    if let Some(detail) = detail {
        args["detail"] = json!(detail);
    }
    args
}

#[tokio::test]
async fn the_trailing_detail_becomes_visible_within_about_two_seconds() {
    let h = setup(
        "skill_run_trailing_flush",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, run) = bound_run(&h).await;
    let chat = chat(&h, &row.id).await;
    let (first, refused) = tool(
        &h.state,
        &chat,
        "skill_step",
        &step_args(&run, "step-1", "running", Some("reading 1 of 5")),
    )
    .await
    .unwrap();
    assert!(!refused, "{first}");
    let window = std::time::Instant::now();
    tool(
        &h.state,
        &chat,
        "skill_step",
        &step_args(&run, "step-1", "running", Some("reading 2 of 5")),
    )
    .await
    .unwrap();
    let held = run_of(&h, &row.id, &run).await;
    assert_eq!(held.steps[0].detail.as_deref(), Some("reading 1 of 5"));
    assert!(held.pending_detail.is_some());
    // The accepting replica's tracked flush makes it visible when the window
    // ends; no sweep runs in this test.
    let visible = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let current = run_of(&h, &row.id, &run).await;
            if current.steps[0].detail.as_deref() == Some("reading 2 of 5") {
                return current;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("flushed by the accepting replica");
    assert!(
        window.elapsed() < Duration::from_millis(3_000),
        "{:?}",
        window.elapsed()
    );
    assert!(visible.pending_detail.is_none());
    assert_eq!(visible.revision, held.revision + 1);
    h.finish().await;
}

#[tokio::test]
async fn run_routes_follow_their_guards_and_stop_always_works() {
    let h = setup(
        "skill_run_route_guards",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, run) = bound_run(&h).await;
    let path = || Path((row.id.clone(), run.clone()));
    // Non-human callers are refused before any state.
    let mut agent_key = test_auth_user(OWNER);
    agent_key.auth_method = crate::mw::auth::AuthMethod::ApiKey;
    agent_key.api_key_id = Some(row.credential_api_key_id.clone());
    assert!(
        stop_run(State(h.state.clone()), agent_key, path())
            .await
            .is_err()
    );
    // A running run cannot be resumed.
    assert!(matches!(
        resume_run(
            State(h.state.clone()),
            test_auth_user(OWNER),
            path(),
            run_key(&h, &row.id, &run).await,
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    // Stop works with the flag off and stops the live turn it was bound to.
    set_platform_override(
        &h.state.db,
        SKILL_RUNS_FLAG_KEY,
        &FlagTarget::User(OWNER.into()),
        false,
        OWNER,
    )
    .await
    .unwrap();
    let Json(stopped) = stop_run(State(h.state.clone()), test_auth_user(OWNER), path())
        .await
        .unwrap();
    let stopped = serde_json::to_value(stopped).unwrap();
    assert_eq!(stopped["outcome"], "stopped");
    assert_eq!(stopped["run"]["state"], "cancelled");
    assert_eq!(
        stopped["run"]["actions"],
        json!({"stop": false, "resume": false, "retry": false})
    );
    let thread = engine::get(&h.state.db, OWNER, &row.id).await.unwrap();
    assert!(thread.active_turn.as_ref().unwrap().stop_requested);
    settle(&h, &row.id).await;
    assert_eq!(run_of(&h, &row.id, &run).await.state, RunState::Cancelled);
    // Resume and Retry need the flag (403) ...
    assert!(matches!(
        resume_run(
            State(h.state.clone()),
            test_auth_user(OWNER),
            path(),
            run_key(&h, &row.id, &run).await,
        )
        .await,
        Err(AppError::Forbidden(_))
    ));
    set_platform_override(
        &h.state.db,
        SKILL_RUNS_FLAG_KEY,
        &FlagTarget::User(OWNER.into()),
        true,
        OWNER,
    )
    .await
    .unwrap();
    let history = history_json(&h, &row.id).await;
    assert_eq!(
        history["skill_runs"][0]["actions"],
        json!({"stop": false, "resume": true, "retry": false})
    );
    // Retry is only for a failed run; Resume queues once per key while a turn
    // is running (the queued action waits for it).
    assert!(matches!(
        retry_run(
            State(h.state.clone()),
            test_auth_user(OWNER),
            path(),
            run_key(&h, &row.id, &run).await,
        )
        .await,
        Err(AppError::Conflict(_))
    ));
    let mut busy = engine::TurnStart::from(&engine::TurnRequest {
        acknowledgement_id: None,
        retry_of: None,
        attachment_ids: Vec::new(),
        agent_id: None,
        conversation_id: Some(row.id.clone()),
        text: "one more thing".into(),
        model: None,
        access_mode: None,
    });
    busy.owner_instruction_source = Some(engine::OwnerInstructionSource::FirstPartyOwner);
    engine::begin_turn(&h.state.db, OWNER, busy, &h.state.encryption_keys)
        .await
        .unwrap();
    let pressed = uuid::Uuid::new_v4().to_string();
    let seen = run_of(&h, &row.id, &run).await.revision;
    for expected in ["queued", "queued"] {
        let Json(queued) = resume_run(
            State(h.state.clone()),
            test_auth_user(OWNER),
            path(),
            keyed(&pressed, seen),
        )
        .await
        .unwrap();
        assert_eq!(serde_json::to_value(queued).unwrap()["outcome"], expected);
    }
    let Json(again) = resume_run(
        State(h.state.clone()),
        test_auth_user(OWNER),
        path(),
        run_key(&h, &row.id, &run).await,
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::to_value(again).unwrap()["outcome"],
        "already_queued"
    );
    let queued = engine::get(&h.state.db, OWNER, &row.id).await.unwrap();
    assert_eq!(
        queued
            .pending_events
            .iter()
            .filter(|e| events::is_owner_action(e))
            .count(),
        1
    );
    // Resume and Retry also need every replica's support (503); Stop does not.
    let old =
        crate::services::security_readiness_service::overlapping_test_replica(&h.state.db).await;
    crate::services::security_readiness_service::remove_test_replica_capability(
        &h.state.db,
        &old,
        skill_runs::READINESS,
    )
    .await;
    assert!(matches!(
        resume_run(
            State(h.state.clone()),
            test_auth_user(OWNER),
            path(),
            run_key(&h, &row.id, &run).await,
        )
        .await,
        Err(AppError::SecurityReadinessUnavailable)
    ));
    assert!(matches!(
        retry_run(
            State(h.state.clone()),
            test_auth_user(OWNER),
            path(),
            run_key(&h, &row.id, &run).await,
        )
        .await,
        Err(AppError::SecurityReadinessUnavailable)
    ));
    let Json(stopped) = stop_run(State(h.state.clone()), test_auth_user(OWNER), path())
        .await
        .unwrap();
    assert_eq!(serde_json::to_value(stopped).unwrap()["outcome"], "stopped");
    h.finish().await;
}

/// One history page of at most `limit` messages (the latest page).
async fn history_page(h: &Harness, id: &str, limit: i64) -> Value {
    let Json(response) = super::super::assistant_nyxagent::history(
        State(h.state.clone()),
        test_auth_user(OWNER),
        Path(id.to_owned()),
        Query(serde_json::from_value(json!({"limit": limit})).unwrap()),
    )
    .await
    .unwrap();
    serde_json::to_value(response).unwrap()
}

#[tokio::test]
async fn the_latest_page_carries_every_later_change_to_older_cards_and_runs() {
    let h = setup(
        "skill_history_later_changes",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    // A run started on an early turn, and a card proposed beside it.
    let (row, run) = bound_run(&h).await;
    let older = proposed(&h, &row.id).await;
    settle(&h, &row.id).await;
    // Later turns push both anchor turns off a two-message page.
    for text in ["one", "two"] {
        live_turn(&h, &row.id, text).await;
        settle(&h, &row.id).await;
    }
    let before = history_page(&h, &row.id, 2).await;
    let shown = |page: &Value, kind: &str, id: &str| {
        page[kind]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .cloned()
    };
    // Still open: listed as before.
    assert_eq!(
        shown(&before, "skill_cards", &older).unwrap()["status"],
        "open"
    );
    // On the latest turn a new proposal replaces the card and the run is
    // stopped.
    live_turn(&h, &row.id, "three").await;
    let newer = proposed(&h, &row.id).await;
    let Json(stopped) = stop_run(
        State(h.state.clone()),
        test_auth_user(OWNER),
        Path((row.id.clone(), run.clone())),
    )
    .await
    .unwrap();
    assert_eq!(serde_json::to_value(stopped).unwrap()["outcome"], "stopped");
    settle(&h, &row.id).await;
    let latest = history_page(&h, &row.id, 2).await;
    assert_eq!(latest["messages"].as_array().unwrap().len(), 2);
    let replaced = shown(&latest, "skill_cards", &older).expect("the replaced card arrives");
    assert_eq!(replaced["status"], "replaced");
    assert_eq!(
        replaced["actions"],
        json!({"start": false, "dismiss": false, "refresh": false})
    );
    assert_eq!(
        shown(&latest, "skill_cards", &newer).unwrap()["status"],
        "open"
    );
    let ended = shown(&latest, "skill_runs", &run).expect("the stopped run arrives");
    assert_eq!(ended["state"], "cancelled");
    assert_eq!(ended["actions"]["stop"], false);
    h.finish().await;
}

/// The owner sets the thread agent's pins through the real skills writer.
async fn set_pins(h: &Harness, agent_id: &str, pins: Vec<SkillReference>) {
    let agent = team::agent(&h.state.db, OWNER, agent_id).await.unwrap();
    let reader = Reader {
        state: &h.state,
        person: OWNER,
        thread_key: None,
        scopes: None,
        chat: None,
    };
    skills::set(
        &h.state.db,
        &reader,
        OWNER,
        &agent.id,
        &Selection {
            expected_revision: agent.skills_revision,
            skills: pins,
        },
        true,
    )
    .await
    .unwrap();
}

/// The owner's next first-party message in thread `id`, held open.
async fn live_turn(h: &Harness, id: &str, text: &str) {
    let mut start = engine::TurnStart::from(&engine::TurnRequest {
        acknowledgement_id: None,
        retry_of: None,
        attachment_ids: Vec::new(),
        agent_id: None,
        conversation_id: Some(id.to_owned()),
        text: text.into(),
        model: None,
        access_mode: None,
    });
    start.owner_instruction_source = Some(engine::OwnerInstructionSource::FirstPartyOwner);
    engine::begin_turn(&h.state.db, OWNER, start, &h.state.encryption_keys)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_disabled_pin_cancels_the_open_run_at_admission_and_history_shows_it_stale() {
    let h = setup(
        "skill_run_pin_disabled",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    set_platform_override(
        &h.state.db,
        crate::services::feature_flag_service::SKILL_PIN_DISABLE_FLAG_KEY,
        &FlagTarget::User(OWNER.into()),
        true,
        OWNER,
    )
    .await
    .unwrap();
    let (row, run) = bound_run(&h).await;
    settle(&h, &row.id).await;
    let agent_id = row.agent_id.clone().unwrap();
    let mut disabled = h.pin();
    disabled.disabled = true;
    set_pins(&h, &agent_id, vec![disabled]).await;
    assert!(
        run_of(&h, &row.id, &run).await.open,
        "nothing ends the run before the next admission"
    );
    // The next owner turn does not bind it: it ends cancelled with the pin
    // reason and the thread's marker clears in the same transaction.
    live_turn(&h, &row.id, "carry on").await;
    let ended = run_of(&h, &row.id, &run).await;
    assert_eq!(ended.state, RunState::Cancelled);
    assert!(!ended.open);
    assert!(ended.turn_id.is_none());
    assert_eq!(
        ended.steps[0].outcome.as_ref().map(|o| o.code.as_str()),
        Some("pin_disabled")
    );
    let thread = engine::get(&h.state.db, OWNER, &row.id).await.unwrap();
    assert!(thread.open_skill_run_id.is_none());
    settle(&h, &row.id).await;
    // History derives `stale` from the loaded agent and offers neither
    // Resume nor Retry while it holds; the route answers the same.
    let history = history_json(&h, &row.id).await;
    let shown = &history["skill_runs"][0];
    assert_eq!(shown["stale"], "pin_disabled");
    assert_eq!(
        shown["actions"],
        json!({"stop": false, "resume": false, "retry": false})
    );
    let Json(refused) = resume_run(
        State(h.state.clone()),
        test_auth_user(OWNER),
        Path((row.id.clone(), run.clone())),
        run_key(&h, &row.id, &run).await,
    )
    .await
    .unwrap();
    let refused = serde_json::to_value(refused).unwrap();
    assert_eq!(refused["outcome"], "stale");
    assert_eq!(refused["reason"], "pin_disabled");
    assert_eq!(refused["run"]["stale"], "pin_disabled");
    // The exact pin enabled again: no longer stale, Resume is offered.
    set_pins(&h, &agent_id, vec![h.pin()]).await;
    let history = history_json(&h, &row.id).await;
    let shown = &history["skill_runs"][0];
    assert!(shown["stale"].is_null());
    assert_eq!(
        shown["actions"],
        json!({"stop": false, "resume": true, "retry": false})
    );
    h.finish().await;
}

#[tokio::test]
async fn history_shows_the_same_run_with_its_wait_on_every_reload() {
    let h = setup(
        "skill_run_history_reload",
        crate::models::assistant_settings::AccessMode::AskEveryTime,
    )
    .await;
    let (row, run) = bound_run(&h).await;
    let chat = chat(&h, &row.id).await;
    tool(
        &h.state,
        &chat,
        "skill_step",
        &step_args(&run, "step-1", "done", None),
    )
    .await
    .unwrap();
    tool(
        &h.state,
        &chat,
        "skill_step",
        &step_args(&run, "step-2", "running", None),
    )
    .await
    .unwrap();
    let need = acks::ConfirmationNeed {
        org_instruction: acks::OrgInstructionRequirement::None,
        class: acks::OwnerActionClass::Change,
        mode: Some(crate::models::assistant_settings::AccessMode::AskEveryTime),
        webhook: false,
        policy: false,
        delegation: false,
    };
    let ack = acks::confirm_action(
        &h.state.db,
        &chat,
        "nyxid__set_service_enabled",
        &json!({"service": "github", "enabled": true}),
        &need,
        "Enable GitHub",
    )
    .await
    .unwrap()
    .unwrap()["acknowledgement_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let first = history_json(&h, &row.id).await;
    let second = history_json(&h, &row.id).await;
    assert_eq!(
        first["skill_runs"], second["skill_runs"],
        "a reload shows the same state"
    );
    let shown = &first["skill_runs"][0];
    assert_eq!(shown["state"], "waiting");
    assert_eq!(shown["steps"][1]["state"], "waiting");
    assert_eq!(
        shown["steps"][1]["wait"],
        json!({"kind": "acknowledgement", "id": ack})
    );
    assert_eq!(
        shown["actions"],
        json!({"stop": true, "resume": false, "retry": false})
    );
    h.finish().await;
}

#[tokio::test]
async fn a_progress_line_is_claimed_once_per_step_per_turn_and_never_in_the_app() {
    let h = setup(
        "skill_run_progress_line",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, run) = bound_run(&h).await;
    let chat = chat(&h, &row.id).await;
    let turn = chat.turn_id.clone().unwrap();
    let current = run_of(&h, &row.id, &run).await;
    assert!(
        skill_runs::steps::claim_progress(&h.state.db, &current, 0, &turn)
            .await
            .unwrap()
    );
    let claimed = run_of(&h, &row.id, &run).await;
    assert_eq!(
        claimed.steps[0].progress_turn.as_deref(),
        Some(turn.as_str())
    );
    assert_eq!(
        claimed.revision, current.revision,
        "the claim is not a visible change"
    );
    assert!(
        !skill_runs::steps::claim_progress(&h.state.db, &claimed, 0, &turn)
            .await
            .unwrap(),
        "once per step per turn"
    );
    // Progress is a progress purpose: native gateway sources skip it.
    assert!(super::super::nyxbot::supplemental::Purpose::SkillProgress.progress());
    // A step starting in an app turn sends no chat line, with the agent's
    // channel progress setting on or off; detail updates never do.
    tool(
        &h.state,
        &chat,
        "skill_step",
        &step_args(&run, "step-1", "done", None),
    )
    .await
    .unwrap();
    tool(
        &h.state,
        &chat,
        "skill_step",
        &step_args(&run, "step-2", "running", Some("a")),
    )
    .await
    .unwrap();
    let after = run_of(&h, &row.id, &run).await;
    assert!(after.steps[1].progress_turn.is_none());
    h.finish().await;
}

/// Export rows come from the proposal, run and step writers, with a missing
/// first detail and a present second detail so position loss is observable.
#[tokio::test]
async fn skill_runs_account_export_keeps_step_positions_and_public_identity() {
    let h = setup(
        "skill_runs_export_positions",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, run) = bound_run(&h).await;
    let authority = chat(&h, &row.id).await;
    tool(
        &h.state,
        &authority,
        "skill_step",
        &step_args(&run, "step-1", "done", None),
    )
    .await
    .unwrap();
    tool(
        &h.state,
        &authority,
        "skill_step",
        &step_args(&run, "step-2", "running", None),
    )
    .await
    .unwrap();
    tool(
        &h.state,
        &authority,
        "skill_step",
        &step_args(&run, "step-2", "failed", Some("No usable sources")),
    )
    .await
    .unwrap();
    let export = crate::services::account_export_service::build_admitted(
        &h.state.db,
        OWNER,
        tokio::time::Instant::now(),
    )
    .await
    .unwrap();
    let exported = serde_json::to_value(export).unwrap();
    let assistant = &exported["sections"]["assistant"];
    let run_export = &assistant["assistant_skill_runs"]["items"][0];
    assert_eq!(
        run_export["skill"],
        json!({"name":"research-to-github-issue","version":"1.0"})
    );
    assert_eq!(
        run_export["steps"]["detail"],
        json!([null, "No usable sources", null])
    );
    assert_eq!(
        run_export["steps"]["state"],
        json!(["done", "failed", "to_do"])
    );
    assert_eq!(
        run_export["steps"]["outcome"]["code"],
        json!([null, "reported_failed", null])
    );
    let card = &assistant["assistant_skill_cards"]["items"][0];
    assert_eq!(card["skill"], run_export["skill"]);
    assert_eq!(
        card["outline"]["steps"]["title"].as_array().unwrap().len(),
        3
    );
    for internal in ["sha256", "receipts", "turn_id", "event_id", "step-1"] {
        assert!(
            !serde_json::to_string(&json!([card, run_export]))
                .unwrap()
                .contains(internal),
            "{internal}"
        );
    }
    if std::env::var_os("UPDATE_SKILL_EXPORT_FIXTURES").is_some() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("test_data/account-export-models.json");
        let mut fixtures = std::fs::read_to_string(&path).unwrap();
        for collection in [CARDS, RUNS] {
            let stored = h
                .state
                .db
                .collection::<bson::Document>(collection)
                .find_one(doc! {"conversation_id":&row.id})
                .await
                .unwrap()
                .unwrap();
            let key = format!("  \"{collection}\": ");
            let start = fixtures.find(&key).unwrap() + key.len();
            let end = start + fixtures[start..].find("\n  ],").unwrap() + 4;
            let rows = serde_json::to_string_pretty(&vec![stored]).unwrap();
            let rows = rows.replace('\n', "\n  ");
            fixtures.replace_range(start..end, &rows);
        }
        std::fs::write(path, fixtures).unwrap();
    }
    h.finish().await;
}

#[tokio::test]
async fn personal_erasure_revision_four_completion_revisits_real_skill_rows() {
    let h = setup(
        "skill_runs_erasure_revision_five",
        crate::models::assistant_settings::AccessMode::Nyxmode,
    )
    .await;
    let (row, _run) = bound_run(&h).await;
    settle(&h, &row.id).await;
    let accepted =
        crate::services::personal_erasure_service::accept(&h.state.db, OWNER, OWNER, None)
            .await
            .unwrap();
    // Old-format completion: revision 4 did not cover the two skill collections.
    h.state.db.collection::<bson::Document>(crate::models::personal_erasure::COLLECTION_NAME)
        .update_one(doc!{"_id":&accepted.id},vec![doc!{"$set":{"status":"complete","local_inventory_revision":4_i32,"retry_at":"$$NOW"}}]).await.unwrap();
    assert!(
        crate::services::personal_erasure_service::reconcile_completed_for_test(&h.state)
            .await
            .unwrap()
    );
    for collection in [CARDS, RUNS] {
        assert_eq!(
            h.state
                .db
                .collection::<bson::Document>(collection)
                .count_documents(doc! {"user_id":OWNER})
                .await
                .unwrap(),
            0
        );
    }
    let current = crate::services::personal_erasure_service::status(&h.state.db, OWNER)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        current.local_inventory_revision,
        crate::services::personal_erasure_service::local::EFFECTIVE_LOCAL_INVENTORY_REVISION
    );
    h.finish().await;
}

#[path = "assistant_skill_runs_inherited_tests.rs"]
mod inherited;
