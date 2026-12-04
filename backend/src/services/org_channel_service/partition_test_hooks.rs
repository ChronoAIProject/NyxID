//! Request-local projection of a fresh persisted origin at its authority check.
//! No stored row, credential, turn, lookup result or authorization is replaced.
use super::*;
use std::{
    future::Future,
    sync::atomic::{AtomicUsize, Ordering},
};

tokio::task_local! {
    static PARTITION_PROBE: Arc<PartitionProbe>;
}

pub(crate) struct PartitionProbe {
    db_name: String,
    user_id: String,
    conversation_id: String,
    credential_id: String,
    turn_id: String,
    source_event_id: String,
    original: ChannelOrigin,
    partition: String,
    lookup: Document,
    projections: AtomicUsize,
    lookups: AtomicUsize,
    missing: AtomicUsize,
}

impl PartitionProbe {
    pub(crate) fn new(
        db: &Database,
        row: &AssistantConversation,
        transport_owner: &str,
        partition: &str,
    ) -> Arc<Self> {
        assert!(row.guest_turn && !row.guest_model_setup);
        let original = row.channel.clone().expect("the guest has a channel origin");
        assert!(original.thread.is_some());
        assert!(
            original
                .org_execution
                .as_ref()
                .is_some_and(|e| { e.guest && e.actor_id == row.user_id })
        );
        assert_ne!(original.partition, partition);
        let turn = super::super::assistant_nyxagent::live_turn(row, chrono::Utc::now())
            .expect("the probe uses the admitted live turn");
        assert!(!turn.stop_requested);
        let source_event_id = turn
            .channel_event_id
            .clone()
            .expect("the live turn has its original event");
        assert_eq!(
            original.native_event_id.as_deref(),
            Some(source_event_id.as_str())
        );
        Arc::new(Self {
            db_name: db.name().into(),
            user_id: row.user_id.clone(),
            conversation_id: row.id.clone(),
            credential_id: row.credential_api_key_id.clone(),
            turn_id: turn.turn_id.clone(),
            source_event_id,
            lookup: doc! {
                "channel_id":&original.nyxbot_channel_id,
                "partition":partition,
                "user_id":transport_owner,
            },
            original,
            partition: partition.into(),
            projections: AtomicUsize::new(0),
            lookups: AtomicUsize::new(0),
            missing: AtomicUsize::new(0),
        })
    }

    pub(crate) fn assert_partition_refusal(&self) {
        assert_eq!(
            self.projections.load(Ordering::SeqCst),
            1,
            "fresh credential origin projected once"
        );
        assert_eq!(
            self.lookups.load(Ordering::SeqCst),
            1,
            "the real authority check queried that partition"
        );
        assert_eq!(
            self.missing.load(Ordering::SeqCst),
            1,
            "that exact lookup found no authorized thread"
        );
    }
}

pub(crate) async fn scope<T>(probe: Arc<PartitionProbe>, request: impl Future<Output = T>) -> T {
    PARTITION_PROBE.scope(probe, request).await
}

pub(super) fn project_conversation(
    db: &Database,
    row: &AssistantConversation,
) -> Option<Box<AssistantConversation>> {
    let probe = PARTITION_PROBE.try_with(Arc::clone).ok()?;
    if db.name() != probe.db_name || row.id != probe.conversation_id {
        return None;
    }
    assert_eq!(row.user_id, probe.user_id);
    assert_eq!(row.credential_api_key_id, probe.credential_id);
    assert_eq!(row.channel.as_ref(), Some(&probe.original));
    let turn = super::super::assistant_nyxagent::live_turn(row, chrono::Utc::now())
        .expect("the fresh authenticated conversation still has this live turn");
    assert!(!turn.stop_requested);
    assert_eq!(turn.turn_id, probe.turn_id);
    assert_eq!(
        turn.channel_event_id.as_deref(),
        Some(probe.source_event_id.as_str())
    );
    assert!(row.guest_turn && !row.guest_model_setup);
    let mut projected = Box::new(row.clone());
    projected
        .channel
        .as_mut()
        .unwrap()
        .partition
        .clone_from(&probe.partition);
    probe.projections.fetch_add(1, Ordering::SeqCst);
    Some(projected)
}

pub(super) fn is_partition_lookup(
    db: &Database,
    collection: &str,
    filter: &Document,
    fence: bool,
) -> bool {
    PARTITION_PROBE
        .try_with(|probe| {
            db.name() == probe.db_name
                && collection == crate::models::nyxbot_channel::THREADS_COLLECTION_NAME
                && !fence
                && filter == &probe.lookup
        })
        .unwrap_or(false)
}

pub(super) fn partition_lookup_result(missing: bool) {
    PARTITION_PROBE.with(|probe| {
        probe.lookups.fetch_add(1, Ordering::SeqCst);
        if missing {
            probe.missing.fetch_add(1, Ordering::SeqCst);
        }
    });
}
