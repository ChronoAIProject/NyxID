use mongodb::{
    Database, IndexModel,
    bson::{DateTime, Document, doc},
    options::IndexOptions,
};

use super::Error;
use crate::{
    db::SCHEMA_MIGRATIONS,
    models::sandbox_usage::{
        application::COLLECTION_NAME as APPLICATIONS,
        completeness::COLLECTION_NAME as COMPLETENESS, event::COLLECTION_NAME as EVENTS,
        fact_head::COLLECTION_NAME as FACT_HEADS, policy_epoch::COLLECTION_NAME as POLICY_EPOCHS,
        stream::COLLECTION_NAME as STREAMS,
    },
    services::transaction_service::durable_database,
};

mod owner_backfill;

pub(in crate::services::billing) const VERSION: &str = "sandbox_raw_usage_custody_v2";

fn index(name: &str, keys: Document, unique: bool) -> IndexModel {
    IndexModel::builder()
        .keys(keys)
        .options(
            IndexOptions::builder()
                .name(name.to_owned())
                .unique(unique)
                .build(),
        )
        .build()
}

pub(crate) async fn migrate(db: &Database) -> Result<(), Error> {
    let db = durable_database(db);
    for (collection, indexes) in [
        (
            db.collection::<Document>(EVENTS),
            vec![
                index(
                    "producer_event",
                    doc! {"producer_namespace":1,"event_id":1},
                    true,
                ),
                index("stream_sequence", doc! {"stream_id":1,"sequence":1}, true),
                index(
                    "stream_accepted",
                    doc! {"stream_id":1,"accepted_at":1},
                    false,
                ),
                index(
                    "stream_source_anchor",
                    doc! {"stream_id":1,"correction":1,"sequence":-1},
                    false,
                ),
                index(
                    "stream_source_digest",
                    doc! {"stream_id":1,"source_revisions":1,"source_digest":1},
                    false,
                ),
                index(
                    "pending_application",
                    doc! {"validation_status":1,"financial_status":1,"next_attempt_at":1,"_id":1},
                    false,
                ),
                index("usage_owner", doc! {"owner_id":1}, false),
            ],
        ),
        (
            db.collection::<Document>(STREAMS),
            vec![
                index(
                    "pending_validation",
                    doc! {"validation_due":1,"next_attempt_at":1,"_id":1},
                    false,
                ),
                index("stream_owner", doc! {"owner_id":1}, false),
                index(
                    "stream_producer",
                    doc! {"producer_id":1,"producer_namespace":1},
                    false,
                ),
            ],
        ),
        (
            db.collection::<Document>(COMPLETENESS),
            vec![
                index("statement_id", doc! {"statement_id":1}, true),
                index(
                    "statement_accepted",
                    doc! {"producer_id":1,"producer_namespace":1,"accepted_at":1},
                    false,
                ),
                index(
                    "statement_head_revision",
                    doc! {"producer_namespace":1,"sandbox_id":1,"source_epoch":1,"basis":1,"minute_start_ms":1,"revision":1},
                    true,
                ),
                index(
                    "pending_completeness",
                    doc! {"status":1,"next_attempt_at":1,"_id":1},
                    false,
                ),
                index("completeness_owner", doc! {"owner_id":1}, false),
                index(
                    "covered_event_proof",
                    doc! {"covered_events":1,"revision":-1},
                    false,
                ),
            ],
        ),
        (
            db.collection::<Document>(APPLICATIONS),
            vec![
                index(
                    "epoch_application",
                    doc! {"producer_namespace":1,"fact_id":1,"evidence_revision":1,"metric":1,"policy_epoch":1},
                    true,
                ),
                index(
                    "fact_revision_application",
                    doc! {"producer_namespace":1,"fact_id":1,"evidence_revision":1,"metric":1},
                    true,
                ),
                index("application_owner", doc! {"owner_id":1}, false),
            ],
        ),
        (
            db.collection::<Document>(POLICY_EPOCHS),
            vec![
                index(
                    "account_epoch",
                    doc! {"account_ref":1,"service_id":1,"policy_epoch":1},
                    true,
                ),
                index(
                    "account_effective",
                    doc! {"account_ref":1,"service_id":1,"effective_at_ms":1},
                    true,
                ),
            ],
        ),
        (
            db.collection::<Document>(FACT_HEADS),
            vec![
                index(
                    "fact_metric",
                    doc! {"producer_namespace":1,"fact_id":1,"metric":1},
                    true,
                ),
                index(
                    "semantic_source",
                    doc! {"producer_namespace":1,"source_keys":1},
                    true,
                ),
                index("fact_owner", doc! {"owner_id":1}, false),
            ],
        ),
    ] {
        collection.create_indexes(indexes).await?;
    }
    db.collection::<Document>(crate::models::usage_meter::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"wallet_id":1,"lago_acked":1,"updated_at":1})
                .options(
                    IndexOptions::builder()
                        .name("raw_sandbox_wallet_delivery".to_owned())
                        .partial_filter_expression(doc! {"operation":super::delivery::RAW_ORIGIN})
                        .build(),
                )
                .build(),
        )
        .await?;
    owner_backfill::run(&db).await?;
    db.collection::<Document>(SCHEMA_MIGRATIONS)
        .update_one(
            doc! {"_id":VERSION},
            doc! {"$setOnInsert":{"created_at":DateTime::now()}},
        )
        .upsert(true)
        .await?;
    Ok(())
}

pub(crate) async fn require_ready(db: &Database) -> Result<(), Error> {
    durable_database(db)
        .collection::<Document>(SCHEMA_MIGRATIONS)
        .find_one(doc! {"_id":VERSION})
        .await?
        .map(|_| ())
        .ok_or(Error::Unavailable)
}
