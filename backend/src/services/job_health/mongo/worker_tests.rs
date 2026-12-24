//! Exercise the recurring passes against the driver command monitor.
use super::{
    DbJob,
    page_tests::{add, budget, database, flag, id},
};
use crate::{
    handlers::{node_ws, nyxbot},
    services::{feature_flag_service as flags, machine_external_service as external},
    test_utils as t,
};
use bson::{DateTime, Document, doc};

fn later() -> DateTime {
    DateTime::from_millis(DateTime::now().timestamp_millis() + 3_600_000)
}

#[tokio::test]
async fn watches_read_targets_in_pages_and_resolve_past_bad_links() {
    let db = database("watch_pages").await;
    let state = t::test_app_state(db.clone());
    let pass = || nyxbot::process_watches(&state);
    let watches = db.collection::<Document>("nyxbot_watches");
    let now = DateTime::now();
    let expires = later();
    budget(DbJob::Watches, pass(), 1).await.unwrap();
    for (from, to) in [(0, 1), (1, 100), (100, 300)] {
        add(&db,"nyxbot_watches",(from..to).map(|i|doc!{"_id":id(i),"user_id":id(i),"conversation_id":id(i),"platform":"discord","agent_id":id(i),"kind":"connect_link","status":"pending","connect_link_id":id(i),"created_at":DateTime::from_millis(now.timestamp_millis()+i as i64),"expires_at":expires})).await;
        add(&db,"connect_links",(from..to).map(|i|doc!{"_id":id(i),"user_id":id(i),"service_slug":id(i),"service_id":id(i),"token_hash":id(i),"status":"pending","created_at":now,"expires_at":expires})).await;
        add(&db,"channel_connect_links",(from..to).map(|i|doc!{"_id":id(i),"user_id":id(i),"created_by_user_id":id(i),"token_hash":id(i),"label":"test","platform":"discord","status":"pending","created_at":now,"expires_at":expires,"delivery_attempts":0_i32})).await;
        for kind in [
            "channel_bot",
            "machine_update",
            "machine_setup",
            "machine_control",
            "trigger_created",
            "connect_link",
        ] {
            watches
                .update_many(doc! {}, doc! {"$set":{"kind":kind}})
                .await
                .unwrap();
            budget(
                DbJob::Watches,
                pass(),
                if kind == "machine_update" { 4 } else { 3 },
            )
            .await
            .unwrap();
        }
    }
    watches
        .update_many(doc! {}, doc! {"$unset":{"checked_at":""}})
        .await
        .unwrap();
    watches
        .update_one(doc! {"_id":id(200)}, doc! {"$set":{"kind":"channel_bot"}})
        .await
        .unwrap();
    db.collection::<Document>("channel_connect_links")
        .update_one(doc! {"_id":id(200)}, doc! {"$unset":{"created_at":""}})
        .await
        .unwrap();
    db.collection::<Document>("connect_links")
        .delete_one(doc! {"_id":id(299)})
        .await
        .unwrap();
    for _ in 0..3 {
        pass().await.unwrap();
    }
    assert_eq!(
        watches
            .count_documents(doc! {"checked_at":{"$exists":true}})
            .await
            .unwrap(),
        300
    );
    assert!(
        watches
            .find_one(doc! {"_id":id(299),"status":"failed","last_error":"not_found"})
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        watches
            .count_documents(doc! {"status":"pending"})
            .await
            .unwrap(),
        299
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn heartbeat_reads_in_pages_and_confirms_a_later_timeout() {
    let db = database("heartbeat_pages").await;
    let state = t::test_app_state(db.clone());
    let manager = &state.node_ws_manager;
    let pass =
        || node_ws::node_ws_manager_heartbeat_sweep(&db, manager, &state.replica_identity, 60);
    let mut rxs = Vec::new();
    budget(DbJob::NodeHeartbeat, pass(), 1).await;
    for (from, to, limit) in [(0, 1, 2), (1, 100, 2), (100, 300, 4)] {
        let now = DateTime::now();
        add(&db,"nodes",(from..to).map(|i| {
            let key=id(i);
            let (tx,rx)=tokio::sync::mpsc::channel(16);
            rxs.push(rx);
            let _=manager.register_connection_with_id(&key,key.clone(),tx);
            doc!{"_id":&key,"user_id":&key,"name":&key,"auth_token_hash":&key,"status":"online","is_active":true,"created_at":now,"updated_at":now,"last_heartbeat_at":now}
        })).await;
        budget(DbJob::NodeHeartbeat, pass(), limit).await;
        assert_eq!(manager.connected_nodes().len(), to);
        assert!(rxs.iter_mut().all(|rx| rx.try_recv().is_ok()));
    }
    let nodes = db.collection::<Document>("nodes");
    let order = manager.connected_nodes();
    let stale = &order[299].0;
    let damaged = &order[298].0;
    nodes
        .update_one(
            doc! {"_id":damaged},
            doc! {"$set":{"last_heartbeat_at":"bad"}},
        )
        .await
        .unwrap();
    nodes
        .update_one(
            doc! {"_id":stale},
            doc! {"$set":{"last_heartbeat_at":DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    pass().await;
    assert!(manager.connection_id(stale).is_none());
    assert!(manager.connection_id(damaged).is_some());
    assert_eq!(manager.connected_nodes().len(), 299);
    db.drop().await.unwrap();
}

fn external_lease(i: usize, expires: DateTime) -> Document {
    let ms = expires.timestamp_millis();
    doc! {"_id":id(i),"kind":"external","job_id":id(i),"node_id":id(i),"expires_at":expires,
    "external_authority":{"principal":{"kind":"api_key","user_id":id(i),"api_key_id":id(i)},
    "context_id":id(i),"generation":1_i64,"mode":"shared_legacy","owner_id":id(i),"actor_id":id(i),
    "node_id":id(i),"runtime_id":id(i),"grant_id":id(i),"grant_revision":1_i64,"assignment_revision":1_i64,
    "lease_id":id(i),"job_id":id(i),"expires_at_ms":ms,"auth_expires_at_ms":ms,"job_expires_at_ms":ms,
    "capabilities":{},"file_roots":[],"services":[]}}
}

#[tokio::test]
async fn external_leases_read_jobs_in_pages_and_expire_past_bad_rows() {
    let db = database("lease_pages").await;
    let state = t::test_app_state(db.clone());
    let pass = || external::maintenance(&state);
    let leases = db.collection::<Document>("machine_authority_leases");
    let jobs = db.collection::<Document>("machine_jobs");
    budget(DbJob::ExternalLeases, pass(), 4).await.unwrap();
    for (from, to, limit) in [(0, 1, 5), (1, 100, 5), (100, 128, 6), (128, 300, 9)] {
        add(
            &db,
            "machine_authority_leases",
            (from..to).map(|i| external_lease(i, later())),
        )
        .await;
        add(&db,"machine_jobs",(from..to).map(|i|doc!{"_id":id(i),"node_id":id(i),"runtime_id":id(i),"state":"finished","retain_until":later()})).await;
        budget(DbJob::ExternalLeases, pass(), limit).await.unwrap();
    }
    leases
        .update_one(
            doc! {"_id":id(0)},
            doc! {"$unset":{"external_authority":""}},
        )
        .await
        .unwrap();
    // The earlier running job cannot be decoded. Its failure must be reported
    // without cancelling the later expiration or inferring revocation.
    jobs.update_many(
        doc! {"_id":{"$in":[id(1),id(299)]}},
        doc! {"$set":{"state":"running"}},
    )
    .await
    .unwrap();
    leases
        .update_one(
            doc! {"_id":id(299)},
            doc! {"$set":{"external_authority.expires_at_ms":0_i64}},
        )
        .await
        .unwrap();
    assert!(pass().await.is_err());
    assert_eq!(leases.count_documents(doc! {}).await.unwrap(), 299);
    assert!(
        leases
            .find_one(doc! {"_id":id(299)})
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        jobs.find_one(doc! {"_id":id(299),"state":"expired"})
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        jobs.find_one(doc! {"_id":id(1),"state":"running"})
            .await
            .unwrap()
            .is_some()
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn transport_switch_reads_pilots_together_and_keeps_independent_platforms() {
    let db = database("transport_pages").await;
    let state = t::test_app_state(db.clone());
    let pass = || nyxbot::switch_to_gateway(&state);
    let now = DateTime::now();
    for (from, to) in [(0, 0), (0, 1), (1, 100), (100, 300)] {
        add(&db,"nyxbot_channels",(from..to).map(|i|doc!{"_id":id(i),"user_id":id(i),"platform":"discord","bot_label":"test","channel_bot_id":id(i),"transport":"direct","status":"active","route_api_key_id":id(i),"route_id":id(i),"created_at":now,"updated_at":now})).await;
        add(&db,"feature_flag_overrides",(from..to).map(|i|doc!{
            "_id":id(i),"flag_key":"nyxbot:gateway-slack","target_kind":"user","target_key":id(i),
            "enabled":true,"created_at":now,"updated_at":now,"updated_by":"test"
        })).await;
        budget(DbJob::TransportSwitch, pass(), 4).await.unwrap();
    }
    let overrides = db.collection::<Document>("feature_flag_overrides");
    overrides.insert_one(doc!{"_id":"pilot","flag_key":"nyxbot:gateway-discord","target_kind":"user","target_key":id(299),"enabled":true,"created_at":now,"updated_at":now,"updated_by":"test"}).await.unwrap();
    flag(&db, "nyxbot:gateway-x", true).await;
    overrides.insert_one(doc!{"_id":"organization","flag_key":"nyxbot:gateway-lark","target_kind":"org","org_user_id":id(350),"enabled":true,"created_at":now,"updated_at":now,"updated_by":"test"}).await.unwrap();
    for ((_, key), targets) in flags::NYXBOT_GATEWAY_FLAGS
        .iter()
        .zip(flags::gateway_targets(&db).await.unwrap())
    {
        let mut expected = flags::flag_enabled_people(&db, key).await.unwrap();
        let mut targets = targets;
        if let Some(ids) = targets.as_mut() {
            ids.sort();
        }
        if let Some(ids) = expected.as_mut() {
            ids.sort();
        }
        assert_eq!(targets, expected);
    }
    overrides
        .update_one(
            doc! {"_id":"organization"},
            doc! {"$unset":{"created_at":""}},
        )
        .await
        .unwrap();
    assert!(flags::gateway_targets(&db).await.is_err());
    // Missing bot prevents dispatch after the live decision.
    pass().await.unwrap();
    let channels = db.collection::<Document>("nyxbot_channels");
    assert_eq!(
        channels
            .count_documents(doc! {"gateway_attempted_at":{"$ne":null}})
            .await
            .unwrap(),
        1
    );
    assert!(
        channels
            .find_one(doc! {"_id":id(299),"gateway_attempted_at":{"$ne":null},"transport":"direct"})
            .await
            .unwrap()
            .is_some()
    );
    db.drop().await.unwrap();
}
