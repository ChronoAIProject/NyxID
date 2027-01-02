use crate::db::background_indexes::Index;
use crate::models::usage_meter::COLLECTION_NAME as USAGE_METER;
use crate::services::job_health::mongo::DbJob;
use mongodb::bson::{Document, doc};

use super::sandbox_usage::delivery;

pub(crate) const PUSH: Index = Index {
    name: "usage_meter_push_due",
    collection: USAGE_METER,
    lease: "billing:usage-meter-push-index",
    job: DbJob::BillingReconcile,
    keys: || doc! {"updated_at": 1},
    partial: push_candidates,
};

// Partial filters cannot use $ne:null. Keep malformed non-null BSON in
// recovery, including arrays. The read still rejects arrays containing null.
const NON_NULL: &[&str] = &[
    "number",
    "string",
    "object",
    "array",
    "binData",
    "undefined",
    "objectId",
    "bool",
    "date",
    "regex",
    "dbPointer",
    "javascript",
    "symbol",
    "javascriptWithScope",
    "timestamp",
    "minKey",
    "maxKey",
];

fn push_candidates() -> Document {
    doc! {
        "status": "finalized", "released": true, "lago_acked": false,
        "wallet_id": {"$type": NON_NULL.to_vec()}, "quantity": {"$type": NON_NULL.to_vec()},
    }
}

fn deliverable() -> Document {
    let mut filter = push_candidates();
    filter.insert(
        "$and",
        vec![doc! {"wallet_id": {"$ne": null}, "quantity": {"$ne": null}}],
    );
    filter
}

pub(super) fn raw_push_filter(retry_before: bson::DateTime) -> Document {
    let mut filter = deliverable();
    filter.extend(delivery::raw_usage_filter());
    delivery::exclude_refused(&mut filter);
    // Only failures wait. Never delay a new fact behind the ordinary grace.
    filter.insert(
        "$or",
        vec![
            doc! {"attempt":0,"raw_attempt":{"$exists":false}},
            doc! {"updated_at":{"$lte":retry_before}},
        ],
    );
    filter
}

pub(super) fn refused_push_filter(cutoff: bson::DateTime) -> Document {
    let mut filter = deliverable();
    filter.extend(delivery::raw_usage_filter());
    filter.extend(doc! {
        "raw_refusal":{"$type":"string", "$ne":"closed_period"},
        "raw_attempt":{"$exists":false}, "updated_at":{"$lte":cutoff},
    });
    filter
}

pub(crate) fn push_filter(cutoff: bson::DateTime, allow_raw: bool) -> Document {
    let mut filter = deliverable();
    filter.insert("updated_at", doc! {"$lt": cutoff});
    if allow_raw {
        delivery::exclude_refused(&mut filter);
    } else {
        filter.insert("$nor", vec![delivery::raw_usage_filter()]);
    }
    filter
}

pub(crate) const TERMINAL: Index = Index {
    name: "usage_meter_terminal_release_due",
    collection: USAGE_METER,
    lease: "billing:usage-meter-terminal-release-index",
    job: DbJob::BillingReconcile,
    // Keep the same input order to the updated_at sort on ties.
    keys: || doc! {"status":1,"released":1,"settlement_next_retry_at":1,"finalized_at":1},
    partial: || doc! {"$or": terminal_branches().to_vec()},
};

// MongoDB can prove partial-index eligibility with the full predicate per
// branch. Include arrays because a dotted path through an empty array does
// not match null, but still satisfies $ne:true.
fn terminal_branches() -> [Document; 3] {
    let other: Vec<_> = NON_NULL
        .iter()
        .copied()
        .filter(|kind| *kind != "bool")
        .collect();
    [
        doc! {"funding": {"$type": NON_NULL.to_vec()}, "funding.settled": {"$in":[false, null]}},
        doc! {"funding": {"$type": NON_NULL.to_vec()}, "funding.settled": {"$type":other}},
        doc! {"funding": {"$type":"array"}},
    ]
    .map(|mut branch| {
        branch.insert("released", true);
        branch.insert("status", doc! {"$in":["failed", "abandoned"]});
        branch
    })
}

pub(crate) fn terminal_filter() -> Document {
    let branches = terminal_branches().map(|mut branch| {
        branch.insert(
            "$and",
            vec![doc! {"funding":{"$ne":null}, "funding.settled":{"$ne":true}}],
        );
        branch
    });
    doc! {"$or":branches.to_vec()}
}

pub(crate) const GRANT_LOCKS: Index = Index {
    name: "credit_grants_active_settlement",
    collection: crate::models::credit_grant::COLLECTION_NAME,
    lease: "billing:grant-lock-index",
    job: DbJob::BillingReconcile,
    keys: || doc! {"active_settlement.updated_at":1},
    partial: || doc! {"active_settlement":{"$type":"object"}},
};

pub(crate) const PERIOD_LOCKS: Index = Index {
    name: "usage_allowance_periods_active_settlement",
    collection: crate::models::usage_allowance_period::COLLECTION_NAME,
    lease: "billing:period-lock-index",
    ..GRANT_LOCKS
};

pub(crate) const GRANT_LEDGER: Index = Index {
    name: "credit_grants_pending_ledger",
    collection: crate::models::credit_grant::COLLECTION_NAME,
    lease: "billing:grant-ledger-index",
    job: DbJob::BillingReconcile,
    keys: || doc! {"created_at":1,"_id":1},
    partial: pending_grant_events,
};

pub(crate) fn pending_grant_events() -> Document {
    doc! {"$or":[
        {"issued_ledgered_at":null, "transfer_origin":null},
        {"status":{"$in":["expired","revoked"]}, "terminal_ledgered_at":null},
    ]}
}

pub(crate) const STRIPE_VERIFICATION: Index = Index {
    name: "billing_wallet_verification_due",
    collection: crate::models::billing_wallet::COLLECTION_NAME,
    lease: "billing:wallet-verification-index",
    job: DbJob::BillingReconcile,
    keys: || doc! {"stripe_enrollment.usage_verified_until":1},
    partial: || doc! {"stripe_enrollment.activated_at":{"$type":"date"}},
};

pub(crate) const STRIPE_RECENT: Index = Index {
    name: "billing_topup_paid",
    collection: crate::models::billing_topup_session::COLLECTION_NAME,
    lease: "billing:paid-topup-index",
    job: DbJob::BillingReconcile,
    keys: || doc! {"paid_at":1},
    partial: || doc! {"stripe_purchase.expired":false,"paid_at":{"$exists":true}},
};

pub(crate) const STRIPE_PENDING: Index = Index {
    name: "billing_topup_pending",
    collection: crate::models::billing_topup_session::COLLECTION_NAME,
    lease: "billing:pending-topup-index",
    job: DbJob::BillingReconcile,
    keys: || doc! {"stripe_purchase.account_id":1,"updated_at":1,"_id":1},
    partial: || {
        let mut branches = open_purchases().to_vec();
        for branch in &mut branches {
            branch.insert("stripe_purchase.expired", false);
        }
        branches.extend([
            doc! {"stripe_purchase.credits_available_at":{"$type":"date"},"stripe_purchase.customer_resync":"pending"},
            doc! {"stripe_purchase.credits_available_at":{"$type":"date"},"stripe_purchase.profile_capture.state":"pending"},
        ]);
        doc! {"$or":branches}
    },
};

pub(super) fn open_purchases() -> [Document; 3] {
    [
        doc! {"stripe_purchase.credits_available_at": null},
        doc! {"stripe_purchase.stripe_invoice_id": null, "paid_at": {"$type": "date"}},
        doc! {"stripe_purchase.reversal_review_required": true},
    ]
}

// MongoDB checks implication branch by branch for a partial $or index.
pub(crate) fn pending_purchases(permitted: &Document) -> Document {
    let branches = open_purchases().map(|mut branch| {
        branch.extend(permitted.clone());
        branch
    });
    doc! {"$or":branches.to_vec()}
}

pub(crate) fn pending_capture(account: &str, live: bool, now: bson::DateTime) -> Document {
    let branches = [
        doc! {"stripe_purchase.customer_resync":"pending","stripe_purchase.profile_capture.state":{"$ne":"pending"}},
        doc! {"stripe_purchase.profile_capture.state":"pending","$or":[
            {"stripe_purchase.profile_capture.next_attempt_at":null},
            {"stripe_purchase.profile_capture.next_attempt_at":{"$lte":now}}
        ]},
    ].map(|mut branch| {
        branch.extend(doc! {
            "stripe_purchase.account_id":account,
            "stripe_purchase.livemode":live,
            "stripe_purchase.credits_available_at":{"$type":"date"},
        });
        branch
    });
    doc! {"$or":branches.to_vec()}
}
