use super::*;
use crate::models::nyxbot_channel::NoticeLanguage::{English, Simplified, Traditional};
use crate::services::assistant_team_service::{looks_secret, workspace_credential};

const PLAN: &str = "Plan: test nyxid_ag_, password: and api_key= parsing. Document -----BEGIN PUBLIC KEY----- and ghp_xxxxxxxxxxxxxxxx.";
const TOO_LONG: &str = "The result was longer than 20,000 characters, also after a second try.";
const CREDENTIAL: &str =
    "The result contained something that looks like a password or key, so it was not passed on.";

#[test]
fn workspace_credentials_require_values_but_memory_stays_strict() {
    assert!(looks_secret(PLAN));
    for example in [
        PLAN,
        "nyxid_ag_... ghp_<token> sk-XXXXXXXXXXXXXXXX",
        "task-oriented-development",
        "-----BEGIN PRIVATE KEY-----\n-----END PRIVATE KEY-----",
        "-----BEGIN PUBLIC KEY-----\nYWJjZGVm\n-----END PUBLIC KEY-----",
        "password: abc1234 api_key=12345678 password: abcdefgh",
        "password: see example1234",
    ] {
        assert!(workspace_credential(example).is_none());
    }
    for prefix in [
        "sk-",
        "nyxid_ag_",
        "nyx_nauth_",
        "nyx_owk_",
        "ghp_",
        "github_pat_",
        "xoxb-",
    ] {
        let token = format!("{prefix}{}", "Ab_-".repeat(4));
        assert!(workspace_credential(&token[..token.len() - 1]).is_none());
        assert!(workspace_credential(&token).is_some());
    }
    let value = "abc1".repeat(2);
    let pem = format!("-----BEGIN RSA PRIVATE KEY-----\n{value}\n-----END RSA PRIVATE KEY-----");
    for secret in [
        format!("PASSWORD: {value}"),
        format!("api_key=\"{value}\""),
        json!({"password":value}).to_string(),
        json!({"nested":[format!("password:\t{value}")]}).to_string(),
        json!({"body":pem}).to_string(),
        pem,
    ] {
        assert!(workspace_credential(&secret).is_some());
    }
}

#[test]
fn structured_fields_and_summary_are_checked_separately() {
    let values = json!({"plan":PLAN, "text":"a".repeat(20_001)});
    let reply = json!({"summary":"界".repeat(20_000),"values":values});
    assert!(values::submission(&reply.to_string()).is_ok());
    let reply = json!({"summary":"界".repeat(20_001),"values":values});
    assert!(matches!(
        values::submission(&reply.to_string()),
        Err(values::Problem::TooLong(20_001))
    ));
    let token = format!("ghp_{}", Uuid::new_v4().simple());
    let reply = json!({"summary":PLAN,"values":{"nested":[token]}})
        .to_string()
        .replace("ghp_", r"gh\u0070_");
    assert!(matches!(
        values::submission(&reply),
        Err(values::Problem::Credential(_))
    ));
}

#[tokio::test]
async fn sign_in_plan_is_submitted_unchanged() {
    registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, stub, server) = guild::sync::tests::fixture().await;
                let (held, session) = ready(&state).await;
                let driver = Driver::default();
                let (row, thread) = start(&state, &driver, &held, &session).await;
                finish_values(&state, &row, &thread, PLAN.into()).await;
                let sent = stub.finishes.lock().unwrap()[0].1.clone();
                assert_eq!(sent["result"], json!({"summary":PLAN}));
                assert_eq!(driver.starts.load(SeqCst), 1);
                server.abort();
                state.db.drop().await.unwrap();
            }),
        )
        .await;
}

#[tokio::test]
async fn result_correction_survives_takeover_once_and_keeps_plain_text() {
    for corrected in [true, false] {
        registration::TEST_READY
            .scope(
                (),
                Box::pin(async {
                    let (state, _, stub, server) = guild::sync::tests::fixture().await;
                    let db = &state.db;
                    let (held, session) = ready(&state).await;
                    let driver = Driver::default();
                    let (row, thread) = start(&state, &driver, &held, &session).await;
                    let long = "界".repeat(20_001);
                    finish_values(&state, &row, &thread, long.clone()).await;
                    assert!(stub.finishes.lock().unwrap().is_empty());
                    let pending = acquire(&state).await;
                    assert!(values::pending(&pending) && !pending.expects_values);
                    assert_eq!(pending.value_attempt, 1);
                    defer(db, &pending, Duration::ZERO).await.unwrap();
                    let retry = acquire(&state).await;
                    assert!(retry.epoch > pending.epoch);
                    stub.discussion.items.lock().unwrap().push(discussion::note(
                        &row.item,
                        1,
                        "While correcting",
                    ));
                    let active = resume_correction(&state, &retry, &driver).await;
                    assert_eq!(active.previous_turns, vec![row.turn_id.unwrap()]);
                    assert_eq!(active.deadline, row.deadline);
                    assert!(active.sealed.is_none());
                    {
                        let prompts = driver.reports.lock().unwrap();
                        assert!(prompts[1].contains("20001") && prompts[1].contains("20,000"));
                        assert!(!prompts[1].contains("expected_values"));
                        assert!(prompts[1].contains("While correcting"));
                    }
                    assert!(
                        Box::pin(values::start(&state, db, &retry, &session, &driver))
                            .await
                            .is_err()
                    );
                    let thread = engine::get(db, &active.user_id, &thread.id).await.unwrap();
                    let reply = if corrected { PLAN.into() } else { long };
                    finish_values(&state, &active, &thread, reply).await;
                    assert_eq!(driver.starts.load(SeqCst), 2);
                    assert_eq!(stub.claims.lock().unwrap().len(), 1);
                    {
                        let posts = stub.finishes.lock().unwrap();
                        assert_eq!(posts.len(), 1);
                        if corrected {
                            assert_eq!(posts[0].1["result"], json!({"summary":PLAN}));
                        } else {
                            assert_eq!(
                                posts[0].1["failure"],
                                json!({"code":"cannot_complete","message":TOO_LONG})
                            );
                            assert_eq!(posts[0].1["retryable"], false);
                        }
                    }
                    server.abort();
                    db.drop().await.unwrap();
                }),
            )
            .await;
    }
}

#[tokio::test]
async fn credentials_never_reach_correction_text_or_guild() {
    for structured in [false, true] {
        registration::TEST_READY
            .scope(
                (),
                Box::pin(async {
                    let (state, _, stub, server) = guild::sync::tests::fixture().await;
                    let db = &state.db;
                    if structured {
                        let field = json!({"name":"note","type":"text","required":true});
                        stub.expected.lock().unwrap().push(field.clone());
                        let mut item = work();
                        item["expected_values"] = json!([field]);
                        *stub.returned.lock().unwrap() = Some(item);
                    }
                    let (held, session) = ready(&state).await;
                    let driver = Driver::default();
                    let (row, thread) = start(&state, &driver, &held, &session).await;
                    let suffix = Uuid::new_v4().simple().to_string();
                    let token = format!("ghp_{suffix}");
                    let reply = if structured {
                        json!({"summary":PLAN,"values":{"note":token}})
                            .to_string()
                            .replace("ghp_", r"gh\u0070_")
                    } else {
                        json!({"nyxid_work":"blocked","reason":token}).to_string()
                    };
                    finish_values(&state, &row, &thread, reply).await;
                    assert!(stub.finishes.lock().unwrap().is_empty());
                    let retry = acquire(&state).await;
                    let messages: Vec<Value> =
                        store::open(&state, &retry, "correction").await.unwrap();
                    assert!(!json!(messages).to_string().contains(&suffix));
                    let active = resume_correction(&state, &retry, &driver).await;
                    {
                        let prompts = driver.reports.lock().unwrap();
                        assert!(prompts[1].contains("GitHub token"));
                        assert!(
                            !prompts[1].contains(&suffix)
                                && !prompts[1].contains("previous_result")
                        );
                        assert_eq!(prompts[1].contains("expected_values"), structured);
                    }
                    let thread = engine::get(db, &active.user_id, &thread.id).await.unwrap();
                    let second = if structured {
                        json!({"summary":PLAN,"values":{"note":PLAN}}).to_string()
                    } else {
                        token
                    };
                    finish_values(&state, &active, &thread, second).await;
                    assert_eq!(driver.starts.load(SeqCst), 2);
                    {
                        let posts = stub.finishes.lock().unwrap();
                        assert_eq!(posts.len(), 1);
                        let post = &posts[0].1;
                        assert!(!post.to_string().contains(&suffix));
                        if structured {
                            assert_eq!(post["result"]["output"]["values"]["note"], PLAN);
                        } else {
                            assert_eq!(
                                post["failure"],
                                json!({"code":"cannot_complete","message":CREDENTIAL})
                            );
                            assert_eq!(post["retryable"], false);
                        }
                    }
                    server.abort();
                    db.drop().await.unwrap();
                }),
            )
            .await;
    }
}

#[test]
fn result_refusals_use_the_notice_language() {
    for (message, cn, tw) in [
        (
            TOO_LONG,
            "第二次尝试后，结果仍超过 20,000 个字符。",
            "第二次嘗試後，結果仍超過 20,000 個字元。",
        ),
        (
            CREDENTIAL,
            "结果中含有疑似密码或密钥的内容，因此未转交。",
            "結果中含有疑似密碼或金鑰的內容，因此未轉交。",
        ),
        (PLAN, PLAN, PLAN),
    ] {
        assert_eq!(failure_text(message, English), message);
        assert_eq!(failure_text(message, Simplified), cn);
        assert_eq!(failure_text(message, Traditional), tw);
    }
}

#[tokio::test]
async fn old_replicas_never_get_a_plain_correction_to_admit() {
    use crate::services::security_readiness_service as readiness;
    let (state, stub, server, row, thread) = registration::TEST_READY
        .scope(
            (),
            Box::pin(async {
                let (state, _, stub, server) = guild::sync::tests::fixture().await;
                let (held, session) = ready(&state).await;
                let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
                (state, stub, server, row, thread)
            }),
        )
        .await;
    let db = &state.db;
    readiness::ready_test_replica(db).await;
    let older = readiness::overlapping_test_replica(db).await;
    readiness::remove_test_replica_capability(db, &older, guild::RESULT_CORRECTION_READINESS).await;
    assert!(
        registration::capability_ready(db, guild::VALUES_READINESS)
            .await
            .unwrap()
    );
    finish_values(&state, &row, &thread, "a".repeat(20_001)).await;
    let saved = jobs(db)
        .find_one(doc! {"_id":&row.id})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved.phase, "settled");
    assert!(saved.sealed.is_none() && saved.reason.is_none());
    assert_eq!(saved.value_attempt, 0);
    assert!(stub.finishes.lock().unwrap().is_empty());
    readiness::stop_test_replica(db).await;
    server.abort();
    db.drop().await.unwrap();
}

#[tokio::test]
async fn failed_turns_use_only_the_fixed_public_reason() {
    for (code, expected) in [
        (
            "model_unavailable",
            "The model could not finish its response.",
        ),
        (
            "cancelled",
            "The agent was stopped before it finished the work.",
        ),
        (
            "invalid_stream",
            "The connection was lost before the agent finished responding.",
        ),
    ] {
        registration::TEST_READY
            .scope(
                (),
                Box::pin(async {
                    let (state, _, stub, server) = guild::sync::tests::fixture().await;
                    let db = &state.db;
                    let (held, session) = ready(&state).await;
                    let (row, thread) = start(&state, &Driver::default(), &held, &session).await;
                    let result = engine::TurnResult {
                        text: "private partial response".into(),
                        session_id: None,
                        response_id: None,
                        error: Some(engine::TurnError::new(code)),
                    };
                    Box::pin(engine::finish_turn(
                        db,
                        &thread,
                        &thread.credential_api_key_id,
                        &Uuid::new_v4().to_string(),
                        &result,
                    ))
                    .await
                    .unwrap();
                    remote::settle(&state, db, &store::owned(db, &row).await.unwrap(), None)
                        .await
                        .unwrap();
                    let post = stub.finishes.lock().unwrap()[0].1.clone();
                    assert_eq!(
                        post["failure"],
                        json!({"code":"turn_failed","message":expected})
                    );
                    assert_ne!(failure_text(expected, Simplified), expected);
                    assert_ne!(failure_text(expected, Traditional), expected);
                    assert!(!post.to_string().contains("private partial"));
                    server.abort();
                    db.drop().await.unwrap();
                }),
            )
            .await;
    }
}
