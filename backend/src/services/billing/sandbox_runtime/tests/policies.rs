use super::{
    raw_custody::{ISSUER, opening_event},
    raw_finance::{
        allocated_v2, completeness_statement, raw_event_status, retry_raw_event, setup_authority,
    },
    *,
};
use crate::{
    models::{
        audit_log::COLLECTION_NAME as AUDIT_LOG,
        sandbox_billing_settings::{COLLECTION_NAME as SETTINGS, SandboxBillingSettings},
        sandbox_usage::{
            FinancialStatus,
            application::COLLECTION_NAME as APPLICATIONS,
            event::{COLLECTION_NAME as EVENTS, EventRecord},
            policy_epoch::COLLECTION_NAME as POLICY_EPOCHS,
            prepaid_policy::COLLECTION_NAME as PREPAID_POLICIES,
            stream::COLLECTION_NAME as STREAMS,
        },
    },
    services::{
        audit_service::AuditActor,
        billing::{
            sandbox_settings,
            sandbox_usage::{
                self,
                contract::digest,
                policies::{PolicyPreview, PublishPolicy, PublishedPolicy, Sizing, StreamFence},
            },
        },
        feature_flag_service as flags,
    },
};
use futures::TryStreamExt;

const KEY: [u8; 32] = [42; 32];

fn sizing() -> Sizing {
    Sizing {
        concurrent_sandboxes: 2,
        cpu_millis: 1000,
        memory_mib: 1024,
        disk_gib: 10,
        reporting_lag_ms: 60_000,
        stop_ms: 60_001,
    }
}

struct Policies {
    f: Fixture,
    billing: BillingService,
    producer: sandbox_usage::Producer,
    stream: String,
    opening: Vec<u8>,
}

impl Policies {
    /// One validated stream of the person, real selection instead of the fixture's.
    async fn new(name: &str) -> Self {
        let f = fixture(name).await;
        let (producer, billing) = setup_authority(&f).await;
        f.db.collection::<Document>(SETTINGS)
            .update_one(doc! {}, doc! {"$unset":{"fixture_payer":""}})
            .await
            .unwrap();
        let stream = Uuid::new_v4().to_string();
        let opening = serde_json::to_vec(&opening_event(&f.owner, &stream)).unwrap();
        let this = Self {
            f,
            billing,
            producer,
            stream,
            opening,
        };
        this.accept(&this.opening).await;
        this
    }

    async fn accept(&self, bytes: &[u8]) {
        sandbox_usage::custody::accept(&self.f.db, &self.producer, bytes)
            .await
            .unwrap();
        self.validate().await;
    }

    async fn submit_usage(&mut self) -> String {
        let scope = sandbox_usage::WRITE_SCOPE;
        self.producer = sandbox_usage::authorize(
            &self.f.db,
            &self.billing.config,
            self.f.producer.id(),
            scope,
            &self.f.producer.token_jti,
            scope,
        )
        .await
        .unwrap();
        let event = allocated_v2(&self.f.owner, &self.stream, digest(&self.opening));
        let bytes = serde_json::to_vec(&event).unwrap();
        self.accept(&bytes).await;
        let statement = serde_json::to_vec(&completeness_statement(&event, &bytes)).unwrap();
        sandbox_usage::completeness::accept(&self.f.db, &self.producer, &statement)
            .await
            .unwrap();
        self.validate().await;
        event["event_id"].as_str().unwrap().to_owned()
    }

    async fn set_start(&self, version: i64, ms: i64) {
        let id = format!("{}:{version}", self.f.service.id);
        for collection in [POLICY_EPOCHS, PREPAID_POLICIES] {
            let changed = self
                .f
                .db
                .collection::<Document>(collection)
                .update_one(doc! {"_id":&id}, doc! {"$set":{"effective_at_ms":ms}})
                .await
                .unwrap();
            assert_eq!(changed.matched_count, 1);
        }
        self.f
            .db
            .collection::<Document>(crate::models::sandbox_rate_card::COLLECTION_NAME)
            .update_one(
                doc! {"version":1},
                doc! {"$set":{"effective_from":bson::DateTime::from_millis(0)}},
            )
            .await
            .unwrap();
    }

    async fn validate(&self) {
        assert!(
            sandbox_usage::validation::process(&self.f.db, ISSUER)
                .await
                .unwrap()
        );
    }

    async fn preview(&self) -> AppResult<PolicyPreview> {
        self.billing
            .preview_sandbox_policy(&self.f.service.id, &self.f.owner, &sizing())
            .await
    }

    async fn input(&self) -> PublishPolicy {
        let preview = self.preview().await.unwrap();
        PublishPolicy {
            expected_version: preview.version,
            account_id: self.f.owner.clone(),
            effective_from: preview.earliest_effective_from + Duration::hours(1),
            buffer_credits: preview.minimum_buffer_credits,
            sizing: sizing(),
            streams: preview.streams,
        }
    }

    async fn publish(&self, input: &PublishPolicy) -> AppResult<PublishedPolicy> {
        let actor = AuditActor::from_auth_user(&crate::test_utils::test_auth_user(&self.f.owner));
        self.billing
            .publish_sandbox_policy(&self.f.service.id, input, &actor, &KEY)
            .await
    }

    async fn history(&self) -> Vec<PublishedPolicy> {
        sandbox_usage::policies::list(&self.f.db, &self.f.service.id)
            .await
            .unwrap()
    }

    async fn settings(&self) -> SandboxBillingSettings {
        sandbox_settings::load(&self.f.db, &self.f.service.id)
            .await
            .unwrap()
            .unwrap()
    }

    async fn save_standing(
        &self,
        receiver: Option<Option<String>>,
        limit: Option<Option<Credits>>,
    ) -> AppResult<SandboxBillingSettings> {
        let saved = self.settings().await;
        sandbox_settings::update(
            &self.f.db,
            &self.f.service.id,
            saved.authorized_producer_service_account_id.as_deref(),
            saved.revision,
            sandbox_settings::StandingUpdate { receiver, limit },
            &AuditActor::from_auth_user(&crate::test_utils::test_auth_user(&self.f.owner)),
            &KEY,
        )
        .await
    }

    async fn refuses_limit(
        &self,
        receiver: Option<Option<String>>,
        limit: Option<Option<Credits>>,
    ) {
        let before = self.settings().await.revision;
        let result = self.save_standing(receiver, limit).await;
        assert!(
            matches!(result, Err(AppError::ValidationError(m)) if m.contains("must cover the prepaid buffer"))
        );
        assert_eq!(self.settings().await.revision, before);
    }

    /// Epochs, policies and audit entries.
    async fn records(&self) -> [u64; 3] {
        let count = |collection: &str, filter: Document| {
            let rows = self.f.db.collection::<Document>(collection);
            async move { rows.count_documents(filter).await.unwrap() }
        };
        [
            count(POLICY_EPOCHS, doc! {}).await,
            count(PREPAID_POLICIES, doc! {}).await,
            count(AUDIT_LOG, doc! {"event_type":"sandbox_policy_published"}).await,
        ]
    }

    async fn refuses(&self, input: &PublishPolicy, reason: &str) {
        match self.publish(input).await {
            Err(AppError::ValidationError(message) | AppError::Conflict(message)) => {
                assert!(message.contains(reason), "{message} instead of {reason}");
            }
            other => panic!("{other:?} instead of {reason}"),
        }
    }
}

#[tokio::test]
async fn a_published_policy_selects_the_person_and_passes_the_unchanged_proof() {
    let mut p = Policies::new("sandbox_policy_proof").await;
    let input = p.input().await;
    assert_eq!(
        input.streams,
        [StreamFence {
            stream_id: p.stream.clone(),
            sequence: 1,
            digest: digest(&p.opening),
        }]
    );
    let published = p.publish(&input).await.unwrap();
    assert_eq!((published.version, published.stream_count), (1, 1));
    assert_eq!(p.records().await, [1, 1, 1]);
    let settings = p.settings().await;
    assert_eq!(
        settings.selected_policy_id,
        Some(format!("{}:1", p.f.service.id))
    );
    assert_eq!(settings.revision, 2);
    let history = p.history().await;
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].account_id, p.f.owner);
    assert_eq!(history[0].effective_from, input.effective_from);
    assert_eq!(history[0].buffer_credits, input.buffer_credits);

    // Usage from before the start has no effect, also when it arrives later.
    let id = p.submit_usage().await;
    let db = &p.f.db;
    let before = wallet(&p.f).await;
    assert!(p.billing.apply_sandbox_usage().await.is_err());
    let events = db.collection::<EventRecord>(EVENTS);
    let row = raw_event_status(&events, &id).await;
    assert_eq!(row.financial_status, FinancialStatus::Held);
    let applications = db.collection::<Document>(APPLICATIONS);
    assert_eq!(applications.count_documents(doc! {}).await.unwrap(), 0);

    // Let the start pass: move only the time of both records and of the price.
    // The reader then takes them exactly as they were published.
    p.set_start(1, 1000).await;
    retry_raw_event(&p.f, &id).await;
    assert!(p.billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(applications.count_documents(doc! {}).await.unwrap(), 3);
    // Two seconds of usage, one of them before the start: 1256 units at 1e-8.
    assert_eq!(
        wallet(&p.f).await.pending_lago_debits.pico() - before.pending_lago_debits.pico(),
        12_560_000
    );
    db.drop().await.unwrap();
}

#[tokio::test]
async fn listing_a_stream_later_never_bills_its_earlier_usage() {
    let mut p = Policies::new("sandbox_policy_late_stream").await;
    let listed = Uuid::new_v4().to_string();
    let mut opening = opening_event(&p.f.owner, &listed);
    opening["sandbox_id"] = serde_json::json!("other-sandbox");
    p.accept(&serde_json::to_vec(&opening).unwrap()).await;
    let mut one = p.input().await;
    assert_eq!(one.streams.len(), 2);
    let omitted = one
        .streams
        .iter()
        .find(|s| s.stream_id == p.stream)
        .unwrap()
        .clone();
    one.streams.retain(|s| s.stream_id == listed);
    p.publish(&one).await.unwrap();
    p.set_start(1, 1000).await;
    let id = p.submit_usage().await;
    let db = &p.f.db;
    let before = wallet(&p.f).await.pending_lago_debits;
    let events = db.collection::<EventRecord>(EVENTS);
    let applications = db.collection::<Document>(APPLICATIONS);
    let assert_held = || async {
        assert!(p.billing.apply_sandbox_usage().await.is_err());
        let held = raw_event_status(&events, &id).await;
        assert_eq!(held.financial_status, FinancialStatus::Held);
        assert_eq!(held.hold_reason.as_deref(), Some("stream_missing"));
        assert_eq!(applications.count_documents(doc! {}).await.unwrap(), 0);
        assert_eq!(wallet(&p.f).await.pending_lago_debits, before);
    };
    assert_held().await;

    // Keep the fence at the opening. The usage is after that position but
    // ends at 2,000 ms, before the version that first includes this stream.
    let mut two = p.input().await;
    two.streams = one.streams;
    two.streams.push(omitted);
    assert_eq!(p.publish(&two).await.unwrap().version, 2);
    p.set_start(2, 3000).await;
    retry_raw_event(&p.f, &id).await;
    assert_held().await;
    db.drop().await.unwrap();
}

#[tokio::test]
async fn debit_waits_for_startup_checks_without_touching_usage_then_charges_once() {
    use super::raw_finance::{hold_trace::HoldTrace, settlement_assertions::SettlementState};
    use super::raw_readiness::set_activation_lead;
    use crate::services::billing::sandbox_usage::DEBIT_RECHECK;
    use tokio::time::Instant;
    use tracing::instrument::WithSubscriber;

    for (case, reason) in [
        ("payer", "payer selection or low limit"),
        ("limit", "payer selection or low limit"),
        ("recheck", "payer or buffer recheck"),
        ("inactive", "catalog service"),
        ("replaced", "effective policy or payer"),
        ("provider", "provider wallet"),
        ("cutoff", "fleet activation or epoch cutoff"),
    ] {
        let mut p = Policies::new(&format!("sandbox_debit_{case}")).await;
        let mut input = p.input().await;
        input.buffer_credits = Credits::from_whole(5);
        p.publish(&input).await.unwrap();
        if case == "recheck" {
            // The first read sees a smaller current buffer. The second read
            // also has to cover the last epoch in this producer namespace.
            let next = p.input().await;
            p.publish(&next).await.unwrap();
            p.set_start(2, 3000).await;
            p.f.db
                .collection::<Document>(POLICY_EPOCHS)
                .update_one(
                    doc! {"effective_at_ms":3000_i64},
                    doc! {"$set":{"producer_namespace":"other-producer"}},
                )
                .await
                .unwrap();
        }
        p.set_start(1, 1000).await;
        let id = p.submit_usage().await;
        let db = &p.f.db;
        let settings = db.collection::<Document>(SETTINGS);
        let saved = settings.find_one(doc! {}).await.unwrap().unwrap();
        let services = db.collection::<Document>("downstream_services");
        let original = services
            .find_one(doc! {"_id":&p.f.service.id})
            .await
            .unwrap()
            .unwrap();
        let replacement = Uuid::new_v4().to_string();
        set_activation_lead(&p.f, if case == "cutoff" { 599_999 } else { 600_000 }).await;
        match case {
            "payer" => {
                settings
                    .update_one(doc! {}, doc! {"$unset":{"selected_policy_id":""}})
                    .await
                    .unwrap();
            }
            "limit" | "recheck" => {
                settings
                    .update_one(
                        doc! {},
                        doc! {"$set":{"standing_low_limit_credits":Credits::from_whole(1)}},
                    )
                    .await
                    .unwrap();
            }
            "inactive" => {
                services
                    .update_one(
                        doc! {"_id":&p.f.service.id},
                        doc! {"$set":{"is_active":false}},
                    )
                    .await
                    .unwrap();
            }
            "replaced" => {
                let mut other = original.clone();
                other.insert("_id", &replacement);
                services
                    .delete_one(doc! {"_id":&p.f.service.id})
                    .await
                    .unwrap();
                services.insert_one(other).await.unwrap();
            }
            "provider" => p.f.provider.available.store(false, Ordering::SeqCst),
            "cutoff" => (),
            _ => unreachable!(),
        }

        let events = db.collection::<Document>(EVENTS);
        let receipts = || async {
            events
                .find(doc! {})
                .sort(doc! {"_id":1})
                .await
                .unwrap()
                .try_collect::<Vec<_>>()
                .await
                .unwrap()
        };
        let pending = receipts().await;
        let before = SettlementState::capture(&p.f).await;
        let trace = HoldTrace::default();
        let worker = p.billing.reconciler();
        let pass = || {
            worker
                .run_application_for_test()
                .with_subscriber(trace.subscriber())
        };
        let retry = &p.billing.sandbox_debit_retry;
        let started = Instant::now();
        p.billing
            .prepare_sandbox_usage_debit()
            .with_subscriber(trace.subscriber())
            .await
            .unwrap();
        assert!(
            retry.lock().unwrap().unwrap() >= started + DEBIT_RECHECK,
            "{case}"
        );

        // Move only the deadline, leaving the worker, MongoDB clock and
        // event retry times alone. One failed pass must schedule the next.
        *retry.lock().unwrap() = Some(Instant::now());
        let checked = Instant::now();
        pass().await.unwrap();
        assert!(
            retry.lock().unwrap().unwrap() >= checked + DEBIT_RECHECK,
            "{case}"
        );
        assert_eq!(pending, receipts().await, "{case}");
        before.assert_unchanged(&p.f).await;
        assert_eq!(p.f.provider.attempts.load(Ordering::SeqCst), 0);

        match case {
            "payer" | "limit" | "recheck" => {
                settings.replace_one(doc! {}, saved).await.unwrap();
            }
            "inactive" => {
                services
                    .replace_one(doc! {"_id":&p.f.service.id}, original)
                    .await
                    .unwrap();
            }
            "replaced" => {
                services
                    .delete_one(doc! {"_id":&replacement})
                    .await
                    .unwrap();
                services.insert_one(original).await.unwrap();
            }
            "provider" => p.f.provider.available.store(true, Ordering::SeqCst),
            "cutoff" => set_activation_lead(&p.f, 600_000).await,
            _ => unreachable!(),
        }
        *retry.lock().unwrap() = Some(Instant::now() + std::time::Duration::from_secs(60));
        pass().await.unwrap();
        assert_eq!(pending, receipts().await, "{case}");
        before.assert_unchanged(&p.f).await;

        *retry.lock().unwrap() = Some(Instant::now());
        pass().await.unwrap();
        assert!(retry.lock().unwrap().is_none(), "{case}");
        assert_eq!(
            raw_event_status(&db.collection(EVENTS), &id)
                .await
                .financial_status,
            FinancialStatus::Applied
        );
        pass().await.unwrap();
        trace.assert_debit_transitions(reason);
        assert_eq!(p.f.provider.attempts.load(Ordering::SeqCst), 2, "{case}");
        assert_eq!(p.f.provider.events.lock().unwrap().len(), 2, "{case}");
        assert_eq!(
            db.collection::<Document>(APPLICATIONS)
                .count_documents(doc! {})
                .await
                .unwrap(),
            3
        );
        assert_eq!(
            wallet(&p.f).await.pending_lago_debits.pico(),
            12_560_000,
            "{case}"
        );
        db.drop().await.unwrap();
    }
}

#[tokio::test]
async fn debit_rejects_invalid_process_configuration_before_any_provider_call() {
    let p = Policies::new("sandbox_debit_config").await;
    for case in ["fail_closed", "client", "namespace"] {
        let mut billing = p.billing.clone();
        match case {
            "fail_closed" => Arc::make_mut(&mut billing.config).billing_fail_closed = true,
            "client" => billing.lago = None,
            "namespace" => Arc::make_mut(&mut billing.config).sandbox_usage.namespace = None,
            _ => unreachable!(),
        }
        assert!(
            billing.prepare_sandbox_usage_debit().await.is_err(),
            "{case}"
        );
        assert!(billing.sandbox_debit_retry.lock().unwrap().is_none());
    }
    assert_eq!(p.f.provider.wallet_checks.load(Ordering::SeqCst), 0);
    p.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn debit_holds_each_fact_if_the_payer_disappears_after_startup() {
    let mut p = Policies::new("sandbox_policy_recovery").await;
    p.publish(&p.input().await).await.unwrap();
    let mut next = p.input().await;
    next.buffer_credits = Credits::from_whole(5);
    p.publish(&next).await.unwrap();
    p.set_start(1, 1000).await;
    p.set_start(2, 3000).await;
    let id = p.submit_usage().await;
    super::raw_readiness::set_activation_lead(&p.f, 600_000).await;
    p.billing.prepare_sandbox_usage_debit().await.unwrap();
    assert!(p.billing.sandbox_debit_retry.lock().unwrap().is_none());
    let db = &p.f.db;
    let settings = db.collection::<Document>(SETTINGS);
    let selected = p.settings().await.selected_policy_id.unwrap();
    settings
        .update_one(doc! {}, doc! {"$unset":{"selected_policy_id":""}})
        .await
        .unwrap();

    let events = db.collection::<EventRecord>(EVENTS);
    let applications = db.collection::<Document>(APPLICATIONS);
    let before = wallet(&p.f).await.pending_lago_debits;
    for limit in [1, 5] {
        assert!(p.billing.apply_sandbox_usage().await.is_err());
        let held = raw_event_status(&events, &id).await;
        assert_eq!(held.financial_status, FinancialStatus::Held);
        assert_eq!(held.hold_reason.as_deref(), Some("policy_unproven"));
        assert_eq!(applications.count_documents(doc! {}).await.unwrap(), 0);
        assert_eq!(wallet(&p.f).await.pending_lago_debits, before);

        // The first restoration covers only the older, pinned buffer.
        settings.update_one(doc! {}, doc! {"$set":{
            "selected_policy_id":&selected,"standing_low_limit_credits":Credits::from_whole(limit)
        }}).await.unwrap();
        retry_raw_event(&p.f, &id).await;
    }
    assert!(p.billing.apply_sandbox_usage().await.unwrap());
    assert!(!p.billing.apply_sandbox_usage().await.unwrap());
    assert_eq!(
        raw_event_status(&events, &id).await.financial_status,
        FinancialStatus::Applied
    );
    assert_eq!(applications.count_documents(doc! {}).await.unwrap(), 3);
    assert_eq!(
        wallet(&p.f).await.pending_lago_debits.pico() - before.pico(),
        12_560_000
    );
    assert!(p.billing.sandbox_debit_retry.lock().unwrap().is_none());
    db.drop().await.unwrap();
}

#[tokio::test]
async fn each_unfit_publication_is_refused_with_its_own_reason_and_saves_nothing() {
    let p = Policies::new("sandbox_policy_refusals").await;
    let other_stream = Uuid::new_v4().to_string();
    let other = Uuid::new_v4().to_string();
    p.accept(&serde_json::to_vec(&opening_event(&other, &other_stream)).unwrap())
        .await;
    let fence = |stream: &str, digest: &str| StreamFence {
        stream_id: stream.into(),
        sequence: 1,
        digest: digest.into(),
    };
    let good = p.input().await;
    assert_eq!(
        good.streams.len(),
        1,
        "only this person's stream is offered"
    );
    let minimum = good.buffer_credits;
    type Change = Box<dyn Fn(&mut PublishPolicy)>;
    let own = good.streams[0].clone();
    let cases: [(&str, Change); 14] = [
        ("at least one", Box::new(|i| i.streams.clear())),
        (
            "or later",
            Box::new(|i| i.effective_from = chrono::DateTime::UNIX_EPOCH),
        ),
        (
            "whole UTC second",
            Box::new(|i| i.effective_from += Duration::milliseconds(1)),
        ),
        (
            "listed twice",
            Box::new(move |i| i.streams.push(own.clone())),
        ),
        (
            "is unknown",
            Box::new(move |i| {
                i.streams = vec![fence(&Uuid::new_v4().to_string(), &"a".repeat(64))];
            }),
        ),
        (
            "does not belong",
            Box::new(move |i| i.streams = vec![fence(&other_stream, &"a".repeat(64))]),
        ),
        (
            "does not match validated",
            Box::new(|i| i.streams[0].digest = "a".repeat(64)),
        ),
        (
            "does not match validated",
            Box::new(|i| i.streams[0].sequence = 2),
        ),
        (
            "must be at least",
            Box::new(move |i| {
                i.buffer_credits = minimum.checked_sub(Credits::from_pico(1).unwrap()).unwrap();
            }),
        ),
        (
            "low credit limit",
            Box::new(|i| i.buffer_credits = Credits::from_whole(6)),
        ),
        ("history changed", Box::new(|i| i.expected_version = 1)),
        ("must be positive", Box::new(|i| i.sizing.disk_gib = 0)),
        (
            "size is too large",
            Box::new(|i| i.sizing.cpu_millis = i64::MAX),
        ),
        (
            "buffer is too large",
            Box::new(|i| {
                i.sizing.concurrent_sandboxes = u32::MAX;
                i.sizing.reporting_lag_ms = u64::MAX;
                i.sizing.memory_mib = 1_000_000;
            }),
        ),
    ];
    for (reason, change) in cases {
        let mut input = p.input().await;
        change(&mut input);
        p.refuses(&input, reason).await;
    }
    assert_eq!(p.records().await, [0, 0, 0]);
    assert_eq!(p.settings().await.revision, 1);

    // The low limit may equal the buffer, and the minimum itself is enough.
    let mut input = p.input().await;
    input.buffer_credits = Credits::from_whole(5);
    p.publish(&input).await.unwrap();
    let mut next = p.input().await;
    next.effective_from = input.effective_from;
    p.refuses(&next, "or later").await;
    next.effective_from = input.effective_from + Duration::seconds(1);
    assert_eq!(p.publish(&next).await.unwrap().version, 2);
    assert_eq!(p.records().await, [2, 2, 2]);
    p.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn publication_requires_an_active_person_a_wallet_and_billable_usage() {
    let p = Policies::new("sandbox_policy_eligibility").await;
    let mut input = p.input().await;
    let db = &p.f.db;
    let mut measured = input.streams[0].clone();
    measured.stream_id = Uuid::new_v4().to_string();
    let mut event = opening_event(&p.f.owner, &measured.stream_id);
    event["basis"] = serde_json::json!("measured");
    event["metric_definition_version"] = serde_json::json!("measured-v1");
    event["algorithm_version"] = serde_json::json!("binding-integral-half-even-v1");
    event["source_refs"][0]["kind"] = serde_json::json!("measured_manifest");
    event["opening"]["first_source"]["kind"] = serde_json::json!("measured_manifest");
    event["opening"]["complete_lifecycle"] = serde_json::json!(false);
    let bytes = serde_json::to_vec(&event).unwrap();
    p.accept(&bytes).await;
    measured.digest = digest(&bytes);
    assert_eq!(p.preview().await.unwrap().streams, input.streams);
    input.streams.push(measured);
    p.refuses(&input, "does not carry billable usage").await;
    input.streams.pop();

    let users = db.collection::<Document>("users");
    users
        .update_one(doc! {"_id":&p.f.owner}, doc! {"$set":{"is_active":false}})
        .await
        .unwrap();
    p.refuses(&input, "active person").await;
    users
        .update_one(doc! {"_id":&p.f.owner}, doc! {"$set":{"is_active":true}})
        .await
        .unwrap();
    db.collection::<Document>(WALLETS)
        .delete_one(doc! {"owner_id":&p.f.owner})
        .await
        .unwrap();
    p.refuses(&input, "no billing wallet").await;
    assert_eq!(p.records().await, [0, 0, 0]);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn a_policy_can_start_at_the_preview_limit_but_not_more_than_31_days_ahead() {
    let p = Policies::new("sandbox_policy_notice").await;
    let before = Utc::now();
    let preview = p.preview().await.unwrap();
    let latest = preview.latest_effective_from;
    assert_eq!(latest.timestamp_subsec_nanos(), 0);
    assert!(latest >= before + Duration::days(31) - Duration::seconds(1));
    assert!(latest <= Utc::now() + Duration::days(31));
    let mut input = p.input().await;
    input.effective_from = latest + Duration::days(1);
    p.refuses(&input, "more than 31 days").await;
    input.effective_from = latest;
    assert_eq!(p.publish(&input).await.unwrap().effective_from, latest);
    p.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn changing_the_producer_changes_both_preview_and_publication() {
    let p = Policies::new("sandbox_policy_producer").await;
    let input = p.input().await;
    let db = &p.f.db;
    let replacement = Uuid::new_v4().to_string();
    let accounts = db.collection::<Document>("service_accounts");
    let mut account = accounts
        .find_one(doc! {"_id":p.f.producer.id()})
        .await
        .unwrap()
        .unwrap();
    account.insert("_id", &replacement);
    account.insert("client_id", format!("sa_{}", Uuid::new_v4().simple()));
    account.insert(
        "allowed_scopes",
        format!(
            "{} {}",
            sandbox_usage::READ_SCOPE,
            sandbox_usage::WRITE_SCOPE
        ),
    );
    accounts.insert_one(account).await.unwrap();
    let actor = AuditActor::from_auth_user(&crate::test_utils::test_auth_user(&p.f.owner));
    sandbox_settings::update(
        db,
        &p.f.service.id,
        Some(&replacement),
        1,
        sandbox_settings::StandingUpdate::default(),
        &actor,
        &KEY,
    )
    .await
    .unwrap();
    assert!(p.preview().await.unwrap().streams.is_empty());
    p.refuses(&input, "current producer").await;
    assert_eq!(p.records().await, [0, 0, 0]);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn preview_uses_last_receipt_and_publication_accepts_older_streams_by_id() {
    let p = Policies::new("sandbox_policy_many").await;
    let db = &p.f.db;
    let mut input = p.input().await;
    let original = input.streams[0].clone();
    let streams = db.collection::<Document>(STREAMS);
    let events = db.collection::<Document>(EVENTS);
    let stream = streams.find_one(doc! {}).await.unwrap().unwrap();
    let event = events.find_one(doc! {}).await.unwrap().unwrap();
    events
        .update_one(
            doc! {},
            doc! {"$set":{"accepted_at":bson::DateTime::from_millis(0)}},
        )
        .await
        .unwrap();
    let mut stream_rows = Vec::new();
    let mut receipts = Vec::new();
    let mut ids = Vec::new();
    for n in 1..=1000 {
        let id = Uuid::new_v4().to_string();
        let mut row = stream.clone();
        row.insert("_id", &id);
        stream_rows.push(row);
        let mut receipt = event.clone();
        receipt.insert("_id", Uuid::new_v4().to_string());
        receipt.insert("event_id", Uuid::new_v4().to_string());
        receipt.insert("stream_id", &id);
        receipt.insert("accepted_at", bson::DateTime::from_millis(n));
        receipts.push(receipt);
        ids.push(id);
    }
    streams.insert_many(stream_rows).await.unwrap();
    events.insert_many(receipts).await.unwrap();
    let preview = p.preview().await.unwrap();
    assert!(preview.streams_truncated);
    assert_eq!(preview.streams.len(), 1000);
    assert!(
        preview
            .streams
            .iter()
            .map(|s| &s.stream_id)
            .eq(ids.iter().rev())
    );

    // An out-of-order arrival changes recency without moving the validated position.
    let mut later = event;
    later.insert("_id", Uuid::new_v4().to_string());
    later.insert("event_id", Uuid::new_v4().to_string());
    later.insert("sequence", 3_i64);
    later.insert("accepted_at", bson::DateTime::from_millis(1001));
    later.insert("validation_status", "pending");
    events.insert_one(later).await.unwrap();
    let preview = p.preview().await.unwrap();
    assert_eq!(preview.streams[0], original);
    input.streams = preview.streams;
    assert!(!input.streams.iter().any(|s| s.stream_id == ids[0]));
    input.streams.push(StreamFence {
        stream_id: ids[0].clone(),
        ..original
    });
    p.refuses(&input, "at most 1000").await;
    input.streams.remove(0);
    assert_eq!(p.publish(&input).await.unwrap().stream_count, 1000);
    let audit = db
        .collection::<crate::models::audit_log::AuditLog>(AUDIT_LOG)
        .find_one(doc! {"event_type":"sandbox_policy_published"})
        .await
        .unwrap()
        .unwrap();
    assert_eq!(audit.event_data.unwrap()["omitted_streams"], 1);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn two_editors_and_a_lost_reply_leave_one_record() {
    let p = Policies::new("sandbox_policy_editors").await;
    let one = p.input().await;
    let mut two = p.input().await;
    two.buffer_credits = Credits::from_whole(1);
    let (a, b) = tokio::join!(p.publish(&one), p.publish(&two));
    assert_ne!(a.is_ok(), b.is_ok(), "{a:?} {b:?}");
    let refused = a.err().or(b.err()).unwrap();
    assert!(matches!(refused, AppError::Conflict(_)), "{refused:?}");
    p.refuses(&one, "history changed").await;
    p.refuses(&two, "history changed").await;
    assert_eq!(p.records().await, [1, 1, 1]);
    p.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn concurrent_publications_across_a_catalog_change_leave_one_record() {
    let p = Policies::new("sandbox_policy_catalog").await;
    let db = &p.f.db;
    let one = p.input().await;
    let mut two = p.input().await;
    let other = Uuid::new_v4().to_string();
    db.collection::<crate::models::user::User>("users")
        .insert_one(crate::test_utils::test_user(&other, UserType::Person))
        .await
        .unwrap();
    flags::set_platform_override(
        db,
        flags::CMA_SANDBOX_BILLING_FLAG_KEY,
        &flags::FlagTarget::User(other.clone()),
        true,
        &p.f.owner,
    )
    .await
    .unwrap();
    let wallets = db.collection::<Document>(WALLETS);
    let mut second = wallets
        .find_one(doc! {"owner_id":&p.f.owner})
        .await
        .unwrap()
        .unwrap();
    second.insert("_id", Uuid::new_v4().to_string());
    second.insert("owner_id", &other);
    second.insert("lago_customer_id", &other);
    second.insert("lago_wallet_id", Uuid::new_v4().to_string());
    second.insert("lago_subscription_id", Uuid::new_v4().to_string());
    wallets.insert_one(second).await.unwrap();
    let stream = Uuid::new_v4().to_string();
    let opening = serde_json::to_vec(&opening_event(&other, &stream)).unwrap();
    p.accept(&opening).await;
    two.account_id = other;
    two.streams = vec![StreamFence {
        stream_id: stream.clone(),
        sequence: 1,
        digest: digest(&opening),
    }];

    // Pause both requests after catalog resolution, just before their transactions.
    let pause = || {
        let (observed, ready) = tokio::sync::oneshot::channel();
        let (release, resume) = tokio::sync::oneshot::channel();
        *p.f.provider.tax_pause.lock().unwrap() = Some(Acceptance { observed, resume });
        (ready, release)
    };
    let (ready, start_one) = pause();
    let first = p.publish(&one);
    tokio::pin!(first);
    tokio::select! {
        result = &mut first => panic!("first publication ended early: {result:?}"),
        result = ready => result.unwrap(),
    }
    let services = db.collection::<DownstreamService>("downstream_services");
    let mut replacement = services
        .find_one_and_delete(doc! {"_id":&p.f.service.id})
        .await
        .unwrap()
        .unwrap();
    replacement.id = Uuid::new_v4().to_string();
    services.insert_one(&replacement).await.unwrap();
    let producer = Uuid::new_v4().to_string();
    let mut settings = p.settings().await;
    settings.service_id = replacement.id.clone();
    settings.authorized_producer_service_account_id = Some(producer.clone());
    db.collection::<SandboxBillingSettings>(SETTINGS)
        .insert_one(settings)
        .await
        .unwrap();
    db.collection::<Document>(STREAMS)
        .update_one(doc! {"_id":stream}, doc! {"$set":{"producer_id":producer}})
        .await
        .unwrap();
    let actor = AuditActor::from_auth_user(&crate::test_utils::test_auth_user(&p.f.owner));
    let (ready, start_two) = pause();
    let second = p
        .billing
        .publish_sandbox_policy(&replacement.id, &two, &actor, &KEY);
    tokio::pin!(second);
    tokio::select! {
        result = &mut second => panic!("second publication ended early: {result:?}"),
        result = ready => result.unwrap(),
    }
    start_one.send(()).unwrap();
    start_two.send(()).unwrap();
    let (a, b) = tokio::join!(first, second);
    assert_ne!(a.is_ok(), b.is_ok(), "{a:?} {b:?}");
    let refused = a.err().or(b.err()).unwrap();
    assert!(
        matches!(&refused, AppError::Conflict(m) if m.contains("Another person")),
        "{refused:?}"
    );
    assert_eq!(p.records().await, [1, 1, 1]);
    db.drop().await.unwrap();
}

#[tokio::test]
async fn nobody_else_can_be_selected_even_after_the_setting_is_lost() {
    let p = Policies::new("sandbox_policy_one_person").await;
    p.publish(&p.input().await).await.unwrap();
    // An older server rewrites the settings row without the field.
    p.f.db
        .collection::<Document>(SETTINGS)
        .update_one(doc! {}, doc! {"$unset":{"selected_policy_id":""}})
        .await
        .unwrap();
    p.f.db
        .collection::<Document>(POLICY_EPOCHS)
        .update_one(
            doc! {},
            doc! {"$set":{"account_ref":Uuid::new_v4().to_string()}},
        )
        .await
        .unwrap();
    let refused = p.preview().await;
    assert!(
        matches!(&refused, Err(AppError::Conflict(m)) if m.contains("Another person")),
        "{refused:?}"
    );
    p.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn both_rollouts_and_the_activation_are_required_at_the_moment_of_publication() {
    let p = Policies::new("sandbox_policy_rollouts").await;
    let input = p.input().await;
    let set = |flag: &'static str, on: bool| {
        let (db, owner) = (&p.f.db, &p.f.owner);
        async move {
            let target = flags::FlagTarget::User(owner.clone());
            flags::set_platform_override(db, flag, &target, on, owner)
                .await
                .unwrap();
        }
    };
    for flag in [flags::BILLING_FLAG_KEY, flags::CMA_SANDBOX_BILLING_FLAG_KEY] {
        set(flag, false).await;
        p.refuses(&input, "Turn on both").await;
        set(flag, true).await;
    }
    let activations =
        p.f.db
            .collection::<Document>(crate::models::security_capability_activation::COLLECTION_NAME);
    let capability = doc! {"capability":sandbox_usage::fleet::CAPABILITY};
    let late = bson::DateTime::from_chrono(input.effective_from);
    activations
        .update_one(capability.clone(), doc! {"$set":{"active_since":late}})
        .await
        .unwrap();
    p.refuses(&input, "or later").await;
    activations.delete_one(capability).await.unwrap();
    p.refuses(&input, "not active on every server").await;
    assert_eq!(p.records().await, [0, 0, 0]);
    p.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn a_preview_shows_the_minimum_and_writes_nothing() {
    let p = Policies::new("sandbox_policy_preview").await;
    *p.f.provider.tax_percent.lock().unwrap() = Credits::from_whole(9);
    let names = p.f.db.list_collection_names().await.unwrap();
    let state = || async {
        let mut rows = Vec::new();
        for name in &names {
            let mut all: Vec<Document> =
                p.f.db
                    .collection::<Document>(name)
                    .find(doc! {})
                    .await
                    .unwrap()
                    .try_collect()
                    .await
                    .unwrap();
            all.sort_by_key(ToString::to_string);
            rows.push((name.clone(), all));
        }
        rows
    };
    let before = state().await;
    let preview = p.preview().await.unwrap();
    assert_eq!(preview.version, 0);
    assert!(!preview.streams_truncated);
    assert_eq!(preview.low_limit_credits, Credits::from_whole(5));
    // (1000 + 1024 + 10) units for 60 s at 1e-8, 9 % tax on each resource.
    assert_eq!(
        preview.peak_credits_per_minute,
        "0.001330236".parse::<Credits>().unwrap()
    );
    // Two Sandboxes, one minute of lag and two started minutes of stopping.
    assert_eq!(
        preview.minimum_buffer_credits,
        "0.007981416".parse::<Credits>().unwrap()
    );
    assert_eq!(preview.earliest_effective_from.timestamp_subsec_nanos(), 0);
    assert!(preview.earliest_effective_from > Utc::now() + Duration::minutes(5));
    assert_eq!(state().await, before);
    p.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn a_publication_without_its_audit_entry_rolls_back_as_a_whole() {
    let p = Policies::new("sandbox_policy_audit").await;
    crate::services::audit_service::log_system_event(p.f.db.clone(), "policy_test_ready", None)
        .await
        .unwrap();
    let input = p.input().await;
    p.f.db
        .run_command(doc! {
            "collMod":AUDIT_LOG,"validationAction":"error",
            "validator":{"event_type":{"$ne":"sandbox_policy_published"}},
        })
        .await
        .unwrap();
    assert!(p.publish(&input).await.is_err());
    assert_eq!(p.records().await, [0, 0, 0]);
    let settings = p.settings().await;
    assert_eq!((settings.revision, settings.selected_policy_id), (1, None));
    p.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn saving_the_settings_keeps_the_selected_policy() {
    let p = Policies::new("sandbox_policy_settings").await;
    p.publish(&p.input().await).await.unwrap();
    let mut scheduled = p.input().await;
    scheduled.buffer_credits = Credits::from_whole(5);
    p.publish(&scheduled).await.unwrap();
    // A later version with a smaller buffer does not lower the requirement.
    p.publish(&p.input().await).await.unwrap();
    let saved = p.settings().await;
    let limit = |credits| Some(Some(Credits::from_whole(credits)));
    for in_effect in [false, true] {
        if in_effect {
            p.set_start(1, 1000).await;
            p.set_start(2, 3000).await;
        }
        p.refuses_limit(None, limit(4)).await;
    }
    let next = p.save_standing(None, limit(7)).await.unwrap();
    assert_eq!(
        next.standing_low_limit_credits,
        Some(Credits::from_whole(7))
    );
    assert_eq!(
        p.settings().await.selected_policy_id,
        saved.selected_policy_id
    );
    p.f.db.drop().await.unwrap();
}

#[tokio::test]
async fn credit_standing_switches_off_with_a_policy_and_on_only_with_a_limit_that_covers_it() {
    let p = Policies::new("sandbox_policy_standing_off").await;
    let mut input = p.input().await;
    input.buffer_credits = Credits::from_whole(5);
    p.publish(&input).await.unwrap();
    let selected = p.settings().await.selected_policy_id;
    assert!(selected.is_some());
    let client = Uuid::new_v4().to_string();
    p.f.db
        .collection::<Document>("oauth_clients")
        .insert_one(doc! {"_id":&client,"is_active":true,"identity_event_generation":"current"})
        .await
        .unwrap();
    p.f.db
        .collection::<Document>("service_accounts")
        .update_one(
            doc! {"_id":p.f.producer.id()},
            doc! {"$set":{"allowed_scopes":"billing:sandbox-usage:read billing:sandbox-usage:write"}},
        )
        .await
        .unwrap();
    let on = || Some(Some(client.clone()));
    let limit = |credits| Some(Some(Credits::from_whole(credits)));
    p.save_standing(on(), None).await.unwrap();
    assert!(matches!(
        p.save_standing(None, Some(None)).await,
        Err(AppError::ValidationError(_))
    ));

    let off = p.save_standing(Some(None), Some(None)).await.unwrap();
    assert_eq!(off.standing_receiver_client_id, None);
    assert_eq!(off.standing_low_limit_credits, None);
    assert_eq!(p.settings().await.selected_policy_id, selected);

    p.refuses_limit(on(), limit(4)).await;
    let again = p.save_standing(on(), limit(5)).await.unwrap();
    assert_eq!(again.standing_receiver_client_id, Some(client));
    assert_eq!(
        again.standing_low_limit_credits,
        Some(Credits::from_whole(5))
    );
    assert_eq!(p.settings().await.selected_policy_id, selected);
    p.f.db.drop().await.unwrap();
}
