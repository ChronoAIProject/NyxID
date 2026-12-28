use super::METERS;
use crate::db::background_indexes::Index;
use mongodb::{
    Database,
    bson::{Document, doc},
};

pub(crate) const NAME: &str = "usage_rollup_allowance_window";
pub(crate) const INDEX: Index = Index {
    name: NAME,
    collection: METERS,
    lease: "billing:usage-rollup-allowance-index",
    job: crate::services::job_health::mongo::DbJob::BillingUsage,
    keys,
    partial: || filter(Document::new()),
};

pub(crate) async fn ready(db: &Database) -> bool {
    INDEX.ready(db).await
}

fn keys() -> Document {
    doc! { "billing_owner_id": 1, "created_at": -1 }
}

/// Keep the owner/time bounds in each branch. With a shared outer AND,
/// MongoDB can scan the entire partial index despite the owner predicate.
pub(crate) fn filter(mut bounds: Document) -> Document {
    let mut exact = bounds.clone();
    exact.insert("funding.allowance_funded_quantity", doc! { "$gt": 0 });
    bounds.insert("funding.allowance_consumptions.0", doc! { "$exists": true });
    doc! { "$or": [exact, bounds] }
}
