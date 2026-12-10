//! Durable, resumable legacy-connection cleanup after catalog service deactivation.
//!
//! `DELETE /api/v1/services/{id}` commits `is_active: false`, this marker,
//! OIDC `oauth_clients` deactivation and the `service_deleted` audit intent in
//! one majority transaction. Active `user_service_connections` rows for that
//! service are unbounded across users, so they are wiped in bounded batches
//! immediately after commit and recovered automatically by the periodic
//! lifecycle cleanup worker after a crash.

use chrono::{DateTime, Utc};
use futures::TryStreamExt;
use mongodb::{
    Database, IndexModel,
    bson::{self, Document, doc},
    options::IndexOptions,
};

use crate::{
    errors::AppResult,
    models::{
        downstream_service::COLLECTION_NAME as DOWNSTREAM_SERVICES,
        user_service_connection::COLLECTION_NAME as USER_SERVICE_CONNECTIONS,
    },
};

pub(crate) const MARKER_FIELD: &str = "deactivation_cleanup_pending_at";
pub(crate) const BATCH_LIMIT: i64 = 500;
const PASS_SERVICES_LIMIT: i64 = 20;

const DOWNSTREAM_INDEX: &str = "deactivation_cleanup_pending";
const CONNECTIONS_INDEX: &str = "user_service_connections_active_service";

pub async fn ensure_downstream_service_index(db: &Database) -> mongodb::error::Result<()> {
    db.collection::<Document>(DOWNSTREAM_SERVICES)
        .create_index(
            IndexModel::builder()
                .keys(doc! { MARKER_FIELD: 1, "_id": 1 })
                .options(
                    IndexOptions::builder()
                        .name(DOWNSTREAM_INDEX.to_owned())
                        .partial_filter_expression(doc! {
                            MARKER_FIELD: { "$type": "date" },
                        })
                        .build(),
                )
                .build(),
        )
        .await?;
    Ok(())
}

pub async fn ensure_connection_index(db: &Database) -> mongodb::error::Result<()> {
    db.collection::<Document>(USER_SERVICE_CONNECTIONS)
        .create_index(
            IndexModel::builder()
                .keys(doc! { "service_id": 1, "_id": 1 })
                .options(
                    IndexOptions::builder()
                        .name(CONNECTIONS_INDEX.to_owned())
                        .partial_filter_expression(doc! { "is_active": true })
                        .build(),
                )
                .build(),
        )
        .await?;
    Ok(())
}

#[cfg(test)]
pub async fn ensure_indexes(db: &Database) -> mongodb::error::Result<()> {
    ensure_downstream_service_index(db).await?;
    ensure_connection_index(db).await?;
    Ok(())
}

/// Wipe active legacy `user_service_connections` rows for a deactivated service
/// in bounded batches and clear the durable marker once none remain.
pub async fn drain_service(
    db: &Database,
    service_id: &str,
    marker: DateTime<Utc>,
) -> AppResult<u64> {
    drain_service_inner(db, service_id, marker, None).await
}

/// Periodic recovery pass for catalog deactivations interrupted before cleanup
/// completed. Stops claiming new services or batches on process drain.
pub async fn sweep(db: &Database) -> AppResult<u64> {
    sweep_with_runtime(db, &super::shutdown::process()).await
}

pub(crate) async fn sweep_with_runtime(
    db: &Database,
    runtime: &super::shutdown::Runtime,
) -> AppResult<u64> {
    if runtime.is_draining() {
        return Ok(0);
    }
    let db = super::transaction_service::durable_database(db);
    let pending: Vec<Document> = db
        .collection::<Document>(DOWNSTREAM_SERVICES)
        .find(doc! {
            MARKER_FIELD: { "$type": "date" },
            "is_active": false,
        })
        .projection(doc! { "_id": 1, MARKER_FIELD: 1 })
        .sort(doc! { MARKER_FIELD: 1, "_id": 1 })
        .limit(PASS_SERVICES_LIMIT)
        .await?
        .try_collect()
        .await?;

    let mut total_wiped = 0_u64;
    for row in pending {
        if runtime.is_draining() {
            break;
        }
        let Ok(service_id) = row.get_str("_id") else {
            continue;
        };
        let Ok(marker) = row.get_datetime(MARKER_FIELD) else {
            continue;
        };
        match drain_service_inner(&db, service_id, marker.to_chrono(), Some(runtime)).await {
            Ok(wiped) => total_wiped += wiped,
            Err(_) => {
                tracing::warn!(
                    service_id = %service_id,
                    "Catalog service deactivation cleanup will retry"
                );
            }
        }
    }
    Ok(total_wiped)
}

async fn drain_service_inner(
    db: &Database,
    service_id: &str,
    marker: DateTime<Utc>,
    runtime: Option<&super::shutdown::Runtime>,
) -> AppResult<u64> {
    let db = super::transaction_service::durable_database(db);
    let marker_bson = bson::DateTime::from_chrono(marker);
    let mut wiped = 0_u64;
    loop {
        let _work = match runtime {
            Some(rt) => match rt.background() {
                Some(work) => Some(work),
                None => return Ok(wiped),
            },
            None => None,
        };
        let rows: Vec<Document> = db
            .collection::<Document>(USER_SERVICE_CONNECTIONS)
            .find(doc! { "service_id": service_id, "is_active": true })
            .projection(doc! { "_id": 1 })
            .sort(doc! { "_id": 1 })
            .limit(BATCH_LIMIT)
            .await?
            .try_collect()
            .await?;
        if rows.is_empty() {
            db.collection::<Document>(DOWNSTREAM_SERVICES)
                .update_one(
                    doc! {
                        "_id": service_id,
                        "is_active": false,
                        MARKER_FIELD: marker_bson,
                    },
                    doc! { "$unset": { MARKER_FIELD: "" } },
                )
                .await?;
            return Ok(wiped);
        }
        // Re-check that the service is still deactivated with this exact marker
        // before wiping a batch (protects against an old replica reactivating).
        let still_pending = db
            .collection::<Document>(DOWNSTREAM_SERVICES)
            .find_one(doc! {
                "_id": service_id,
                "is_active": false,
                MARKER_FIELD: marker_bson,
            })
            .projection(doc! { "_id": 1 })
            .await?
            .is_some();
        if !still_pending {
            return Ok(wiped);
        }
        let ids: Vec<bson::Bson> = rows
            .into_iter()
            .filter_map(|mut row| row.remove("_id"))
            .collect();
        let now = bson::DateTime::from_chrono(Utc::now());
        let result = db
            .collection::<Document>(USER_SERVICE_CONNECTIONS)
            .update_many(
                doc! {
                    "_id": { "$in": &ids },
                    "service_id": service_id,
                    "is_active": true,
                },
                doc! {
                    "$set": {
                        "is_active": false,
                        "credential_encrypted": bson::Bson::Null,
                        "secret_context_versions": doc! {},
                        "credential_type": bson::Bson::Null,
                        "credential_label": bson::Bson::Null,
                        "updated_at": now,
                    },
                    "$inc": { "state_version": 1_i64 },
                },
            )
            .await?;
        wiped += result.modified_count;
    }
}
