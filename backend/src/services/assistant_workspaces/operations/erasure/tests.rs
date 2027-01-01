use super::*;
use crate::services::{assistant_workspaces as workspaces, personal_erasure_service as personal};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{any, method, path},
};
use workspaces::tests::{WS, client, fixture, login};

const MEMBER: &str = "mem_00000000000000000000000001";
const HEIR: &str = "mem_00000000000000000000000002";
const STATUS: &str = "ers_00000000000000000000000001";
const SEARCH: &str = "/v1/admin/people/workspaces";

async fn setup() -> (MockServer, AppState, Person) {
    let server = MockServer::start().await;
    let (mut state, auth) = fixture(&server.uri()).await;
    state.workspaces.as_mut().unwrap().operator_role = Some("admin".into());
    crate::test_utils::init_test_audit_chain_hmac_key();
    personal::ensure_indexes(&state.db).await.unwrap();
    personal::ensure_workspace_indexes(&state.db).await.unwrap();
    (server, state, Person::authenticated(&auth).unwrap())
}

fn request(data: Value) -> Request {
    serde_json::from_value(data).unwrap()
}

fn receipt(subject: Uuid, days: i64, open: bool) -> Document {
    let now = Utc::now() - chrono::Duration::days(days);
    let mut doc = doc! {"_id":Uuid::new_v4().to_string(),"user_id":subject.to_string(),"accepted_at":bson::DateTime::from_chrono(now)};
    Plan::default().attach(&mut doc, now, open).unwrap();
    doc
}

fn record(need: Option<&str>) -> Value {
    json!({"member_id":MEMBER,"workspace_id":WS,"active":need.is_some(),"needs":need})
}

fn answer(whole: bool, done: bool) -> Value {
    json!({"id":STATUS,"member_id":MEMBER,"workspace_id":WS,"erase_text":false,"erase_workspace":whole,
        "created_at":"2026-12-20T10:00:00Z","state":if done{"done"}else{"running"}})
}

#[tokio::test]
async fn operator_profile_is_short_lived_rechecked_and_never_on_ordinary_calls() {
    let (server, mut state, person) = setup().await;
    let (caller, _) = client(&state, "receiver").await.unwrap();
    let other = Person::authenticated(&login(&state, false).await).unwrap();
    let subject = Uuid::new_v4();
    let preview = || Request::Preview { subject };
    assert_eq!(
        admin(&state, other, preview()).await.unwrap()["missing_role"],
        "admin"
    );
    state.workspaces.as_mut().unwrap().operator_role = Some("cleanup".into());
    assert_eq!(
        admin(&state, person, preview()).await.unwrap()["missing_role"],
        "cleanup"
    );
    assert!(server.received_requests().await.unwrap().is_empty());
    state.workspaces.as_mut().unwrap().operator_role = Some("admin".into());
    Mock::given(method("POST"))
        .and(path(SEARCH))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":[]})))
        .expect(1)
        .mount(&server)
        .await;
    let r = admin(&state, person, preview()).await.unwrap();
    assert_eq!(r["partial"], false);
    let requests = server.received_requests().await.unwrap();
    let token = requests[0].headers["authorization"]
        .to_str()
        .unwrap()
        .strip_prefix("Bearer ")
        .unwrap();
    let c = workspaces::introspect(&state, &caller, token)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(c.exp - c.iat, 20);
    assert_eq!(c.roles.unwrap(), ["admin"]);
    assert!(c.name.is_none() && c.authorization_details.is_none());
    let ordinary = person.mint(&state).await.unwrap();
    assert!(
        workspaces::introspect(&state, &caller, &ordinary)
            .await
            .unwrap()
            .unwrap()
            .roles
            .is_none()
    );
    state
        .db
        .collection::<Document>(user::COLLECTION_NAME)
        .update_one(
            doc! {"_id":person.user.to_string()},
            doc! {"$set":{"role_ids":[],"is_admin":false}},
        )
        .await
        .unwrap();
    assert!(
        workspaces::introspect(&state, &caller, token)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn outage_does_not_block_deletion_or_persist_personal_text() {
    let (server, state, person) = setup().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    assert_eq!(preview(&state, person).await.unwrap()["partial"], true);
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
    let user = person.user.to_string();
    let request = json!({"workspaces":{"choices":[{"member":MEMBER,"workspace":WS,"choice":"handover","new_owner":HEIR,
        "review":"private text","confirmed":true}]}});
    let accept = || {
        personal::accept_with_workspaces(
            &state.db,
            &user,
            &user,
            None,
            Some((&state, person)),
            plan(&serde_json::to_vec(&request).unwrap(), false),
        )
    };
    for _ in 0..64 {
        match Box::pin(accept()).await {
            Ok(_) => break,
            Err(crate::errors::AppError::ErasurePreparing) => {
                assert!(
                    personal::prepare_one_for_test(&state.db, &state.encryption_keys)
                        .await
                        .unwrap()
                );
            }
            Err(e) => panic!("{e}"),
        }
    }
    assert!(personal::status(&state.db, &user).await.unwrap().is_some());
    // Preview and acceptance each repeat their membership read once.
    let attempts = server.received_requests().await.unwrap();
    assert_eq!(attempts.len(), 4);
    assert!(
        attempts
            .iter()
            .all(|r| r.method == "GET" && r.url.path() == "/v1/me")
    );
    Box::pin(accept()).await.unwrap();
    assert_eq!(
        server.received_requests().await.unwrap().len(),
        attempts.len()
    );
    let list = list(&state, None).await.unwrap();
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    let row = &list["items"][0];
    assert_eq!(row["state"], "check_needed");
    assert_eq!(row["choices"][0]["new_owner"], HEIR);
    assert_eq!(row["choices"][0]["confirmed"], false);
    let doc = state
        .db
        .collection::<Document>(JOBS)
        .find_one(doc! {"user_id":&user})
        .await
        .unwrap()
        .unwrap();
    let record = doc.get_document("workspace_cleanup").unwrap().to_string();
    for forbidden in ["private text", "review", "email", "name", "token"] {
        assert!(!record.contains(forbidden))
    }
}

#[tokio::test]
async fn unconfigured_deletion_endpoints_are_absent_and_ignore_old_reviews() {
    use crate::handlers::assistant_workspaces as http;
    use axum::{
        Json,
        extract::{Query, State},
        http::StatusCode,
    };

    let server = MockServer::start().await;
    let (state, auth) = fixture(&server.uri()).await;
    assert!(!enabled(&state));
    let page = serde_json::from_value(json!({})).unwrap();
    let check = request(json!({"action":"check"}));
    let responses = [
        Box::pin(http::deletion_preview(State(state.clone()), auth.clone())).await,
        Box::pin(http::erasures(
            State(state.clone()),
            auth.clone(),
            Ok(Query(page)),
        ))
        .await,
        Box::pin(http::manage_erasures(
            State(state.clone()),
            auth,
            Ok(Json(check)),
        ))
        .await,
    ];
    for response in responses {
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    state.db.drop().await.unwrap();
}

#[tokio::test]
async fn local_evidence_and_unchecked_receipts_share_the_existing_acceptance() {
    let (server, state, person) = setup().await;
    let active = Person::authenticated(&login(&state, false).await).unwrap();
    let other = active.user.to_string();
    let mut disabled = state.clone();
    disabled.workspaces.as_mut().unwrap().operator_role = None;
    assert!(preview(&disabled, person).await.is_err());
    state
        .db
        .collection::<Document>(crate::models::guild_link::COLLECTION_NAME)
        .insert_one(doc! {"_id":"prior","user_id":&other})
        .await
        .unwrap();
    // A stale review on a disabled replica must make no remote call or
    // cleanup entry, even with local evidence and an explicit choice.
    let old = person.user.to_string();
    state
        .db
        .collection::<Document>(crate::models::guild_link::COLLECTION_NAME)
        .insert_one(doc! {"_id":"disabled","user_id":&old})
        .await
        .unwrap();
    let stale = serde_json::to_vec(
        &json!({"workspaces":{"choices":[{"member":MEMBER,"workspace":WS,"choice":"leave"}]}}),
    )
    .unwrap();
    for (replica, actor) in [(&state, active), (&disabled, person)] {
        let id = actor.user.to_string();
        for _ in 0..64 {
            let plan = if id == old {
                plan(&stale, false)
            } else {
                Plan::default()
            };
            match Box::pin(personal::accept_with_workspaces(
                &state.db,
                &id,
                &id,
                None,
                Some((replica, actor)),
                plan,
            ))
            .await
            {
                Ok(_) => break,
                Err(crate::errors::AppError::ErasurePreparing) => {
                    assert!(
                        personal::prepare_one_for_test(&state.db, &state.encryption_keys)
                            .await
                            .unwrap()
                    );
                }
                Err(e) => panic!("{e}"),
            }
        }
    }
    assert!(server.received_requests().await.unwrap().is_empty());
    let receipts = state.db.collection::<Document>(JOBS);
    let original = receipts
        .find_one(doc! {"user_id":old})
        .await
        .unwrap()
        .unwrap();
    assert!(!original.contains_key("workspace_cleanup"));
    assert!(!original.contains_key("workspace_checked"));
    // The pre-upgrade worker reads this same type and updates only its fields.
    let new = receipts
        .find_one(doc! {"user_id":&other})
        .await
        .unwrap()
        .unwrap();
    let job: crate::models::personal_erasure::PersonalErasureJob =
        bson::from_document(new).unwrap();
    assert_eq!(job.user_id, other);
    let view = list(&state, None).await.unwrap();
    assert_eq!(view["unchecked"], 1);
    assert_eq!(view["items"][0]["subject"], other);
}

#[tokio::test]
async fn resumable_search_uses_original_date_and_notices_are_unique() {
    let (server, state, person) = setup().await;
    let jobs = state.db.collection::<Document>(JOBS);
    let mut lost = receipt(Uuid::new_v4(), 30, false);
    lost.remove("user_id");
    jobs.insert_one(lost).await.unwrap();
    let target = Uuid::new_v4();
    let old = receipt(target, 25, false);
    let id = old.get_str("_id").unwrap().to_owned();
    let at = old.get_datetime("accepted_at").unwrap().to_chrono();
    jobs.insert_one(old).await.unwrap();
    for _ in 0..8 {
        jobs.insert_one(receipt(Uuid::new_v4(), 1, false))
            .await
            .unwrap();
    }
    let acknowledge = |notice: &str| {
        admin(
            &state,
            person,
            request(json!({"action":"acknowledge","id":id,"notice":notice})),
        )
    };
    for _ in 0..2 {
        let view = list(&state, None).await.unwrap();
        assert_eq!(view["unchecked"], 9);
        assert_eq!(view["cannot_check"], 1);
        assert_eq!(view["notice_unchecked"], id);
    }
    acknowledge("unchecked").await.unwrap();
    assert!(list(&state, None).await.unwrap()["notice_unchecked"].is_null());
    Mock::given(path(SEARCH))
        .respond_with(ResponseTemplate::new(503))
        .mount(&server)
        .await;
    assert!(admin(&state, person, Request::Check).await.is_err());
    assert_eq!(list(&state, None).await.unwrap()["unchecked"], 9);
    server.reset().await;
    Mock::given(path(SEARCH))
        .respond_with(move |r: &wiremock::Request| {
            let input: Value = r.body_json().unwrap();
            let items = if input["subject"] == target.to_string() {
                vec![record(Some("removal"))]
            } else {
                vec![]
            };
            ResponseTemplate::new(200).set_body_json(json!({"items":items}))
        })
        .expect(9)
        .mount(&server)
        .await;
    for n in [8, 1, 0] {
        assert_eq!(
            admin(&state, person, Request::Check).await.unwrap()["checked"],
            n
        )
    }
    let view = list(&state, None).await.unwrap();
    let row = &view["items"][0];
    assert_eq!(
        row["deadline"],
        (at + chrono::Duration::days(30)).timestamp_millis()
    );
    assert_eq!(row["notice_open"], true);
    assert_eq!(row["notice_due"], true);
    for notice in ["opened", "opened", "due"] {
        acknowledge(notice).await.unwrap();
    }
    let view = list(&state, None).await.unwrap();
    assert_eq!(view["items"][0]["notice_open"], false);
    assert_eq!(view["items"][0]["notice_due"], false);
}

#[tokio::test]
async fn unfinished_status_survives_a_restart_and_two_tabs_never_repeat_a_create() {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let (server, state, person) = setup().await;
    let doc = receipt(Uuid::new_v4(), 0, true);
    let id = doc.get_str("_id").unwrap().to_owned();
    let jobs = state.db.collection::<Document>(JOBS);
    jobs.insert_one(doc).await.unwrap();
    let erase = || admin(&state, person, request(json!({"action":"erase","id":id})));
    let sent = Arc::new(AtomicBool::new(false));
    let started = sent.clone();
    Mock::given(path(SEARCH))
        .respond_with(move |_: &wiremock::Request| {
            let items = if started.load(Ordering::SeqCst) {
                vec![]
            } else {
                vec![record(None)]
            };
            ResponseTemplate::new(200).set_body_json(json!({"items":items}))
        })
        .mount(&server)
        .await;
    Mock::given(method("POST")).and(path("/v1/admin/erasures")).respond_with(move |r:&wiremock::Request|{
        assert!(r.headers.contains_key("idempotency-key"));
        assert_eq!(r.body_json::<Value>().unwrap(),json!({"workspace_id":WS,"member":MEMBER,"erase_workspace":false,"erase_text":false}));
        sent.store(true,Ordering::SeqCst);
        ResponseTemplate::new(201).set_body_json(answer(false,false))
    }).expect(1).mount(&server).await;
    let done = Arc::new(AtomicBool::new(false));
    let finished = done.clone();
    Mock::given(method("GET"))
        .and(path(format!("/v1/admin/erasures/{STATUS}")))
        .respond_with(move |_: &wiremock::Request| {
            ResponseTemplate::new(200).set_body_json(answer(false, finished.load(Ordering::SeqCst)))
        })
        .mount(&server)
        .await;
    let (first, second) = tokio::join!(Box::pin(erase()), Box::pin(erase()));
    assert!(matches!(
        (&first, &second),
        (Ok(_), Err(Error::Busy)) | (Err(Error::Busy), Ok(_))
    ));
    let result = first.or(second).unwrap();
    assert_eq!(result["waiting"], true);
    assert_eq!(result["closed"], false);
    assert_eq!(
        list(&state, None).await.unwrap()["items"][0]["waiting"],
        true
    );
    done.store(true, Ordering::SeqCst);
    let resumed = admin(
        &state,
        person,
        request(json!({"action":"continue","id":id})),
    )
    .await
    .unwrap();
    assert_eq!(resumed["closed"], true);
    assert_eq!(list(&state, None).await.unwrap()["items"], json!([]));
    purge(&state.db).await.unwrap();
    let filter = doc! {"_id":&id};
    let saved = jobs.find_one(filter.clone()).await.unwrap().unwrap();
    let purge_at = saved
        .get_document("workspace_cleanup")
        .unwrap()
        .get_datetime("purge_after")
        .unwrap();
    assert!(purge_at.to_chrono() > Utc::now() + chrono::Duration::days(89));
    jobs.update_one(
        filter.clone(),
        doc! {"$set":{"workspace_cleanup.purge_after":bson::DateTime::now()}},
    )
    .await
    .unwrap();
    purge(&state.db).await.unwrap();
    let saved = jobs.find_one(filter).await.unwrap().unwrap();
    assert!(!saved.contains_key("workspace_cleanup"));
    assert_eq!(saved.get_bool("workspace_checked"), Ok(true));
}

#[tokio::test]
async fn removal_never_forces_a_transfer_and_wrong_nominees_stay_open() {
    let (server, state, person) = setup().await;
    let doc = receipt(Uuid::new_v4(), 0, true);
    let id = doc.get_str("_id").unwrap().to_owned();
    state
        .db
        .collection::<Document>(JOBS)
        .insert_one(doc)
        .await
        .unwrap();
    let who = Uuid::new_v4();
    let erase = || {
        admin(
            &state,
            person,
            request(json!({"action":"erase","id":id,"owners":{(MEMBER):who},"whole":[MEMBER]})),
        )
    };
    for need in ["removal", "new_owner", "whole_workspace"] {
        let found = record(Some(need));
        Mock::given(path(SEARCH))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"items":[found]})))
            .mount(&server)
            .await;
        if need != "removal" {
            Mock::given(path("/v1/admin/erasures"))
                .respond_with(move |req: &wiremock::Request| {
                    let body: Value = req.body_json().unwrap();
                    assert_eq!(body["erase_workspace"], need == "whole_workspace");
                    if need == "new_owner" {
                        assert_eq!(body["new_owner"], who.to_string());
                        return ResponseTemplate::new(422);
                    }
                    assert!(body.get("new_owner").is_none());
                    ResponseTemplate::new(201).set_body_json(answer(true, false))
                })
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(path(format!("/v1/admin/erasures/{STATUS}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(answer(true, true)))
                .mount(&server)
                .await;
        }
        let result = Box::pin(erase()).await.unwrap();
        assert_eq!(result["closed"], false);
        assert_eq!(result["refused"], need == "new_owner");
        assert_eq!(result["items"][0]["needs"], need);
        if need == "removal" {
            assert_eq!(server.received_requests().await.unwrap().len(), 2)
        }
        server.reset().await;
    }
}

#[tokio::test]
async fn admin_review_paginates_and_resumes_a_lost_create_with_the_same_choice() {
    use std::sync::{Arc, Mutex};
    let (server, state, person) = setup().await;
    let account = Uuid::new_v4();
    let subject = Uuid::new_v4();
    let posted = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let sent = posted.clone();
    Mock::given(path(SEARCH))
        .respond_with(move |req: &wiremock::Request| {
            let body: Value = req.body_json().unwrap();
            assert_eq!(body["subject"], subject.to_string());
            let page = if body.get("cursor").is_none() {
                json!({"items":[],"next_cursor":"next"})
            } else {
                assert_eq!(body["cursor"], "next");
                let items = if sent.lock().unwrap().is_empty() {
                    vec![record(Some("new_owner"))]
                } else {
                    vec![]
                };
                json!({"items":items})
            };
            ResponseTemplate::new(200).set_body_json(page)
        })
        .mount(&server)
        .await;
    let review = admin(&state, person, Request::Preview { subject })
        .await
        .unwrap();
    assert_eq!(review["items"][0]["needs"], "new_owner");
    let body = json!({"workspaces":{"choices":[{"workspace":WS,"member":MEMBER,"choice":"decide","new_owner":account}]}});
    let mut plan = plan(&serde_json::to_vec(&body).unwrap(), true);
    Box::pin(plan.prepare(
        Some((&state, person)),
        &subject.to_string(),
        &person.user.to_string(),
    ))
    .await;
    let mut doc = receipt(subject, 0, false);
    plan.attach(&mut doc, Utc::now(), false).unwrap();
    let id = doc.get_str("_id").unwrap().to_owned();
    state
        .db
        .collection::<Document>(JOBS)
        .insert_one(doc)
        .await
        .unwrap();
    let sent = posted.clone();
    Mock::given(method("POST"))
        .and(path("/v1/admin/erasures"))
        .respond_with(move |req: &wiremock::Request| {
            let body: Value = req.body_json().unwrap();
            assert_eq!(body["new_owner"], account.to_string());
            let mut calls = sent.lock().unwrap();
            calls.push((
                req.headers["idempotency-key"].to_str().unwrap().to_owned(),
                body,
            ));
            if calls.len() == 1 {
                return ResponseTemplate::new(503);
            }
            let mut result = answer(false, false);
            result["new_owner"] = json!(HEIR);
            ResponseTemplate::new(201).set_body_json(result)
        })
        .expect(2)
        .mount(&server)
        .await;
    let mut status = answer(false, true);
    status["new_owner"] = json!(HEIR);
    Mock::given(path(format!("/v1/admin/erasures/{STATUS}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(status))
        .expect(1)
        .mount(&server)
        .await;
    let erase = || admin(&state, person, request(json!({"action":"erase","id":id})));
    assert_eq!(Box::pin(erase()).await, Err(Error::Unavailable));
    assert_eq!(
        list(&state, None).await.unwrap()["items"][0]["waiting"],
        true
    );
    assert_eq!(Box::pin(erase()).await.unwrap()["closed"], true);
    let calls = posted.lock().unwrap();
    assert_eq!(calls[0], calls[1]);
}
