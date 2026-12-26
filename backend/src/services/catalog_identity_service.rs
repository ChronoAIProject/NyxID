use chrono::{DateTime, Utc};
use mongodb::bson::{self, Bson, Document, doc};
use serde::Serialize;

use crate::errors::{AppError, AppResult};
use crate::models::catalog_identity_reconciliation::{
    CatalogIdentityReconciliation, CatalogIdentityReconciliationStatus,
    FIELD_NAME as RECONCILIATION_FIELD,
};
use crate::models::downstream_service::{
    COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService,
};
use crate::models::user_service::{COLLECTION_NAME as USER_SERVICES, UserService};
use crate::services::audit_service::{self, AuditActor};
use crate::services::user_service_service::IdentityConfig;

const MAX_CATCH_UP_REVISIONS: usize = 32;

const IDENTITY_FIELDS: [&str; 9] = [
    "identity_propagation_mode",
    "identity_include_user_id",
    "identity_include_email",
    "identity_include_name",
    "identity_jwt_audience",
    "identity_token_issuer",
    "forward_access_token",
    "inject_delegation_token",
    "delegation_token_scope",
];

#[derive(Clone, Debug)]
pub struct CatalogIdentityState {
    pub revision: DateTime<Utc>,
    pub config: IdentityConfig,
    pub identity_token_issuer: Option<String>,
}

impl CatalogIdentityState {
    pub fn from_service(service: &DownstreamService) -> Self {
        Self {
            revision: service.updated_at,
            config: effective_identity_config(service),
            identity_token_issuer: service.identity_token_issuer.clone(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct FieldReconciliationCounts {
    pub field: String,
    pub matched_count: u64,
    pub modified_count: u64,
    pub skipped_customized_count: u64,
}

/// Counts materialized field snapshots rather than distinct rows because each
/// identity field has independent owner-customization semantics.
#[derive(Clone, Debug, Default, Serialize)]
pub struct ReconciliationReport {
    pub fields: Vec<String>,
    pub matched_count: u64,
    pub modified_count: u64,
    pub skipped_customized_count: u64,
    pub field_results: Vec<FieldReconciliationCounts>,
}

impl ReconciliationReport {
    fn with_fields(fields: impl IntoIterator<Item = &'static str>) -> Self {
        let mut report = Self::default();
        for field in fields {
            report.ensure_field(field);
        }
        report
    }

    fn ensure_field(&mut self, field: &'static str) {
        if self
            .field_results
            .iter()
            .any(|result| result.field == field)
        {
            return;
        }
        self.fields.push(field.to_string());
        self.field_results.push(FieldReconciliationCounts {
            field: field.to_string(),
            ..FieldReconciliationCounts::default()
        });
    }

    fn record(&mut self, field: &'static str, matched: u64, modified: u64, skipped: u64) {
        self.ensure_field(field);
        let result = self
            .field_results
            .iter_mut()
            .find(|result| result.field == field)
            .expect("field result was inserted above");
        result.matched_count += matched;
        result.modified_count += modified;
        result.skipped_customized_count += skipped;
        self.matched_count += matched;
        self.modified_count += modified;
        self.skipped_customized_count += skipped;
    }

    fn merge(&mut self, other: Self) {
        for result in other.field_results {
            self.record(
                identity_field_name(&result.field),
                result.matched_count,
                result.modified_count,
                result.skipped_customized_count,
            );
        }
    }
}

struct ReconciliationFailure {
    report: ReconciliationReport,
    stage: &'static str,
    source: AppError,
}

#[derive(Clone)]
struct IdentityFieldChange {
    name: &'static str,
    previous: Bson,
    current: Bson,
    previous_is_model_default: bool,
}

/// Return the identity values a newly provisioned `UserService` receives.
/// This includes the existing active-mode include-flag defaults and scope
/// normalization performed by `user_service_service` at creation time.
pub fn effective_identity_config(service: &DownstreamService) -> IdentityConfig {
    let has_active_mode = matches!(
        service.identity_propagation_mode.as_str(),
        "headers" | "jwt" | "both"
    );
    let all_flags_off = !service.identity_include_user_id
        && !service.identity_include_email
        && !service.identity_include_name;
    let apply_defaults = has_active_mode && all_flags_off;
    let delegation_token_scope = {
        let scopes: Vec<&str> = service.delegation_token_scope.split_whitespace().collect();
        if scopes.is_empty() {
            "llm:proxy".to_string()
        } else {
            scopes.join(" ")
        }
    };

    IdentityConfig {
        identity_propagation_mode: service.identity_propagation_mode.clone(),
        identity_include_user_id: service.identity_include_user_id || apply_defaults,
        identity_include_email: service.identity_include_email || apply_defaults,
        identity_include_name: service.identity_include_name || apply_defaults,
        identity_jwt_audience: service.identity_jwt_audience.clone(),
        forward_access_token: service.forward_access_token,
        inject_delegation_token: service.inject_delegation_token,
        delegation_token_scope,
    }
}

/// Build the write-ahead marker stored atomically with a catalog identity edit.
pub fn pending_reconciliation_marker(revision: DateTime<Utc>, fields: &[&'static str]) -> Document {
    bson::to_document(&CatalogIdentityReconciliation {
        status: CatalogIdentityReconciliationStatus::Pending,
        fields: fields.iter().map(|field| (*field).to_string()).collect(),
        revision,
        requested_at: revision,
        failure_stage: None,
        failed_at: None,
        matched_count: None,
        modified_count: None,
        skipped_customized_count: None,
    })
    .expect("catalog identity reconciliation markers always serialize to BSON")
}

/// Reconcile an admin catalog edit and catch up across any later catalog
/// revisions that committed while this request was updating instances.
///
/// Legacy `UserService` rows have no per-field ownership provenance, so an
/// explicit owner write equal to the catalog value (including an ABA change)
/// is indistinguishable from inheritance. Equality with the previous effective
/// catalog value is intentionally the bounded fallback until provenance exists.
pub async fn propagate_catalog_update(
    db: &mongodb::Database,
    actor: &AuditActor,
    catalog_service_id: &str,
    previous: CatalogIdentityState,
    committed: CatalogIdentityState,
) -> AppResult<ReconciliationReport> {
    let marker_revision = committed.revision;
    let outcome = reconcile_catalog_revisions(db, catalog_service_id, previous, committed).await;

    match outcome {
        Ok(report) => {
            persist_outcome(
                db,
                actor,
                "catalog_identity_propagation_succeeded",
                catalog_service_id,
                "success",
                &report,
                None,
            )
            .await?;
            clear_reconciliation_marker(db, catalog_service_id, marker_revision).await?;
            Ok(report)
        }
        Err(failure) => {
            if let Err(marker_error) =
                mark_reconciliation_failed(db, catalog_service_id, marker_revision, &failure).await
            {
                tracing::error!(
                    catalog_service_id,
                    error = %marker_error,
                    "Failed to update catalog identity reconciliation marker"
                );
            }
            if let Err(audit_error) = persist_outcome(
                db,
                actor,
                "catalog_identity_propagation_failed",
                catalog_service_id,
                "failure",
                &failure.report,
                Some(failure.stage),
            )
            .await
            {
                tracing::error!(
                    catalog_service_id,
                    error = %audit_error,
                    "Failed to persist catalog identity propagation failure audit"
                );
            }
            Err(failure.source)
        }
    }
}

/// Result of one identity resync.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResyncOutcome {
    /// Instances of the catalog service that were checked.
    pub matched_count: u64,
    /// Instances whose stored identity differed and were rewritten.
    pub changed_count: u64,
}

/// Deliberately overwrite all identity fields on every instance of one catalog
/// service whose stored identity differs from the catalog's, including
/// customized instances. This is the recovery path for legacy drift and
/// previously failed propagation. Instances that already match are untouched.
pub async fn force_resync(
    db: &mongodb::Database,
    authority: &super::catalog_mutation_service::Authority,
    service: &DownstreamService,
    audit_key: &[u8],
) -> AppResult<ResyncOutcome> {
    let db = db.clone();
    let observed = service.clone();
    let authority = authority.clone();
    let key = zeroize::Zeroizing::new(audit_key.to_vec());
    super::service_history::transaction::run(&db.clone(), async move |transaction| {
        let result = async {
            let (live, admin) = super::catalog_mutation_service::fence(
                &db,
                transaction,
                &observed,
                Some(&authority),
            )
            .await?;
            let config = effective_identity_config(&live);
            let instances = super::service_history::collection::<UserService>(&db, USER_SERVICES);
            let matched_count = instances
                .count_documents(doc! {"catalog_service_id": &live.id})
                .session(&mut **transaction)
                .await?;
            let mut set_doc = identity_set_document(&config);
            set_doc.insert("updated_at", bson::DateTime::from_chrono(Utc::now()));
            let changed_count = instances
                .update_many(
                    drifted_identity_filter(&live.id, &config),
                    doc! {"$set": set_doc},
                )
                .session(transaction)
                .await?
                .modified_count;
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .update_one(
                    doc! {"_id": &live.id},
                    doc! {"$unset": {RECONCILIATION_FIELD: ""}},
                )
                .session(&mut **transaction)
                .await?;
            // Ingress admits only Admins and the row's plain creator; the
            // fence reports which one still holds at commit.
            audit_service::log_actor_event_in_session(
                &db,
                transaction,
                &key,
                &authority.actor,
                "catalog_identity_resync_succeeded",
                serde_json::json!({
                    "catalog_service_id": live.id,
                    "status": "success",
                    "authority": if admin { "admin" } else { "creator" },
                    "fields": IDENTITY_FIELDS,
                    "matched_count": matched_count,
                    "changed_count": changed_count,
                }),
            )
            .await?;
            Ok(ResyncOutcome {
                matched_count,
                changed_count,
            })
        }
        .await;
        super::api_key_mutation_service::transaction_result(result)
    })
    .await
    .map_err(super::api_key_mutation_service::map_transaction_error)
}

/// Instances of `catalog_service_id` with at least one identity field that
/// differs from `config`. Missing legacy fields read as the model default, as
/// in `inherited_field_filter`, so they differ only when the target does not.
fn drifted_identity_filter(catalog_service_id: &str, config: &IdentityConfig) -> Document {
    let defaults = identity_set_document(&IdentityConfig::none());
    let differs: Vec<Document> = identity_set_document(config)
        .into_iter()
        .map(|(field, target)| {
            let condition = if defaults.get(&field) == Some(&target) && target != Bson::Null {
                doc! {"$exists": true, "$ne": target}
            } else {
                // `$ne: null` already excludes missing fields.
                doc! {"$ne": target}
            };
            doc! {field: condition}
        })
        .collect();
    doc! {"catalog_service_id": catalog_service_id, "$or": differs}
}

async fn mark_reconciliation_failed(
    db: &mongodb::Database,
    catalog_service_id: &str,
    marker_revision: DateTime<Utc>,
    failure: &ReconciliationFailure,
) -> AppResult<()> {
    let mut filter = doc! { "_id": catalog_service_id };
    filter.insert(
        format!("{RECONCILIATION_FIELD}.revision"),
        bson::DateTime::from_chrono(marker_revision),
    );

    let mut set_doc = Document::new();
    set_doc.insert(format!("{RECONCILIATION_FIELD}.status"), "failed");
    set_doc.insert(
        format!("{RECONCILIATION_FIELD}.fields"),
        bson::to_bson(&failure.report.fields)
            .expect("catalog identity field names always serialize to BSON"),
    );
    set_doc.insert(
        format!("{RECONCILIATION_FIELD}.failure_stage"),
        failure.stage,
    );
    set_doc.insert(
        format!("{RECONCILIATION_FIELD}.failed_at"),
        bson::DateTime::from_chrono(Utc::now()),
    );
    set_doc.insert(
        format!("{RECONCILIATION_FIELD}.matched_count"),
        durable_count(failure.report.matched_count),
    );
    set_doc.insert(
        format!("{RECONCILIATION_FIELD}.modified_count"),
        durable_count(failure.report.modified_count),
    );
    set_doc.insert(
        format!("{RECONCILIATION_FIELD}.skipped_customized_count"),
        durable_count(failure.report.skipped_customized_count),
    );

    db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .update_one(filter, doc! { "$set": set_doc })
        .await?;
    Ok(())
}

async fn clear_reconciliation_marker(
    db: &mongodb::Database,
    catalog_service_id: &str,
    marker_revision: DateTime<Utc>,
) -> AppResult<()> {
    let mut filter = doc! { "_id": catalog_service_id };
    filter.insert(
        format!("{RECONCILIATION_FIELD}.revision"),
        bson::DateTime::from_chrono(marker_revision),
    );
    clear_reconciliation_marker_with_filter(db, filter).await
}

async fn clear_reconciliation_marker_with_filter(
    db: &mongodb::Database,
    filter: Document,
) -> AppResult<()> {
    let mut unset_doc = Document::new();
    unset_doc.insert(RECONCILIATION_FIELD, "");
    db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
        .update_one(filter, doc! { "$unset": unset_doc })
        .await?;
    Ok(())
}

fn durable_count(count: u64) -> i64 {
    i64::try_from(count).unwrap_or(i64::MAX)
}

#[allow(clippy::result_large_err)]
async fn reconcile_catalog_revisions(
    db: &mongodb::Database,
    catalog_service_id: &str,
    mut previous: CatalogIdentityState,
    mut target: CatalogIdentityState,
) -> Result<ReconciliationReport, ReconciliationFailure> {
    let mut aggregate = ReconciliationReport::default();

    for _ in 0..MAX_CATCH_UP_REVISIONS {
        // Connections take the live catalog issuer. Include it in the audit
        // without copying it to a user-editable connection snapshot.
        if previous.identity_token_issuer != target.identity_token_issuer {
            aggregate.ensure_field("identity_token_issuer");
        }
        match reconcile_transition(db, catalog_service_id, &previous.config, &target.config).await {
            Ok(report) => aggregate.merge(report),
            Err(mut failure) => {
                aggregate.merge(failure.report);
                failure.report = aggregate;
                return Err(failure);
            }
        }

        let latest = db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! { "_id": catalog_service_id })
            .await
            .map_err(|error| ReconciliationFailure {
                report: aggregate.clone(),
                stage: "catalog_revision_read",
                source: error.into(),
            })?
            .ok_or_else(|| ReconciliationFailure {
                report: aggregate.clone(),
                stage: "catalog_revision_read",
                source: AppError::NotFound("Service not found".to_string()),
            })?;
        let latest = CatalogIdentityState::from_service(&latest);

        if latest.revision == target.revision {
            return Ok(aggregate);
        }

        previous = target;
        target = latest;
    }

    Err(ReconciliationFailure {
        report: aggregate,
        stage: "catalog_revision_limit",
        source: AppError::Conflict(
            "Catalog identity changed repeatedly during propagation; run identity resync"
                .to_string(),
        ),
    })
}

#[allow(clippy::result_large_err)]
async fn reconcile_transition(
    db: &mongodb::Database,
    catalog_service_id: &str,
    previous: &IdentityConfig,
    current: &IdentityConfig,
) -> Result<ReconciliationReport, ReconciliationFailure> {
    let changes = identity_field_changes(previous, current);
    let mut report = ReconciliationReport::with_fields(changes.iter().map(|change| change.name));
    if changes.is_empty() {
        return Ok(report);
    }

    let total = crate::services::service_history::collection::<UserService>(db, USER_SERVICES)
        .count_documents(doc! { "catalog_service_id": catalog_service_id })
        .await
        .map_err(|error| ReconciliationFailure {
            report: report.clone(),
            stage: "user_services_count",
            source: error.into(),
        })?;
    let updated_at = bson::DateTime::from_chrono(Utc::now());

    for change in changes {
        let filter = inherited_field_filter(catalog_service_id, &change);
        let mut set_doc = Document::new();
        set_doc.insert(change.name, change.current);
        set_doc.insert("updated_at", updated_at);
        let result = crate::services::service_history::collection::<UserService>(db, USER_SERVICES)
            .update_many(filter, doc! { "$set": set_doc })
            .await
            .map_err(|error| ReconciliationFailure {
                report: report.clone(),
                stage: "user_services_update",
                source: error.into(),
            })?;
        report.record(
            change.name,
            result.matched_count,
            result.modified_count,
            total.saturating_sub(result.matched_count),
        );
    }

    Ok(report)
}

fn identity_field_changes(
    previous: &IdentityConfig,
    current: &IdentityConfig,
) -> Vec<IdentityFieldChange> {
    let defaults = IdentityConfig::none();
    let candidates = [
        field_change(
            "identity_propagation_mode",
            &previous.identity_propagation_mode,
            &current.identity_propagation_mode,
            &defaults.identity_propagation_mode,
        ),
        field_change(
            "identity_include_user_id",
            previous.identity_include_user_id,
            current.identity_include_user_id,
            defaults.identity_include_user_id,
        ),
        field_change(
            "identity_include_email",
            previous.identity_include_email,
            current.identity_include_email,
            defaults.identity_include_email,
        ),
        field_change(
            "identity_include_name",
            previous.identity_include_name,
            current.identity_include_name,
            defaults.identity_include_name,
        ),
        field_change(
            "identity_jwt_audience",
            previous.identity_jwt_audience.clone(),
            current.identity_jwt_audience.clone(),
            defaults.identity_jwt_audience,
        ),
        field_change(
            "forward_access_token",
            previous.forward_access_token,
            current.forward_access_token,
            defaults.forward_access_token,
        ),
        field_change(
            "inject_delegation_token",
            previous.inject_delegation_token,
            current.inject_delegation_token,
            defaults.inject_delegation_token,
        ),
        field_change(
            "delegation_token_scope",
            &previous.delegation_token_scope,
            &current.delegation_token_scope,
            &defaults.delegation_token_scope,
        ),
    ];

    candidates.into_iter().flatten().collect()
}

fn field_change<T: Serialize>(
    name: &'static str,
    previous: T,
    current: T,
    model_default: T,
) -> Option<IdentityFieldChange> {
    let previous = bson::to_bson(&previous).expect("identity fields always serialize to BSON");
    let current = bson::to_bson(&current).expect("identity fields always serialize to BSON");
    if previous == current {
        return None;
    }
    let model_default =
        bson::to_bson(&model_default).expect("identity defaults always serialize to BSON");
    Some(IdentityFieldChange {
        name,
        previous_is_model_default: previous == model_default,
        previous,
        current,
    })
}

fn inherited_field_filter(catalog_service_id: &str, change: &IdentityFieldChange) -> Document {
    let mut filter = doc! { "catalog_service_id": catalog_service_id };
    let mut equals_previous = Document::new();
    equals_previous.insert(change.name, change.previous.clone());

    // Missing legacy fields deserialize to the model default, so they are an
    // inherited match only when the previous effective value is that default.
    // `null` equality already matches missing fields in MongoDB.
    if change.previous_is_model_default && change.previous != Bson::Null {
        let mut missing = Document::new();
        missing.insert(change.name, doc! { "$exists": false });
        filter.insert("$or", vec![equals_previous, missing]);
    } else {
        filter.extend(equals_previous);
    }
    filter
}

fn identity_set_document(config: &IdentityConfig) -> Document {
    doc! {
        "identity_propagation_mode": &config.identity_propagation_mode,
        "identity_include_user_id": config.identity_include_user_id,
        "identity_include_email": config.identity_include_email,
        "identity_include_name": config.identity_include_name,
        "identity_jwt_audience": bson::to_bson(&config.identity_jwt_audience)
            .expect("identity audience always serializes to BSON"),
        "forward_access_token": config.forward_access_token,
        "inject_delegation_token": config.inject_delegation_token,
        "delegation_token_scope": &config.delegation_token_scope,
    }
}

async fn persist_outcome(
    db: &mongodb::Database,
    actor: &AuditActor,
    event_type: &'static str,
    catalog_service_id: &str,
    status: &'static str,
    report: &ReconciliationReport,
    failure_stage: Option<&'static str>,
) -> AppResult<()> {
    let mut data = serde_json::json!({
        "catalog_service_id": catalog_service_id,
        "status": status,
        "fields": report.fields,
        "matched_count": report.matched_count,
        "modified_count": report.modified_count,
        "skipped_customized_count": report.skipped_customized_count,
        "field_results": report.field_results,
    });
    if let Some(failure_stage) = failure_stage {
        data["failure_stage"] = serde_json::Value::String(failure_stage.to_string());
    }
    audit_service::log_actor_event(db.clone(), actor, event_type, Some(data)).await?;
    Ok(())
}

fn identity_field_name(field: &str) -> &'static str {
    IDENTITY_FIELDS
        .into_iter()
        .find(|candidate| *candidate == field)
        .expect("only identity field results are merged")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::audit_log::{AuditLog, COLLECTION_NAME as AUDIT_LOG};
    use crate::models::downstream_service::test_helpers::dummy_service;
    use crate::test_utils::{connect_test_database, test_user_service};

    fn actor() -> AuditActor {
        AuditActor {
            user_id: "admin-user".to_string(),
            ip_address: None,
            user_agent: None,
            api_key_id: None,
            api_key_name: None,
        }
    }

    async fn resync_authority(
        db: &mongodb::Database,
    ) -> super::super::catalog_mutation_service::Authority {
        crate::services::role_service::seed_system_roles(db)
            .await
            .unwrap();
        let role = db
            .collection::<crate::models::role::Role>(crate::models::role::COLLECTION_NAME)
            .find_one(doc! {"slug":"admin"})
            .await
            .unwrap()
            .unwrap();
        let mut user =
            crate::test_utils::test_user(&actor().user_id, crate::models::user::UserType::Person);
        user.role_ids.push(role.id);
        db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_one(user)
            .await
            .unwrap();
        super::super::catalog_mutation_service::Authority {
            catalog_base_aliases: Vec::new(),
            catalog_base_url: "http://localhost:3001".into(),
            actor: actor(),
            first_party_human: true,
            privileged_mfa_denied: false,
            admin_required: true,
        }
    }

    fn catalog_service(id: &str) -> DownstreamService {
        let mut service = dummy_service();
        service.id = id.to_string();
        service.delegation_token_scope = "llm:proxy".to_string();
        service.updated_at = Utc::now();
        service
    }

    fn field_result<'a>(
        report: &'a ReconciliationReport,
        field: &str,
    ) -> &'a FieldReconciliationCounts {
        report
            .field_results
            .iter()
            .find(|result| result.field == field)
            .expect("field result")
    }

    #[tokio::test]
    async fn propagation_is_per_field_and_preserves_owner_and_routing_fields() {
        let Some(db) = connect_test_database("catalog_identity_per_field").await else {
            eprintln!("skipping catalog identity test: no local MongoDB available");
            return;
        };
        let catalog_id = "catalog-per-field";
        let previous = catalog_service(catalog_id);
        let mut current = previous.clone();
        current.identity_propagation_mode = "headers".to_string();
        current.forward_access_token = true;
        current.delegation_token_scope = "proxy:*".to_string();
        current.updated_at = previous.updated_at + chrono::Duration::seconds(1);
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&current)
            .await
            .expect("insert current catalog service");

        let mut inherited = test_user_service(
            "inherited",
            "owner-a",
            "service-a",
            "endpoint-a",
            Some(catalog_id),
            Some("node-a"),
        );
        inherited.api_key_id = Some("credential-a".to_string());
        inherited.node_priority = 7;
        inherited.custom_user_agent = Some("OwnerAgent/1.0".to_string());
        inherited.admin_only = true;
        inherited.is_active = false;

        let mut customized_forward = test_user_service(
            "custom-forward",
            "owner-b",
            "service-b",
            "endpoint-b",
            Some(catalog_id),
            None,
        );
        customized_forward.forward_access_token = true;

        let mut customized_scope = test_user_service(
            "custom-scope",
            "owner-c",
            "service-c",
            "endpoint-c",
            Some(catalog_id),
            None,
        );
        customized_scope.delegation_token_scope = "owner:scope".to_string();

        db.collection::<UserService>(USER_SERVICES)
            .insert_many([&inherited, &customized_forward, &customized_scope])
            .await
            .expect("insert user services");

        let report = propagate_catalog_update(
            &db,
            &actor(),
            catalog_id,
            CatalogIdentityState::from_service(&previous),
            CatalogIdentityState::from_service(&current),
        )
        .await
        .expect("propagate identity update");

        let inherited_after = db
            .collection::<UserService>(USER_SERVICES)
            .find_one(doc! { "_id": "inherited" })
            .await
            .expect("find inherited service")
            .expect("inherited service exists");
        assert_eq!(inherited_after.identity_propagation_mode, "headers");
        assert!(inherited_after.identity_include_user_id);
        assert!(inherited_after.identity_include_email);
        assert!(inherited_after.identity_include_name);
        assert!(inherited_after.forward_access_token);
        assert_eq!(inherited_after.delegation_token_scope, "proxy:*");
        assert_eq!(inherited_after.api_key_id.as_deref(), Some("credential-a"));
        assert_eq!(inherited_after.endpoint_id, "endpoint-a");
        assert_eq!(inherited_after.node_id.as_deref(), Some("node-a"));
        assert_eq!(inherited_after.node_priority, 7);
        assert_eq!(
            inherited_after.custom_user_agent.as_deref(),
            Some("OwnerAgent/1.0")
        );
        assert!(inherited_after.admin_only);
        assert!(!inherited_after.is_active);

        let customized_scope_after = db
            .collection::<UserService>(USER_SERVICES)
            .find_one(doc! { "_id": "custom-scope" })
            .await
            .expect("find customized scope service")
            .expect("customized scope service exists");
        assert_eq!(customized_scope_after.identity_propagation_mode, "headers");
        assert!(customized_scope_after.forward_access_token);
        assert_eq!(customized_scope_after.delegation_token_scope, "owner:scope");

        let forward_counts = field_result(&report, "forward_access_token");
        assert_eq!(forward_counts.matched_count, 2);
        assert_eq!(forward_counts.skipped_customized_count, 1);
        let scope_counts = field_result(&report, "delegation_token_scope");
        assert_eq!(scope_counts.matched_count, 2);
        assert_eq!(scope_counts.skipped_customized_count, 1);

        let audit = db
            .collection::<AuditLog>(AUDIT_LOG)
            .find_one(doc! { "event_type": "catalog_identity_propagation_succeeded" })
            .await
            .expect("find propagation audit")
            .expect("propagation audit exists");
        let data = audit.event_data.expect("propagation audit data");
        assert_eq!(data["status"], "success");
        assert_eq!(data["catalog_service_id"], catalog_id);
        assert!(data.get("previous_value").is_none());
        assert!(data.get("current_value").is_none());
    }

    #[tokio::test]
    async fn unchanged_effective_identity_performs_no_user_service_write() {
        let Some(db) = connect_test_database("catalog_identity_noop").await else {
            eprintln!("skipping catalog identity test: no local MongoDB available");
            return;
        };
        let catalog_id = "catalog-noop";
        let previous = catalog_service(catalog_id);
        let mut current = previous.clone();
        current.updated_at = previous.updated_at + chrono::Duration::seconds(1);
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&current)
            .await
            .expect("insert current catalog service");
        let service = test_user_service(
            "user-service",
            "owner",
            "service",
            "endpoint",
            Some(catalog_id),
            None,
        );
        let original_updated_at = service.updated_at;
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(&service)
            .await
            .expect("insert user service");

        let report = propagate_catalog_update(
            &db,
            &actor(),
            catalog_id,
            CatalogIdentityState::from_service(&previous),
            CatalogIdentityState::from_service(&current),
        )
        .await
        .expect("no-op propagation");

        assert!(report.fields.is_empty());
        let after = db
            .collection::<UserService>(USER_SERVICES)
            .find_one(doc! { "_id": "user-service" })
            .await
            .expect("find user service")
            .expect("user service exists");
        assert_eq!(
            after.updated_at.timestamp_millis(),
            original_updated_at.timestamp_millis()
        );
    }

    #[tokio::test]
    async fn propagation_catches_up_to_a_later_catalog_revision() {
        let Some(db) = connect_test_database("catalog_identity_revision_catchup").await else {
            eprintln!("skipping catalog identity test: no local MongoDB available");
            return;
        };
        let catalog_id = "catalog-catchup";
        let previous = catalog_service(catalog_id);
        let mut committed = previous.clone();
        committed.delegation_token_scope = "proxy:*".to_string();
        committed.updated_at = previous.updated_at + chrono::Duration::seconds(1);
        let mut latest = committed.clone();
        latest.delegation_token_scope = "account:read".to_string();
        latest.updated_at = committed.updated_at + chrono::Duration::seconds(1);
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&latest)
            .await
            .expect("insert latest catalog service");
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(test_user_service(
                "user-service",
                "owner",
                "service",
                "endpoint",
                Some(catalog_id),
                None,
            ))
            .await
            .expect("insert user service");

        let report = propagate_catalog_update(
            &db,
            &actor(),
            catalog_id,
            CatalogIdentityState::from_service(&previous),
            CatalogIdentityState::from_service(&committed),
        )
        .await
        .expect("catch up propagation");

        let after = db
            .collection::<UserService>(USER_SERVICES)
            .find_one(doc! { "_id": "user-service" })
            .await
            .expect("find user service")
            .expect("user service exists");
        assert_eq!(after.delegation_token_scope, "account:read");
        assert_eq!(
            field_result(&report, "delegation_token_scope").matched_count,
            2
        );
    }

    #[tokio::test]
    async fn propagation_failure_is_persisted_without_identity_values() {
        let Some(db) = connect_test_database("catalog_identity_failure_audit").await else {
            eprintln!("skipping catalog identity test: no local MongoDB available");
            return;
        };
        let catalog_id = "catalog-failure";
        let previous = catalog_service(catalog_id);
        let mut current = previous.clone();
        current.forward_access_token = true;
        current.updated_at = previous.updated_at + chrono::Duration::seconds(1);
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&current)
            .await
            .expect("insert current catalog service");
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(test_user_service(
                "user-service",
                "owner",
                "service",
                "endpoint",
                Some(catalog_id),
                None,
            ))
            .await
            .expect("insert user service");
        db.run_command(doc! {
            "collMod": USER_SERVICES,
            "validator": { "forward_access_token": { "$ne": true } },
            "validationLevel": "strict",
            "validationAction": "error",
        })
        .await
        .expect("install rejecting validator");

        let error = propagate_catalog_update(
            &db,
            &actor(),
            catalog_id,
            CatalogIdentityState::from_service(&previous),
            CatalogIdentityState::from_service(&current),
        )
        .await
        .expect_err("validator should reject propagation");
        assert!(matches!(error, AppError::DatabaseError(_)));

        let audit = db
            .collection::<AuditLog>(AUDIT_LOG)
            .find_one(doc! { "event_type": "catalog_identity_propagation_failed" })
            .await
            .expect("find failure audit")
            .expect("failure audit exists");
        let data = audit.event_data.expect("failure audit data");
        assert_eq!(data["status"], "failure");
        assert_eq!(data["failure_stage"], "user_services_update");
        assert_eq!(data["fields"], serde_json::json!(["forward_access_token"]));
        assert!(data.get("previous_value").is_none());
        assert!(data.get("current_value").is_none());
    }

    #[tokio::test]
    async fn force_resync_overwrites_custom_identity_only() {
        let Some(db) = connect_test_database("catalog_identity_force_resync").await else {
            eprintln!("skipping catalog identity test: no local MongoDB available");
            return;
        };
        let catalog_id = "catalog-force";
        let mut service = catalog_service(catalog_id);
        service.identity_propagation_mode = "jwt".to_string();
        service.forward_access_token = true;
        service.delegation_token_scope = "account:read".to_string();
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&service)
            .await
            .expect("insert catalog service");
        let mut user_service = test_user_service(
            "user-service",
            "owner",
            "service",
            "endpoint",
            Some(catalog_id),
            Some("node-a"),
        );
        user_service.identity_propagation_mode = "both".to_string();
        user_service.delegation_token_scope = "owner:scope".to_string();
        user_service.node_priority = 9;
        user_service.custom_user_agent = Some("OwnerAgent/2.0".to_string());
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(&user_service)
            .await
            .expect("insert user service");

        let outcome = force_resync(&db, &resync_authority(&db).await, &service, &[2; 32])
            .await
            .expect("force resync");
        assert_eq!(
            outcome,
            ResyncOutcome {
                matched_count: 1,
                changed_count: 1
            }
        );
        let audit = db
            .collection::<AuditLog>(AUDIT_LOG)
            .find_one(doc! { "event_type": "catalog_identity_resync_succeeded" })
            .await
            .expect("find resync audit")
            .expect("resync audit exists")
            .event_data
            .expect("resync audit data");
        assert_eq!(audit["authority"], "admin");
        assert_eq!(audit["matched_count"], 1);
        assert_eq!(audit["changed_count"], 1);

        let after = db
            .collection::<UserService>(USER_SERVICES)
            .find_one(doc! { "_id": "user-service" })
            .await
            .expect("find user service")
            .expect("user service exists");
        assert_eq!(after.identity_propagation_mode, "jwt");
        assert!(after.identity_include_user_id);
        assert!(after.identity_include_email);
        assert!(after.identity_include_name);
        assert!(after.forward_access_token);
        assert_eq!(after.delegation_token_scope, "account:read");
        assert_eq!(after.node_id.as_deref(), Some("node-a"));
        assert_eq!(after.node_priority, 9);
        assert_eq!(after.custom_user_agent.as_deref(), Some("OwnerAgent/2.0"));
    }

    #[tokio::test]
    async fn force_resync_reads_missing_legacy_fields_as_model_defaults() {
        let db = connect_test_database("catalog_identity_force_legacy")
            .await
            .expect("MongoDB required");
        let authority = resync_authority(&db).await;
        let defaults = catalog_service("catalog-defaults");
        let mut forwarding = catalog_service("catalog-forwarding");
        forwarding.slug = "catalog-forwarding".to_string();
        forwarding.forward_access_token = true;
        for service in [&defaults, &forwarding] {
            db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .insert_one(service)
                .await
                .expect("insert catalog service");
        }
        for (id, catalog_id) in [
            ("legacy-defaults", &defaults.id),
            ("null-audience", &defaults.id),
            ("legacy-forwarding", &forwarding.id),
        ] {
            db.collection::<UserService>(USER_SERVICES)
                .insert_one(test_user_service(id, id, id, id, Some(catalog_id), None))
                .await
                .expect("insert user service");
        }
        // Legacy rows predate the identity fields; one also stores an explicit
        // null audience, which reads the same as a missing one.
        let updated_at = bson::DateTime::from_millis(1_000);
        let raw = db.collection::<Document>(USER_SERVICES);
        let mut unset = Document::new();
        for field in IDENTITY_FIELDS {
            unset.insert(field, "");
        }
        raw.update_many(
            doc! {},
            doc! {"$unset": unset, "$set": {"updated_at": updated_at}},
        )
        .await
        .expect("strip identity fields");
        raw.update_one(
            doc! {"_id": "null-audience"},
            doc! {"$set": {"identity_jwt_audience": Bson::Null}},
        )
        .await
        .expect("store explicit null audience");

        let outcome = force_resync(&db, &authority, &defaults, &[2; 32])
            .await
            .expect("resync defaults");
        assert_eq!(
            outcome,
            ResyncOutcome {
                matched_count: 2,
                changed_count: 0
            }
        );
        for id in ["legacy-defaults", "null-audience"] {
            let row = raw.find_one(doc! {"_id": id}).await.unwrap().unwrap();
            assert_eq!(row.get_datetime("updated_at").unwrap(), &updated_at);
            assert!(!row.contains_key("identity_propagation_mode"));
        }

        let outcome = force_resync(&db, &authority, &forwarding, &[2; 32])
            .await
            .expect("resync forwarding");
        assert_eq!(
            outcome,
            ResyncOutcome {
                matched_count: 1,
                changed_count: 1
            }
        );
        let row = raw
            .find_one(doc! {"_id": "legacy-forwarding"})
            .await
            .unwrap()
            .unwrap();
        assert!(row.get_bool("forward_access_token").unwrap());
        assert_ne!(row.get_datetime("updated_at").unwrap(), &updated_at);
    }

    #[tokio::test]
    async fn force_resync_rejects_stale_catalog_authority_without_instance_writes() {
        let Some(db) = connect_test_database("catalog_identity_force_catchup").await else {
            eprintln!("skipping catalog identity test: no local MongoDB available");
            return;
        };
        let catalog_id = "catalog-force-catchup";
        let stale = catalog_service(catalog_id);
        let mut latest = stale.clone();
        latest.identity_propagation_mode = "jwt".to_string();
        latest.forward_access_token = true;
        latest.delegation_token_scope = "account:read".to_string();
        latest.updated_at = stale.updated_at + chrono::Duration::seconds(1);
        db.collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .insert_one(&latest)
            .await
            .expect("insert latest catalog service");
        db.collection::<UserService>(USER_SERVICES)
            .insert_one(test_user_service(
                "user-service",
                "owner",
                "service",
                "endpoint",
                Some(catalog_id),
                None,
            ))
            .await
            .expect("insert user service");

        let error = force_resync(&db, &resync_authority(&db).await, &stale, &[2; 32])
            .await
            .unwrap_err();
        assert!(matches!(error, AppError::Conflict(_)));

        let after = db
            .collection::<UserService>(USER_SERVICES)
            .find_one(doc! { "_id": "user-service" })
            .await
            .expect("find user service")
            .expect("user service exists");
        assert_eq!(after.identity_propagation_mode, "none");
        assert!(!after.forward_access_token);
        assert_eq!(after.delegation_token_scope, "llm:proxy");
    }
}
