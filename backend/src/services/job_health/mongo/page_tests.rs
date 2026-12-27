//! Count completed attempts on the same task-local path as the private listener.
use super::{DbJob, Metrics, Usage};
use crate::{
    services::{assistant_group_service as groups, billing::wallet_setup},
    test_utils as t,
};
use mongodb::{
    Database,
    bson::{self, Document, doc},
    event::{EventHandler, command::CommandEvent},
};
use std::sync::Arc;

pub(crate) async fn database(prefix: &str) -> Database {
    let metrics = Metrics::default();
    t::connect_transaction_test_database_with_command_handler(
        prefix,
        EventHandler::callback(move |e| match e {
            CommandEvent::Succeeded(e) => metrics.command(None, &e.command_name, false, e.duration),
            CommandEvent::Failed(e) => metrics.command(None, &e.command_name, true, e.duration),
            _ => {}
        }),
    )
    .await
}

pub(crate) async fn budget<T>(job: DbJob, pass: impl Future<Output = T>, limit: u64) -> T {
    job.scope(async {
        let result = pass.await;
        let used = Usage::current().commands;
        eprintln!(
            "{} used {used} commands",
            super::background::LABELS[job as usize]
        );
        assert!(
            (1..=limit).contains(&used),
            "page used {used} commands, expected at most {limit}"
        );
        result
    })
    .await
}

pub(crate) async fn add(db: &Database, name: &str, rows: impl Iterator<Item = Document>) {
    let rows: Vec<_> = rows.collect();
    if !rows.is_empty() {
        db.collection::<Document>(name)
            .insert_many(rows)
            .await
            .unwrap();
    }
}

pub(crate) fn id(i: usize) -> String {
    uuid::Uuid::from_u128(i as u128 + 1).to_string()
}

pub(crate) async fn flag(db: &Database, key: &str, on: bool) {
    let now = bson::DateTime::now();
    db.collection::<Document>("feature_flag_overrides").replace_one(doc!{"_id":key},
    doc!{"_id":key,"flag_key":key,"target_kind":"global","enabled":on,"created_at":now,"updated_at":now,"updated_by":"test"}).upsert(true).await.unwrap();
}

#[tokio::test]
async fn wallet_discovery_reads_in_pages_and_reaches_a_missing_wallet() {
    use crate::models::user::UserType;
    use crate::services::{billing::BillingService, feature_flag_service::BILLING_FLAG_KEY};
    let db = database("wallet_pages").await;
    let mut config = t::test_app_config();
    config.billing_enabled = true;
    let billing = BillingService::new_with_lago(
        db.clone(),
        Arc::new(config),
        Arc::new(crate::billing_integration_tests::FakeLago::default()),
    );
    flag(&db, BILLING_FLAG_KEY, true).await;
    let pass = || wallet_setup::run_once(&db, &billing);
    budget(DbJob::WalletDiscovery, pass(), 8).await.unwrap();
    let now = bson::DateTime::now();
    for (from, to) in [(0, 1), (1, 100), (100, 300)] {
        db.collection("users")
            .insert_many((from..to).map(|i| t::test_user(&id(i), UserType::Person)))
            .await
            .unwrap();
        add(&db,"billing_wallet",(from..to).map(|i|doc!{"_id":id(i),"owner_id":id(i),"lago_customer_id":id(i),"plan_kind":"prepaid","collection_state":"good","balance_synced_at":now,"created_at":now,"updated_at":now})).await;
        budget(DbJob::WalletDiscovery, pass(), 9).await.unwrap();
    }
    db.collection("users")
        .insert_one(t::test_user(&id(300), UserType::Person))
        .await
        .unwrap();
    budget(DbJob::WalletDiscovery, pass(), 9).await.unwrap();
    assert!(billing.get_wallet(&id(300)).await.unwrap().is_none());
    pass().await.unwrap();
    assert!(billing.get_wallet(&id(300)).await.unwrap().is_some());

    // One undecodable wallet must leave healthy owners and later pages reachable.
    let wallets = db.collection::<Document>("billing_wallet");
    wallets
        .update_one(doc! {"_id":id(0)}, doc! {"$set":{"owner_id":[id(0)]}})
        .await
        .unwrap();
    wallets
        .delete_many(doc! {"_id":{"$in":[id(1),id(100)]}})
        .await
        .unwrap();
    let error = pass().await.unwrap_err();
    assert!(
        matches!(
            error,
            crate::errors::AppError::BillingRecoveryFailed {
                failed_units: 1,
                ..
            }
        ),
        "{error}"
    );
    assert_eq!(
        wallets
            .count_documents(doc! {"owner_id":id(0)})
            .await
            .unwrap(),
        1
    );
    assert!(billing.get_wallet(&id(1)).await.unwrap().is_some());
    assert!(billing.get_wallet(&id(100)).await.unwrap().is_none());
    pass().await.unwrap();
    assert!(billing.get_wallet(&id(100)).await.unwrap().is_some());
    db.drop().await.unwrap();
}

#[tokio::test]
async fn group_retry_reads_in_pages_and_rotates_distinct_groups_with_work() {
    use crate::models::assistant_group::{
        COLLECTION_NAME as GROUPS, REQUESTS_COLLECTION_NAME as REQUESTS,
    };
    let db = database("group_pages").await;
    crate::services::assistant_wake_service::ensure_indexes(&db)
        .await
        .unwrap();
    let now = bson::DateTime::now();
    let group = |i| format!("nyxg-{i:032x}");
    let pass = || groups::with_pending(&db);
    // Selection remains valid before and after the additive index build.
    assert!(
        budget(DbJob::GroupRetry, pass(), 1)
            .await
            .unwrap()
            .is_empty()
    );
    groups::index_pending_requests(&db).await.unwrap();
    for (from, to) in [(0, 1), (1, 50), (50, 150)] {
        add(&db,GROUPS,(from..to).map(|i|doc!{"_id":group(i),"user_id":"org","created_by_user_id":"owner","participant_user_ids":["owner"],"name":"test","member_agent_ids":["a"],"lead_agent_id":"a","created_by":"owner","message_count":0,"created_at":now,"updated_at":now})).await;
        add(
            &db,
            REQUESTS,
            (from..to).map(|i| doc! {"group_id":group(i),"pending_agent_ids":[],"created_at":now}),
        )
        .await;
        assert!(
            budget(DbJob::GroupRetry, pass(), 1)
                .await
                .unwrap()
                .is_empty()
        );
    }
    add(
        &db,
        REQUESTS,
        (0..100).map(|_| doc! {"group_id":group(149),"pending_agent_ids":["a"],"created_at":now}),
    )
    .await;
    let rows = budget(DbJob::GroupRetry, pass(), 2).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, group(149));
    add(
        &db,
        REQUESTS,
        (0..50).map(|i| doc! {"group_id":group(i),"pending_agent_ids":["a"],"created_at":now}),
    )
    .await;
    let rows = pass().await.unwrap();
    assert_eq!(rows.len(), 50);
    assert!(!rows.iter().any(|g| g.id == group(149)));

    // A personal follower is still work. Older replicas keep their hinted index.
    let groups = db.collection::<Document>(GROUPS);
    groups
        .update_one(
            doc! {"_id":group(51)},
            doc! {
                "$unset":{"created_by_user_id":""},
                "$set":{"followers":[{"conversation_id":id(1),"since_seq":0,"created_at":now}]}
            },
        )
        .await
        .unwrap();
    assert!(pass().await.unwrap().iter().any(|g| g.id == group(51)));
    groups
        .find_one(doc! {"created_by_user_id":{"$type":"string"}})
        .hint(mongodb::options::Hint::Name(
            crate::services::assistant_wake_service::GROUP_PENDING_INDEX.into(),
        ))
        .await
        .unwrap()
        .unwrap();
    db.drop().await.unwrap();
}

pub(crate) fn bot(i: usize, platform: &str) -> Document {
    let now = bson::DateTime::now();
    doc! {"_id":id(i),"user_id":id(i),"platform":platform,"label":"test","platform_bot_id":id(i),"platform_bot_username":"test",
    "bot_token_encrypted":bson::Binary{subtype:bson::spec::BinarySubtype::Generic,bytes:vec![]},"webhook_registered":true,"webhook_secret_hash":"test","status":"active","is_active":true,"created_at":now,"updated_at":now}
}

#[tokio::test]
async fn channel_delivery_reads_in_pages_and_checks_a_later_route() {
    let db = database("channel_pages").await;
    crate::services::channel_activity_service::ensure_indexes(&db)
        .await
        .unwrap();
    let state = t::test_app_state(db.clone());
    let now = bson::DateTime::now();
    let pass = || crate::handlers::nyxbot::check_deliveries(&state);
    budget(DbJob::ChannelDelivery, pass(), 1).await.unwrap();
    for (from, to) in [(0, 1), (1, 100), (100, 300)] {
        add(&db, "channel_bots", (from..to).map(|i| bot(i, "slack"))).await;
        add(&db,"nyxbot_channels",(from..to).map(|i|doc!{"_id":id(i),"user_id":id(i),"platform":"slack","bot_label":"test","channel_bot_id":id(i),"transport":"direct","status":"active","route_api_key_id":id(i),"route_id":id(i),"created_at":now,"updated_at":now})).await;
        budget(DbJob::ChannelDelivery, pass(), 6).await.unwrap();
    }
    let channels = db.collection::<Document>("nyxbot_channels");
    let later = bson::DateTime::from_millis(now.timestamp_millis() + 10);
    add(&db,"channel_messages",[doc!{"_id":id(301),"user_id":id(299),"channel_bot_id":id(299),"conversation_id":id(299),"platform":"slack","direction":"inbound","content_type":"text","callback_status":"delivered","created_at":later}].into_iter()).await;
    for _ in 0..3 {
        pass().await.unwrap();
    }
    assert!(
        channels
            .find_one(doc! {"_id":id(299),"delivery_seen_at":later,"delivery_status":"ok"})
            .await
            .unwrap()
            .is_some()
    );
    flag(
        &db,
        crate::services::feature_flag_service::DISCORD_GATEWAY_FLAG_KEY,
        false,
    )
    .await;
    for c in ["nyxbot_channels", "channel_bots"] {
        db.collection::<Document>(c)
            .update_many(doc! {}, doc! {"$set":{"platform":"discord"}})
            .await
            .unwrap();
    }
    budget(DbJob::ChannelDelivery, pass(), 11).await.unwrap();

    use crate::models::{org_membership::OrgRole, user::UserType};
    let org = id(500);
    db.collection("users")
        .insert_one(t::test_user(&org, UserType::Org))
        .await
        .unwrap();
    db.collection("org_memberships")
        .insert_many((0..300).map(|i| t::test_membership(&org, &id(i), OrgRole::Admin, None)))
        .await
        .unwrap();
    channels
        .update_many(
            doc! {},
            doc! {"$set":{"platform":"slack","bot_owner_id":&org}},
        )
        .await
        .unwrap();
    budget(DbJob::ChannelDelivery, pass(), 8).await.unwrap();
    // Both routes have activity, but only the second has a readable membership.
    add(&db,"channel_messages",(0..2).map(|i|doc!{"_id":id(302+i),"user_id":&org,"channel_bot_id":id(i),"conversation_id":id(i),"platform":"slack","direction":"inbound","content_type":"text","callback_status":"delivered","created_at":later})).await;
    channels
        .update_many(
            doc! {"_id":{"$in":[id(0),id(1)]}},
            doc! {"$unset":{"delivery_checked_at":""}},
        )
        .await
        .unwrap();
    db.collection::<Document>("org_memberships")
        .update_one(
            doc! {"member_user_id":id(0)},
            doc! {"$unset":{"created_at":""}},
        )
        .await
        .unwrap();
    pass().await.unwrap();
    assert_eq!(
        channels
            .count_documents(doc! {"status":"active"})
            .await
            .unwrap(),
        300
    );
    for i in 0..2 {
        let row = channels
            .find_one(doc! {"_id":id(i)})
            .await
            .unwrap()
            .unwrap();
        assert!(row.get_datetime("delivery_checked_at").is_ok());
        assert_eq!(
            row.get_datetime("delivery_seen_at").ok(),
            (i == 1).then_some(&later)
        );
    }
    db.drop().await.unwrap();
}

#[path = "gateway_page_tests.rs"]
mod gateway;
