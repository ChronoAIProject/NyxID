use mongodb::{
    ClientSession, Database,
    bson::{Document, doc},
};
use serde::Serialize;
use uuid::Uuid;

use crate::{
    models::sandbox_usage::{
        StatementRecord, StatementStatus, completeness::COLLECTION_NAME as COMPLETENESS,
    },
    services::transaction_service::durable_database,
};

use super::{
    Error, Producer, binary,
    contract::{Number, digest, uuid},
    sandbox_runtime,
    statement::{self, Statement},
};

#[derive(Serialize)]
struct Receipt {
    statement_id: String,
    receipt_id: String,
    statement_digest: String,
    accepted_at_ms: Number,
    custody: &'static str,
}

#[derive(Serialize)]
struct Validation {
    status: StatementStatus,
}

#[derive(Serialize)]
pub(crate) struct Response {
    receipt: Receipt,
    validation: Validation,
}

impl TryFrom<StatementRecord> for Response {
    type Error = Error;
    fn try_from(row: StatementRecord) -> Result<Self, Error> {
        Ok(Self {
            receipt: Receipt {
                statement_id: row.statement_id,
                receipt_id: row.receipt_id,
                statement_digest: row.statement_digest,
                custody: "persisted",
                accepted_at_ms: Number(
                    row.accepted_at
                        .timestamp_millis()
                        .try_into()
                        .map_err(|_| Error::Unavailable)?,
                ),
            },
            validation: Validation { status: row.status },
        })
    }
}

pub(crate) fn head(statement: &Statement) -> Document {
    doc! {
        "producer_namespace": &statement.producer_namespace,
        "sandbox_id": &statement.sandbox_id,
        "source_epoch": &statement.source_epoch,
        "basis": statement.basis.as_str(),
        "minute_start_ms": statement.minute_start_ms.bson(),
    }
}

pub(crate) async fn accept(
    db: &Database,
    producer: &Producer,
    bytes: &[u8],
) -> Result<(bool, Response), Error> {
    let statement = statement::parse(bytes)?;
    producer.check_origin(&statement.producer_namespace, &statement.owner)?;
    crate::services::transaction_service::run_journaled(
        db,
        &(db, producer, &statement, bytes),
        |session, &(db, producer, statement, bytes)| Box::pin(accept_in_session(db, session, producer, statement, bytes)),
        |error| matches!(error, Error::Database(error)
            if error.contains_label("TransientTransactionError") || super::super::ledger::is_duplicate_key_error(error)),
    ).await
}

async fn accept_in_session(
    db: &Database,
    session: &mut ClientSession,
    producer: &Producer,
    statement: &Statement,
    bytes: &[u8],
) -> Result<(bool, Response), Error> {
    sandbox_runtime::fence_producer(db, session, &producer.authority).await?;
    let rows = db.collection::<StatementRecord>(COMPLETENESS);
    if let Some(existing) = rows
        .find_one(doc! {"statement_id":&statement.statement_id})
        .session(&mut *session)
        .await?
    {
        if existing.producer_namespace != statement.producer_namespace
            || existing.producer_id != producer.authority.id()
        {
            return Err(Error::NotFound);
        }
        if existing.payload.bytes != bytes {
            return Err(Error::StatementConflict);
        }
        return Ok((false, existing.try_into()?));
    }
    let mut revision = head(statement);
    revision.insert("revision", statement.revision.bson());
    if let Some(existing) = rows.find_one(revision).session(&mut *session).await? {
        return Err(if existing.producer_id == producer.authority.id() {
            Error::StatementConflict
        } else {
            Error::NotFound
        });
    }
    let now = super::now();
    let row = StatementRecord {
        receipt_id: Uuid::new_v4().to_string(),
        producer_namespace: producer.namespace.clone(),
        producer_id: producer.authority.id().into(),
        statement_id: statement.statement_id.clone(),
        sandbox_id: statement.sandbox_id.clone(),
        source_epoch: statement.source_epoch.clone(),
        basis: statement.basis.as_str().into(),
        minute_start_ms: statement.minute_start_ms.bson(),
        revision: statement.revision.bson(),
        owner_id: None,
        statement_digest: digest(bytes),
        covered_events: statement
            .facts
            .iter()
            .map(|fact| fact.event_digest.clone())
            .collect(),
        payload: binary(bytes),
        accepted_at: now,
        status: StatementStatus::Pending,
        next_attempt_at: now,
    };
    rows.insert_one(&row).session(&mut *session).await?;
    Ok((true, row.try_into()?))
}

pub(crate) async fn receipt(
    db: &Database,
    producer: &Producer,
    id: &str,
) -> Result<Response, Error> {
    if !uuid(id) {
        return Err(Error::Invalid);
    }
    durable_database(db).collection::<StatementRecord>(COMPLETENESS).find_one(doc! {
        "producer_namespace":&producer.namespace, "producer_id":producer.authority.id(), "statement_id":id,
    }).await?.ok_or(Error::NotFound)?.try_into()
}
