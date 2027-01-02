#![cfg_attr(not(test), allow(dead_code))]

use std::{collections::BTreeMap, time::Duration};

use bson::{DateTime, Document, doc};
use futures::future::BoxFuture;
use mongodb::{ClientSession, Database, IndexModel, options::IndexOptions};
use program_engine::{CodeId, Data, Entry, Program, Replay};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::crypto::{
    aes::EncryptionKeys,
    record_field::{self, RecordContext},
};
use crate::errors::AppError;
use crate::models::mcp_program_run::*;
use crate::services::{
    audit_service::keyed_fingerprint, erasure_admission, service_history::transaction,
    transaction_service,
};

mod adapter;
pub use adapter::RunJournal;
pub(crate) use adapter::{
    bind_card, call_timer, connected_wait, dispatch, dispatching, require_wait_budget,
};
mod journal;
mod receipt;
use receipt::Verdict;
pub(crate) mod record;
mod selection;
mod sweep;
pub use sweep::spawn_sweep;

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::{assert_access_change, shared_quota_access};

const ENGINE_REVISION: &str = "a97cb20a0bac81224a3ffb53968be21c48101b5a";
const MAX_BSON: usize = 12_582_912;
const MAX_CALLS: usize = nyxid_programs::limits::DEFAULT.calls;
const LEASE_MS: i64 = 30_000;
const REPEAT_MS: i64 = nyxid_programs::limits::DEFAULT.repeat_ms as i64;
const DAY_MS: i64 = nyxid_programs::limits::DEFAULT.run_ms as i64;

#[derive(Debug)]
pub enum Error {
    StorageUnavailable,
    UnreadableRecord,
    AccessChanged,
    RunNotFound,
    RunClosed,
    RunBusy,
    RunningLimit,
    OwnerRunningLimit,
    OwnerWaitingLimit,
    WaitingLimit,
    CallLimit,
    FuelLimit,
    AnswerTooLarge,
    AnswersTooLarge,
    LeaseLost,
    InvalidTransition,
    OutcomeUnknown,
    NotMarked,
    Retry,
    Transient(mongodb::error::Error),
}

#[cfg(test)]
impl PartialEq for Error {
    fn eq(&self, other: &Self) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }
}

type Result<T> = std::result::Result<T, Error>;

impl From<mongodb::error::Error> for Error {
    fn from(error: mongodb::error::Error) -> Self {
        if transaction::retryable(&error) {
            Self::Transient(error)
        } else {
            Self::StorageUnavailable
        }
    }
}

impl From<AppError> for Error {
    fn from(error: AppError) -> Self {
        match error {
            AppError::DatabaseError(error) => error.into(),
            _ => Self::StorageUnavailable,
        }
    }
}

#[derive(Clone)]
pub struct Caller {
    owner_id: String,
    key: String,
}

#[derive(Clone)]
pub struct Invocation {
    pub program: Program,
    pub input: Data,
    pub authority: Value,
    pub intent: Value,
}

#[derive(Clone, Copy)]
pub enum Selector {
    New,
    Id(Uuid),
    Latest,
}

pub enum Selection {
    Acquired(Lease),
    Waiting(Wait),
    Repeated(BTreeMap<String, Data>),
    Unknown {
        id: String,
        position: i32,
        calls: i32,
        changes: i32,
        fuel: i64,
    },
}

#[derive(Clone)]
pub struct Lease {
    pub id: String,
    caller: Caller,
    fingerprint: String,
    token: String,
    generation: i64,
}

impl Lease {
    fn filter(&self) -> Document {
        doc! {
            "_id": &self.id, "owner_id": &self.caller.owner_id, "caller": &self.caller.key,
            "fingerprint": &self.fingerprint, "state": "running", "lease_token": &self.token,
            "generation": self.generation,
            "$expr": {"$and":[{"$gt":["$lease_expires_at","$$NOW"]},{"$gt":["$expires_at","$$NOW"]}]}
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Request {
    pub name: String,
    pub arguments: Data,
    pub destination: String,
    pub operation: String,
    pub connection: String,
    pub generations: Value,
    pub remaining_budget: Value,
    pub effect: Effect,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct Decision {
    pub reference: String,
    pub reason: String,
    pub background: bool,
}

pub struct Wait {
    pub id: String,
    pub position: i32,
    pub decision: Decision,
    pub expires_at: DateTime,
    pub calls: i32,
    pub changes: i32,
    pub fuel: i64,
}

#[derive(Serialize, Deserialize)]
struct Payload {
    request: Request,
    decision: Option<Decision>,
    answer: Option<Answer>,
}

pub type Answer = std::result::Result<Data, Data>;

pub fn service_value(text: &str) -> Data {
    Data::parse(text.as_bytes()).unwrap_or_else(|_| {
        Data::new(&Value::String(text.to_owned())).expect("a string is valid engine data")
    })
}

pub struct JournalEntry {
    pub request: Request,
    pub attempt: i32,
    pub state: PositionState,
    pub decision: Option<Decision>,
    pub bytes: i64,
}

#[derive(Serialize, Deserialize)]
pub struct RecordedReplay {
    pub after_entries: usize,
    pub engine: String,
    pub code_id: CodeId,
    pub replay: Replay,
}

pub struct History<T = Value> {
    pub invocation: Invocation,
    pub checkpoint: Option<T>,
    pub entries: Vec<Entry>,
    pub buffered: Vec<(u32, Answer)>,
    pub journal: Vec<JournalEntry>,
    pub replays: Vec<RecordedReplay>,
    pub engine: String,
    pub fuel: i64,
    pub steps: i64,
    pub changes: i32,
}

pub struct Store<'a> {
    pub quota_owner: Option<String>,
    pub access: Value,
    pub actor: Option<super::audit_service::AuditActor>,
    visible: Option<std::collections::HashSet<String>>,
    db: &'a Database,
    keys: &'a EncryptionKeys,
    lookup_key: &'a [u8; 32],
}

impl<'a> Store<'a> {
    pub fn new(state: &'a crate::AppState) -> Self {
        Self {
            visible: None,
            quota_owner: None,
            access: Value::Null,
            actor: None,
            db: &state.db,
            keys: &state.encryption_keys,
            lookup_key: &state.audit_chain_hmac_key,
        }
    }

    fn digest(&self, purpose: &[u8], fields: Value) -> String {
        keyed_fingerprint(
            Some(self.lookup_key),
            purpose,
            &serde_json_canonicalizer::to_vec(&fields).expect("valid JSON"),
        )
        .expect("server key supplied")
    }

    pub fn caller(
        &self,
        owner_id: &str,
        tenant: &str,
        actor: &str,
        principal: &str,
        credential: &str,
    ) -> Caller {
        Caller {
            owner_id: owner_id.to_owned(),
            key: self.digest(
                b"mcp-program-caller",
                json!([owner_id, tenant, actor, principal, credential]),
            ),
        }
    }

    pub fn change_digest(&self, caller: &Caller, request: &Request) -> String {
        self.digest(
            b"mcp-program-operation",
            json!([
                caller.key,
                request.destination,
                request.operation,
                request.arguments.to_json()
            ]),
        )
    }

    async fn seal(
        &self,
        run: &McpProgramRun,
        field: &str,
        position: i32,
        revision: i64,
        value: &impl Serialize,
    ) -> Result<Sealed> {
        if !self.keys.contextual_record_writes() {
            return Err(Error::StorageUnavailable);
        }
        let path = [field, &run.id, &position.to_string(), &revision.to_string()];
        let context = RecordContext::new(RUNS, &run.id, &run.owner_id, &path)?;
        let bytes =
            nyxid_programs::answer::record_json(value).map_err(|_| Error::StorageUnavailable)?;
        Ok(Sealed {
            revision,
            ciphertext: bson::Binary {
                subtype: bson::spec::BinarySubtype::Generic,
                bytes: record_field::encrypt_context(self.keys, &context, &bytes).await?,
            },
        })
    }

    async fn open<T: DeserializeOwned>(
        &self,
        run: &McpProgramRun,
        field: &str,
        position: i32,
        sealed: Option<&Sealed>,
    ) -> Result<T> {
        let sealed = sealed.ok_or(Error::StorageUnavailable)?;
        let path = [
            field,
            &run.id,
            &position.to_string(),
            &sealed.revision.to_string(),
        ];
        let context = RecordContext::new(RUNS, &run.id, &run.owner_id, &path)?;
        let bytes =
            record_field::decrypt_context(self.keys, &context, Some(3), &sealed.ciphertext.bytes)
                .await
                .map_err(|_| Error::UnreadableRecord)?;
        serde_json::from_slice(&bytes).map_err(|_| Error::StorageUnavailable)
    }

    async fn transact<C: Sync, T>(
        &self,
        caller: &Caller,
        context: C,
        operation: impl for<'b> Fn(&'b Self, &'b mut ClientSession, &'b C) -> BoxFuture<'b, Result<T>>
        + Sync,
    ) -> Result<T> {
        let mut retry = transaction::Retry::within(Duration::from_secs(10));
        loop {
            let mut tx = transaction_service::begin_journaled(self.db)
                .await
                .map_err(|_| Error::StorageUnavailable)?;
            let result =
                match erasure_admission::fence_in_session(self.db, &caller.owner_id, &mut tx).await
                {
                    Ok(()) => operation(self, &mut tx, &context).await,
                    Err(e) => Err(e.into()),
                };
            match result {
                Ok(value) => {
                    // Retry only the same commit after an ambiguous result.
                    // A definite abort may restart the entire transaction.
                    if transaction::commit(&mut tx, &mut retry)
                        .await
                        .map_err(|_| Error::StorageUnavailable)?
                    {
                        return Ok(value);
                    }
                }
                Err(e) => {
                    let _ = tx.abort_transaction().await;
                    if !matches!(e, Error::Retry | Error::Transient(_)) {
                        return Err(e);
                    }
                    if !retry.pause().await {
                        return Err(Error::StorageUnavailable);
                    }
                }
            }
        }
    }
}

pub async fn ensure_indexes(db: &Database) -> mongodb::error::Result<()> {
    let owner = IndexModel::builder().keys(doc! {"owner_id":1}).build();
    let ttl = IndexModel::builder()
        .keys(doc! {"purge_at":1})
        .options(IndexOptions::builder().expire_after(Duration::ZERO).build())
        .build();
    db.collection::<McpProgramCaller>(CALLERS)
        .create_indexes([owner.clone(), ttl.clone()])
        .await?;
    db.collection::<McpProgramRun>(RUNS)
        .create_indexes([
            owner,
            ttl,
            // Older replicas still hint this index during rolling upgrades.
            sweep::Batch::Expiry.index(),
            sweep::Batch::Receipts.index(),
            IndexModel::builder()
                .keys(doc! {"caller":1,"fingerprint":1,"sequence":-1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"state":1,"lease_expires_at":1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"state":1,"next_reconcile_at":1,"lease_expires_at":1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"state":1,"expiry_retry_at":1,"expires_at":1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"state":1,"wait_expires_at":1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"state":1,"next_reconcile_at":1,"wait_expires_at":1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"state":1,"finished_at":1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"state":1,"expires_at":1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"answer_expires_at":1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"operation_digest":1})
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(doc! {"operation_digest":{"$type":"string"}})
                        .build(),
                )
                .build(),
        ])
        .await?;
    Ok(())
}
