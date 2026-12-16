use bson::{Binary, DateTime, Document, doc, spec::BinarySubtype};
use serde::{Serialize, de::DeserializeOwned};

use crate::models::{
    credits::Credits,
    sandbox_usage::{
        application, completeness, event, fact_head, policy_epoch, prepaid_policy, stream,
    },
};

const ID: &str = "2ad7d0f5-fb4b-442d-bc27-dbdec3812865";

fn round_trip<T: DeserializeOwned + Serialize>(stored: Document) {
    let decoded = bson::from_document::<T>(stored.clone()).unwrap();
    assert_eq!(bson::to_document(&decoded).unwrap(), stored);
}

#[test]
fn usage_collections_keep_their_persisted_names() {
    assert_eq!(event::COLLECTION_NAME, "sandbox_usage_events_v1");
    assert_eq!(stream::COLLECTION_NAME, "sandbox_usage_streams_v1");
    assert_eq!(
        completeness::COLLECTION_NAME,
        "sandbox_usage_completeness_v1"
    );
    assert_eq!(
        application::COLLECTION_NAME,
        "sandbox_usage_applications_v1"
    );
    assert_eq!(fact_head::COLLECTION_NAME, "sandbox_usage_fact_heads_v1");
    assert_eq!(
        policy_epoch::COLLECTION_NAME,
        "sandbox_usage_policy_epochs_v1"
    );
    assert_eq!(
        prepaid_policy::COLLECTION_NAME,
        "sandbox_prepaid_policies_v1"
    );
}

fn stream_document() -> Document {
    doc! {
        "_id": ID, "producer_namespace": "namespace", "producer_id": ID,
        "sandbox_id": "sandbox", "source_epoch": "epoch", "basis": "allocated",
        "owner_fingerprint": "fingerprint", "highest": 1_i64, "custody": 1_i64,
        "custody_digest": "digest", "validated": 1_i64, "validated_digest": "digest",
        "revision": 2_i64, "validation_due": false, "next_attempt_at": DateTime::from_millis(2),
    }
}

#[test]
fn custody_records_preserve_bson_shapes() {
    round_trip::<stream::StreamRecord>(stream_document());
    let payload = Binary {
        subtype: BinarySubtype::Generic,
        bytes: vec![0x7b, 0x7d],
    };
    let mut event = doc! {
        "_id": ID, "producer_namespace": "namespace", "event_id": ID, "stream_id": ID,
        "sequence": 1_i64, "payload_digest": "digest", "source_digest": "source",
        "source_revisions": [1_i64], "payload": payload.clone(), "accepted_at": DateTime::from_millis(1),
        "owner_id": ID, "validation_status": "validated", "validation_reason": null,
        "owner_status": "resolved", "financial_status": "shadow", "next_attempt_at": DateTime::from_millis(2),
    };
    let decoded: event::EventRecord = bson::from_document(event.clone()).unwrap();
    assert!(!decoded.correction && !decoded.has_applied_facts);
    assert_eq!(decoded.next_application_fact, 0);
    assert!(decoded.hold_reason.is_none());
    event.insert("correction", false);
    event.insert("next_application_fact", 0_i64);
    event.insert("has_applied_facts", false);
    assert_eq!(bson::to_document(&decoded).unwrap(), event);
    event.insert("financial_status", "held");
    event.insert("hold_reason", "provider_unproven");
    round_trip::<event::EventRecord>(event);

    round_trip::<completeness::StatementRecord>(doc! {
        "_id": ID, "producer_namespace": "namespace", "producer_id": ID, "statement_id": ID,
        "sandbox_id": "sandbox", "source_epoch": "epoch", "basis": "allocated",
        "minute_start_ms": 0_i64, "revision": 1_i64, "owner_id": null, "statement_digest": "statement",
        "covered_events": ["digest"], "payload": payload, "accepted_at": DateTime::from_millis(1),
        "status": "validated", "next_attempt_at": DateTime::from_millis(2),
    });
}

#[test]
fn stream_owner_decodes_from_new_and_legacy_rows() {
    let mut stored = stream_document();
    let legacy: stream::StreamRecord = bson::from_document(stored.clone()).unwrap();
    assert!(legacy.owner_id.is_none());
    stored.insert("owner_id", ID);
    let bound: stream::StreamRecord = bson::from_document(stored.clone()).unwrap();
    assert_eq!(bound.owner_id.as_deref(), Some(ID));
    assert_eq!(bson::to_document(&bound).unwrap(), stored);
}

#[test]
fn financial_records_preserve_bson_shapes() {
    let rate = Credits::from_pico(275).unwrap().decimal();
    let adjustment = Credits::from_pico(-275).unwrap().decimal();
    let zero = Credits::ZERO.decimal();
    round_trip::<application::Application>(doc! {
        "_id": ID, "producer_namespace": "namespace", "fact_id": "fact",
        "evidence_revision": 2_i64, "metric": "sandbox_cpu_millis_seconds",
        "policy_epoch": "epoch", "event_digest": "event", "completeness_digest": "statement",
        "owner_id": ID, "service_id": ID, "target": null, "status": "applied",
        "cumulative": [{"price": {"start_ms": 0_i64, "end_ms": 1000_i64, "rate_card_id": ID,
            "rate_card_version": 1_i64, "lago_metric_code": "cpu", "rate": rate, "tax": null},
            "quantity": 1_i64, "base": rate, "tax": zero}],
        "deliveries": [{"row_id": ID, "segment": 0_i64, "quantity": -1_i64,
            "base": adjustment, "tax": zero}],
    });
    round_trip::<fact_head::FactHead>(doc! {
        "_id": ID, "producer_namespace": "namespace", "fact_id": "fact",
        "metric": "sandbox_cpu_millis_seconds", "source_keys": ["source"], "owner_id": ID,
        "service_id": ID, "start_ms": 0_i64, "end_ms": 1000_i64, "evidence_revision": 2_i64,
        "application_id": ID, "status": "applied",
    });
}

#[test]
fn policy_readers_accept_existing_bson() {
    let epoch: policy_epoch::PolicyEpoch = bson::from_document(doc! {
        "_id": ID, "account_ref": ID, "service_id": ID, "producer_namespace": "namespace",
        "policy_epoch": "epoch", "effective_at_ms": 1_i64,
        "stream_fences": [{"stream_id": ID, "sequence": 2_i64, "digest": "digest"}],
    })
    .unwrap();
    assert_eq!(epoch.account_ref, ID);
    assert_eq!(epoch.stream_fences[0].sequence, 2);

    let buffer = Credits::from_pico(500).unwrap();
    let policy: prepaid_policy::PrepaidPolicy = bson::from_document(doc! {
        "_id": ID, "schema_version": 1, "policy_version": "v1", "currency": "USD",
        "buffer_credits": buffer.decimal(), "effective_at_ms": 1_i64, "revision": 2_i64,
    })
    .unwrap();
    assert_eq!(policy.buffer_credits, buffer);
    assert_eq!(policy.revision, 2);
}
