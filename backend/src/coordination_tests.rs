use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::TryStreamExt;
use mongodb::{IndexModel, bson::doc};

use crate::models::coordination::{
    CoordinationHolder, EVENT_DEDUP_COLLECTION_NAME, LEASE_COLLECTION_NAME,
    RATE_WINDOW_COLLECTION_NAME, REPLAY_COLLECTION_NAME, SLOT_COLLECTION_NAME,
    TOKEN_BUCKET_COLLECTION_NAME, TokenBucketRecord,
};
use crate::services::cluster_slot_service::RenewableSlotManager;
use crate::services::coordination_service::{
    self, ClusterLeaseRuntime, EventDedupClaimResult, EventDedupStore, LeaseStore, RateWindowStore,
    ReplayStore, SlotStore, TokenBucketStore,
};
use crate::test_utils::connect_test_database;

fn holder(instance: &str, generation: &str) -> CoordinationHolder {
    CoordinationHolder {
        instance_id: instance.to_string(),
        generation_id: generation.to_string(),
    }
}

#[tokio::test]
async fn coordination_collections_have_ttl_indexes() {
    let Some(db) = connect_test_database("coordination_indexes").await else {
        return;
    };
    coordination_service::ensure_indexes(&db)
        .await
        .expect("create coordination indexes");

    for collection_name in [
        LEASE_COLLECTION_NAME,
        REPLAY_COLLECTION_NAME,
        RATE_WINDOW_COLLECTION_NAME,
        TOKEN_BUCKET_COLLECTION_NAME,
        SLOT_COLLECTION_NAME,
        EVENT_DEDUP_COLLECTION_NAME,
    ] {
        let indexes: Vec<IndexModel> = db
            .collection::<mongodb::bson::Document>(collection_name)
            .list_indexes()
            .await
            .expect("list coordination indexes")
            .try_collect()
            .await
            .expect("read coordination indexes");
        assert!(
            indexes.iter().any(|index| {
                index
                    .options
                    .as_ref()
                    .and_then(|options| options.expire_after)
                    == Some(Duration::from_secs(0))
            }),
            "{collection_name} must have an expires_at TTL index"
        );
    }
}

#[tokio::test]
async fn named_lease_is_exclusive_and_release_is_fenced() {
    let Some(db) = connect_test_database("coordination_lease").await else {
        return;
    };
    let first_holder = holder("pod-a", "generation-a");
    let second_holder = holder("pod-b", "generation-b");
    let ttl = Duration::from_secs(30);

    let first = LeaseStore::acquire(&db, "telegram-poller", &first_holder, ttl)
        .await
        .expect("acquire first lease")
        .expect("first holder wins");
    assert!(
        LeaseStore::acquire(&db, "telegram-poller", &second_holder, ttl)
            .await
            .expect("contending acquire")
            .is_none()
    );

    let mut stale = first.clone();
    stale.lease_id = uuid::Uuid::new_v4().to_string();
    assert!(
        !LeaseStore::renew(&db, &stale, ttl)
            .await
            .expect("stale renew")
    );
    assert!(
        !LeaseStore::release(&db, &stale)
            .await
            .expect("stale release")
    );
    assert!(
        LeaseStore::renew(&db, &first, ttl)
            .await
            .expect("owner renew")
    );
    assert!(
        LeaseStore::release(&db, &first)
            .await
            .expect("owner release")
    );
    assert!(
        LeaseStore::acquire(&db, "telegram-poller", &second_holder, ttl)
            .await
            .expect("acquire after release")
            .is_some()
    );
}

#[tokio::test]
async fn live_lease_renews_in_its_acquisition_millisecond() {
    let db = connect_test_database("lease_unchanged").await.unwrap();
    let ttl = Duration::from_secs(30);
    let token = LeaseStore::acquire(&db, "work", &holder("a", "first"), ttl)
        .await
        .unwrap()
        .unwrap();
    let leases = db.collection::<mongodb::bson::Document>(LEASE_COLLECTION_NAME);
    let before = leases.find_one(doc! {}).await.unwrap().unwrap();
    let at = *before.get_datetime("updated_at").unwrap();
    let renewed = coordination_service::TEST_LEASE_WRITE_AT
        .scope(at, LeaseStore::renew(&db, &token, ttl))
        .await
        .unwrap();
    assert_eq!(leases.find_one(doc! {}).await.unwrap().unwrap(), before);
    assert!(renewed);
}

#[tokio::test]
async fn expired_lease_cannot_renew_before_takeover() {
    let db = connect_test_database("lease_expired").await.unwrap();
    let ttl = Duration::from_secs(30);
    let token = LeaseStore::acquire(&db, "work", &holder("a", "first"), ttl)
        .await
        .unwrap()
        .unwrap();
    let leases = db.collection::<mongodb::bson::Document>(LEASE_COLLECTION_NAME);
    let expired = mongodb::bson::DateTime::from_millis(0);
    leases
        .update_one(doc! {"_id": "work"}, doc! {"$set": {"expires_at": expired}})
        .await
        .unwrap();
    assert!(!LeaseStore::renew(&db, &token, ttl).await.unwrap());
    let saved = leases.find_one(doc! {}).await.unwrap().unwrap();
    assert_eq!(saved.get_datetime("expires_at").unwrap(), &expired);
}

#[tokio::test]
async fn replaced_holder_cannot_renew_a_successors_lease() {
    let db = connect_test_database("lease_replaced").await.unwrap();
    let ttl = Duration::from_secs(30);
    let old = LeaseStore::acquire(&db, "work", &holder("a", "first"), ttl)
        .await
        .unwrap()
        .unwrap();
    assert!(LeaseStore::release(&db, &old).await.unwrap());
    let new = LeaseStore::acquire(&db, "work", &holder("a", "second"), ttl)
        .await
        .unwrap()
        .unwrap();
    assert!(!LeaseStore::renew(&db, &old, ttl).await.unwrap());
    let mut wrong_generation = new.clone();
    wrong_generation.holder = old.holder;
    assert!(
        !LeaseStore::renew(&db, &wrong_generation, ttl)
            .await
            .unwrap()
    );
    assert!(LeaseStore::renew(&db, &new, ttl).await.unwrap());
}

#[tokio::test]
async fn duplicate_checkpoint_still_confirms_live_ownership() {
    let db = connect_test_database("lease_checkpoint_repeat")
        .await
        .unwrap();
    let token = LeaseStore::acquire(&db, "work", &holder("a", "first"), Duration::from_secs(30))
        .await
        .unwrap()
        .unwrap();
    coordination_service::TEST_LEASE_WRITE_AT
        .scope(mongodb::bson::DateTime::now(), async {
            for _ in 0..2 {
                assert!(
                    LeaseStore::store_checkpoint(&db, &token, 42_i64.into())
                        .await
                        .unwrap()
                );
            }
        })
        .await;
    assert_eq!(
        LeaseStore::load_checkpoint(&db, &token).await.unwrap(),
        Some(42_i64.into())
    );
}

#[tokio::test]
async fn live_event_claim_renews_in_its_claim_millisecond() {
    let db = connect_test_database("claim_unchanged").await.unwrap();
    let ttl = Duration::from_secs(30);
    let EventDedupClaimResult::Claimed(claim) =
        EventDedupStore::claim(&db, "channel", "chat", "event", ttl)
            .await
            .unwrap()
    else {
        panic!("fresh event");
    };
    let events = db.collection::<mongodb::bson::Document>(EVENT_DEDUP_COLLECTION_NAME);
    let before = events.find_one(doc! {}).await.unwrap().unwrap();
    let at = *before.get_datetime("updated_at").unwrap();
    let renewed = coordination_service::TEST_LEASE_WRITE_AT
        .scope(at, EventDedupStore::renew(&db, &claim, ttl))
        .await
        .unwrap();
    assert_eq!(events.find_one(doc! {}).await.unwrap().unwrap(), before);
    assert!(renewed);
    assert!(EventDedupStore::commit(&db, &claim, ttl).await.unwrap());
    assert!(!EventDedupStore::renew(&db, &claim, ttl).await.unwrap());
}

#[tokio::test]
async fn expired_named_lease_can_be_taken_over() {
    let Some(db) = connect_test_database("coordination_lease_expiry").await else {
        return;
    };
    let first = LeaseStore::acquire(
        &db,
        "oauth:key-1",
        &holder("pod-a", "generation-a"),
        Duration::from_millis(80),
    )
    .await
    .expect("acquire first")
    .expect("first lease");
    tokio::time::sleep(Duration::from_millis(120)).await;

    let replacement = LeaseStore::acquire(
        &db,
        "oauth:key-1",
        &holder("pod-b", "generation-b"),
        Duration::from_secs(30),
    )
    .await
    .expect("take over expired lease")
    .expect("replacement lease");
    assert_ne!(first.lease_id, replacement.lease_id);
    assert!(
        !LeaseStore::release(&db, &first)
            .await
            .expect("stale release")
    );
}

#[tokio::test]
async fn checkpoint_is_fenced_and_survives_lease_handoff() {
    let Some(db) = connect_test_database("coordination_lease_checkpoint").await else {
        eprintln!("skipping checkpoint lease test: no local MongoDB available");
        return;
    };
    let first_holder = holder("pod-a", "generation-a");
    let second_holder = holder("pod-b", "generation-b");
    let ttl = Duration::from_secs(30);
    let first = LeaseStore::acquire(&db, "telegram-poller", &first_holder, ttl)
        .await
        .expect("acquire first")
        .expect("first lease");

    assert!(
        LeaseStore::store_checkpoint(&db, &first, mongodb::bson::Bson::Int64(42))
            .await
            .expect("store checkpoint")
    );
    assert_eq!(
        LeaseStore::load_checkpoint(&db, &first)
            .await
            .expect("load checkpoint"),
        Some(mongodb::bson::Bson::Int64(42))
    );
    assert!(
        LeaseStore::release(&db, &first)
            .await
            .expect("release checkpoint lease")
    );
    assert!(
        !LeaseStore::store_checkpoint(&db, &first, mongodb::bson::Bson::Int64(43))
            .await
            .expect("stale checkpoint write")
    );

    let second = LeaseStore::acquire(&db, "telegram-poller", &second_holder, ttl)
        .await
        .expect("acquire replacement")
        .expect("replacement lease");
    assert_eq!(
        LeaseStore::load_checkpoint(&db, &second)
            .await
            .expect("replacement loads checkpoint"),
        Some(mongodb::bson::Bson::Int64(42))
    );
}

#[tokio::test]
async fn renewal_loss_cancels_fenced_operation() {
    struct DropSignal(Arc<AtomicBool>);
    impl Drop for DropSignal {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    let Some(db) = connect_test_database("coordination_lease_cancel").await else {
        eprintln!("skipping lease cancellation test: no local MongoDB available");
        return;
    };
    let runtime = ClusterLeaseRuntime::new(
        holder("pod-a", "generation-a"),
        Duration::from_millis(200),
        Duration::from_millis(20),
    );
    let lease = runtime
        .acquire(&db, "cancel-on-fence-loss")
        .await
        .expect("acquire lease")
        .expect("lease acquired");
    let release_token = lease.clone();
    let operation_db = db.clone();
    let dropped = Arc::new(AtomicBool::new(false));
    let operation_dropped = dropped.clone();
    let (started_tx, started_rx) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        runtime
            .run_while_renewed(&operation_db, &lease, async move {
                let _drop_signal = DropSignal(operation_dropped);
                let _ = started_tx.send(());
                futures::future::pending::<()>().await;
            })
            .await
    });

    started_rx.await.expect("operation started");
    assert!(
        LeaseStore::release(&db, &release_token)
            .await
            .expect("force lease loss")
    );
    let result = tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("renewal detected lease loss")
        .expect("operation task joined");
    assert!(result.is_none());
    assert!(dropped.load(Ordering::SeqCst));
}

#[tokio::test]
async fn replay_insert_is_first_writer_wins_across_callers() {
    let Some(db) = connect_test_database("coordination_replay").await else {
        return;
    };
    let db = Arc::new(db);
    let attempts = (0..12).map(|_| {
        let db = Arc::clone(&db);
        tokio::spawn(async move {
            ReplayStore::claim(&db, "dpop", "same-jti", Duration::from_secs(600))
                .await
                .expect("replay insert")
        })
    });
    let results = futures::future::join_all(attempts).await;
    assert_eq!(
        results
            .into_iter()
            .filter(|result| *result.as_ref().expect("task joined"))
            .count(),
        1
    );
}

#[tokio::test]
async fn fixed_window_counter_never_admits_above_the_global_limit() {
    let Some(db) = connect_test_database("coordination_rate").await else {
        return;
    };
    let db = Arc::new(db);
    // Windows are epoch-aligned 30 s bins: a burst that straddles a boundary
    // would legitimately admit five more, so start it with headroom.
    crate::test_utils::ensure_rate_window_headroom(
        Duration::from_secs(30),
        Duration::from_secs(10),
    )
    .await;
    let attempts = (0..24).map(|_| {
        let db = Arc::clone(&db);
        tokio::spawn(async move {
            RateWindowStore::admit(&db, "auth", "198.51.100.7", 5, Duration::from_secs(30))
                .await
                .expect("rate admission")
        })
    });
    let results = futures::future::join_all(attempts).await;
    // Concurrent calls may straddle a wall-clock window boundary. Enforce the
    // cap within each returned window, rather than across different windows.
    let mut windows = std::collections::BTreeMap::new();
    for result in results {
        let admission = result.expect("task joined");
        let (attempted, allowed) = windows.entry(admission.reset_at).or_insert((0, 0));
        *attempted += 1;
        *allowed += usize::from(admission.allowed);
    }
    for (reset_at, (attempted, allowed)) in windows {
        assert_eq!(allowed, attempted.min(5), "window ending at {reset_at}");
    }
    let separate = RateWindowStore::admit(&db, "auth", "203.0.113.9", 5, Duration::from_secs(30))
        .await
        .expect("separate rate admission");
    assert!(separate.allowed);
    assert_eq!(separate.remaining, 4);
    assert!(separate.reset_at > chrono::Utc::now());
}

#[tokio::test]
async fn token_bucket_never_admits_above_the_cluster_wide_burst() {
    let Some(db) = connect_test_database("coordination_token_bucket").await else {
        return;
    };
    let db = Arc::new(db);
    let attempts = (0..24).map(|_| {
        let db = Arc::clone(&db);
        tokio::spawn(async move {
            TokenBucketStore::admit(&db, "agent", "key-1", 1, 5)
                .await
                .expect("token admission")
        })
    });
    let results = futures::future::join_all(attempts).await;
    let allowed: Vec<_> = results
        .into_iter()
        .map(|result| result.expect("task joined"))
        .filter(|admission| admission.allowed)
        .collect();
    assert!(
        allowed.len() >= 5,
        "initial burst capacity must be available"
    );
    let first = allowed
        .iter()
        .min_by_key(|admission| admission.reset_at)
        .expect("initial admission");
    assert_eq!(first.remaining, 4);
    // The first admission consumes one token from a full bucket, so its
    // full-refill deadline is exactly one second after MongoDB's admission time.
    // Concurrent admits may span refills; count their server-time budget too.
    let first_admitted_at = first.reset_at - chrono::Duration::seconds(1);
    let bucket = db
        .collection::<TokenBucketRecord>(TOKEN_BUCKET_COLLECTION_NAME)
        .find_one(doc! { "namespace": "agent" })
        .await
        .expect("read final bucket state")
        .expect("bucket exists");
    let elapsed_ms = (bucket.last_refill_at - first_admitted_at).num_milliseconds();
    let refilled = usize::try_from(elapsed_ms)
        .expect("MongoDB refill time must not precede the first admission")
        / 1_000;
    let max_admitted = 5 + refilled;
    eprintln!(
        "token bucket: {} admitted over {elapsed_ms} ms of MongoDB refill time; budget {max_admitted}",
        allowed.len()
    );
    assert!(
        allowed.len() <= max_admitted,
        "{} admissions exceed burst plus observed refill budget {max_admitted}",
        allowed.len()
    );

    let separate = TokenBucketStore::admit(&db, "trigger", "key-1", 1, 5)
        .await
        .expect("namespace-isolated admission");
    assert!(separate.allowed);
    assert_eq!(separate.remaining, 4);
}

#[tokio::test]
async fn token_bucket_refills_using_mongodb_time() {
    let Some(db) = connect_test_database("coordination_token_refill").await else {
        return;
    };
    for _ in 0..2 {
        assert!(
            TokenBucketStore::admit(&db, "agent", "key-1", 1, 2)
                .await
                .expect("initial admission")
                .allowed
        );
    }
    assert!(
        !TokenBucketStore::admit(&db, "agent", "key-1", 1, 2)
            .await
            .expect("empty admission")
            .allowed
    );
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    assert!(
        TokenBucketStore::admit(&db, "agent", "key-1", 1, 2)
            .await
            .expect("refilled admission")
            .allowed
    );
}

#[tokio::test]
async fn global_slots_enforce_cap_and_fence_release() {
    let Some(db) = connect_test_database("coordination_slots").await else {
        return;
    };
    let owner = holder("pod-a", "generation-a");
    let ttl = Duration::from_secs(30);
    let first = SlotStore::acquire(&db, "ssh", "user-1", 2, &owner, ttl)
        .await
        .expect("first slot")
        .expect("slot available")
        .token;
    let second = SlotStore::acquire(&db, "ssh", "user-1", 2, &owner, ttl)
        .await
        .expect("second slot")
        .expect("slot available")
        .token;
    assert_ne!(first.slot, second.slot);
    assert_eq!(first.namespace, "ssh");
    assert!(!first.scope_hash.is_empty());
    assert!(
        SlotStore::renew(&db, &first, ttl)
            .await
            .expect("slot renew")
    );
    assert!(
        SlotStore::acquire(&db, "ssh", "user-1", 2, &owner, ttl)
            .await
            .expect("third slot")
            .is_none()
    );

    let mut stale = first.clone();
    stale.lease_id = uuid::Uuid::new_v4().to_string();
    assert!(
        !SlotStore::release(&db, &stale)
            .await
            .expect("stale release")
    );
    assert!(
        SlotStore::release(&db, &first)
            .await
            .expect("owner release")
    );
    assert!(
        SlotStore::acquire(&db, "ssh", "user-1", 2, &owner, ttl)
            .await
            .expect("replacement slot")
            .is_some()
    );
}

#[tokio::test]
async fn renewable_slot_survives_rejected_renewal_and_recovers() {
    use mongodb::event::{EventHandler, command::CommandEvent};
    let rejected = Arc::new(tokio::sync::Notify::new());
    let observed = rejected.clone();
    let db = crate::test_utils::connect_test_database_with_command_handler(
        "slot_transient_renewal",
        EventHandler::callback(move |event| {
            if let CommandEvent::Succeeded(event) = event
                && event.command_name == "update"
                && event.reply.contains_key("writeErrors")
            {
                observed.notify_one();
            }
        }),
    )
    .await
    .unwrap();
    // Permit acquisition but reject renewals until the validator is lifted.
    db.run_command(doc! {"create": SLOT_COLLECTION_NAME,
    "validator": {"$expr": {"$eq": ["$acquired_at", "$updated_at"]}}})
        .await
        .unwrap();
    let ttl = Duration::from_secs(3);
    let manager = RenewableSlotManager::new(
        db.clone(),
        holder("pod-a", "generation-a"),
        ttl,
        Duration::from_millis(50),
    );
    let guard = manager.acquire("test", "owner", 1).await.unwrap().unwrap();
    tokio::time::timeout(ttl, rejected.notified())
        .await
        .expect("renewal was rejected");
    db.run_command(doc! {"collMod": SLOT_COLLECTION_NAME, "validator": {}})
        .await
        .unwrap();
    tokio::select! {
        () = guard.cancelled() => panic!("transient write rejection cancelled a live slot"),
        () = tokio::time::sleep(ttl) => {}
    }
    assert!(manager.acquire("test", "owner", 1).await.unwrap().is_none());
}

#[tokio::test]
async fn capacity_slot_keeps_a_matched_renewal_across_its_previous_deadline() {
    use mongodb::event::{EventHandler, command::CommandEvent};
    use tokio::time::{Instant, advance, pause, resume};

    let dispatched = Arc::new(tokio::sync::Notify::new());
    let observed = dispatched.clone();
    let db = crate::test_utils::connect_test_database_with_command_handler(
        "slot_late_reply",
        EventHandler::callback(move |event| {
            if let CommandEvent::Started(event) = event
                && event.command.get_str("update") == Ok(SLOT_COLLECTION_NAME)
                && !event.command.contains_key("autocommit")
            {
                observed.notify_one();
            }
        }),
    )
    .await
    .unwrap();
    let ttl = Duration::from_secs(60);
    let interval = Duration::from_secs(20);
    let manager =
        RenewableSlotManager::new(db.clone(), holder("pod-a", "generation-a"), ttl, interval);
    let guard = manager
        .acquire("capacity", "owner", 1)
        .await
        .unwrap()
        .unwrap();
    let acquired = Instant::now();
    let mut transaction = db.client().start_session().await.unwrap();
    transaction.start_transaction().await.unwrap();
    db.collection::<mongodb::bson::Document>(SLOT_COLLECTION_NAME)
        .update_one(doc! {}, doc! {"$set": {"test_lock": true}})
        .session(&mut transaction)
        .await
        .unwrap();

    // Advance only the client's clock. MongoDB still has a live fence when the
    // transaction releases its lock and the outstanding renewal can match.
    pause();
    advance(interval).await;
    resume();
    tokio::time::timeout(interval, dispatched.notified())
        .await
        .expect("first renewal dispatched");
    pause();
    advance((acquired + ttl).saturating_duration_since(Instant::now())).await;
    resume();
    transaction.abort_transaction().await.unwrap();
    tokio::select! {
        biased;
        () = guard.cancelled() => panic!("capacity lost before the matching write returned"),
        result = tokio::time::timeout(interval, dispatched.notified()) => {
            result.expect("confirmed renewal must schedule the next one");
        }
    }
}

#[tokio::test]
async fn renewable_slot_expires_while_a_renewal_write_is_blocked() {
    let db = crate::test_utils::connect_transaction_test_database("slot_blocked_renewal").await;
    let ttl = Duration::from_secs(2);
    let manager = RenewableSlotManager::new(
        db.clone(),
        holder("pod-a", "generation-a"),
        ttl,
        Duration::from_millis(400),
    );
    let start = tokio::time::Instant::now();
    let guard = manager
        .acquire_exclusive("exclusive", "owner")
        .await
        .unwrap()
        .unwrap();
    let mut transaction = db.client().start_session().await.unwrap();
    transaction.start_transaction().await.unwrap();
    let rows = db.collection::<mongodb::bson::Document>(SLOT_COLLECTION_NAME);
    rows.update_one(doc! {}, doc! {"$set": {"test_lock": true}})
        .session(&mut transaction)
        .await
        .unwrap();
    let expired = tokio::time::timeout(ttl * 2, guard.cancelled()).await;
    transaction.abort_transaction().await.unwrap();
    expired.expect("expiry must interrupt work even with a renewal outstanding");
    assert!(start.elapsed() >= ttl);
}

#[tokio::test]
async fn renewable_slot_signals_when_its_fence_is_lost() {
    let Some(db) = connect_test_database("coordination_slot_renewal_loss").await else {
        return;
    };
    let manager = RenewableSlotManager::new(
        db.clone(),
        holder("pod-a", "generation-a"),
        Duration::from_secs(30),
        Duration::from_millis(20),
    );
    let guard = manager
        .acquire("ws", "global", 1)
        .await
        .expect("slot acquisition")
        .expect("slot available");
    db.collection::<mongodb::bson::Document>(SLOT_COLLECTION_NAME)
        .delete_many(doc! {})
        .await
        .expect("delete held slot");

    tokio::time::timeout(Duration::from_secs(1), guard.cancelled())
        .await
        .expect("renewal loss must cancel work");
}

#[tokio::test]
async fn renewable_slots_enforce_one_cluster_cap_across_managers() {
    let Some(db) = connect_test_database("coordination_renewable_slot_cluster_cap").await else {
        return;
    };
    let first_manager = RenewableSlotManager::new(
        db.clone(),
        holder("pod-a", "generation-a"),
        Duration::from_secs(30),
        Duration::from_secs(10),
    );
    let second_manager = RenewableSlotManager::new(
        db,
        holder("pod-b", "generation-b"),
        Duration::from_secs(30),
        Duration::from_secs(10),
    );

    let first = first_manager
        .acquire("ws_passthrough", "global", 1)
        .await
        .expect("first acquisition")
        .expect("first slot available");
    assert!(
        second_manager
            .acquire("ws_passthrough", "global", 1)
            .await
            .expect("contending acquisition")
            .is_none()
    );

    drop(first);
    let replacement = tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if let Some(slot) = second_manager
                .acquire("ws_passthrough", "global", 1)
                .await
                .expect("replacement acquisition")
            {
                return slot;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("dropped slot must become available");
    drop(replacement);
}

#[tokio::test]
async fn renewable_slot_loss_cancels_guarded_work() {
    let Some(db) = connect_test_database("coordination_slot_guarded_work_loss").await else {
        return;
    };
    let manager = RenewableSlotManager::new(
        db.clone(),
        holder("pod-a", "generation-a"),
        Duration::from_secs(30),
        Duration::from_millis(20),
    );
    let guard = manager
        .acquire("ssh_session", "user-1", 1)
        .await
        .expect("slot acquisition")
        .expect("slot available");
    db.collection::<mongodb::bson::Document>(SLOT_COLLECTION_NAME)
        .delete_many(doc! {})
        .await
        .expect("delete held slot");

    let result = tokio::time::timeout(
        Duration::from_secs(1),
        guard
            .run_until_lost(async { std::future::pending::<crate::errors::AppResult<()>>().await }),
    )
    .await
    .expect("lease loss must stop guarded work");
    assert!(matches!(result, Err(crate::errors::AppError::RateLimited)));
}

#[tokio::test]
async fn event_dedup_claim_commit_and_release_are_atomic_and_fenced() {
    let Some(db) = connect_test_database("coordination_event_dedup").await else {
        return;
    };
    let db = Arc::new(db);
    let claim_ttl = Duration::from_secs(30);
    let dedup_ttl = Duration::from_secs(300);
    let attempts = (0..12).map(|_| {
        let db = Arc::clone(&db);
        tokio::spawn(async move {
            EventDedupStore::claim(&db, "channel", "conversation-1", "event-1", claim_ttl)
                .await
                .expect("concurrent claim")
        })
    });
    let mut winners = futures::future::join_all(attempts)
        .await
        .into_iter()
        .filter_map(|result| match result.expect("claim task joined") {
            EventDedupClaimResult::Claimed(claim) => Some(claim),
            EventDedupClaimResult::Duplicate => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(winners.len(), 1);
    let first = winners.pop().expect("one claim winner");
    assert!(
        EventDedupStore::renew(&db, &first, claim_ttl)
            .await
            .expect("claim renew")
    );
    assert!(matches!(
        EventDedupStore::claim(&db, "channel", "conversation-1", "event-1", claim_ttl)
            .await
            .expect("concurrent claim"),
        EventDedupClaimResult::Duplicate
    ));

    let mut stale = first.clone();
    stale.claim_id = uuid::Uuid::new_v4().to_string();
    assert!(
        !EventDedupStore::release(&db, &stale)
            .await
            .expect("stale release")
    );
    assert!(
        EventDedupStore::release(&db, &first)
            .await
            .expect("owner release")
    );

    let retry = EventDedupStore::claim(&db, "channel", "conversation-1", "event-1", claim_ttl)
        .await
        .expect("retry claim");
    let retry = match retry {
        EventDedupClaimResult::Claimed(claim) => claim,
        EventDedupClaimResult::Duplicate => panic!("released claim must be retryable"),
    };
    assert!(
        EventDedupStore::commit(&db, &retry, dedup_ttl)
            .await
            .expect("commit")
    );
    assert!(matches!(
        EventDedupStore::claim(&db, "channel", "conversation-1", "event-1", claim_ttl)
            .await
            .expect("claim committed key"),
        EventDedupClaimResult::Duplicate
    ));
}

#[tokio::test]
async fn expired_event_claim_cannot_be_committed() {
    let Some(db) = connect_test_database("coordination_event_dedup_expired_commit").await else {
        return;
    };
    let claim = EventDedupStore::claim(
        &db,
        "channel",
        "conversation-1",
        "event-expired",
        Duration::from_secs(30),
    )
    .await
    .expect("claim event");
    let claim = match claim {
        EventDedupClaimResult::Claimed(claim) => claim,
        EventDedupClaimResult::Duplicate => panic!("fresh event must be claimable"),
    };
    db.collection::<mongodb::bson::Document>(EVENT_DEDUP_COLLECTION_NAME)
        .update_one(
            doc! { "_id": &claim.id },
            doc! { "$set": { "expires_at": mongodb::bson::DateTime::from_millis(0) } },
        )
        .await
        .expect("expire claim");

    assert!(
        !EventDedupStore::commit(&db, &claim, Duration::from_secs(300))
            .await
            .expect("commit expired claim")
    );
}

#[tokio::test]
async fn rate_window_precheck_is_read_only_and_tracks_window_rollover() {
    let db = crate::test_utils::connect_transaction_test_database("rate_precheck").await;
    let rows = db.collection::<mongodb::bson::Document>(RATE_WINDOW_COLLECTION_NAME);
    let at = mongodb::bson::DateTime::from_millis(1_800_000_000_000);
    coordination_service::TEST_RATE_WINDOW_NOW
        .scope(std::cell::Cell::new(at), async {
            let window = Duration::from_secs(3600);
            assert!(
                !RateWindowStore::is_exhausted(&db, "check", "owner", 1, window)
                    .await
                    .unwrap()
            );
            assert!(
                RateWindowStore::is_exhausted(&db, "check", "zero", 0, window)
                    .await
                    .unwrap()
            );
            assert_eq!(rows.count_documents(doc! {}).await.unwrap(), 0);
            assert!(
                RateWindowStore::admit(&db, "check", "owner", 1, window)
                    .await
                    .unwrap()
                    .allowed
            );
            let full = rows.find_one(doc! {}).await.unwrap().unwrap();
            for _ in 0..2 {
                assert!(
                    RateWindowStore::is_exhausted(&db, "check", "owner", 1, window)
                        .await
                        .unwrap()
                );
            }
            assert_eq!(rows.find_one(doc! {}).await.unwrap().unwrap(), full);
            coordination_service::TEST_RATE_WINDOW_NOW.with(|clock| {
                clock.set(mongodb::bson::DateTime::from_millis(
                    at.timestamp_millis() + 3_600_000,
                ))
            });
            assert!(
                !RateWindowStore::is_exhausted(&db, "check", "owner", 1, window)
                    .await
                    .unwrap()
            );
            assert_eq!(rows.find_one(doc! {}).await.unwrap().unwrap(), full);
            assert!(
                RateWindowStore::admit(&db, "check", "owner", 1, window)
                    .await
                    .unwrap()
                    .allowed
            );
            assert_eq!(
                rows.find_one(doc! {})
                    .await
                    .unwrap()
                    .unwrap()
                    .get_i64("count")
                    .unwrap(),
                1
            );
        })
        .await;
    db.drop().await.unwrap();
}
