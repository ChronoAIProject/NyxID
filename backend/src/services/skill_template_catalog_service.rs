//! DB-backed Learn catalog. A projection is display data, never execution authority.
use crate::models::skill_template_catalog::{COLLECTION_NAME, SkillTemplateEntry};
use mongodb::{Database, IndexModel, bson::doc, options::IndexOptions};

mod seed;
pub use seed::seed_if_needed;
mod projection;
mod reader;
mod suggestions;
pub(crate) use reader::PublicCatalogOrnnReader;
pub(crate) use suggestions::{Suggestion, preview_publisher, suggestions};
mod reconcile;
pub use reconcile::spawn_worker;
pub mod admin;
mod view;
pub use reconcile::bring_forward;
pub use view::{CardView, PublicCardView, get, list, listable};
pub(crate) fn valid_pin_hash(value: &str) -> bool {
    projection::valid_hash(value)
}

pub async fn active_origin(db: &Database) -> crate::errors::AppResult<String> {
    reader::PublicCatalogOrnnReader::load(db)
        .await
        .map(|reader| reader.origin().to_owned())
        .map_err(|_| crate::errors::AppError::ServicePoolInfrastructureUnavailable)
}
pub async fn active_origin_in_session(
    db: &Database,
    session: &mut mongodb::ClientSession,
) -> crate::errors::AppResult<String> {
    reader::origin_in_session(db, session).await
}

/// A locally classified, definite catalog-row write conflict. The shared
/// transaction runner retries only this marker in addition to its existing
/// labelled conflicts; unrelated transaction behavior is unchanged.
#[derive(Debug)]
pub(crate) struct CatalogWriteConflict;
fn write_conflict(error: &mongodb::error::Error) -> bool {
    use mongodb::error::{ErrorKind, WriteFailure};
    matches!(&*error.kind,ErrorKind::Command(error) if error.code==112)
        || matches!(&*error.kind,ErrorKind::Write(WriteFailure::WriteError(error)) if error.code==112)
}
pub(crate) fn changed() -> crate::errors::AppError {
    crate::errors::AppError::SkillsetConflict(
        crate::errors::skill_read::SkillsetConflictReason::TemplateCatalogChanged,
    )
}
pub(crate) async fn run_transaction<C: Sync, R: Send + 'static, F>(
    db: &Database,
    context: &C,
    mut operation: F,
) -> crate::errors::AppResult<R>
where
    F: Send
        + for<'a> FnMut(
            &'a mut mongodb::ClientSession,
            &'a C,
        ) -> futures::future::BoxFuture<'a, crate::errors::AppResult<R>>,
{
    use crate::errors::AppError;
    super::transaction_service::run_db_only(db, context, move |session, context| {
        let future = operation(session, context);
        Box::pin(async move {
            match future.await {
                Err(AppError::DatabaseError(error))
                    if write_conflict(&error)
                        && !error.contains_label("TransientTransactionError") =>
                {
                    Err(AppError::DatabaseError(mongodb::error::Error::custom(
                        CatalogWriteConflict,
                    )))
                }
                result => result,
            }
        })
    })
    .await
    .map_err(|error| match error {
        AppError::DatabaseError(ref cause)
            if cause.contains_label("TransientTransactionError")
                || write_conflict(cause)
                || cause.get_custom::<CatalogWriteConflict>().is_some() =>
        {
            changed()
        }
        error => error,
    })
}

#[cfg(test)]
mod admin_tests;
#[cfg(test)]
pub(crate) mod fixtures_tests;
#[cfg(test)]
mod verification_tests;
#[cfg(test)]
mod view_tests;

pub const READINESS: &str = "assistant:skill-template-catalog-v1";
pub const MAX_ENTRIES: usize = 64;
pub const PROJECTION_SCHEMA_VERSION: u32 = 1;

pub async fn ensure_indexes(db: &Database) -> mongodb::error::Result<()> {
    let collection = db.collection::<SkillTemplateEntry>(COLLECTION_NAME);
    for (name, keys, unique) in [
        ("skill_template_catalog_slug", doc! {"slug":1}, true),
        (
            "skill_template_catalog_listing",
            doc! {"status":1,"reconcile.mechanical.state":1,"reconcile.editorial.state":1,"curated.featured":1,"curated.category":1,"curated.rank":1},
            false,
        ),
        (
            "skill_template_catalog_due",
            doc! {"reconcile.reconcile_due_at":1},
            false,
        ),
    ] {
        collection
            .create_index(
                IndexModel::builder()
                    .keys(keys)
                    .options(
                        IndexOptions::builder()
                            .name(name.to_owned())
                            .unique(unique)
                            .build(),
                    )
                    .build(),
            )
            .await?;
    }
    Ok(())
}
