use super::{
    projection,
    reader::{PublicCatalogOrnnReader, ReadFailure, ReadResult},
};
use crate::services::job_health::mongo::DbJob;
use crate::{
    errors::{AppError, AppResult},
    models::skill_template_catalog::*,
    services::{
        coordination_service::{LeaseStore, cluster_lease_runtime},
        shutdown,
    },
};
use chrono::{Duration, Utc};
use futures::{StreamExt, TryStreamExt, stream};
use mongodb::{
    Database,
    bson::{self, doc},
};
use std::time::Duration as StdDuration;

const LEASE: &str = "assistant:skill-template-catalog:reconcile";
const PAGE: i64 = 32;
const PASS_HOURS: i64 = 6;

pub(super) fn text_hash(text: &CardText) -> String {
    projection::hash(&(
        &text.title,
        &text.summary,
        &text.inputs,
        &text.output,
        &text.override_reason,
    ))
}
pub(super) fn curated_hash(curated: &CuratedPresentation) -> String {
    projection::hash(&(
        curated.locales.get("en").map(text_hash),
        curated.category,
        curated.featured,
    ))
}
pub(super) fn locale_current(text: &CardText, projection: &SourceProjection) -> bool {
    text.review.as_ref().is_some_and(|review| {
        review.reviewed_text_hash == text_hash(text)
            && review.reviewed_source_digest == projection.source_digest
            && review.reviewed_meta_hash == projection.meta_hash
    })
}
pub(super) fn editorial(
    curated: &CuratedPresentation,
    review: Option<&EditorialReview>,
    projection: &SourceProjection,
) -> EditorialState {
    let Some(review) = review else {
        return EditorialState::Unreviewed;
    };
    let mut parts = vec![];
    if review.reviewed_source_digest != projection.source_digest {
        parts.push("source".into());
    }
    if review.reviewed_meta_hash != projection.meta_hash {
        parts.push("meta".into());
    }
    if review.reviewed_curated_hash != curated_hash(curated) {
        parts.push("curated".into());
    }
    if parts.is_empty() {
        EditorialState::Current
    } else {
        EditorialState::NeedsReview { parts }
    }
}

pub(super) fn apply_result(
    previous: &mut Option<SourceProjection>,
    state: &mut ReconcileState,
    curated: &CuratedPresentation,
    review: Option<&EditorialReview>,
    result: ReadResult<SourceProjection>,
) {
    let now = Utc::now();
    state.last_attempt_at = Some(now);
    state.attempts = state.attempts.saturating_add(1);
    state.reconcile_due_at = Some(now + Duration::hours(PASS_HOURS));
    match result {
        Ok(current) => {
            let mut drift = vec![];
            if let Some(old) = previous {
                if old.source_digest != current.source_digest {
                    drift.push(DriftSignal::SourceDigestChanged);
                }
                for (field, signal) in [
                    ("name", DriftSignal::NameChanged),
                    ("description", DriftSignal::DescriptionChanged),
                    ("outline", DriftSignal::OutlineChanged),
                    ("needs_produces", DriftSignal::NeedsProducesChanged),
                    ("members", DriftSignal::MembersChanged),
                    ("publisher", DriftSignal::PublisherChanged),
                ] {
                    if old.field_hashes.get(field) != current.field_hashes.get(field) {
                        drift.push(signal);
                    }
                }
            }
            for issue in &current.compatibility_issues {
                let signal = match issue.code {
                    CompatibilityCode::SourceDeprecated => Some(DriftSignal::SourceDeprecated),
                    CompatibilityCode::UnsupportedRuntime => Some(DriftSignal::IncompatibleRuntime),
                    CompatibilityCode::UnavailableTool => Some(DriftSignal::UnavailableTool),
                    CompatibilityCode::MetadataUnreadable => None,
                };
                if let Some(signal) = signal
                    && !drift.contains(&signal)
                {
                    drift.push(signal);
                }
            }
            for (locale, text) in &curated.locales {
                if locale != "en" && !locale_current(text, &current) {
                    drift.push(DriftSignal::LocaleNeedsReview {
                        locale: locale.clone(),
                    });
                }
            }
            if let Some(version) = &current.latest_version {
                drift.push(DriftSignal::UpdateAvailable {
                    version: version.clone(),
                });
            }
            state.mechanical = MechanicalState::Verified;
            state.editorial = editorial(curated, review, &current);
            state.drift_signals = drift;
            state.last_success_at = Some(now);
            state.last_error_code = None;
            *previous = Some(current);
        }
        Err(ReadFailure::Unavailable(reason)) => {
            state.mechanical = MechanicalState::Unavailable {
                reason: reason.into(),
            };
            state.last_error_code = Some(reason.into());
            *previous = None;
        }
        Err(ReadFailure::Failed(reason)) => {
            state.mechanical = MechanicalState::Failed {
                reason: reason.into(),
            };
            state.last_error_code = Some(reason.into());
        }
        Err(ReadFailure::Transient(reason)) => {
            state.last_error_code = Some(reason.into());
            state.reconcile_due_at = Some(now + Duration::minutes(5));
        }
    }
}

pub(super) fn identity(source: &SourceBinding) -> (&str, &str, &str) {
    match source {
        SourceBinding::Skill {
            skill_id, version, ..
        } => ("skill", skill_id, version),
        SourceBinding::Skillset {
            skillset_id,
            version,
            ..
        } => ("skillset", skillset_id, version),
    }
}
async fn inspect(
    db: &Database,
    reader: &PublicCatalogOrnnReader,
    source: &SourceBinding,
    lane: ReaderLane,
) -> ReadResult<SourceProjection> {
    let (kind, id, version) = identity(source);
    projection::inspect(
        db,
        reader,
        reader.origin(),
        kind,
        id,
        version,
        Some(source),
        lane,
    )
    .await
    .map(|(_, projection)| projection)
}

pub(super) async fn reconcile_entry(
    db: &Database,
    reader: &PublicCatalogOrnnReader,
    entry: SkillTemplateEntry,
    lane: ReaderLane,
) -> SkillTemplateEntry {
    let mut fallback = entry.clone();
    match tokio::time::timeout(
        StdDuration::from_secs(20),
        reconcile_entry_inner(db, reader, entry, lane),
    )
    .await
    {
        Ok(entry) => entry,
        Err(_) => {
            apply_result(
                &mut fallback.projection,
                &mut fallback.reconcile,
                &fallback.curated,
                fallback.review.as_ref(),
                Err(ReadFailure::Transient("ornn_timeout")),
            );
            if let Some(staged) = &mut fallback.staged {
                apply_result(
                    &mut staged.projection,
                    &mut staged.reconcile,
                    &staged.curated,
                    staged.review.as_ref(),
                    Err(ReadFailure::Transient("ornn_timeout")),
                );
            }
            fallback
        }
    }
}

async fn reconcile_entry_inner(
    db: &Database,
    reader: &PublicCatalogOrnnReader,
    mut entry: SkillTemplateEntry,
    lane: ReaderLane,
) -> SkillTemplateEntry {
    if let Some(source) = &entry.source {
        let result = inspect(db, reader, source, lane).await;
        apply_result(
            &mut entry.projection,
            &mut entry.reconcile,
            &entry.curated,
            entry.review.as_ref(),
            result,
        );
    } else {
        entry.reconcile.reconcile_due_at = Some(Utc::now() + Duration::hours(PASS_HOURS));
    }
    if let Some(staged) = &mut entry.staged
        && let Some(source) = &staged.source
    {
        let result = inspect(db, reader, source, lane).await;
        apply_result(
            &mut staged.projection,
            &mut staged.reconcile,
            &staged.curated,
            staged.review.as_ref(),
            result,
        );
    }
    entry
}

/// Updates only derived data, filtered by the observed curator revision.
pub(super) async fn save_derived(db: &Database, entry: &SkillTemplateEntry) -> AppResult<bool> {
    Ok(save_derived_guarded(db, entry, None).await? == SaveOutcome::Saved)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SaveOutcome {
    Saved,
    RevisionSkipped,
    Stop,
}

async fn save_derived_guarded(
    db: &Database,
    entry: &SkillTemplateEntry,
    guard: Option<(
        &crate::services::coordination_service::LeaseToken,
        &shutdown::Runtime,
    )>,
) -> AppResult<SaveOutcome> {
    let mut set = doc! {"projection":bson::to_bson(&entry.projection).map_err(serialization)?,"reconcile":bson::to_bson(&entry.reconcile).map_err(serialization)?};
    if let Some(staged) = &entry.staged {
        set.insert(
            "staged.projection",
            bson::to_bson(&staged.projection).map_err(serialization)?,
        );
        set.insert(
            "staged.reconcile",
            bson::to_bson(&staged.reconcile).map_err(serialization)?,
        );
    }
    let context = (db.clone(), entry.id.clone(), entry.revision, set, guard);
    super::run_transaction(db, &context, |session, (db, id, revision, set, guard)| {
        Box::pin(async move {
            if let Some((token, shutdown)) = guard
                && (shutdown.is_draining()
                    || !LeaseStore::renew(db, token, cluster_lease_runtime().ttl).await?)
            {
                return Ok(SaveOutcome::Stop);
            }
            let changed = db
                .collection::<SkillTemplateEntry>(COLLECTION_NAME)
                .update_one(
                    doc! {"_id":id,"revision":*revision},
                    doc! {"$set":set.clone()},
                )
                .session(session)
                .await?;
            Ok(if changed.matched_count == 1 {
                SaveOutcome::Saved
            } else {
                SaveOutcome::RevisionSkipped
            })
        })
    })
    .await
}
fn serialization(_: bson::ser::Error) -> AppError {
    AppError::Internal("Template projection serialization failed".into())
}

/// User-lane errors schedule anonymous re-verification; they cannot hide a card.
pub async fn bring_forward(db: &Database, slug: &str) -> AppResult<()> {
    db.collection::<SkillTemplateEntry>(COLLECTION_NAME)
        .update_one(
            doc! {"slug":slug},
            doc! {"$min":{"reconcile.reconcile_due_at":bson::DateTime::now()}},
        )
        .await?;
    Ok(())
}

pub fn spawn_worker(db: Database) {
    let runtime = shutdown::process();
    runtime.clone().spawn_recurring(DbJob::Catalog, async move {
        let mut interval = tokio::time::interval_at(
            tokio::time::Instant::now() + StdDuration::from_secs(30),
            StdDuration::from_secs(300),
        );
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        while let Some(_work) = runtime.tick(&mut interval).await {
            if sweep(&db).await.is_err() {
                tracing::warn!("Template catalog reconcile deferred");
            }
        }
    });
}

pub(super) async fn sweep(db: &Database) -> AppResult<()> {
    sweep_with_shutdown(db, &shutdown::process()).await
}

pub(super) async fn save_if_active(
    db: &Database,
    token: &crate::services::coordination_service::LeaseToken,
    entry: &SkillTemplateEntry,
    shutdown: &shutdown::Runtime,
) -> AppResult<SaveOutcome> {
    save_derived_guarded(db, entry, Some((token, shutdown))).await
}

pub(super) async fn sweep_with_shutdown(
    db: &Database,
    shutdown: &shutdown::Runtime,
) -> AppResult<()> {
    let runtime = cluster_lease_runtime();
    let Some(token) = runtime.acquire_background(db, LEASE, shutdown).await? else {
        return Ok(());
    };
    let result=runtime.run_while_renewed(db,&token,async {
        let reader=PublicCatalogOrnnReader::load(db).await?;
        let rows=db.collection::<SkillTemplateEntry>(COLLECTION_NAME);
        mark_origin_changes_due(db,reader.origin()).await?;
        loop {
            if shutdown.is_draining() { return Ok(()); }
            let page:Vec<SkillTemplateEntry>=rows.find(doc! {"$or":[{"reconcile.reconcile_due_at":{"$lte":bson::DateTime::now()}},{"reconcile.reconcile_due_at":null}]})
                .sort(doc! {"reconcile.reconcile_due_at":1,"_id":1}).limit(PAGE).await?.try_collect().await?;
            if page.is_empty() { return Ok(()); }
            let mut results=stream::iter(page.into_iter().map(|entry|reconcile_entry(db,&reader,entry,ReaderLane::Scheduled))).buffer_unordered(4);
            while let Some(entry)=results.next().await {
                match save_if_active(db,&token,&entry,shutdown).await? {
                    SaveOutcome::Saved | SaveOutcome::RevisionSkipped => {},
                    SaveOutcome::Stop => return Ok(()),
                }
            }
        }
    }).await;
    let _ = LeaseStore::release(db, &token).await;
    result.unwrap_or(Ok(()))
}

pub(super) async fn mark_origin_changes_due(db: &Database, origin: &str) -> AppResult<bool> {
    let rows = db.collection::<bson::Document>(COLLECTION_NAME);
    let mismatch = doc! {"$or":[{"projection":{"$ne":null},"projection.source_origin":{"$ne":origin}},{"staged.projection":{"$ne":null},"staged.projection.source_origin":{"$ne":origin}}]};
    if rows
        .find_one(mismatch)
        .projection(doc! {"_id":1})
        .await?
        .is_none()
    {
        return Ok(false);
    }
    // One observed mismatch invalidates the schedule for the whole catalog,
    // including drafts and entries whose previous projection was purged.
    rows.update_many(
        doc! {},
        doc! {"$min":{"reconcile.reconcile_due_at":bson::DateTime::now()}},
    )
    .await?;
    Ok(true)
}
