use mongodb::Database;
use serde::Serialize;
use std::time::Duration;
use thiserror::Error;

use crate::{config::AppConfig, errors::AppError, services::coordination_service::RateWindowStore};

use crate::services::transaction_service::{begin_journaled as durable_transaction, finish};

use super::sandbox_runtime::{self, ProducerAuthority, digest as fingerprint};

pub(super) mod application;
pub(crate) mod completeness;
mod completeness_validation;
pub(crate) mod contract;
pub(crate) mod cursors;
pub(crate) mod custody;
pub(super) mod delivery;
mod facts;
pub(crate) mod fleet;
#[cfg(test)]
pub(in crate::services::billing) mod golden_tests;
pub(super) mod hold;
pub(crate) mod policies;
mod pricing;
pub(super) mod provider;
pub(crate) mod schema;
mod settlement;
pub(super) use settlement::{ApplicationPass, debit_payer};
#[cfg(test)]
pub(super) use settlement::{DEBIT_RECHECK, DebitCheck};
mod statement;
pub(crate) mod summary;
pub(crate) mod validation;

pub(crate) const WRITE_SCOPE: &str = "billing:sandbox-usage:write";
pub(crate) const READ_SCOPE: &str = "billing:sandbox-usage:read";

#[derive(Clone, Debug, Default)]
pub(crate) struct Config {
    pub(crate) ingest: bool,
    pub(crate) debit: bool,
    pub(crate) namespace: Option<String>,
}

impl Config {
    #[cfg(test)]
    pub(crate) fn test_ingest(namespace: &str) -> Self {
        Self {
            ingest: true,
            debit: false,
            namespace: Some(namespace.into()),
        }
    }

    pub(crate) fn validate(
        &self,
        billing: bool,
        reconcile_interval_secs: u64,
    ) -> Result<(), Error> {
        if self.debit && (!self.ingest || !billing || reconcile_interval_secs == 0) {
            return Err(Error::Unavailable);
        }
        if self.ingest {
            self.namespace()?;
        }
        Ok(())
    }

    pub(super) fn debit_enabled(&self) -> bool {
        self.ingest && self.debit
    }

    fn namespace(&self) -> Result<&str, Error> {
        self.namespace
            .as_deref()
            .filter(|s| contract::text(s))
            .ok_or(Error::Unavailable)
    }
}

#[derive(Debug, Error)]
pub(crate) enum Error {
    #[error("invalid Sandbox usage request")]
    Invalid,
    #[error("Sandbox usage event is dated ahead of the clock")]
    ProducedInFuture,
    #[error("unsupported Sandbox usage schema")]
    Unsupported,
    #[error("Sandbox usage request exceeds the size limit")]
    TooLarge,
    #[error("Sandbox usage requires an authenticated producer")]
    Unauthorized,
    #[error("Sandbox usage producer is not authorized")]
    Forbidden,
    #[error("Sandbox usage ingest is disabled")]
    Disabled,
    #[error("Sandbox usage record not found")]
    NotFound,
    #[error("event identity already has different frozen bytes")]
    PayloadConflict,
    #[error("stream position already has a different event")]
    SequenceConflict,
    #[error("statement identity or revision already occupied")]
    StatementConflict,
    #[error("cursor snapshot changed")]
    CursorConflict,
    #[error("Sandbox usage rate limit exceeded")]
    RateLimited(u64),
    #[error("Sandbox usage is unavailable")]
    Unavailable,
    #[error("Sandbox usage storage failed")]
    Database(#[from] mongodb::error::Error),
}

impl Error {
    /// Another transaction changed the same row first.
    pub(crate) fn is_write_conflict(&self) -> bool {
        use mongodb::error::{ErrorKind, WriteFailure};
        let Self::Database(error) = self else {
            return false;
        };
        match error.kind.as_ref() {
            ErrorKind::Command(command) => command.code == 112,
            ErrorKind::Write(WriteFailure::WriteError(write)) => write.code == 112,
            _ => false,
        }
    }
}

impl From<crate::models::credits::CreditsError> for Error {
    fn from(_: crate::models::credits::CreditsError) -> Self {
        Self::Unavailable
    }
}

impl From<AppError> for Error {
    fn from(error: AppError) -> Self {
        match error {
            AppError::Forbidden(_) => Self::Forbidden,
            AppError::Unauthorized(_)
            | AppError::AuthenticationFailed(_)
            | AppError::TokenExpired => Self::Unauthorized,
            AppError::DatabaseError(error) => Self::Database(error),
            _ => Self::Unavailable,
        }
    }
}

pub(crate) struct Producer {
    authority: ProducerAuthority,
    namespace: String,
    owner_issuer: String,
}

impl Producer {
    fn check_origin(&self, namespace: &str, owner: &contract::Owner) -> Result<(), Error> {
        if namespace == self.namespace && owner.issuer == self.owner_issuer {
            Ok(())
        } else {
            Err(Error::Forbidden)
        }
    }
}

pub(crate) async fn authorize(
    db: &Database,
    config: &AppConfig,
    actor: &str,
    scopes: &str,
    jti: &str,
    scope: &'static str,
) -> Result<Producer, Error> {
    let authority =
        sandbox_runtime::authorize_producer_for_scope(db, actor, scopes, jti, scope).await?;
    if !config.sandbox_usage.ingest {
        return Err(Error::Disabled);
    }
    schema::require_ready(db).await?;
    if super::sandbox_settings::resolve_service(db).await?.id != authority.service_id() {
        return Err(Error::Forbidden);
    }
    // Separate quotas keep receipt and repair reads available during exporter bursts.
    let quota = if scope == READ_SCOPE {
        "sandbox_usage_read"
    } else {
        "sandbox_usage_write"
    };
    let window = RateWindowStore::admit(db, quota, actor, 600, Duration::from_secs(60)).await?;
    if !window.allowed {
        let retry_after = window
            .reset_at
            .signed_duration_since(chrono::Utc::now())
            .num_seconds()
            .clamp(1, 3600) as u64;
        return Err(Error::RateLimited(retry_after));
    }
    Ok(Producer {
        authority,
        namespace: config.sandbox_usage.namespace()?.to_owned(),
        owner_issuer: config.jwt_issuer.clone(),
    })
}

fn now() -> mongodb::bson::DateTime {
    #[cfg(test)]
    if let Ok(ms) = golden_tests::CLOCK.try_with(std::cell::Cell::get) {
        return mongodb::bson::DateTime::from_millis(ms);
    }
    mongodb::bson::DateTime::now()
}

fn binary(bytes: &[u8]) -> mongodb::bson::Binary {
    mongodb::bson::Binary {
        subtype: mongodb::bson::spec::BinarySubtype::Generic,
        bytes: bytes.to_vec(),
    }
}

#[derive(Serialize)]
pub(crate) struct Capabilities {
    schema_versions: [u8; 2],
    receipt_version: u8,
    completeness_version: u8,
}

pub(crate) const CAPABILITIES: Capabilities = Capabilities {
    schema_versions: [1, 2],
    receipt_version: 1,
    completeness_version: 1,
};
