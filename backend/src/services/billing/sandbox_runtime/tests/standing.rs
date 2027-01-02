use super::raw_custody::{ISSUER, NAMESPACE, call_raw, call_raw_bytes, opening_event};
use super::*;
use crate::models::{
    sandbox_billing_settings::COLLECTION_NAME as SETTINGS,
    security_capability_activation::COLLECTION_NAME as ROLLOUTS,
};
use crate::services::{
    billing::{
        sandbox_standing as standing,
        sandbox_usage::{Config, READ_SCOPE, fleet::CAPABILITY},
    },
    feature_flag_service::{self as flags, FlagTarget},
    identity_event_service::COLLECTION_NAME as OUTBOX,
    security_readiness_service as readiness,
};
use axum::{Router, http::StatusCode};
use serde_json::json;

async fn setup(name: &str) -> (Fixture, Router, String) {
    configure(fixture(name).await).await
}

pub(super) async fn configure(f: Fixture) -> (Fixture, Router, String) {
    configure_producer(f, READ_SCOPE, "https://example.test").await
}

async fn configure_producer(
    mut f: Fixture,
    scopes: &str,
    frontend: &str,
) -> (Fixture, Router, String) {
    let cfg = AppConfig {
        sandbox_usage: Config {
            debit: f.billing.config.sandbox_usage.debit,
            ..Config::test_ingest(NAMESPACE)
        },
        jwt_issuer: ISSUER.into(),
        frontend_url: frontend.into(),
        ..(*f.billing.config).clone()
    };
    f.billing.config = Arc::new(cfg.clone());
    let mut state = crate::test_utils::test_app_state_with_config(f.db.clone(), cfg);
    state.billing = Arc::new(f.billing.clone());
    let (token, jti) = crate::crypto::jwt::generate_service_account_token(
        &state.jwt_keys,
        &state.config,
        f.producer.id(),
        scopes,
        3600,
        0,
    )
    .unwrap();
    f.db.collection::<Document>("service_accounts").update_one(doc!{"_id":f.producer.id()},doc!{"$set":{"allowed_scopes":"billing:sandbox-usage:read billing:sandbox-usage:write"}}).await.unwrap();
    f.db.collection::<Document>("service_account_tokens")
        .update_one(
            doc! {"jti":&f.producer.token_jti},
            doc! {"$set":{"jti":&jti,"scope":scopes}},
        )
        .await
        .unwrap();
    f.producer = authorize_producer_for_scope(&f.db, f.producer.id(), scopes, &jti, READ_SCOPE)
        .await
        .unwrap();
    let (_, mounted) = crate::routes::build_router();
    (f, mounted.with_state(state), token)
}

pub(super) async fn enable(f: &Fixture) {
    let id = Uuid::new_v4().to_string();
    f.db.collection::<Document>("oauth_clients")
        .insert_one(doc! {"_id":&id,"is_active":true,"identity_event_generation":"current"})
        .await
        .unwrap();
    f.db.collection::<Document>(SETTINGS).update_one(doc!{"_id":&f.service.id},doc!{"$set":{"standing_receiver_client_id":id,"standing_low_limit_credits":Credits::from_whole(1)}}).await.unwrap();
}

async fn change(f: &Fixture, fields: Document) {
    f.db.collection::<Document>(WALLETS)
        .update_one(doc! {"owner_id":&f.owner}, doc! {"$set":fields})
        .await
        .unwrap();
}

async fn count(f: &Fixture) -> u64 {
    f.db.collection::<Document>(OUTBOX)
        .count_documents(doc! {"standing_service_id":&f.service.id})
        .await
        .unwrap()
}

#[tokio::test]
async fn standing_mounted_read_is_private_scoped_and_publishes_only_changes() {
    let (f, router, token) = setup("standing_read").await;
    let path = format!("/standing/{}", f.owner);
    let read = || call_raw(&router, Some(&token), "GET", &path, vec![]);
    assert_eq!(read().await.0, StatusCode::NOT_FOUND);
    enable(&f).await;
    assert_eq!(
        call_raw(&router, None, "GET", &path, vec![]).await.0,
        StatusCode::UNAUTHORIZED
    );
    for p in ["/standing/bad", &format!("{path}?x=1")] {
        assert_eq!(
            call_raw(&router, Some(&token), "GET", p, vec![]).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    assert_eq!(
        call_raw(&router, Some(&token), "GET", &path, vec![1])
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    for (balance, revision, restricted) in
        [(10, 1, false), (0, 2, true), (-1, 2, true), (10, 3, false)]
    {
        change(&f, doc! {"balance_credits": Credits::from_whole(balance)}).await;
        for _ in 0..2 {
            let (status, body) = read().await;
            assert_eq!(status, StatusCode::OK, "{body}");
            let mut actions = vec!["read_history", "download_files", "delete_sandbox", "top_up"];
            if !restricted {
                actions.splice(
                    ..0,
                    [
                        "create_sandbox",
                        "resume_sandbox",
                        "new_conversation",
                        "continue_compute",
                    ],
                );
            }
            assert_eq!(
                body,
                json!({
                    "schema_version":1,"service_id":f.service.id,
                    "owner_ref":{"issuer":ISSUER,"kind":"user","subject":f.owner},
                    "funding_state":if restricted {"restricted"} else {"normal"},
                    "reason_code":if restricted {"credits_exhausted"} else {"ok"},
                    "standing_revision":revision.to_string(),"restricted_since_revision":restricted.then_some("2"),"low":restricted,"allowed_actions":actions,
                    "observed_at_ms":body["observed_at_ms"],"valid_until_ms":body["valid_until_ms"],
                    "top_up_url":"https://example.test/billing?tab=billing&action=topup"
                })
            );
            let ms = |key: &str| body[key].as_str().unwrap().parse::<i64>().unwrap();
            assert!((1..=300000).contains(&(ms("valid_until_ms") - ms("observed_at_ms"))));
            assert_eq!(count(&f).await, revision);
        }
    }
    f.db.collection::<Document>("service_accounts")
        .update_one(doc! {}, doc! {"$set":{"allowed_scopes":WRITE_SCOPE}})
        .await
        .unwrap();
    assert_eq!(read().await.0, StatusCode::FORBIDDEN);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn standing_bytes_match_all_six_responses_and_the_usage_identity() {
    use crate::services::billing::sandbox_usage::{
        WRITE_SCOPE as USAGE_WRITE, golden_tests::FIXTURES,
    };
    use serde_json::Value;
    use std::{fs, path::Path};

    let scopes = format!("{READ_SCOPE} {USAGE_WRITE}");
    let (f, router, token) =
        configure_producer(fixture("standing_wire").await, &scopes, ISSUER).await;
    enable(&f).await;
    let event = opening_event(&f.owner, &Uuid::new_v4().to_string());
    let (status, _) = call_raw(
        &router,
        Some(&token),
        "POST",
        "/usage-events",
        serde_json::to_vec(&event).unwrap(),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let path = format!("/standing/{}", f.owner);
    let root = Path::new(FIXTURES);
    for (name, billed, balance, suspended) in [
        ("outside-rollout", false, 10, false),
        ("normal", true, 10, false),
        ("normal-low", true, 1, false),
        ("restricted-credits-exhausted", true, 0, false),
        ("restricted-wallet-on-hold", true, 10, true),
        ("left-rollout", false, 10, false),
    ] {
        flags::set_platform_override(
            &f.db,
            flags::CMA_SANDBOX_BILLING_FLAG_KEY,
            &FlagTarget::User(f.owner.clone()),
            billed,
            &f.owner,
        )
        .await
        .unwrap();
        let expected = fs::read_to_string(
            root.with_file_name("sandbox-standing")
                .join(format!("{name}.json")),
        )
        .unwrap();
        let sample: Value = serde_json::from_str(&expected).unwrap();
        let ms = sample["observed_at_ms"].as_str().unwrap().parse().unwrap();
        let at = chrono::DateTime::from_timestamp_millis(ms).unwrap();
        change(
            &f,
            doc! {"balance_credits":Credits::from_whole(balance),"suspended":suspended,
            "balance_synced_at":bson::DateTime::from_chrono(at)},
        )
        .await;
        let (status, bytes) = standing::CLOCK
            .scope(
                at,
                call_raw_bytes(&router, Some(&token), "GET", &path, vec![]),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{name}");
        let actual: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(actual["schema_version"], 1);
        // Raw events bind their service through producer authority.
        assert_eq!(actual["service_id"], f.producer.service_id());
        assert_eq!(actual["owner_ref"], event["owner_ref"]);
        assert!(actual["low"].is_boolean());
        let normalized = std::str::from_utf8(&bytes)
            .unwrap()
            .replace(
                f.producer.service_id(),
                sample["service_id"].as_str().unwrap(),
            )
            .replace(
                f.owner.as_str(),
                sample["owner_ref"]["subject"].as_str().unwrap(),
            );
        assert_eq!(normalized, expected, "{name}");

        let golden = match name {
            "normal" => "c4-standing-normal.json",
            "restricted-credits-exhausted" => "c4-standing-buffer_exceeded.json",
            _ => continue,
        };
        let reference: Value =
            serde_json::from_slice(&fs::read(root.join(golden)).unwrap()).unwrap();
        for pointer in [
            "/schema_version",
            "/service_id",
            "/owner_ref/issuer",
            "/owner_ref/kind",
            "/owner_ref/subject",
            "/funding_state",
            "/reason_code",
            "/standing_revision",
            "/observed_at_ms",
            "/valid_until_ms",
        ] {
            assert_eq!(
                std::mem::discriminant(actual.pointer(pointer).unwrap()),
                std::mem::discriminant(reference.pointer(pointer).unwrap()),
                "{golden} {pointer}"
            );
        }
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn standing_unknown_and_excluded_match_and_rollout_never_resets_revision() {
    let (f, router, token) = setup("standing_excluded").await;
    enable(&f).await;
    let outside = Uuid::new_v4().to_string();
    let org = Uuid::new_v4().to_string();
    for (id, kind) in [(&outside, UserType::Person), (&org, UserType::Org)] {
        f.db.collection::<crate::models::user::User>("users")
            .insert_one(crate::test_utils::test_user(id, kind))
            .await
            .unwrap();
    }
    let mut answers = vec![];
    let instant = Utc::now();
    for id in [outside, org, Uuid::new_v4().to_string()] {
        let (status, mut body) = standing::CLOCK
            .scope(
                instant,
                call_raw(
                    &router,
                    Some(&token),
                    "GET",
                    &format!("/standing/{id}"),
                    vec![],
                ),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["low"], false);
        assert_eq!(body["reason_code"], "not_billed");
        assert_eq!(body["standing_revision"], "0");
        assert_eq!(
            body.get("restricted_since_revision"),
            Some(&serde_json::Value::Null)
        );
        assert_eq!(
            body["owner_ref"],
            json!({"issuer":ISSUER,"kind":"user","subject":id})
        );
        body["owner_ref"]["subject"] = serde_json::Value::Null;
        answers.push(body);
    }
    assert!(answers.windows(2).all(|a| a[0] == a[1]));
    assert_eq!(count(&f).await, 0);
    let path = format!("/standing/{}", f.owner);
    change(&f, doc! {"balance_credits":Credits::ZERO}).await;
    for (i, (key, on)) in [
        (flags::BILLING_FLAG_KEY, true),
        (flags::BILLING_FLAG_KEY, false),
        (flags::BILLING_FLAG_KEY, true),
        (flags::CMA_SANDBOX_BILLING_FLAG_KEY, false),
        (flags::CMA_SANDBOX_BILLING_FLAG_KEY, true),
    ]
    .into_iter()
    .enumerate()
    {
        flags::set_platform_override(&f.db, key, &FlagTarget::User(f.owner.clone()), on, &f.owner)
            .await
            .unwrap();
        let (_, body) = call_raw(&router, Some(&token), "GET", &path, vec![]).await;
        assert_eq!(body["standing_revision"], (i + 1).to_string());
        assert_eq!(body["low"], on);
        assert_eq!(
            body["restricted_since_revision"],
            json!(on.then(|| (i + 1).to_string()))
        );
        assert_eq!(count(&f).await, (i + 1) as u64);
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn standing_unknown_never_publishes_and_refresh_precedes_restriction() {
    let (f, router, token) = setup("standing_stale").await;
    enable(&f).await;
    let path = format!("/standing/{}", f.owner);
    let read = || call_raw(&router, Some(&token), "GET", &path, vec![]);
    // A partially provisioned record must not deserialize as a zero balance.
    f.db.collection::<Document>(WALLETS)
        .update_one(
            doc! {"owner_id":&f.owner},
            doc! {"$unset":{"balance_credits":""}},
        )
        .await
        .unwrap();
    assert_eq!(read().await.0, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(count(&f).await, 0);
    change(&f, doc! {"balance_credits":Credits::from_whole(10)}).await;
    let allowances = f.db.collection::<Document>("usage_allowances");
    allowances.insert_one(doc!{"is_active":true,"metric":bson::to_bson(&METRICS[0]).unwrap(),"service_id":&f.service.id,"target_kind":"selected_users","target_user_ids":[&f.owner]}).await.unwrap();
    assert_eq!(read().await.0, StatusCode::SERVICE_UNAVAILABLE);
    allowances
        .update_one(doc! {}, doc! {"$set":{"metric":"input_tokens"}})
        .await
        .unwrap();
    for fields in [
        doc! {"collection_state":"past_due","lago_wallet_id":null},
        doc! {"collection_state":"suspended","lago_wallet_id":"test-wallet","lago_subscription_id":""},
        doc! {"lago_subscription_id":"test-subscription","balance_synced_at":bson::DateTime::from_chrono(Utc::now()-Duration::seconds(300))},
        doc! {"collection_state":"good","balance_synced_at":bson::DateTime::from_chrono(Utc::now()+Duration::seconds(60))},
        doc! {"balance_credits":Credits::ZERO,"balance_synced_at":bson::DateTime::from_chrono(Utc::now()-Duration::seconds(300))},
    ] {
        change(&f, fields).await;
        assert_eq!(read().await.0, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(count(&f).await, 0);
    }
    f.provider.balance_readback.store(true, Ordering::SeqCst);
    change(&f, doc! {"active_settlement":{"operation_id":"pending"}}).await;
    assert_eq!(read().await.0, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(count(&f).await, 0);
    change(&f, doc! {"active_settlement":null}).await;
    assert_eq!(read().await.1["reason_code"], "ok");
    assert_eq!(count(&f).await, 1);
    let fresh = Uuid::new_v4().to_string();
    f.db.collection::<crate::models::user::User>("users")
        .insert_one(crate::test_utils::test_user(&fresh, UserType::Person))
        .await
        .unwrap();
    flags::set_platform_override(
        &f.db,
        flags::CMA_SANDBOX_BILLING_FLAG_KEY,
        &FlagTarget::User(fresh.clone()),
        true,
        &f.owner,
    )
    .await
    .unwrap();
    assert_eq!(
        call_raw(
            &router,
            Some(&token),
            "GET",
            &format!("/standing/{fresh}"),
            vec![]
        )
        .await
        .0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(count(&f).await, 1);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn standing_wallet_hold_and_recovery_publish_once_even_without_usage() {
    let (f, router, token) = setup("standing_wallet_hold").await;
    enable(&f).await;
    let path = format!("/standing/{}", f.owner);
    let read = || call_raw(&router, Some(&token), "GET", &path, vec![]);
    assert_eq!(read().await.1["reason_code"], "ok");
    assert_eq!(count(&f).await, 1);
    change(&f, doc! {"suspended":true}).await;
    for _ in 0..2 {
        let (status, body) = read().await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["funding_state"], "restricted");
        assert_eq!(body["reason_code"], "wallet_on_hold");
        assert_eq!(
            body["allowed_actions"],
            json!(["read_history", "download_files", "delete_sandbox", "top_up"])
        );
        assert_eq!(body["restricted_since_revision"], "2");
        assert_eq!(body["low"], false);
        assert_eq!(count(&f).await, 2);
    }
    // No recent receipt and no low credit. The hold itself keeps the watch.
    change(&f, doc! {"suspended":false}).await;
    Worker::default().pass(&f.billing).await.unwrap();
    assert_eq!(count(&f).await, 3);
    let (_, normal) = read().await;
    assert_eq!(normal["funding_state"], "normal");
    assert_eq!(normal["reason_code"], "ok");
    assert_eq!(normal["restricted_since_revision"], serde_json::Value::Null);
    assert_eq!(count(&f).await, 3);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn standing_reason_changes_preserve_one_restriction() {
    let (f, router, token) = setup("standing_hold_episode").await;
    enable(&f).await;
    let path = format!("/standing/{}", f.owner);
    for (state, reason, revision) in [
        ("good", "credits_exhausted", 1),
        ("past_due", "wallet_on_hold", 2),
        ("suspended", "wallet_on_hold", 2),
        ("good", "credits_exhausted", 3),
    ] {
        change(
            &f,
            doc! {"balance_credits":Credits::ZERO, "collection_state":state},
        )
        .await;
        let (status, body) = call_raw(&router, Some(&token), "GET", &path, vec![]).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["funding_state"], "restricted");
        assert_eq!(body["reason_code"], reason);
        assert_eq!(body["standing_revision"], revision.to_string());
        assert_eq!(body["restricted_since_revision"], "1");
        assert_eq!(count(&f).await, revision);
    }
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn standing_outbox_failure_aborts_revision_and_retry_recovers() {
    let (f, router, token) = setup("standing_abort").await;
    enable(&f).await;
    let path = format!("/standing/{}", f.owner);
    let read = || call_raw(&router, Some(&token), "GET", &path, vec![]);
    f.db.run_command(doc! {"collMod":OUTBOX,"validator":{"standing_service_id":{"$exists":false}}})
        .await
        .unwrap();
    assert_eq!(read().await.0, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(count(&f).await, 0);
    assert_eq!(
        f.db.collection::<Document>(WALLETS)
            .count_documents(doc! {"cma_standing":{"$exists":true}})
            .await
            .unwrap(),
        0
    );
    f.db.run_command(doc! {"collMod":OUTBOX,"validator":{}})
        .await
        .unwrap();
    assert_eq!(read().await.1["standing_revision"], "1");
    assert_eq!(count(&f).await, 1);
    f.db.drop().await.unwrap();
}

use crate::models::sandbox_usage::event::COLLECTION_NAME as EVENTS;
use standing::Worker;

async fn active(f: &Fixture) {
    f.db.collection::<Document>(EVENTS)
        .insert_one(doc! {
            "producer_namespace":NAMESPACE,"owner_id":&f.owner,"validation_status":"validated",
            "accepted_at":bson::DateTime::now(),"event_id":Uuid::new_v4().to_string(),
            "stream_id":Uuid::new_v4().to_string(),"sequence":1_i64
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn standing_debit_without_selection_blocks_both_read_and_worker() {
    let (mut f, _, _) = setup("standing_guard").await;
    enable(&f).await;
    active(&f).await;
    Arc::make_mut(&mut f.billing.config).sandbox_usage.debit = true;
    let result = f
        .billing
        .standing(f.producer.id(), READ_SCOPE, &f.producer.token_jti, &f.owner)
        .await;
    assert!(matches!(
        result,
        Err(crate::services::billing::sandbox_usage::Error::Unavailable)
    ));
    assert!(Worker::default().pass(&f.billing).await.is_err());
    assert_eq!(count(&f).await, 0);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn standing_races_recover_after_crash_and_top_up_after_silence() {
    let (f, router, token) = setup("standing_race").await;
    enable(&f).await;
    active(&f).await;
    let path = format!("/standing/{}", f.owner);
    let read = || call_raw(&router, Some(&token), "GET", &path, vec![]);
    assert_eq!(read().await.1["standing_revision"], "1");
    let wallets = f.db.collection::<Document>(WALLETS);
    let adjust = |amount| {
        wallets.update_one(
            doc! {"owner_id":&f.owner},
            doc! {"$inc":{"balance_credits":Credits::from_whole(amount)}},
        )
    };
    let (payment, debit) = tokio::join!(async { adjust(2).await }, async { adjust(-12).await });
    payment.unwrap();
    debit.unwrap();
    assert_eq!(wallet(&f).await.balance_credits, Credits::ZERO);
    assert_eq!(count(&f).await, 1);
    let mut first = Worker::default();
    let mut second = Worker::default();
    let (a, b) = tokio::join!(first.pass(&f.billing), second.pass(&f.billing));
    a.unwrap();
    b.unwrap();
    assert_eq!(count(&f).await, 2);
    let later = Utc::now() + Duration::minutes(11);
    change(&f,doc!{"balance_credits":Credits::from_whole(10),"balance_synced_at":bson::DateTime::from_chrono(later)}).await;
    standing::CLOCK
        .scope(later, async {
            let mut restarted = Worker::default();
            restarted.pass(&f.billing).await.unwrap();
            assert_eq!(count(&f).await, 3);
            assert_eq!(read().await.1["standing_revision"], "3");
            change(&f, doc! {"balance_credits":Credits::ZERO}).await;
            // A fresh event makes this formerly healthy owner a candidate again.
            f.db.collection::<Document>(EVENTS)
                .update_one(
                    doc! {},
                    doc! {"$set":{"accepted_at":bson::DateTime::from_chrono(later)}},
                )
                .await
                .unwrap();
            let (result, pass) = tokio::join!(read(), restarted.pass(&f.billing));
            pass.unwrap();
            assert_eq!(result.1["standing_revision"], "4");
            assert_eq!(result.1["restricted_since_revision"], "4");
            assert_eq!(count(&f).await, 4);
            flags::set_platform_override(
                &f.db,
                flags::BILLING_FLAG_KEY,
                &FlagTarget::Global,
                false,
                &f.owner,
            )
            .await
            .unwrap();
            f.db.collection::<Document>(EVENTS)
                .delete_many(doc! {})
                .await
                .unwrap();
            restarted.pass(&f.billing).await.unwrap();
            assert_eq!(count(&f).await, 5);
            assert_eq!(read().await.1["reason_code"], "not_billed");
        })
        .await;
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn standing_worker_caches_spend_for_one_minute_get_reads_fresh_and_low_is_sticky() {
    let (f, router, token) = setup("standing_hour").await;
    enable(&f).await;
    active(&f).await;
    let mut worker = Worker::default();
    let path = format!("/standing/{}", f.owner);
    let read = || call_raw(&router, Some(&token), "GET", &path, vec![]);
    let base = Utc::now();
    standing::CLOCK
        .scope(base, worker.pass(&f.billing))
        .await
        .unwrap();
    assert_eq!(count(&f).await, 1);
    let meter = f.db.collection::<Document>(USAGE);
    for (age, released, wallet, grant, allowance) in [
        (1, true, 7, 3, 1),
        (1, true, -1, 0, 0),
        (1, false, 99, 0, 0),
        (3601, true, 99, 0, 0),
    ] {
        meter.insert_one(doc!{"_id":Uuid::new_v4().to_string(),"transaction_id":Uuid::new_v4().to_string(),
            "billing_owner_id":&f.owner,"released":released,"lago_acked":false,
            "funding":{"settled":true,"settled_at":bson::DateTime::from_chrono(base-Duration::seconds(age)),
                "wallet_charge_credits":Credits::from_whole(wallet),"grant_funded":Credits::from_whole(grant),
                "allowance_funded":Credits::from_whole(allowance)}}).await.unwrap();
    }
    standing::CLOCK
        .scope(base + Duration::seconds(59), worker.pass(&f.billing))
        .await
        .unwrap();
    assert_eq!(count(&f).await, 1);
    assert_eq!(read().await.1["low"], true);
    assert_eq!(count(&f).await, 2);
    standing::CLOCK
        .scope(base + Duration::seconds(60), worker.pass(&f.billing))
        .await
        .unwrap();
    assert_eq!(count(&f).await, 2);
    meter.delete_many(doc! {}).await.unwrap();
    change(&f, doc! {"balance_credits":Credits::from_whole(19)}).await;
    assert_eq!(read().await.1["low"], true);
    change(&f, doc! {"balance_credits":Credits::from_whole(20)}).await;
    assert_eq!(read().await.1["low"], false);
    assert_eq!(count(&f).await, 3);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn standing_disconnect_during_enqueue_keeps_revision_and_event_atomic() {
    use mongodb::event::{EventHandler, command::CommandEvent};
    let signal = Arc::new(tokio::sync::Notify::new());
    let started = signal.clone();
    let db = crate::test_utils::connect_transaction_test_database_with_command_handler(
        "standing_disconnect",
        EventHandler::callback(move |event| {
            if let CommandEvent::Started(event) = event
                && event.command.get_str("insert").ok() == Some(OUTBOX)
            {
                started.notify_one();
            }
        }),
    )
    .await;
    let (f, router, token) = configure(fixture_with_database(db).await).await;
    enable(&f).await;
    let path = format!("/standing/{}", f.owner);
    let read = || call_raw(&router, Some(&token), "GET", &path, vec![]);
    // Drop the HTTP future as the outbox insert starts, after the wallet write.
    tokio::select! {
        biased;
        _=signal.notified()=>(),
        _=read()=>panic!("GET finished before the insert was observed"),
    }
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while count(&f).await == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("detached commit completes");
    let (code, body) = read().await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(body["standing_revision"], "1");
    assert_eq!(count(&f).await, 1);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn standing_read_checks_principal_issued_scope_revocation_and_quota() {
    use crate::services::billing::sandbox_usage::Error;
    let (f, router, token) = setup("standing_authority").await;
    enable(&f).await;
    let other = Uuid::new_v4().to_string();
    for (actor, scope) in [(other.as_str(), READ_SCOPE), (f.producer.id(), WRITE_SCOPE)] {
        assert!(matches!(
            f.billing
                .standing(actor, scope, &f.producer.token_jti, &f.owner)
                .await,
            Err(Error::Forbidden)
        ));
    }
    let path = format!("/standing/{}", f.owner);
    let read = || call_raw(&router, Some(&token), "GET", &path, vec![]);
    let tokens = f.db.collection::<Document>("service_account_tokens");
    for (revoked, expected) in [(true, StatusCode::UNAUTHORIZED), (false, StatusCode::OK)] {
        tokens
            .update_one(
                doc! {"jti":&f.producer.token_jti},
                doc! {"$set":{"revoked":revoked}},
            )
            .await
            .unwrap();
        assert_eq!(read().await.0, expected);
    }
    f.db.collection::<Document>(crate::models::coordination::RATE_WINDOW_COLLECTION_NAME)
        .update_one(
            doc! {"namespace":"sandbox_standing_read"},
            doc! {"$set":{"count":600_i64}},
        )
        .await
        .unwrap();
    assert_eq!(read().await.0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(count(&f).await, 1);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn standing_grant_expires_without_a_money_write() {
    let (f, router, token) = setup("standing_expiry").await;
    enable(&f).await;
    active(&f).await;
    change(&f, doc! {"balance_credits":Credits::ZERO}).await;
    let base = Utc::now();
    let now = bson::DateTime::from_chrono(base);
    let expiry = base + Duration::seconds(120);
    f.db.collection::<Document>("credit_grants").insert_one(doc!{
        "_id":Uuid::new_v4().to_string(),"batch_id":"standing","recipient_user_id":&f.owner,"target_kind":"selected_users",
        "amount_credits":10_i64,"amount":Credits::from_whole(10),"remaining":Credits::from_whole(10),
        "scope":{"all_services":true},"status":"active","issued_ledgered_at":now,"reserved":Credits::from_whole(10),
        "expires_at":bson::DateTime::from_chrono(expiry),"granted_by":"admin","created_at":now,"updated_at":now,
    }).await.unwrap();
    let path = format!("/standing/{}", f.owner);
    let read = || call_raw(&router, Some(&token), "GET", &path, vec![]);
    let (_, body) = standing::CLOCK.scope(base, read()).await;
    assert_eq!(body["reason_code"], "ok");
    assert_eq!(body["low"], true);
    assert_eq!(
        body["valid_until_ms"],
        expiry.timestamp_millis().to_string()
    );
    let mut worker = Worker::default();
    standing::CLOCK
        .scope(expiry, worker.pass(&f.billing))
        .await
        .unwrap();
    assert_eq!(count(&f).await, 2);
    assert_eq!(
        standing::CLOCK.scope(expiry, read()).await.1["reason_code"],
        "credits_exhausted"
    );
    assert_eq!(count(&f).await, 2);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn standing_worker_batches_a_thousand_unchanged_owners_and_skips_warm_meter_reads() {
    use mongodb::event::{EventHandler, command::CommandEvent};
    let aggregate = Arc::new(AtomicUsize::new(0));
    let commands = Arc::new(AtomicUsize::new(0));
    let (meter, calls) = (aggregate.clone(), commands.clone());
    let db = crate::test_utils::connect_transaction_test_database_with_command_handler(
        "standing_pages",
        EventHandler::callback(move |event| {
            if let CommandEvent::Started(e) = event {
                calls.fetch_add(1, Ordering::Relaxed);
                if e.command.get_str("aggregate").ok() == Some(USAGE) {
                    meter.fetch_add(1, Ordering::Relaxed);
                }
            }
        }),
    )
    .await;
    let (f, _, _) = configure(fixture_with_database(db).await).await;
    enable(&f).await;
    flags::set_platform_override(
        &f.db,
        flags::CMA_SANDBOX_BILLING_FLAG_KEY,
        &FlagTarget::Global,
        true,
        &f.owner,
    )
    .await
    .unwrap();
    let mut worker = Worker::default();
    let measure = |label: &str| {
        let n = commands.swap(0, Ordering::Relaxed);
        let reads = aggregate.swap(0, Ordering::Relaxed);
        eprintln!("{label}: {n} commands, {reads} meter aggregates");
        reads
    };
    measure("fixture");
    worker.pass(&f.billing).await.unwrap();
    assert_eq!(measure("idle"), 0);
    let at = Utc::now();
    let owners: Vec<_> = (0..1000).map(|_| Uuid::new_v4().to_string()).collect();
    f.db.collection::<crate::models::user::User>("users")
        .insert_many(
            owners
                .iter()
                .map(|id| crate::test_utils::test_user(id, UserType::Person)),
        )
        .await
        .unwrap();
    let mut template = bson::to_document(&wallet(&f).await).unwrap();
    template.insert(
        "cma_standing",
        doc! {"reason":"ok","revision":1_i64,"watch":false},
    );
    f.db.collection::<Document>(WALLETS)
        .insert_many(owners.iter().map(|id| {
            let mut w = template.clone();
            w.insert("_id", Uuid::new_v4().to_string());
            w.insert("owner_id", id);
            w.insert("lago_customer_id", id);
            w
        }))
        .await
        .unwrap();
    f.db.collection::<Document>(EVENTS)
        .insert_many(owners.iter().map(|owner| {
            doc! {
                "producer_namespace":NAMESPACE,"owner_id":owner,"validation_status":"validated",
                "accepted_at":bson::DateTime::from_chrono(at),"event_id":Uuid::new_v4().to_string(),
                "stream_id":Uuid::new_v4().to_string(),"sequence":1_i64
            }
        }))
        .await
        .unwrap();
    measure("seed");
    for (label, seconds, reads) in [("cold", 0, 10), ("warm", 59, 0), ("expired", 60, 10)] {
        let started = std::time::Instant::now();
        standing::CLOCK
            .scope(at + Duration::seconds(seconds), worker.pass(&f.billing))
            .await
            .unwrap();
        eprintln!("{label} elapsed {:?}", started.elapsed());
        assert_eq!(measure(label), reads);
    }
    assert_eq!(count(&f).await, 0);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn standing_migration_upgrades_existing_schema_without_disabling_ingest() {
    use crate::services::billing::sandbox_usage::schema;
    let (f, router, token) = setup("standing_upgrade").await;
    enable(&f).await;
    let path = format!("/standing/{}", f.owner);
    let read = || call_raw(&router, Some(&token), "GET", &path, vec![]);
    f.db.collection::<Document>(crate::db::SCHEMA_MIGRATIONS)
        .update_one(
            doc! {"_id":schema::VERSION},
            doc! {"$unset":{"standing_indexes":""}},
        )
        .await
        .unwrap();
    schema::require_ready(&f.db).await.unwrap();
    assert_eq!(read().await.0, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(count(&f).await, 0);
    schema::migrate(&f.db).await.unwrap();
    assert_eq!(read().await.0, StatusCode::OK);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn standing_leader_keeps_the_lease_between_scans_and_releases_on_drain() {
    use crate::services::{coordination_service::cluster_lease_runtime, shutdown};
    use tokio::time::{Duration as Wait, Instant, interval_at, timeout};

    let (f, _, _) = setup("standing_leader").await;
    enable(&f).await;
    active(&f).await;
    let stop = shutdown::Runtime::default();
    let mut worker = Worker::default();
    let tick = Wait::from_secs(60);
    let mut interval = interval_at(Instant::now() + tick, tick);
    let lead = worker.lead(&f.billing, &mut interval, &stop);
    let contender = async {
        while count(&f).await == 0 {
            tokio::time::sleep(Wait::from_millis(10)).await;
        }
        let claim = cluster_lease_runtime()
            .acquire(&f.db, "billing:sandbox-standing")
            .await
            .unwrap();
        assert!(claim.is_none());
        assert!(stop.begin_drain().is_some());
    };
    timeout(Wait::from_secs(15), async {
        let (result, ()) = tokio::join!(lead, contender);
        result.unwrap();
    })
    .await
    .expect("the leader wakes on drain");
    assert!(
        cluster_lease_runtime()
            .acquire(&f.db, "billing:sandbox-standing")
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(count(&f).await, 1);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn restriction_start_matches_the_hint_through_races_outage_and_recovery() {
    use futures::TryStreamExt;
    let (f, router, token) = setup("standing_episode").await;
    enable(&f).await;
    let path = format!("/standing/{}", f.owner);
    let read = || call_raw(&router, Some(&token), "GET", &path, vec![]);
    change(&f, doc! {"balance_credits":Credits::ZERO}).await;
    let (a, b) = tokio::join!(read(), read());
    for (status, body) in [a, b] {
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["restricted_since_revision"], "1");
    }
    assert_eq!(count(&f).await, 1);
    // Force a low-only publication within the same restriction.
    change(&f, doc! {"cma_standing.threshold":null}).await;
    let (_, body) = read().await;
    assert_eq!(body["standing_revision"], "2");
    assert_eq!(body["restricted_since_revision"], "1");
    change(
        &f,
        doc! {"balance_synced_at":bson::DateTime::from_chrono(Utc::now()-Duration::minutes(6))},
    )
    .await;
    assert_eq!(read().await.0, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(count(&f).await, 2);
    change(&f, doc! {"balance_synced_at":bson::DateTime::now()}).await;
    assert_eq!(read().await.1["restricted_since_revision"], "1");
    change(&f, doc! {"balance_credits":Credits::from_whole(10)}).await;
    assert_eq!(
        read().await.1.get("restricted_since_revision"),
        Some(&serde_json::Value::Null)
    );
    let wallets = f.db.collection::<Document>(WALLETS);
    assert!(
        wallets
            .find_one(doc! {"cma_standing.restricted_since_revision":{"$exists":true}})
            .await
            .unwrap()
            .is_none()
    );
    change(&f, doc! {"balance_credits":Credits::ZERO}).await;
    assert_eq!(read().await.1["restricted_since_revision"], "4");
    let mut hints =
        f.db.collection::<Document>(OUTBOX)
            .find(doc! {"standing_service_id":&f.service.id})
            .await
            .unwrap();
    let mut values = std::collections::BTreeMap::new();
    while let Some(row) = hints.try_next().await.unwrap() {
        let hint: serde_json::Value = serde_json::from_str(row.get_str("body").unwrap()).unwrap();
        let data = &hint["data"];
        assert_eq!(data["service_id"], f.service.id);
        values.insert(
            data["standing_revision"].as_str().unwrap().to_owned(),
            data.get("restricted_since_revision").unwrap().clone(),
        );
    }
    assert_eq!(json!(values), json!({"1":"1","2":"1","3":null,"4":"4"}));
    wallets
        .update_one(
            doc! {"owner_id":&f.owner},
            doc! {"$unset":{"cma_standing.restricted_since_revision":""}},
        )
        .await
        .unwrap();
    assert_eq!(read().await.0, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(count(&f).await, 4);
    // Credit ends the restriction even when its start was lost.
    change(&f, doc! {"balance_credits":Credits::from_whole(10)}).await;
    let (status, body) = read().await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["funding_state"], "normal");
    assert_eq!(
        body.get("restricted_since_revision"),
        Some(&serde_json::Value::Null)
    );
    f.db.drop().await.unwrap();
}

async fn activate_finance(f: &Fixture) {
    readiness::ready_test_replica(&f.db).await;
    readiness::stop_test_replica(&f.db).await;
}

async fn take_activation(f: &Fixture) -> Document {
    f.db.collection::<Document>(ROLLOUTS)
        .find_one_and_delete(doc! {"capability":CAPABILITY})
        .await
        .unwrap()
        .unwrap()
}

async fn add_v3_replica(f: &Fixture) {
    let sibling = readiness::overlapping_test_replica(&f.db).await;
    readiness::remove_test_replica_capability(&f.db, &sibling, CAPABILITY).await;
}

async fn stored_wallet(f: &Fixture) -> Document {
    // The typed history synthesizes a period for a legacy restriction.
    f.db.collection::<Document>(WALLETS)
        .find_one(doc! {"owner_id":&f.owner})
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn standing_adopts_an_unchanged_restriction_after_finance_activation() {
    let (f, router, token) = setup("standing_adoption").await;
    enable(&f).await;
    change(&f, doc! {"balance_credits":Credits::ZERO}).await;
    let path = format!("/standing/{}", f.owner);
    let read = || call_raw(&router, Some(&token), "GET", &path, vec![]);
    let (status, body) = read().await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["reason_code"], "credits_exhausted");
    assert_eq!(body["standing_revision"], "1");
    assert_eq!(body["restricted_since_revision"], "1");
    let mut worker = Worker::default();
    worker.pass(&f.billing).await.unwrap();
    let before = stored_wallet(&f).await;
    assert!(!before.contains_key("cma_restrictions"));
    assert_eq!(count(&f).await, 1);

    activate_finance(&f).await;
    // An incompatible live replica blocks debit but cannot interrupt history.
    add_v3_replica(&f).await;
    worker.pass(&f.billing).await.unwrap();
    let adopted = stored_wallet(&f).await;
    assert_eq!(adopted.get("cma_standing"), before.get("cma_standing"));
    let expected = doc! {"cma_restrictions":[{"start_ms":0_i64,"end_ms":null}]};
    assert_eq!(
        adopted.get("cma_restrictions"),
        expected.get("cma_restrictions")
    );
    assert_eq!(count(&f).await, 1);

    // Even with an existing period, recovery publishes independently.
    let activation = take_activation(&f).await;
    change(&f, doc! {"balance_credits":Credits::from_whole(10)}).await;
    assert_eq!(read().await.1["reason_code"], "ok");
    assert_eq!(
        stored_wallet(&f).await.get("cma_restrictions"),
        adopted.get("cma_restrictions")
    );
    f.db.collection::<Document>(ROLLOUTS)
        .insert_one(activation)
        .await
        .unwrap();
    assert_eq!(read().await.1["standing_revision"], "2");
    let history = standing::RestrictionHistory::read(&f.db, None, &f.owner)
        .await
        .unwrap();
    assert_eq!(history.periods.len(), 1);
    assert!(history.periods[0].end_ms.is_some());
    assert_eq!(count(&f).await, 2);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn standing_publishes_rollout_exit_for_a_nonpayer_before_activation() {
    let (f, router, token) = setup_debit("standing_other_owner").await;
    select_payer(&f).await;
    let path = format!("/standing/{}", f.owner);
    let read = || call_raw(&router, Some(&token), "GET", &path, vec![]);
    let activation = take_activation(&f).await;
    assert_eq!(read().await.0, StatusCode::SERVICE_UNAVAILABLE);

    // The owner was restricted on v3. A different payer is selected now.
    change(
        &f,
        doc! {"cma_standing":{"reason":"credits_exhausted","revision":1_i64,
        "restricted_since_revision":1_i64,"watch":true}},
    )
    .await;
    f.db.collection::<Document>(SETTINGS)
        .update_one(
            doc! {},
            doc! {"$set":{"fixture_payer":Uuid::new_v4().to_string()}},
        )
        .await
        .unwrap();
    let (status, body) = read().await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["reason_code"], "not_billed");
    assert_eq!(body["standing_revision"], "2");
    assert_eq!(body["restricted_since_revision"], serde_json::Value::Null);
    assert!(!stored_wallet(&f).await.contains_key("cma_restrictions"));
    assert_eq!(count(&f).await, 1);

    f.db.collection::<Document>(ROLLOUTS)
        .insert_one(activation)
        .await
        .unwrap();
    select_payer(&f).await;
    add_v3_replica(&f).await;
    assert_eq!(read().await.0, StatusCode::SERVICE_UNAVAILABLE);
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn standing_retains_each_stop_and_closes_an_unpublished_crossing() {
    let (f, router, token) = setup("standing_multiple_stops").await;
    activate_finance(&f).await;
    enable(&f).await;
    active(&f).await;
    let path = format!("/standing/{}", f.owner);
    let read = || call_raw(&router, Some(&token), "GET", &path, vec![]);
    let start = Utc::now();
    for (i, balance) in [0, 1, 0, 10].into_iter().enumerate() {
        let at = start + Duration::seconds(i as i64);
        change(
            &f,
            doc! {"balance_credits":Credits::from_whole(balance),"suspended":false},
        )
        .await;
        assert_eq!(standing::CLOCK.scope(at, read()).await.0, StatusCode::OK);
        if balance == 0 {
            change(&f, doc! {"suspended":true}).await;
            let held = standing::CLOCK
                .scope(at + Duration::milliseconds(500), read())
                .await
                .1;
            assert_eq!(held["reason_code"], "wallet_on_hold");
        }
    }
    let periods = standing::RestrictionHistory::read(&f.db, None, &f.owner)
        .await
        .unwrap()
        .periods;
    assert_eq!(periods.len(), 2);
    for (i, p) in periods.iter().enumerate() {
        assert_eq!(p.start_ms, start.timestamp_millis() + 2000 * i as i64);
        assert_eq!(p.end_ms, Some(p.start_ms + 1000));
    }
    let revision = count(&f).await;
    f.db.collection::<Document>(WALLETS).update_one(doc!{"owner_id":&f.owner},
        doc!{"$push":{"cma_restrictions":{"start_ms":start.timestamp_millis()+4000,"end_ms":null}}}).await.unwrap();
    standing::CLOCK
        .scope(
            start + Duration::seconds(5),
            Worker::default().pass(&f.billing),
        )
        .await
        .unwrap();
    assert_eq!(count(&f).await, revision);
    let history = standing::RestrictionHistory::read(&f.db, None, &f.owner)
        .await
        .unwrap();
    assert_eq!(history.periods.len(), 3);
    assert_eq!(
        history.periods[2].end_ms,
        Some(start.timestamp_millis() + 5000)
    );
    f.db.drop().await.unwrap();
}

mod crossing;

async fn setup_debit(name: &str) -> (Fixture, Router, String) {
    let mut f = fixture(name).await;
    activate_finance(&f).await;
    Arc::make_mut(&mut f.billing.config).sandbox_usage.debit = true;
    let (f, router, token) = configure(f).await;
    enable(&f).await;
    f.db.collection::<Document>(crate::models::sandbox_usage::prepaid_policy::COLLECTION_NAME)
        .insert_one(doc!{"service_id":&f.service.id,"effective_at_ms":0_i64,"schema_version":1,
            "policy_version":"floor","revision":1_i64,"currency":"USD","buffer_credits":Credits::from_whole(5)}).await.unwrap();
    (f, router, token)
}

#[tokio::test]
async fn debit_standing_is_scoped_and_requires_low_at_least_the_buffer() {
    let (f, _, _) = setup_debit("standing_low_buffer").await;
    let settings = f.db.collection::<Document>(SETTINGS);
    let read = || {
        f.billing
            .standing(f.producer.id(), READ_SCOPE, &f.producer.token_jti, &f.owner)
    };
    change(&f, doc! {"balance_credits":Credits::from_pico(1).unwrap()}).await;
    assert!(read().await.is_err());
    settings
        .update_one(doc! {}, doc! {"$set":{"fixture_payer":&f.owner}})
        .await
        .unwrap();
    assert!(read().await.is_err());
    assert_eq!(count(&f).await, 0);
    select_payer(&f).await;
    let (cold, _) = read().await.unwrap();
    assert_eq!(cold.reason, standing::Reason::Ok);
    assert!(cold.low);
    change(&f, doc! {"balance_credits":Credits::ZERO}).await;
    crossing::baseline(&f, 10).await;
    let (empty, _) = read().await.unwrap();
    assert_eq!(empty.reason, standing::Reason::CreditsExhausted);
    assert_eq!(empty.restricted_since_revision, Some(empty.revision));
    f.db.drop().await.unwrap();
}

#[tokio::test]
async fn leaving_selection_clears_the_notice_but_keeps_paused_disk_waived_until_recovery() {
    for legacy in [false, true] {
        let (f, router, token) = setup_debit("standing_selection_gap").await;
        select_payer(&f).await;
        change(&f, doc! {"balance_credits":Credits::ZERO}).await;
        crossing::baseline(&f, 10).await;
        let path = format!("/standing/{}", f.owner);
        let start = Utc::now();
        let at = |seconds| start + Duration::seconds(seconds);
        let read = |seconds| {
            standing::CLOCK.scope(
                at(seconds),
                call_raw(&router, Some(&token), "GET", &path, vec![]),
            )
        };
        assert_eq!(read(0).await.1["funding_state"], "restricted");
        if legacy {
            f.db.collection::<Document>(WALLETS)
                .update_one(
                    doc! {"owner_id":&f.owner},
                    doc! {"$unset":{"cma_restrictions":""}},
                )
                .await
                .unwrap();
        }
        f.db.collection::<Document>(SETTINGS)
            .update_one(
                doc! {},
                doc! {"$set":{"fixture_payer":Uuid::new_v4().to_string()}},
            )
            .await
            .unwrap();
        let (status, excluded) = read(1).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(excluded["funding_state"], "normal");
        assert_eq!(excluded["reason_code"], "not_billed");
        assert_eq!(
            excluded.get("restricted_since_revision"),
            Some(&serde_json::Value::Null)
        );
        let history = || standing::RestrictionHistory::read(&f.db, None, &f.owner);
        let open = history().await.unwrap().periods;
        assert_eq!(open.len(), 1);
        assert_eq!(
            open[0].start_ms,
            if legacy { 0 } else { start.timestamp_millis() }
        );
        assert_eq!(open[0].end_ms, None);

        select_payer(&f).await;
        assert_eq!(read(3).await.1["reason_code"], "credits_exhausted");
        change(&f, doc! {"balance_credits":Credits::from_whole(10)}).await;
        assert_eq!(read(4).await.1["reason_code"], "ok");
        let periods = history().await.unwrap().periods;
        assert_eq!(periods.len(), 1);
        assert_eq!(periods[0].start_ms, open[0].start_ms);
        assert_eq!(periods[0].end_ms, Some(at(4).timestamp_millis()));
        let waived = |from, to| {
            standing::rules::is_usage_waived(
                [0, 0, 1],
                0,
                at(from).timestamp_millis(),
                at(to).timestamp_millis(),
                &periods,
                false,
            )
        };
        assert!(waived(1, 3));
        assert!(waived(2, 5));
        assert!(!waived(4, 5));
        f.db.drop().await.unwrap();
    }
}
