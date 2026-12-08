mod pool_monitor;
mod session_cursor;

pub(crate) use session_cursor::{next_document, read_documents};

use std::collections::HashSet;
use std::future::Future;
use std::time::Duration;

use chrono::Utc;
use futures::TryStreamExt;
use mongodb::bson::{Document, doc};
use mongodb::options::{ClientOptions, IndexOptions};
use mongodb::{Client, Database, IndexModel};

use crate::config::AppConfig;
use crate::models::anonymous_endpoint_usage::COLLECTION_NAME as ANONYMOUS_ENDPOINT_USAGE;
use crate::models::assistant_wire_log::AssistantWireLog;
use crate::models::auth_device_code::{
    AuthDeviceCode, COLLECTION_NAME as AUTH_DEVICE_CODES,
    RESERVATION_COLLECTION_NAME as AUTH_DEVICE_CODE_RESERVATIONS,
};
use crate::models::billing_topup_session::COLLECTION_NAME as BILLING_TOPUP_SESSIONS;
use crate::models::catalog_delegation_grant::COLLECTION_NAME as CATALOG_DELEGATION_GRANTS;
use crate::models::connect_link::{COLLECTION_NAME as CONNECT_LINKS, ConnectLink};
use crate::models::credit_grant::COLLECTION_NAME as CREDIT_GRANTS;
use crate::models::credit_schedule::COLLECTION_NAME as CREDIT_SCHEDULES;
use crate::models::credit_schedule_period::COLLECTION_NAME as CREDIT_SCHEDULE_PERIODS;
use crate::models::device_code::COLLECTION_NAME as DEVICE_CODES;
use crate::models::device_onboard_credential::COLLECTION_NAME as DEVICE_ONBOARD_CREDENTIALS;
use crate::models::downstream_service::{
    COLLECTION_NAME as DOWNSTREAM_SERVICES, DownstreamService,
};
use crate::models::node_service_binding::{
    COLLECTION_NAME as NODE_SERVICE_BINDINGS, NodeServiceBinding,
};
use crate::models::oauth_broker_binding::{
    COLLECTION_NAME as OAUTH_BROKER_BINDINGS, OauthBrokerBinding,
};
use crate::models::oauth_consent_request::COLLECTION_NAME as OAUTH_CONSENT_REQUESTS;
use crate::models::provider_config::{COLLECTION_NAME as PROVIDER_CONFIGS, ProviderConfig};
use crate::models::pushed_authorization_request::COLLECTION_NAME as PAR_COLLECTION;
use crate::models::ssh_auth_mode::SshAuthMode;
use crate::models::startup_diagnostic::{
    COLLECTION_NAME as STARTUP_DIAGNOSTICS, EXACT_SERVICE_SEMANTIC_EFFECT_INDEX,
};
use crate::models::trigger::{COLLECTION_NAME as TRIGGERS, Trigger};
use crate::models::trigger_delivery::{
    COLLECTION_NAME as TRIGGER_DELIVERIES, TriggerDeliveryRecord,
};
use crate::models::usage_allowance::COLLECTION_NAME as USAGE_ALLOWANCES;
use crate::models::usage_allowance_period::COLLECTION_NAME as USAGE_ALLOWANCE_PERIODS;
use crate::models::user_api_key::{COLLECTION_NAME as USER_API_KEYS, UserApiKey};
use crate::models::user_endpoint::{COLLECTION_NAME as USER_ENDPOINTS, UserEndpoint};
use crate::models::user_provider_credentials::{
    COLLECTION_NAME as USER_PROVIDER_CREDENTIALS, UserProviderCredentials,
};
use crate::models::user_provider_token::{
    COLLECTION_NAME as USER_PROVIDER_TOKENS, UserProviderToken,
};
use crate::models::user_service::{COLLECTION_NAME as USER_SERVICES, UserService};
use crate::models::user_service_connection::{
    COLLECTION_NAME as USER_SERVICE_CONNECTIONS, UserServiceConnection,
};

#[cfg(test)]
mod index_tests;

/// Type alias for the MongoDB database handle used throughout the application.
pub type DbHandle = Database;

/// Create a configured MongoDB connection and return the database handle.
///
/// Parses the connection string, configures the connection pool, verifies
/// connectivity and transaction support without writing application data.
pub async fn create_connection(config: &AppConfig) -> Result<DbHandle, mongodb::error::Error> {
    create_connection_with_url(&config.database_url, config.database_max_connections).await
}

pub(crate) async fn create_connection_with_url(
    database_url: &str,
    max_pool_size: u32,
) -> Result<DbHandle, mongodb::error::Error> {
    let mut client_options = ClientOptions::parse(database_url).await?;

    client_options.max_pool_size = Some(max_pool_size);
    client_options.min_pool_size = Some(2);
    client_options.connect_timeout = Some(Duration::from_secs(10));
    client_options.server_selection_timeout = Some(Duration::from_secs(10));
    client_options.max_idle_time = Some(Duration::from_secs(600));

    #[cfg(test)]
    crate::pool_starvation_tests::configure(&mut client_options);
    pool_monitor::install(&mut client_options);
    let client = Client::with_options(client_options)?;

    // Extract database name from the connection string, default to "nyxid"
    let db_name = client
        .default_database()
        .map(|db| db.name().to_string())
        .unwrap_or_else(|| "nyxid".to_string());

    let db = client.database(&db_name);

    // Verify connectivity
    db.run_command(doc! { "ping": 1 }).await?;
    tracing::info!("MongoDB connection established");

    require_transactions(&db).await?;
    Ok(db)
}

/// Startup writes begin here, after the connection-only shutdown safe point.
pub async fn initialize(db: &Database) -> Result<(), mongodb::error::Error> {
    ensure_indexes(db).await?;
    tracing::info!("MongoDB indexes verified");

    backfill_downstream_service_types(db).await?;
    migrate_legacy_api_spec_url(db).await?;
    crate::services::oracle_pool_service::migrate_legacy_default_model_label(db).await?;
    migrate_remove_org_scoped_feature_flag_overrides(db).await?;
    backfill_onboarding_state(db).await?;

    Ok(())
}

/// Service configuration changes require an atomic mutation + history journal.
pub async fn require_transactions(db: &Database) -> Result<(), mongodb::error::Error> {
    let hello = db.run_command(doc! { "hello": 1 }).await?;
    if !hello.contains_key("logicalSessionTimeoutMinutes")
        || (!hello.contains_key("setName") && hello.get_str("msg") != Ok("isdbgrid"))
    {
        return Err(mongodb::error::Error::custom(
            "NyxID requires transaction-capable MongoDB (replica set or mongos). See docs/SERVICE_HISTORY.md for local setup and existing-volume migration.",
        ));
    }
    Ok(())
}

async fn ensure_named_index(
    collection: &mongodb::Collection<Document>,
    name: &str,
    desired: IndexModel,
) -> Result<(), mongodb::error::Error> {
    ensure_named_index_with_retry(collection, name, desired, || async { Ok(()) }).await
}

/// Re-list after concurrent drop/build collisions, at most three attempts.
/// The callback keeps coordination's backfill between removal and creation;
/// a read or backfill error is never retried by this index-build policy.
pub(crate) async fn ensure_named_index_with_retry<F, Fut>(
    collection: &mongodb::Collection<Document>,
    name: &str,
    mut desired: IndexModel,
    mut before_create: F,
) -> Result<(), mongodb::error::Error>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<(), mongodb::error::Error>>,
{
    desired.options.get_or_insert_default().name = Some(name.to_owned());
    let mut attempt = 0;
    loop {
        attempt += 1;
        if named_index_needs_replacement(collection, name, &desired).await? {
            match collection.drop_index(name).await {
                Ok(_) => {}
                Err(error) if matches!(error.kind.as_ref(), mongodb::error::ErrorKind::Command(e) if e.code == 26 || e.code == 27) =>
                    {}
                Err(error) if attempt < 3 && is_retryable_index_build_error(&error) => continue,
                Err(error) => return Err(error),
            }
        }
        before_create().await?;
        // Even a matching definition may be an in-progress build. Idempotent
        // creation waits for it and surfaces its result without rebuilding it.
        match collection.create_index(desired.clone()).await {
            Ok(_) => return Ok(()),
            Err(error) if attempt < 3 && is_retryable_index_build_error(&error) => continue,
            Err(error) => return Err(error),
        }
    }
}

fn is_retryable_index_build_error(error: &mongodb::error::Error) -> bool {
    matches!(
        error.kind.as_ref(),
        mongodb::error::ErrorKind::Command(command) if matches!(command.code, 276 | 12587)
    )
}

async fn named_index_needs_replacement(
    collection: &mongodb::Collection<Document>,
    name: &str,
    desired: &IndexModel,
) -> Result<bool, mongodb::error::Error> {
    let mut indexes = match collection.list_indexes().await {
        Ok(indexes) => indexes,
        Err(error) if matches!(error.kind.as_ref(), mongodb::error::ErrorKind::Command(e) if e.code == 26) =>
        {
            return Ok(false);
        }
        Err(error) => return Err(error),
    };
    let wanted = desired.options.as_ref().expect("named index has options");
    while let Some(index) = indexes.try_next().await? {
        let options = index.options.unwrap_or_default();
        if options.name.as_deref() != Some(name) {
            continue;
        }
        // BSON document equality ignores order; compound index keys do not.
        // Omitted boolean options have the same meaning as explicit false.
        return Ok(!(index.keys.iter().eq(desired.keys.iter())
            && options.unique.unwrap_or(false) == wanted.unique.unwrap_or(false)
            && options.partial_filter_expression == wanted.partial_filter_expression
            && options.sparse.unwrap_or(false) == wanted.sparse.unwrap_or(false)
            && options.expire_after == wanted.expire_after));
    }
    Ok(false)
}

/// Create all required indexes for every collection.
///
/// Uses `create_index` which is idempotent -- if the index already exists
/// with the same specification it is a no-op.
pub async fn ensure_indexes(db: &Database) -> Result<(), mongodb::error::Error> {
    db.collection::<bson::Document>(crate::services::assistant_cma_slot_audit::COLLECTION)
        .create_indexes(crate::services::assistant_cma_slot_audit::indexes())
        .await?;
    crate::services::crash_report_service::ensure_indexes(db).await?;
    crate::services::channel_guest_access::ensure_indexes(db).await?;
    db.collection::<bson::Document>(crate::models::assistant_cma_sandbox::COLLECTION_NAME)
        .create_indexes(crate::services::assistant_cma_sandbox_service::indexes())
        .await?;
    db.collection::<bson::Document>(crate::models::assistant_cma_agent::COLLECTION_NAME)
        .create_indexes(crate::services::assistant_cma_agent_service::indexes())
        .await?;
    db.collection::<bson::Document>(crate::models::assistant_cma_creation::COLLECTION_NAME)
        .create_indexes(crate::services::assistant_cma_admission::indexes())
        .await?;
    db.collection::<bson::Document>(crate::models::channel_whatsapp_native::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"owner_id": 1, "_id": 1})
                .build(),
        )
        .await?;
    ensure_lark_base_write_indexes(db).await?;
    ensure_zoho_lark_transfer_indexes(db).await?;
    ensure_image_publication_indexes(db).await?;
    db.collection::<crate::models::assistant_skill_draft_attempt::AssistantSkillDraftAttempt>(
        crate::models::assistant_skill_draft_attempt::COLLECTION_NAME,
    )
    .create_index(
        IndexModel::builder()
            .keys(doc! {"created_at":1})
            .options(
                IndexOptions::builder()
                    .name("assistant_skill_draft_attempts_ttl".to_owned())
                    .expire_after(Duration::from_secs(86400))
                    .build(),
            )
            .build(),
    )
    .await?;
    // Poll index groups and migrations sequentially without retaining the
    // large index-construction frame while a migration calls into MongoDB.
    Box::pin(ensure_core_indexes(db)).await?;
    crate::services::admin_assistant_analytics::real_work::ensure_indexes(db).await?;
    db.collection::<bson::Document>(crate::models::assistant_message_feedback::COLLECTION_NAME)
        .create_index(
            mongodb::IndexModel::builder()
                .keys(doc! {"user_id":1,"message_id":1})
                .options(
                    mongodb::options::IndexOptions::builder()
                        .unique(true)
                        .build(),
                )
                .build(),
        )
        .await?;
    db.collection::<bson::Document>(crate::models::assistant_message_feedback::COLLECTION_NAME)
        .create_index(
            mongodb::IndexModel::builder()
                .keys(doc! {"created_at": -1, "_id": -1})
                .build(),
        )
        .await?;
    // Transactional conversation and group purges delete by parent id.
    for key in ["conversation_id", "group_id"] {
        db.collection::<bson::Document>(crate::models::assistant_message_feedback::COLLECTION_NAME)
            .create_index(
                mongodb::IndexModel::builder()
                    .keys(doc! {key: 1})
                    .options(
                        mongodb::options::IndexOptions::builder()
                            .sparse(true)
                            .build(),
                    )
                    .build(),
            )
            .await?;
    }

    Box::pin(ensure_service_indexes(db)).await?;
    backfill_downstream_service_types(db).await?;
    migrate_legacy_ssh_auth_mode(db).await?;
    backfill_org_scope_sources(db).await?;
    purge_legacy_channel_message_content(db).await?;

    Ok(())
}

pub(crate) async fn ensure_image_publication_indexes(
    db: &Database,
) -> Result<(), mongodb::error::Error> {
    let indexes = [
        IndexModel::builder()
            .keys(doc! {"key": 1})
            .options(IndexOptions::builder().unique(true).build())
            .build(),
        IndexModel::builder()
            .keys(doc! {"user_id": 1, "conversation_id": 1})
            .build(),
        IndexModel::builder()
            .keys(doc! {"state": 1, "lease_until": 1})
            .build(),
    ];
    db.collection::<Document>(crate::models::image_publication::COLLECTION_NAME)
        .create_indexes(indexes)
        .await?;
    Ok(())
}

pub(crate) async fn ensure_zoho_lark_transfer_indexes(
    db: &Database,
) -> Result<(), mongodb::error::Error> {
    db.collection::<Document>(crate::models::zoho_lark_transfer::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"user_id":1, "scope_key":1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    let rows = db.collection::<Document>(crate::models::zoho_lark_transfer::COLLECTION_NAME);
    rows.create_index(
        IndexModel::builder()
            .keys(doc! {"user_id":1,"resource_key":1})
            .options(
                IndexOptions::builder()
                    .unique(true)
                    .partial_filter_expression(doc! {"resource_key":{"$type":"string"}})
                    .build(),
            )
            .build(),
    )
    .await?;
    // Non-unique raw lookup: distinct proven provider realms may share IDs.
    rows.create_index(
        IndexModel::builder()
            .keys(doc! {"user_id":1,"scope.account_id":1,"scope.message_id":1,
            "scope.attachment_id":1,"scope.destination_folder_token":1})
            .build(),
    )
    .await?;
    Ok(())
}

pub(crate) async fn ensure_lark_base_write_indexes(
    db: &Database,
) -> Result<(), mongodb::error::Error> {
    for (collection, identity) in [
        (crate::models::lark_base_write::COLLECTION_NAME, "key"),
        (
            crate::models::lark_base_write_photo::COLLECTION_NAME,
            "photo_key",
        ),
    ] {
        db.collection::<Document>(collection)
            .create_indexes([
                IndexModel::builder()
                    .keys(doc! {identity: 1})
                    .options(IndexOptions::builder().unique(true).build())
                    .build(),
                IndexModel::builder().keys(doc! {"user_id": 1}).build(),
                // Cleanup is transactional with the parent; no independent TTL
                // may remove a photo reservation or an active dispatch barrier.
                IndexModel::builder().keys(doc! {"expires_at": 1}).build(),
            ])
            .await?;
    }
    db.collection::<Document>(crate::models::lark_base_write::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"state": 1, "deadline_at": 1})
                .build(),
        )
        .await?;
    db.collection::<Document>(crate::models::lark_base_write_photo::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"write_id": 1, "attempt": 1})
                .build(),
        )
        .await?;
    Ok(())
}

/// Retain only the minimal indexes for historical hosted-machine collections
/// still queried by erasure, account export, or billing plan/reconcile reads.
async fn ensure_retained_remote_machine_indexes(
    db: &Database,
) -> Result<(), mongodb::error::Error> {
    db.collection::<Document>("managed_machines")
        .create_index(
            IndexModel::builder()
                .keys(doc! {"owner_id": 1, "resource_state": 1})
                .build(),
        )
        .await?;
    db.collection::<Document>(crate::models::machine_runtime_billing::RATE_COLLECTION)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"lago_metric_code": 1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    db.collection::<Document>(crate::models::machine_free_slot::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"machine_id": 1})
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(doc! {"machine_id": {"$type": "string"}})
                        .build(),
                )
                .build(),
        )
        .await?;
    db.collection::<Document>("machine_orphan_inventory")
        .create_index(
            IndexModel::builder()
                .keys(doc! {"state": 1, "created_at": 1, "_id": 1})
                .build(),
        )
        .await?;
    Ok(())
}

async fn ensure_core_indexes(db: &Database) -> Result<(), mongodb::error::Error> {
    db.collection::<Document>(crate::services::assistant_service_execution::COLLECTION)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"kind":1,"pending":1,"created_at":1})
                .build(),
        )
        .await?;
    db.collection::<Document>(crate::services::assistant_service_execution::COLLECTION)
        .create_indexes([
            IndexModel::builder().keys(doc! {"expires_at": 1})
                .options(IndexOptions::builder().expire_after(Duration::ZERO).build()).build(),
            IndexModel::builder().keys(doc! {"user_id": 1, "conversation_id": 1, "api_key_id": 1, "turn_id": 1, "kind": 1}).build(),
            IndexModel::builder().keys(doc! {"kind":1,"user_id":1,"agent_id":1,"profile":1}).build(),
            IndexModel::builder().keys(doc! {"kind":1,"status":1,"until":1}).build(),
        ]).await?;
    db.collection::<Document>(crate::models::nyxbot_channel::EVENTS_COLLECTION_NAME)
        .create_indexes([
            IndexModel::builder()
                .keys(doc! {"guest_setup_deadline":1})
                .options(IndexOptions::builder().sparse(true).build())
                .build(),
            IndexModel::builder()
                .keys(doc! { "accepted_answer.due": 1 })
                .options(
                    IndexOptions::builder()
                        .name("nyxbot_events_accepted_answer_due_v1".to_owned())
                        .partial_filter_expression(
                            doc! { "accepted_answer.due": { "$type": "date" } },
                        )
                        .build(),
                )
                .build(),
        ])
        .await?;
    db.collection::<Document>("assistant_conversations")
        .create_index(
            IndexModel::builder()
                .keys(doc! {"guest_model_setup":1,"created_at":1})
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(doc! {"guest_model_setup":true})
                        .build(),
                )
                .build(),
        )
        .await?;
    db.collection::<Document>(crate::models::assistant_agent_learning::PROPOSALS_COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"publication.started":1,"status":1})
                .build(),
        )
        .await?;
    // Stale legacy release finds dispatched rows by `started` or by
    // `uncertain_dispatch`; this keeps the second branch off a collection scan.
    db.collection::<Document>(crate::models::assistant_agent_learning::PROPOSALS_COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"publication.uncertain_dispatch":1,"status":1})
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(doc! {"publication.uncertain_dispatch":true})
                        .build(),
                )
                .build(),
        )
        .await?;
    db.collection::<Document>("assistant_upload_limits")
        .create_index(
            IndexModel::builder()
                .keys(doc! {"expires_at": 1})
                .options(IndexOptions::builder().expire_after(Duration::ZERO).build())
                .build(),
        )
        .await?;
    crate::services::assistant_upload_service::pdf_vision::ensure_indexes(db).await?;
    Box::pin(crate::services::assistant_upload_retention::ensure_indexes(
        db,
    ))
    .await
    .map_err(|_| mongodb::error::Error::custom("Attachment retention index migration failed"))?;
    crate::services::assistant_channel_media::ensure_indexes(db).await?;
    crate::services::service_history::relay::ensure_indexes(db).await?;
    crate::services::security_effect_service::ensure_indexes(db).await?;
    crate::services::node_credential_delivery::ensure_indexes(db).await?;
    crate::services::catalog_skill_service::ensure_indexes(db).await?;
    crate::services::skill_template_catalog_service::ensure_indexes(db).await?;
    crate::services::assistant_nyxagent::ensure_indexes(db).await?;
    crate::services::assistant_notification_service::ensure_indexes(db).await?;
    crate::services::cma_session_origin::ensure_indexes(db).await?;
    crate::services::assistant_invocation_service::ensure_indexes(db).await?;
    crate::services::assistant_agent_learning::ensure_indexes(db).await?;
    crate::services::execution_permission_enrollment::jobs::ensure_indexes(db).await?;
    crate::services::assistant_voice::ensure_indexes(db).await?;
    crate::services::channel_image_delivery::ensure_indexes(db).await?;
    crate::services::voice::session::ensure_indexes(db).await?;
    Box::pin(crate::services::machine_access_service::ensure_indexes(db))
        .await
        .map_err(|_| mongodb::error::Error::custom("Machine authority index migration failed"))?;
    ensure_retained_remote_machine_indexes(db).await?;
    crate::services::billing::sandbox_runtime::ensure_indexes(db)
        .await
        .map_err(|_| mongodb::error::Error::custom("Sandbox billing index migration failed"))?;
    crate::services::machine_external_grant_service::create_indexes(db)
        .await
        .map_err(|error| mongodb::error::Error::custom(error.to_string()))?;
    crate::services::machine_external_service::ensure_indexes(db)
        .await
        .map_err(|error| mongodb::error::Error::custom(error.to_string()))?;
    db.collection::<mongodb::bson::Document>(
        crate::models::machine_oauth_consent_request::COLLECTION_NAME,
    )
    .create_indexes(crate::services::machine_oauth_consent_service::indexes())
    .await?;
    // Best effort: a failure only leaves bad home pointers for lazy repair.
    if let Err(error) = crate::services::assistant_nyxagent::repair_channel_homes(db).await {
        tracing::warn!(%error, "NyxBot home repair deferred");
    }
    if let Err(error) = crate::services::assistant_nyxagent::reset_direct_reply_channels(db).await {
        tracing::warn!(%error, "NyxBot reply channel reset deferred");
    }
    crate::services::coordination_service::ensure_indexes(db).await?;
    crate::services::service_concurrency_service::ensure_indexes(db).await?;
    crate::services::platform_entry_migration::ensure_indexes(db).await?;
    crate::services::platform_bot_config_service::ensure_indexes(db).await?;
    crate::services::platform_setup_service::ensure_indexes(db).await?;
    crate::services::platform_binding_service::ensure_indexes(db).await?;
    crate::services::platform_bot_runtime_control_service::ensure_indexes(db).await?;
    crate::services::platform_link_intent_service::ensure_indexes(db).await?;
    crate::services::platform_personal_binding_service::ensure_indexes(db).await?;
    crate::services::platform_manager_ingress_service::ensure_indexes(db).await?;
    crate::services::platform_manager_delivery::ensure_indexes(db).await?;
    crate::services::nyxbot_event_binding_service::ensure_indexes(db).await?;
    db.collection::<bson::Document>(crate::models::user::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"platform_personal_retirement_attempted_at":1,"_id":1})
                .options(
                    IndexOptions::builder()
                        .name("personal_retirement_recovery".to_owned())
                        .partial_filter_expression(
                            doc! {"platform_personal_retirement_pending":true,"is_active":false},
                        )
                        .build(),
                )
                .build(),
        )
        .await?;
    crate::services::platform_public_agent_service::ensure_indexes(db).await?;
    crate::services::platform_public_budget_service::ensure_indexes(db).await?;
    crate::services::managed_execution_service::ensure_indexes(db).await?;
    crate::services::platform_public_credential_service::ensure_indexes(db).await?;
    crate::services::platform_provisioning_service::ensure_indexes(db).await?;
    crate::services::platform_inference_service::ensure_indexes(db).await?;
    crate::services::platform_model_service::ensure_indexes(db).await?;
    crate::services::platform_model_execution::ensure_indexes(db).await?;
    crate::services::billing::model_tariffs::ensure_indexes(db).await?;
    crate::services::platform_native_receipt_service::ensure_indexes(db).await?;

    // ── assistant_wire_logs ──
    db.collection::<AssistantWireLog>(AssistantWireLog::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;

    crate::services::org_service::cascade::ensure_indexes(db).await?;
    crate::services::org_service::diagnostics::ensure_indexes(db).await?;

    // ── users ──
    let users = db.collection::<mongodb::bson::Document>("users");
    // Backfill user_type before changing the email index. Without this, legacy
    // rows would not be matched by the new partial-unique filter and a
    // duplicate person email could slip in (the index wouldn't see the legacy row).
    backfill_user_type(db).await?;
    // Backfill org slugs before creating the partial unique slug index.
    migrate_backfill_org_slugs(db).await?;
    // Migration: drop legacy non-partial unique index on email so the new
    // partial-unique index (filtered to user_type=person) can be created.
    // Org users do not need a unique email; they often share contact emails
    // or have none at all. Preserve the partial index once installed.
    ensure_named_index(
        &users,
        "email_1",
        IndexModel::builder()
            .keys(doc! { "email": 1 })
            .options(
                IndexOptions::builder()
                    .unique(true)
                    .partial_filter_expression(doc! { "user_type": "person" })
                    .build(),
            )
            .build(),
    )
    .await?;
    users
        .create_index(
            IndexModel::builder()
                .keys(doc! { "email_verification_token": 1 })
                .build(),
        )
        .await?;
    users
        .create_index(
            IndexModel::builder()
                .keys(doc! { "password_reset_token": 1 })
                .build(),
        )
        .await?;
    users
        .create_index(
            IndexModel::builder()
                .keys(doc! { "slug": 1 })
                .options(
                    IndexOptions::builder()
                        .name("users_org_slug_unique".to_string())
                        .unique(true)
                        .partial_filter_expression(doc! {
                            "user_type": "org",
                            "slug": { "$type": "string" },
                        })
                        .build(),
                )
                .build(),
        )
        .await?;
    // Social login lookup: find user by (provider, provider_id)
    // Drop old sparse index if it exists (sparse doesn't work with null values from serde)
    ensure_named_index(
        &users,
        "social_provider_1_social_provider_id_1",
        IndexModel::builder()
            .keys(doc! { "social_provider": 1, "social_provider_id": 1 })
            .options(
                IndexOptions::builder()
                    .unique(true)
                    .partial_filter_expression(doc! {
                        "social_provider": { "$type": "string" },
                        "social_provider_id": { "$type": "string" },
                    })
                    .build(),
            )
            .build(),
    )
    .await?;

    db.collection::<mongodb::bson::Document>(crate::models::login_approval::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;

    // ── sessions ──
    let sessions = db.collection::<mongodb::bson::Document>("sessions");
    sessions
        .create_index(IndexModel::builder().keys(doc! { "token_hash": 1 }).build())
        .await?;
    sessions
        .create_index(IndexModel::builder().keys(doc! { "user_id": 1 }).build())
        .await?;
    sessions
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;

    // ── authorization_codes ──
    let auth_codes = db.collection::<mongodb::bson::Document>("authorization_codes");
    auth_codes
        .create_index(IndexModel::builder().keys(doc! { "code_hash": 1 }).build())
        .await?;
    auth_codes
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;

    // ── refresh_tokens ──
    let refresh_tokens = db.collection::<mongodb::bson::Document>("refresh_tokens");
    refresh_tokens
        .create_index(
            IndexModel::builder()
                .keys(doc! { "jti": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    refresh_tokens
        .create_index(IndexModel::builder().keys(doc! { "session_id": 1 }).build())
        .await?;
    refresh_tokens
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;

    db.collection::<Document>(crate::models::permission_policy::COLLECTION_NAME)
        .create_index(IndexModel::builder().keys(doc! { "user_id": 1 }).build())
        .await?;

    // ── api_keys ──
    let api_keys = db.collection::<mongodb::bson::Document>("api_keys");
    api_keys
        .create_index(IndexModel::builder().keys(doc! { "key_hash": 1 }).build())
        .await?;
    api_keys
        .create_index(IndexModel::builder().keys(doc! { "user_id": 1 }).build())
        .await?;
    api_keys
        .create_index(
            IndexModel::builder()
                .keys(doc! { "rotation_predecessor_id": 1 })
                .options(
                    IndexOptions::builder()
                        .name("api_keys_rotation_predecessor_unique".to_string())
                        .unique(true)
                        .partial_filter_expression(doc! {
                            "rotation_predecessor_id": { "$type": "string" }
                        })
                        .build(),
                )
                .build(),
        )
        .await?;

    // ── assistant_action_receipts ──
    // A user/action/request identity admits exactly one durable reservation.
    // The receipt is secret-free and reserves the eventual resource UUID.
    let action_receipts = db.collection::<mongodb::bson::Document>("assistant_action_receipts");
    action_receipts
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "action": 1, "action_request_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;

    // First-factor challenges are physically separate from authenticated sessions,
    // including while old replicas still ignore additive session purpose fields.
    let challenges =
        db.collection::<mongodb::bson::Document>(crate::models::session::MFA_CHALLENGES);
    challenges
        .create_index(
            IndexModel::builder()
                .keys(doc! {"token_hash": 1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    challenges
        .create_index(
            IndexModel::builder()
                .keys(doc! {"expires_at": 1})
                .options(
                    IndexOptions::builder()
                        .expire_after(std::time::Duration::ZERO)
                        .build(),
                )
                .build(),
        )
        .await?;

    let mobile_flows = db.collection::<crate::models::mobile_social::MobileSocialFlow>(
        crate::models::mobile_social::MobileSocialFlow::COLLECTION_NAME,
    );
    let mobile_deliveries = db.collection::<crate::models::mobile_social::MobileSocialDelivery>(
        crate::models::mobile_social::MobileSocialDelivery::COLLECTION_NAME,
    );
    let expiry = IndexModel::builder()
        .keys(doc! {"expires_at": 1})
        .options(
            IndexOptions::builder()
                .expire_after(std::time::Duration::ZERO)
                .build(),
        )
        .build();
    let invite_flows = db.collection::<crate::models::social_invite_flow::SocialInviteFlow>(
        crate::models::social_invite_flow::COLLECTION_NAME,
    );
    invite_flows.create_index(expiry.clone()).await?;
    invite_flows
        .create_index(
            IndexModel::builder()
                .keys(doc! {"state_hash": 1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    mobile_flows.create_index(expiry.clone()).await?;
    mobile_deliveries.create_index(expiry).await?;
    mobile_flows
        .create_index(
            IndexModel::builder()
                .keys(doc! {"state_hash": 1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    mobile_deliveries
        .create_index(
            IndexModel::builder()
                .keys(doc! {"code_hash": 1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    mobile_deliveries
        .create_index(IndexModel::builder().keys(doc! {"user_id": 1}).build())
        .await?;

    // ── mfa_factors ──
    let mfa = db.collection::<mongodb::bson::Document>("mfa_factors");
    mfa.create_index(IndexModel::builder().keys(doc! { "user_id": 1 }).build())
        .await?;

    // ── downstream_services ──
    let services = db.collection::<mongodb::bson::Document>("downstream_services");
    services
        .create_index(
            IndexModel::builder()
                .keys(doc! { "owner_user_id": 1, "is_active": 1 })
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(doc! { "owner_user_id": { "$type": "string" } })
                        .build(),
                )
                .build(),
        )
        .await?;
    // Migration: drop legacy non-partial unique index on slug so the new partial index can be created
    ensure_named_index(
        &services,
        "slug_1",
        IndexModel::builder()
            .keys(doc! { "slug": 1 })
            .options(
                IndexOptions::builder()
                    .unique(true)
                    .partial_filter_expression(doc! { "is_active": true })
                    .build(),
            )
            .build(),
    )
    .await?;
    // Non-partial slug lookup for read paths that must also see inactive
    // services (e.g. admin audit-log enrichment); the partial unique index
    // above only covers `is_active: true` rows and cannot serve those queries.
    services
        .create_index(
            IndexModel::builder()
                .keys(doc! { "slug": 1, "is_active": 1 })
                .build(),
        )
        .await?;
    services
        .create_index(
            IndexModel::builder()
                .keys(doc! { "service_category": 1, "is_active": 1 })
                .build(),
        )
        .await?;
    services
        .create_index(
            IndexModel::builder()
                .keys(doc! { "service_type": 1, "service_category": 1, "is_active": 1 })
                .build(),
        )
        .await?;
    services
        .create_index(
            IndexModel::builder()
                .keys(doc! {
                    "slug": 1,
                    "is_active": 1,
                    "service_type": 1,
                    "anonymous_endpoints.enabled": 1,
                    "anonymous_endpoints.method": 1,
                })
                .options(
                    IndexOptions::builder()
                        .name("anonymous_endpoint_lookup".to_string())
                        .build(),
                )
                .build(),
        )
        .await?;

    services
        .create_index(
            IndexModel::builder()
                .keys(doc! { "provider_config_id": 1 })
                .options(
                    IndexOptions::builder()
                        .name("service_provider_lookup".to_string())
                        .sparse(true)
                        .build(),
                )
                .build(),
        )
        .await?;
    // Multiple Google product services share a provider. Install the lookup
    // index before dropping the old one-to-one constraint.
    if let Err(error) = services.drop_index("provider_config_id_1").await {
        match error.kind.as_ref() {
            mongodb::error::ErrorKind::Command(command) if command.code == 27 => {}
            _ => return Err(error),
        }
    }

    // ── user_service_connections ──
    let usc = db.collection::<mongodb::bson::Document>("user_service_connections");
    usc.create_index(
        IndexModel::builder()
            .keys(doc! { "user_id": 1, "service_id": 1 })
            .options(IndexOptions::builder().unique(true).build())
            .build(),
    )
    .await?;

    crate::services::admin_audit_service::ensure_turn_trace_index(db).await?;

    // Bounded machine metadata pages, with and without an agent filter.
    for keys in [
        doc! {"event_type":1,"event_data.node_id":1,"created_at":-1,"_id":-1},
        doc! {"event_type":1,"event_data.node_id":1,"event_data.agent_id":1,"created_at":-1,"_id":-1},
    ] {
        db.collection::<mongodb::bson::Document>("audit_log")
            .create_index(
                IndexModel::builder()
                    .keys(keys)
                    .options(
                        IndexOptions::builder()
                            .partial_filter_expression(doc! {"event_type":"machine_operation"})
                            .build(),
                    )
                    .build(),
            )
            .await?;
    }
    // ── audit_log ──
    let audit = db.collection::<mongodb::bson::Document>("audit_log");
    audit.create_index(IndexModel::builder()
        .keys(doc! { "event_data.flag_key": 1, "event_data.definition_id": 1, "created_at": -1, "_id": -1 })
        .options(mongodb::options::IndexOptions::builder().name("flag_history".to_string()).partial_filter_expression(doc! {"event_data.flag_key":{"$exists":true}}).build())
        .build()).await?;
    audit
        .create_index(
            IndexModel::builder()
                .keys(doc! { "event_type": 1, "event_data.user_service_id": 1, "created_at": -1, "_id": -1 })
                .options(IndexOptions::builder().name("audit_service_requests".to_string()).build())
                .build(),
        )
        .await?;
    audit
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "created_at": -1 })
                .build(),
        )
        .await?;
    // An agent's skill history (pin changes and learning/authoring events).
    audit
        .create_index(
            IndexModel::builder()
                .keys(doc! { "event_data.agent_id": 1, "event_type": 1, "created_at": -1 })
                .options(
                    IndexOptions::builder()
                        .name("audit_agent_skill_history".to_string())
                        .partial_filter_expression(
                            doc! { "event_data.agent_id": { "$exists": true } },
                        )
                        .build(),
                )
                .build(),
        )
        .await?;
    audit
        .create_index(
            IndexModel::builder()
                .keys(doc! { "event_type": 1, "created_at": -1 })
                .build(),
        )
        .await?;
    audit
        .create_index(
            IndexModel::builder()
                .keys(doc! { "api_key_id": 1, "created_at": -1 })
                .build(),
        )
        .await?;
    audit
        .create_index(
            IndexModel::builder()
                .keys(doc! { "seq": 1 })
                .options(
                    IndexOptions::builder()
                        .name("audit_log_seq_unique".to_string())
                        .unique(true)
                        .partial_filter_expression(doc! { "seq": { "$exists": true } })
                        .build(),
                )
                .build(),
        )
        .await?;
    // Sort support for the admin audit-log table (`admin_audit_service`).
    //
    // Every sortable column there sorts as `{column: d, created_at: d, _id: d}`
    // with one uniform direction, so each needs its own all-ascending index:
    // MongoDB can only serve a sort from an index whose key pattern matches the
    // sort exactly or is its exact reverse, and `_id` must be present because it
    // is the final tiebreaker. Without these the server does a blocking
    // in-memory SORT over the whole filtered set on every page load -- it will
    // allocate up to 100 MB for a single query and then fail the query outright
    // on collections past that. The mixed-direction indexes above cannot help:
    // `{event_type: 1, created_at: -1}` matches neither direction of
    // `{event_type: d, created_at: d, _id: d}`.
    for sort_key in [
        "event_type",
        "api_key_name",
        "api_key_id",
        "user_id",
        "ip_address",
        "user_agent",
        // `status` is a bucket over the proxied response status, stored nested.
        "event_data.response_status",
    ] {
        audit
            .create_index(
                IndexModel::builder()
                    .keys(doc! { sort_key: 1, "created_at": 1, "_id": 1 })
                    .options(
                        IndexOptions::builder()
                            .name(format!("audit_log_sort_{}", sort_key.replace('.', "_")))
                            .build(),
                    )
                    .build(),
            )
            .await?;
    }
    // The default sort (`-created_at`) omits the redundant second `created_at`
    // key, so it needs its own two-key index rather than a prefix of the above.
    audit
        .create_index(
            IndexModel::builder()
                .keys(doc! { "created_at": 1, "_id": 1 })
                .options(
                    IndexOptions::builder()
                        .name("audit_log_sort_created_at".to_string())
                        .build(),
                )
                .build(),
        )
        .await?;

    let anonymous_usage = db.collection::<mongodb::bson::Document>(ANONYMOUS_ENDPOINT_USAGE);
    anonymous_usage
        .create_index(
            IndexModel::builder()
                .keys(doc! { "service_id": 1, "rule_id": 1, "day": 1 })
                .options(
                    IndexOptions::builder()
                        .name("anonymous_usage_service_rule_day_unique".to_string())
                        .unique(true)
                        .build(),
                )
                .build(),
        )
        .await?;
    anonymous_usage
        .create_index(
            IndexModel::builder()
                .keys(doc! { "updated_at": 1 })
                .options(
                    IndexOptions::builder()
                        .name("anonymous_usage_day_ttl".to_string())
                        .expire_after(Duration::from_secs(90 * 24 * 60 * 60))
                        .build(),
                )
                .build(),
        )
        .await?;

    // ── oauth_clients ──
    let oauth_clients = db.collection::<mongodb::bson::Document>("oauth_clients");
    oauth_clients
        .create_index(
            IndexModel::builder()
                .keys(doc! { "created_at": 1, "_id": 1 })
                .options(
                    IndexOptions::builder()
                        .name("oauth_clients_created_at_id".to_string())
                        .build(),
                )
                .build(),
        )
        .await?;
    oauth_clients
        .create_index(
            IndexModel::builder()
                .keys(doc! { "created_by": 1, "created_at": 1, "_id": 1 })
                .options(
                    IndexOptions::builder()
                        .name("oauth_clients_creator_created_at".to_string())
                        .build(),
                )
                .build(),
        )
        .await?;
    oauth_clients
        .create_index(
            IndexModel::builder()
                .keys(doc! { "client_type": 1, "created_at": 1, "_id": 1 })
                .options(
                    IndexOptions::builder()
                        .name("oauth_clients_type_created_at".to_string())
                        .build(),
                )
                .build(),
        )
        .await?;
    oauth_clients
        .create_index(
            IndexModel::builder()
                .keys(doc! { "is_active": 1, "created_at": 1, "_id": 1 })
                .options(
                    IndexOptions::builder()
                        .name("oauth_clients_active_created_at".to_string())
                        .build(),
                )
                .build(),
        )
        .await?;
    oauth_clients
        .create_index(
            IndexModel::builder()
                .keys(doc! { "client_name": 1, "created_at": 1, "_id": 1 })
                .options(
                    IndexOptions::builder()
                        .name("oauth_clients_name_created_at".to_string())
                        .build(),
                )
                .build(),
        )
        .await?;
    oauth_clients
        .create_index(
            IndexModel::builder()
                .keys(doc! { "broker_capability_enabled": 1, "created_at": 1, "_id": 1 })
                .options(
                    IndexOptions::builder()
                        .name("oauth_clients_broker_created_at".to_string())
                        .build(),
                )
                .build(),
        )
        .await?;
    oauth_clients
        .create_index(
            IndexModel::builder()
                .keys(doc! { "allowed_scopes": 1, "created_at": 1, "_id": 1 })
                .options(
                    IndexOptions::builder()
                        .name("oauth_clients_allowed_scopes_created_at".to_string())
                        .build(),
                )
                .build(),
        )
        .await?;

    // ── catalog_delegation_grants ──
    let catalog_delegation_grants =
        db.collection::<mongodb::bson::Document>(CATALOG_DELEGATION_GRANTS);
    catalog_delegation_grants
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;
    catalog_delegation_grants
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "receiving_client_id": 1 })
                .build(),
        )
        .await?;

    // ── oauth_broker_bindings ──
    let oauth_broker_bindings = db.collection::<OauthBrokerBinding>(OAUTH_BROKER_BINDINGS);

    // Client/user listing (used by client-credentials reverse lookup in commit #5).
    oauth_broker_bindings
        .create_index(
            IndexModel::builder()
                .keys(doc! { "client_id": 1, "user_id": 1 })
                .build(),
        )
        .await?;

    // Reverse lookup by external_subject, scoped to client_id.
    // Partial-sparse so non-broker bindings (no external_subject) don't bloat the index.
    oauth_broker_bindings
        .create_index(
            IndexModel::builder()
                .keys(doc! {
                    "client_id": 1,
                    "external_subject.platform": 1,
                    "external_subject.tenant": 1,
                    "external_subject.external_user_id": 1,
                })
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(doc! {
                            "external_subject": { "$type": "object" }
                        })
                        .build(),
                )
                .build(),
        )
        .await?;

    // User-side authorizations page.
    oauth_broker_bindings
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "revoked": 1 })
                .build(),
        )
        .await?;

    // Cascade revoke when a RefreshToken.jti is invalidated.
    oauth_broker_bindings
        .create_index(
            IndexModel::builder()
                .keys(doc! { "refresh_token_jti": 1 })
                .build(),
        )
        .await?;

    // ── pushed_authorization_requests ──
    let par = db.collection::<mongodb::bson::Document>(PAR_COLLECTION);
    par.create_index(
        IndexModel::builder()
            .keys(doc! { "expires_at": 1 })
            .options(
                IndexOptions::builder()
                    .expire_after(Duration::from_secs(0))
                    .build(),
            )
            .build(),
    )
    .await?;
    par.create_index(IndexModel::builder().keys(doc! { "client_id": 1 }).build())
        .await?;

    let consent_requests = db.collection::<mongodb::bson::Document>(OAUTH_CONSENT_REQUESTS);
    consent_requests
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;

    // ── service_endpoints ──
    let endpoints = db.collection::<mongodb::bson::Document>("service_endpoints");
    endpoints
        .create_index(
            IndexModel::builder()
                .keys(doc! { "service_id": 1, "is_active": 1 })
                .build(),
        )
        .await?;
    backfill_service_endpoint_operation_generations(db).await?;
    endpoints
        .create_index(
            IndexModel::builder()
                .keys(doc! { "service_id": 1, "name": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;

    // ── durable operation grants / operation-id ledger ──
    let durable_grants = db.collection::<mongodb::bson::Document>("durable_operation_grants");
    durable_grants
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "api_key_id": 1, "created_at": -1 })
                .build(),
        )
        .await?;
    durable_grants
        .create_index(
            IndexModel::builder()
                .keys(doc! {
                    "api_key_id": 1,
                    "user_service_id": 1,
                    "endpoint_id": 1,
                    "revoked_at": 1,
                })
                .build(),
        )
        .await?;

    let durable_executions =
        db.collection::<mongodb::bson::Document>("durable_operation_executions");
    durable_executions
        .create_index(
            IndexModel::builder()
                .keys(doc! { "grant_id": 1, "operation_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    durable_executions
        .create_index(
            IndexModel::builder()
                .keys(doc! { "api_key_id": 1, "created_at": -1 })
                .build(),
        )
        .await?;

    // ── provider_configs ──
    let provider_configs = db.collection::<mongodb::bson::Document>("provider_configs");
    provider_configs
        .create_index(
            IndexModel::builder()
                .keys(doc! { "slug": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    provider_configs
        .create_index(
            IndexModel::builder()
                .keys(doc! { "provider_type": 1, "is_active": 1 })
                .build(),
        )
        .await?;

    // ── user_provider_tokens ──
    let user_tokens = db.collection::<mongodb::bson::Document>("user_provider_tokens");
    user_tokens
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "provider_config_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    user_tokens
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "status": 1 })
                .build(),
        )
        .await?;
    user_tokens
        .create_index(
            IndexModel::builder()
                .keys(doc! { "status": 1, "expires_at": 1 })
                .build(),
        )
        .await?;

    // ── service_provider_requirements ──
    let spr = db.collection::<mongodb::bson::Document>("service_provider_requirements");
    spr.create_index(
        IndexModel::builder()
            .keys(doc! { "service_id": 1, "provider_config_id": 1 })
            .options(IndexOptions::builder().unique(true).build())
            .build(),
    )
    .await?;
    spr.create_index(IndexModel::builder().keys(doc! { "service_id": 1 }).build())
        .await?;
    spr.create_index(
        IndexModel::builder()
            .keys(doc! { "provider_config_id": 1 })
            .build(),
    )
    .await?;

    // ── oauth_states ──
    let oauth_states = db.collection::<mongodb::bson::Document>("oauth_states");
    oauth_states
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;
    oauth_states
        .create_index(IndexModel::builder().keys(doc! { "user_id": 1 }).build())
        .await?;
    // Multi-connection: a placeholder `UserApiKey.connection_id` should
    // back AT MOST one in-flight `OAuthState`. Two parallel initiates
    // for the same placeholder (e.g. double-clicked "Connect" + a
    // retry) would otherwise produce duplicate state rows; both
    // callbacks could land valid token writes, and the second one
    // would overwrite the first's freshly-rotated refresh_token.
    //
    // `OAuthState.connection_id` is `Option<String>` and serializes
    // `None` as BSON `null` (not as a missing field), so the partial
    // filter uses `$gt: null` rather than `$exists: true` to exclude
    // legacy single-tenant rows from the uniqueness constraint.
    // MongoDB orders `null < string`, so `$gt: null` selects only the
    // string values we want covered.
    oauth_states
        .create_index(
            IndexModel::builder()
                .keys(doc! { "connection_id": 1 })
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(doc! {
                            "connection_id": { "$gt": mongodb::bson::Bson::Null }
                        })
                        .build(),
                )
                .build(),
        )
        .await?;

    // ── roles ──
    let roles = db.collection::<mongodb::bson::Document>("roles");
    roles
        .create_index(
            IndexModel::builder()
                .keys(doc! { "slug": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    roles
        .create_index(
            IndexModel::builder()
                .keys(doc! { "client_id": 1 })
                .options(IndexOptions::builder().sparse(true).build())
                .build(),
        )
        .await?;

    // ── groups ──
    let groups = db.collection::<mongodb::bson::Document>("groups");
    groups
        .create_index(
            IndexModel::builder()
                .keys(doc! { "slug": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    groups
        .create_index(
            IndexModel::builder()
                .keys(doc! { "parent_group_id": 1 })
                .build(),
        )
        .await?;

    // Short-lived authorization state, independent of immutable audit evidence.
    let delegation = db.collection::<mongodb::bson::Document>(
        crate::models::oauth_delegation_authority::COLLECTION_NAME,
    );
    delegation
        .create_index(
            IndexModel::builder()
                .keys(doc! {"expires_at":1})
                .options(
                    IndexOptions::builder()
                        .expire_after(std::time::Duration::ZERO)
                        .build(),
                )
                .build(),
        )
        .await?;
    delegation
        .create_index(IndexModel::builder().keys(doc! {"user_id":1}).build())
        .await?;

    // ── consents ──
    let consents = db.collection::<mongodb::bson::Document>("consents");
    consents
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "client_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    consents
        .create_index(IndexModel::builder().keys(doc! { "user_id": 1 }).build())
        .await?;
    db.collection::<mongodb::bson::Document>(crate::services::consent_service::REVOCATION_FENCES)
        .create_index(IndexModel::builder().keys(doc! { "user_id": 1 }).build())
        .await?;

    // ── service_accounts ──
    let sa = db.collection::<mongodb::bson::Document>("service_accounts");
    sa.create_index(
        IndexModel::builder()
            .keys(doc! { "client_id": 1 })
            .options(IndexOptions::builder().unique(true).build())
            .build(),
    )
    .await?;
    sa.create_index(IndexModel::builder().keys(doc! { "is_active": 1 }).build())
        .await?;
    sa.create_index(IndexModel::builder().keys(doc! { "created_by": 1 }).build())
        .await?;
    sa.create_index(
        IndexModel::builder()
            .keys(doc! { "owner_user_id": 1 })
            .build(),
    )
    .await?;

    // ── service_account_tokens ──
    let sat = db.collection::<mongodb::bson::Document>("service_account_tokens");
    sat.create_index(
        IndexModel::builder()
            .keys(doc! { "jti": 1 })
            .options(IndexOptions::builder().unique(true).build())
            .build(),
    )
    .await?;
    sat.create_index(
        IndexModel::builder()
            .keys(doc! { "service_account_id": 1 })
            .build(),
    )
    .await?;
    sat.create_index(
        IndexModel::builder()
            .keys(doc! { "expires_at": 1 })
            .options(
                IndexOptions::builder()
                    .expire_after(Duration::from_secs(0))
                    .build(),
            )
            .build(),
    )
    .await?;

    // ── mcp_sessions ──
    let mcp_sessions = db.collection::<mongodb::bson::Document>("mcp_sessions");
    mcp_sessions
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;
    mcp_sessions
        .create_index(IndexModel::builder().keys(doc! { "user_id": 1 }).build())
        .await?;
    let mcp_session_slots = db.collection::<mongodb::bson::Document>("mcp_session_slots");
    mcp_session_slots
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;
    mcp_session_slots
        .create_index(
            IndexModel::builder()
                .keys(doc! { "session_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    mcp_session_slots
        .create_index(IndexModel::builder().keys(doc! { "user_id": 1 }).build())
        .await?;

    let mcp_notifications = db.collection::<mongodb::bson::Document>("mcp_session_notifications");
    mcp_notifications
        .create_index(
            IndexModel::builder()
                .keys(doc! { "session_id": 1, "sequence": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    mcp_notifications
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;

    // ── approval_requests ──
    let approval_requests = db.collection::<mongodb::bson::Document>("approval_requests");
    approval_requests
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "status": 1 })
                .build(),
        )
        .await?;
    approval_requests
        .create_index(
            IndexModel::builder()
                .keys(doc! { "status": 1, "expires_at": 1 })
                .build(),
        )
        .await?;
    // Migration: drop the legacy auto-named index on idempotency_key if it exists.
    // The current index uses a stable explicit name to avoid accidental drop/recreate
    // loops on startup.
    let _ = approval_requests.drop_index("idempotency_key_1").await;
    approval_requests
        .create_index(
            IndexModel::builder()
                .keys(doc! { "idempotency_key": 1 })
                .options(
                    IndexOptions::builder()
                        .name("idempotency_key_pending_unique".to_string())
                        .unique(true)
                        .partial_filter_expression(doc! { "status": "pending" })
                        .build(),
                )
                .build(),
        )
        .await?;
    approval_requests
        .create_index(
            IndexModel::builder()
                .keys(doc! { "created_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(90 * 24 * 60 * 60))
                        .build(),
                )
                .build(),
        )
        .await?;
    approval_requests
        .create_index(
            IndexModel::builder()
                .keys(doc! { "exact_service.request_key": 1 })
                .options(
                    IndexOptions::builder()
                        .name("exact_service_request_key_unique".to_string())
                        .unique(true)
                        .partial_filter_expression(
                            doc! { "exact_service.request_key": { "$type": "string" } },
                        )
                        .build(),
                )
                .build(),
        )
        .await?;
    ensure_exact_service_semantic_effect_index(&approval_requests).await?;

    approval_requests
        .create_index(
            IndexModel::builder()
                .keys(doc! {"execution_proposal.v1.effect_id":1})
                .options(
                    IndexOptions::builder()
                        .name("execution_proposal_effect_v1".to_owned())
                        .unique(true)
                        .partial_filter_expression(
                            doc! {"execution_proposal.v1.effect_id":{"$type":"string"}},
                        )
                        .build(),
                )
                .build(),
        )
        .await?;
    approval_requests.create_index(IndexModel::builder().keys(doc! {"execution_proposal.version":1,"execution_proposal.v1.delivered_turn_id":1,"execution_proposal.v1.maintenance_at":1,"created_at":1}).build()).await?;
    approval_requests
        .create_index(
            IndexModel::builder()
                .keys(doc! {"execution_proposal.v1.gap_key":1,"created_at":-1})
                .build(),
        )
        .await?;

    approval_requests
        .create_index(
            IndexModel::builder()
                .keys(doc! {"execution_proposal.v2.locator":1})
                .options(
                    IndexOptions::builder()
                        .name("execution_proposal_locator_v2".to_owned())
                        .unique(true)
                        .partial_filter_expression(
                            doc! {"execution_proposal.v2.locator":{"$type":"string"}},
                        )
                        .build(),
                )
                .build(),
        )
        .await?;
    approval_requests.create_index(IndexModel::builder().keys(doc!{"execution_proposal.version":1,"execution_proposal.v2.state":1,"execution_proposal.v2.maintenance_at":1,"created_at":1}).build()).await?;
    // Assistant v3 retains v1's bounded effect/gap/maintenance access patterns.
    approval_requests
        .create_index(
            IndexModel::builder()
                .keys(doc! {"execution_proposal.v3.effect_id":1})
                .options(
                    IndexOptions::builder()
                        .name("execution_proposal_effect_v3".to_owned())
                        .unique(true)
                        .partial_filter_expression(
                            doc! {"execution_proposal.v3.effect_id":{"$type":"string"}},
                        )
                        .build(),
                )
                .build(),
        )
        .await?;
    approval_requests.create_index(IndexModel::builder()
        .keys(doc! {"execution_proposal.version":1,"execution_proposal.v3.delivered_turn_id":1,"execution_proposal.v3.maintenance_at":1,"created_at":1})
        .build()).await?;
    approval_requests
        .create_index(
            IndexModel::builder()
                .keys(doc! {"execution_proposal.v3.gap_key":1,"created_at":-1})
                .build(),
        )
        .await?;
    crate::services::execution_permission_channel::deliveries::ensure_indexes(db).await?;
    approval_requests
        .create_index(
            IndexModel::builder()
                .keys(doc! {"execution_proposal.v4.effect_id":1})
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(
                            doc! {"execution_proposal.v4.effect_id":{"$type":"string"}},
                        )
                        .build(),
                )
                .build(),
        )
        .await?;
    approval_requests.create_index(IndexModel::builder().keys(doc!{"execution_proposal.version":1,"execution_proposal.v4.delivered_turn_id":1,"execution_proposal.v4.maintenance_at":1,"created_at":1}).build()).await?;
    approval_requests
        .create_index(
            IndexModel::builder()
                .keys(doc! {"execution_proposal.v4.gap_key":1,"created_at":-1})
                .build(),
        )
        .await?;
    crate::services::execution_permission_dispatch::proposals::ensure_owner_continuation_indexes(
        db,
    )
    .await?;
    // ── approval_grants ──
    let approval_grants = db.collection::<mongodb::bson::Document>("approval_grants");
    approval_grants
        .create_index(
            IndexModel::builder()
                .keys(doc! {
                    "user_id": 1,
                    "service_id": 1,
                    "requester_type": 1,
                    "requester_id": 1,
                })
                .build(),
        )
        .await?;
    approval_grants
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;
    approval_grants
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "granted_at": -1 })
                .build(),
        )
        .await?;

    // Additive candidate lookup; the existing expires_at TTL remains unchanged.
    approval_grants.create_index(IndexModel::builder()
        .keys(doc! {"execution.v1.subject.actor_user_id":1,"execution.v1.subject.principal":1,"execution.v1.binding.connection_id":1})
        .options(IndexOptions::builder().name("execution_permission_candidates_v1".to_owned())
            .partial_filter_expression(doc! {"execution.version":{"$exists":true}}).build())
        .build()).await?;

    // ── service_approval_configs ──
    let sac = db.collection::<mongodb::bson::Document>("service_approval_configs");
    sac.create_index(
        IndexModel::builder()
            .keys(doc! { "user_id": 1, "service_id": 1 })
            .options(IndexOptions::builder().unique(true).build())
            .build(),
    )
    .await?;
    sac.create_index(IndexModel::builder().keys(doc! { "user_id": 1 }).build())
        .await?;

    sac.create_index(
        IndexModel::builder()
            .keys(doc! {"approver_grants_pending": 1})
            .options(
                IndexOptions::builder()
                    .partial_filter_expression(doc! {"approver_grants_pending": true})
                    .build(),
            )
            .build(),
    )
    .await?;

    // ── user_provider_credentials ──
    let user_creds = db.collection::<mongodb::bson::Document>("user_provider_credentials");
    user_creds
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "provider_config_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;

    // ── notification_channels ──
    let notification_channels = db.collection::<mongodb::bson::Document>("notification_channels");
    notification_channels
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    notification_channels
        .create_index(
            IndexModel::builder()
                .keys(doc! { "telegram_link_code": 1 })
                .options(IndexOptions::builder().sparse(true).build())
                .build(),
        )
        .await?;
    notification_channels
        .create_index(
            IndexModel::builder()
                .keys(doc! { "telegram_chat_id": 1 })
                .options(IndexOptions::builder().sparse(true).build())
                .build(),
        )
        .await?;
    // Supports token-based cleanup paths (e.g. account switching and logout detach).
    notification_channels
        .create_index(
            IndexModel::builder()
                .keys(doc! { "push_devices.token": 1 })
                .options(IndexOptions::builder().sparse(true).build())
                .build(),
        )
        .await?;

    // ── nodes ──
    let nodes = db.collection::<mongodb::bson::Document>("nodes");
    // Drop legacy index without partial filter (if it exists) to replace with soft-delete-safe version
    ensure_named_index(
        &nodes,
        "user_id_1_name_1",
        IndexModel::builder()
            .keys(doc! { "user_id": 1, "name": 1 })
            .options(
                IndexOptions::builder()
                    .unique(true)
                    .partial_filter_expression(doc! { "is_active": true })
                    .build(),
            )
            .build(),
    )
    .await?;
    nodes
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "is_active": 1 })
                .build(),
        )
        .await?;
    nodes
        .create_index(
            IndexModel::builder()
                .keys(doc! { "auth_token_hash": 1 })
                .build(),
        )
        .await?;
    nodes
        .create_index(
            IndexModel::builder()
                .keys(doc! {
                    "connection_owner.instance_name": 1,
                    "connection_owner.generation_id": 1,
                    "connection_owner.expires_at": 1,
                })
                .options(IndexOptions::builder().sparse(true).build())
                .build(),
        )
        .await?;
    nodes
        .create_index(
            IndexModel::builder()
                .keys(doc! { "connection_owner.expires_at": 1 })
                .options(IndexOptions::builder().sparse(true).build())
                .build(),
        )
        .await?;

    // ── node_service_bindings ──
    let nsb = db.collection::<mongodb::bson::Document>("node_service_bindings");
    // Drop legacy index without partial filter (if it exists) to replace with soft-delete-safe version
    ensure_named_index(
        &nsb,
        "node_id_1_service_id_1",
        IndexModel::builder()
            .keys(doc! { "node_id": 1, "service_id": 1 })
            .options(
                IndexOptions::builder()
                    .unique(true)
                    .partial_filter_expression(doc! { "is_active": true })
                    .build(),
            )
            .build(),
    )
    .await?;
    nsb.create_index(
        IndexModel::builder()
            .keys(doc! { "user_id": 1, "service_id": 1, "is_active": 1 })
            .build(),
    )
    .await?;
    nsb.create_index(
        IndexModel::builder()
            .keys(doc! { "node_id": 1, "is_active": 1 })
            .build(),
    )
    .await?;

    // ── node_registration_tokens ──
    let nrt = db.collection::<mongodb::bson::Document>("node_registration_tokens");
    nrt.create_index(
        IndexModel::builder()
            .keys(doc! {"user_id":1,"issuer_user_id":1,"used":1})
            .build(),
    )
    .await?;
    nrt.create_index(
        IndexModel::builder()
            .keys(doc! {"issuer_user_id":1,"used":1})
            .build(),
    )
    .await?;
    nrt.create_index(IndexModel::builder().keys(doc! { "token_hash": 1 }).build())
        .await?;
    nrt.create_index(
        IndexModel::builder()
            .keys(doc! { "expires_at": 1 })
            .options(
                IndexOptions::builder()
                    .expire_after(Duration::from_secs(0))
                    .build(),
            )
            .build(),
    )
    .await?;

    // ── device_codes ──
    let device_codes = db.collection::<mongodb::bson::Document>(DEVICE_CODES);
    device_codes
        .create_index(
            IndexModel::builder()
                .keys(doc! { "device_code_hash": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    device_codes
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_code_history.code": 1 })
                .build(),
        )
        .await?;
    device_codes
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_code_history.0.code": 1 })
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(doc! { "status": "pending" })
                        .name("device_code_pending_current_user_code_unique".to_string())
                        .build(),
                )
                .build(),
        )
        .await?;
    device_codes
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;

    db.collection::<bson::Document>(crate::models::machine_desktop::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"user_id":1,"conversation_id":1,"updated_at":-1})
                .build(),
        )
        .await?;
    db.collection::<bson::Document>(crate::models::machine_update::COLLECTION_NAME)
        .create_indexes([
            IndexModel::builder()
                .keys(doc! {"attempt_id":1})
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(doc! {"attempt_id":{"$type":"string"}})
                        .build(),
                )
                .build(),
            IndexModel::builder()
                .keys(doc! {"automatic":1,"phase":1,"updated_at":1})
                .build(),
        ])
        .await?;
    db.collection::<bson::Document>(crate::models::machine_update::ATTEMPTS_COLLECTION_NAME)
        .create_indexes([
            IndexModel::builder().keys(doc! {"user_id": 1}).build(),
            IndexModel::builder()
                .keys(doc! {"state.updated_at": 1})
                .options(
                    IndexOptions::builder()
                        .expire_after(std::time::Duration::from_secs(90 * 86400))
                        .build(),
                )
                .build(),
        ])
        .await?;
    // Machine records carry metadata only; ephemeral setup proofs are HMACs.
    let setups = db.collection::<bson::Document>(crate::models::machine_setup::COLLECTION_NAME);
    for field in ["code_hmac", "device_hmac"] {
        setups
            .create_index(
                IndexModel::builder()
                    .keys(doc! {field:1})
                    .options(
                        IndexOptions::builder()
                            .unique(true)
                            .partial_filter_expression(doc! {field:{"$type":"string"}})
                            .build(),
                    )
                    .build(),
            )
            .await?;
    }
    setups
        .create_indexes([
            IndexModel::builder()
                .keys(doc! {"user_id":1,"created_at":-1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"purge_at":1})
                .options(IndexOptions::builder().expire_after(Duration::ZERO).build())
                .build(),
        ])
        .await?;
    let machine_jobs = db.collection::<bson::Document>(crate::models::machine_job::COLLECTION_NAME);
    machine_jobs
        .create_index(
            IndexModel::builder()
                .keys(doc! {"user_id":1,"conversation_id":1,"state":1})
                .build(),
        )
        .await?;
    // External startup above creates the terminal retain_until index first.
    // Execution expiry cannot be a history TTL: it previously removed rows an
    // hour after execution, including active cleanup and 30-day metadata.
    let job_indexes: Vec<IndexModel> = machine_jobs.list_indexes().await?.try_collect().await?;
    for index in job_indexes {
        if index.keys == doc! {"expires_at":1}
            && let Some(options) = index.options
            && options.expire_after.is_some()
            && let Some(name) = options.name
            && let Err(error) = machine_jobs.drop_index(name).await
        {
            match error.kind.as_ref() {
                mongodb::error::ErrorKind::Command(command) if command.code == 27 => {}
                _ => return Err(error),
            }
        }
    }
    db.collection::<bson::Document>(crate::models::saved_login::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"user_id":1,"label":1,"_id":1})
                .build(),
        )
        .await?;

    // Agent Key login credentials and exchanges.
    let credentials = db.collection::<crate::models::api_key_credential::ApiKeyCredential>(
        crate::models::api_key_credential::COLLECTION_NAME,
    );
    credentials
        .create_indexes([
            IndexModel::builder()
                .keys(doc! {"secret_hash": 1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
            IndexModel::builder()
                .keys(doc! {"api_key_id": 1, "is_active": 1})
                .build(),
            IndexModel::builder().keys(doc! {"user_id": 1}).build(),
        ])
        .await?;
    let agent_key_logins = db
        .collection::<crate::models::agent_key_login_request::AgentKeyLoginRequest>(
            crate::models::agent_key_login_request::COLLECTION_NAME,
        );
    agent_key_logins
        .create_indexes([
            IndexModel::builder()
                .keys(doc! {"device_code_hmac": 1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
            IndexModel::builder()
                .keys(doc! {"user_code_hmac": 1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
            IndexModel::builder()
                .keys(doc! {"status": 1, "expires_at": 1})
                .build(),
            // Retain terminal outcomes for a day. An incomplete cleanup must never
            // lose the durable IDs needed to revoke its credential.
            IndexModel::builder()
                .keys(doc! {"expires_at": 1})
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(86400))
                        .partial_filter_expression(doc! {"$or": [
                            {"status": {"$in": ["pending", "denied", "delivered"]}},
                            {"status": "expired", "credential_id": bson::Bson::Null}
                        ]})
                        .build(),
                )
                .build(),
        ])
        .await?;

    // ── auth_device_codes ──
    let login_codes = db.collection::<crate::models::login_code::LoginCode>(
        crate::models::login_code::COLLECTION_NAME,
    );
    login_codes
        .create_index(
            IndexModel::builder()
                .keys(doc! {"code_hmac": 1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    login_codes
        .create_index(
            IndexModel::builder()
                .keys(doc! {"user_id": 1, "created_at": -1})
                .build(),
        )
        .await?;
    login_codes
        .create_index(
            IndexModel::builder()
                .keys(doc! {"purge_at": 1})
                .options(
                    IndexOptions::builder()
                        .expire_after(std::time::Duration::ZERO)
                        .build(),
                )
                .build(),
        )
        .await?;
    for collection_name in [
        AUTH_DEVICE_CODES,
        crate::models::auth_device_code::V2_COLLECTION_NAME,
    ] {
        let auth_device_codes = db.collection::<AuthDeviceCode>(collection_name);
        auth_device_codes
            .create_index(
                IndexModel::builder()
                    .keys(doc! {"user_code_hmac": 1, "_id": 1})
                    .build(),
            )
            .await?;
        auth_device_codes
            .create_index(
                IndexModel::builder()
                    .keys(doc! {"user_code_reservation_hmac": 1})
                    .options(
                        IndexOptions::builder()
                            .unique(true)
                            .partial_filter_expression(
                                doc! {"user_code_reservation_hmac": {"$type": "string"}},
                            )
                            .build(),
                    )
                    .build(),
            )
            .await?;
        auth_device_codes
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "device_code_hmac": 1 })
                    .options(IndexOptions::builder().unique(true).build())
                    .build(),
            )
            .await?;
        auth_device_codes
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "user_code_hmac": 1 })
                    .options(
                        IndexOptions::builder()
                            .unique(true)
                            .partial_filter_expression(doc! { "status": "pending" })
                            .build(),
                    )
                    .build(),
            )
            .await?;
        // Cleanup must revoke undelivered grants before TTL can remove the row.
        // Drop only the obsolete unconditional TTL index during rolling upgrades.
        let mut indexes = auth_device_codes.list_indexes().await?;
        while let Some(index) = indexes.try_next().await? {
            if index.keys == doc! {"expires_at": 1}
                && index
                    .options
                    .as_ref()
                    .is_some_and(|options| options.expire_after.is_some())
                && let Some(name) = index.options.and_then(|options| options.name)
                && let Err(error) = auth_device_codes.drop_index(name).await
                && !matches!(error.kind.as_ref(), mongodb::error::ErrorKind::Command(command) if matches!(command.code, 26 | 27))
            {
                return Err(error);
            }
        }
        auth_device_codes
            .create_index(
                IndexModel::builder()
                    .keys(doc! { "purge_at": 1 })
                    .options(
                        IndexOptions::builder()
                            .expire_after(Duration::from_secs(0))
                            .build(),
                    )
                    .build(),
            )
            .await?;
        auth_device_codes
            .create_index(
                IndexModel::builder()
                    .keys(doc! {"status": 1, "expires_at": 1})
                    .build(),
            )
            .await?;
        auth_device_codes.update_many(doc! {"status": {"$in": ["denied", "delivered"]}, "purge_at": bson::Bson::Null},
        doc! {"$set": {"purge_at": bson::DateTime::from_chrono(chrono::Utc::now() + chrono::Duration::days(1))}}).await?;
    }

    // Public user codes are accepted by both legacy and grant-capable clients.
    // A single reservation collection makes uniqueness global across the two
    // request collections, including when different protocol writers race.
    let reservations = db.collection::<Document>(AUTH_DEVICE_CODE_RESERVATIONS);
    reservations
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_code_hmac": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    reservations
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;

    crate::services::channel_connect_link_service::ensure_indexes(db).await?;

    // ── connect_links ──
    let connect_links = db.collection::<ConnectLink>(CONNECT_LINKS);
    connect_links
        .create_index(
            IndexModel::builder()
                .keys(doc! { "token_hash": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    connect_links
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "created_at": -1 })
                .build(),
        )
        .await?;
    // Keep expired rows long enough to surface the terminal state to pollers.
    // Expiration is claimed atomically at read/complete time instead of using
    // a Mongo TTL index that could erase the status before the agent sees it.
    connect_links
        .create_index(IndexModel::builder().keys(doc! { "expires_at": 1 }).build())
        .await?;
    connect_links
        .create_index(
            IndexModel::builder()
                .keys(doc! {
                    "webhook_event_status": 1,
                    "webhook_event_reserved_at": 1,
                    "webhook_event_attempts": 1,
                })
                .build(),
        )
        .await?;

    crate::services::trigger_schedule::indexes(db).await?;
    // ── triggers ──
    let triggers = db.collection::<Trigger>(TRIGGERS);
    triggers
        .create_index(
            IndexModel::builder()
                .keys(doc! { "secret_hash": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;

    // ── trigger_deliveries ──
    let trigger_deliveries = db.collection::<TriggerDeliveryRecord>(TRIGGER_DELIVERIES);
    trigger_deliveries
        .create_index(
            IndexModel::builder()
                .keys(doc! { "trigger_id": 1, "event_id": 1 })
                .options(
                    IndexOptions::builder()
                        .name("trigger_delivery_event_unique".to_string())
                        .unique(true)
                        .build(),
                )
                .build(),
        )
        .await?;
    trigger_deliveries
        .create_index(
            IndexModel::builder()
                .keys(doc! { "trigger_id": 1, "created_at": -1, "_id": -1 })
                .build(),
        )
        .await?;
    trigger_deliveries
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .name("trigger_deliveries_expiry_ttl".to_string())
                        .expire_after(Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;
    triggers
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "created_at": -1 })
                .build(),
        )
        .await?;
    triggers
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_service_id": 1 })
                .options(IndexOptions::builder().sparse(true).build())
                .build(),
        )
        .await?;

    // ── device_onboard_credentials ──
    let device_onboard_credentials =
        db.collection::<mongodb::bson::Document>(DEVICE_ONBOARD_CREDENTIALS);
    let _ = device_onboard_credentials.drop_index("node_id_1").await;
    let _ = device_onboard_credentials.drop_index("api_key_id_1").await;
    device_onboard_credentials
        .create_index(
            IndexModel::builder()
                .keys(doc! { "bootstrap_token_hash": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    device_onboard_credentials
        .create_index(
            IndexModel::builder()
                .keys(doc! { "used": 1, "expires_at": 1 })
                .build(),
        )
        .await?;
    device_onboard_credentials
        .create_index(
            IndexModel::builder()
                .keys(doc! { "owner_user_id": 1, "created_at": -1 })
                .build(),
        )
        .await?;
    device_onboard_credentials
        .create_index(
            IndexModel::builder()
                .keys(doc! { "redeemed_node_id": 1 })
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(doc! {
                            "redeemed_node_id": { "$type": "string" },
                        })
                        .build(),
                )
                .build(),
        )
        .await?;
    device_onboard_credentials
        .create_index(
            IndexModel::builder()
                .keys(doc! { "redeemed_api_key_id": 1 })
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(doc! {
                            "redeemed_api_key_id": { "$type": "string" },
                        })
                        .build(),
                )
                .build(),
        )
        .await?;
    device_onboard_credentials
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;

    // ── node_pending_credentials ──
    let npc = db.collection::<mongodb::bson::Document>("node_pending_credentials");
    npc.create_index(
        IndexModel::builder()
            .keys(doc! { "node_id": 1, "service_slug": 1 })
            .options(
                IndexOptions::builder()
                    .name("node_pending_credentials_active_slug_unique".to_string())
                    .unique(true)
                    .partial_filter_expression(doc! { "is_active": true })
                    .build(),
            )
            .build(),
    )
    .await?;
    npc.create_index(
        IndexModel::builder()
            .keys(doc! { "expires_at": 1 })
            .options(
                IndexOptions::builder()
                    .name("node_pending_credentials_expiry_ttl".to_string())
                    .expire_after(Duration::from_secs(0))
                    .build(),
            )
            .build(),
    )
    .await?;
    npc.create_index(
        IndexModel::builder()
            .keys(doc! { "created_by_user_id": 1, "is_active": 1 })
            .options(
                IndexOptions::builder()
                    .name("node_pending_credentials_creator_active".to_string())
                    .build(),
            )
            .build(),
    )
    .await?;
    npc.create_index(
        IndexModel::builder()
            .keys(doc! {
                "node_id": 1,
                "remote_state": 1,
                "ciphertext_expires_at": 1,
            })
            .options(
                IndexOptions::builder()
                    .name("node_pending_credentials_queue_cap".to_string())
                    .partial_filter_expression(doc! {
                        "is_active": true,
                        "remote_state": "ciphertext_queued",
                    })
                    .build(),
            )
            .build(),
    )
    .await?;
    npc.create_index(
        IndexModel::builder()
            .keys(doc! {
                "remote_state": 1,
                "ciphertext_expires_at": 1,
            })
            .options(
                IndexOptions::builder()
                    .name("node_pending_credentials_ciphertext_sweep".to_string())
                    .partial_filter_expression(doc! {
                        "is_active": true,
                        "remote_state": "ciphertext_queued",
                    })
                    .build(),
            )
            .build(),
    )
    .await?;
    npc.create_index(
        IndexModel::builder()
            .keys(doc! {
                "fan_out_nodes.node_id": 1,
                "is_active": 1,
            })
            .options(
                IndexOptions::builder()
                    .name("node_pending_credentials_fan_out_node_active".to_string())
                    .build(),
            )
            .build(),
    )
    .await?;
    npc.create_index(
        IndexModel::builder()
            .keys(doc! {
                "fan_out_nodes.node_id": 1,
                "fan_out_nodes.remote_state": 1,
                "fan_out_nodes.ciphertext_expires_at": 1,
            })
            .options(
                IndexOptions::builder()
                    .name("node_pending_credentials_fan_out_ciphertext_sweep".to_string())
                    .partial_filter_expression(doc! {
                        "is_active": true,
                        "fan_out_nodes.remote_state": "ciphertext_queued",
                    })
                    .build(),
            )
            .build(),
    )
    .await?;
    npc.create_index(
        IndexModel::builder()
            .keys(doc! {
                "created_by_user_id": 1,
                "fan_out_revision": 1,
            })
            .options(
                IndexOptions::builder()
                    .name("node_pending_credentials_creator_fan_out_revision".to_string())
                    .build(),
            )
            .build(),
    )
    .await?;

    // ── cli_pairings (remote CLI pairing / Mode B wizard flow) ──
    let cli_pairings = db.collection::<mongodb::bson::Document>("cli_pairings");
    // `code_hash` is the primary lookup on `claim`; unique so a freak
    // SHA-256 collision fails fast instead of silently binding to the
    // wrong user.
    cli_pairings
        .create_index(
            IndexModel::builder()
                .keys(doc! { "code_hash": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    // `user_id` is used for scoped list/cancel operations.
    cli_pairings
        .create_index(IndexModel::builder().keys(doc! { "user_id": 1 }).build())
        .await?;
    // TTL sweep: auto-delete expired records so leaked codes stop
    // being valid even if the handler-side `expires_at` check is
    // bypassed.
    cli_pairings
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;

    Ok(())
}

async fn ensure_feature_flag_indexes(db: &Database) -> Result<(), mongodb::error::Error> {
    // ── feature_flag_overrides ──
    // One override per (org, flag definition, target scope). target_key is null for
    // org-scope rows, the role string for role scope, the member_user_id for
    // user scope — so the compound key uniquely identifies each override.
    let feature_flag_overrides =
        db.collection::<Document>(crate::models::feature_flag_override::COLLECTION_NAME);
    feature_flag_overrides
        .create_index(
            IndexModel::builder()
                .keys(doc! { "org_user_id": 1, "flag_key": 1, "definition_id": 1, "target_kind": 1, "target_key": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;

    // Single-flag enrollment snapshot/live reads must not scan every flag.
    feature_flag_overrides
        .create_index(
            IndexModel::builder()
                .keys(doc! {"flag_key":1,"definition_id":1,"org_user_id":1})
                .options(
                    IndexOptions::builder()
                        .name("feature_flag_single_scope".to_owned())
                        .build(),
                )
                .build(),
        )
        .await?;

    db.collection::<Document>(crate::models::feature_flag_definition::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! { "flag_key": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;

    // ── feature_flag_metadata ──
    // Metadata belongs to one built-in or runtime definition.
    let feature_flag_metadata =
        db.collection::<Document>(crate::models::feature_flag_metadata::COLLECTION_NAME);
    feature_flag_metadata
        .create_index(
            IndexModel::builder()
                .keys(doc! { "flag_key": 1, "definition_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;

    for (collection, name) in [
        (
            &feature_flag_overrides,
            "org_user_id_1_flag_key_1_target_kind_1_target_key_1",
        ),
        (&feature_flag_metadata, "flag_key_1"),
    ] {
        if let Err(error) = collection.drop_index(name).await
            && !matches!(error.kind.as_ref(), mongodb::error::ErrorKind::Command(command) if command.code == 27)
        {
            return Err(error);
        }
    }

    Ok(())
}

async fn ensure_service_indexes(db: &Database) -> Result<(), mongodb::error::Error> {
    let invocation_diagnostics = db.collection::<mongodb::bson::Document>(
        crate::models::invocation_diagnostic::COLLECTION_NAME,
    );
    invocation_diagnostics
        .create_index(
            IndexModel::builder()
                .keys(doc! {"handle_hash":1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    invocation_diagnostics
        .create_index(
            IndexModel::builder()
                .keys(doc! {"expires_at":1})
                .options(
                    IndexOptions::builder()
                        .expire_after(std::time::Duration::ZERO)
                        .build(),
                )
                .build(),
        )
        .await?;

    // -- user_endpoints --
    let user_endpoints = db.collection::<mongodb::bson::Document>("user_endpoints");
    user_endpoints
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "catalog_service_id": 1 })
                .build(),
        )
        .await?;
    user_endpoints
        .create_index(IndexModel::builder().keys(doc! { "user_id": 1 }).build())
        .await?;

    // -- user_api_keys --
    let user_api_keys = db.collection::<mongodb::bson::Document>("user_api_keys");
    user_api_keys
        .create_index(IndexModel::builder().keys(doc! { "user_id": 1 }).build())
        .await?;
    user_api_keys
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "provider_config_id": 1 })
                .options(IndexOptions::builder().sparse(true).build())
                .build(),
        )
        .await?;
    ensure_named_index(
        &user_api_keys,
        "source_1_source_id_1",
        IndexModel::builder()
            .keys(doc! { "source": 1, "source_id": 1 })
            .options(
                IndexOptions::builder()
                    .unique(true)
                    .partial_filter_expression(doc! {
                        "source_id": { "$type": "string" }
                    })
                    .build(),
            )
            .build(),
    )
    .await?;

    user_api_keys
        .create_index(
            IndexModel::builder()
                .keys(doc! { "source": 1, "status": 1, "created_at": 1 })
                .build(),
        )
        .await?;

    // Multi-connection OAuth: partial unique on `connection_id` where the
    // field exists. The field is mint-once-per-add (UUID v4) for new
    // OAuth/device-code services that need independent per-connection
    // tokens. Existing rows (created before the multi-connection rollout)
    // have no `connection_id` and are excluded by the partial filter, so
    // the index is purely additive — no backfill, no row mutation.
    //
    // Defense-in-depth: UUID collisions are astronomically unlikely, but
    // a duplicate non-null value would indicate a code bug. The pre-check
    // audit below refuses to create the index if duplicates are present.
    let pre_check = user_api_keys
        .aggregate(vec![
            doc! { "$match": { "connection_id": { "$exists": true, "$ne": null } } },
            doc! { "$group": { "_id": "$connection_id", "n": { "$sum": 1 } } },
            doc! { "$match": { "n": { "$gt": 1 } } },
            doc! { "$limit": 5 },
        ])
        .await?;
    let dupes: Vec<mongodb::bson::Document> = pre_check.try_collect().await?;
    if !dupes.is_empty() {
        let sample: Vec<String> = dupes
            .iter()
            .filter_map(|d| d.get_str("_id").ok().map(String::from))
            .collect();
        tracing::error!(
            duplicates = ?sample,
            "user_api_keys has duplicate connection_id values; refusing to create unique index. \
             Investigate the offending rows before redeploying."
        );
        return Err(mongodb::error::Error::custom(
            "user_api_keys.connection_id has duplicates; partial unique index cannot be created",
        ));
    }
    user_api_keys
        .create_index(
            IndexModel::builder()
                .keys(doc! { "connection_id": 1 })
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(doc! {
                            "connection_id": { "$exists": true }
                        })
                        .build(),
                )
                .build(),
        )
        .await?;

    // -- user_services --
    db.collection::<mongodb::bson::Document>("user_services")
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "source": 1, "is_active": 1, "_id": 1 })
                .build(),
        )
        .await?;
    let user_services = db.collection::<mongodb::bson::Document>("user_services");
    user_services
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "slug": 1 })
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(doc! { "is_active": true })
                        .build(),
                )
                .build(),
        )
        .await?;
    user_services
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "catalog_service_id": 1 })
                .options(IndexOptions::builder().sparse(true).build())
                .build(),
        )
        .await?;
    user_services
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "is_active": 1 })
                .build(),
        )
        .await?;
    user_services
        .create_index(
            IndexModel::builder()
                .keys(doc! { "endpoint_id": 1 })
                .build(),
        )
        .await?;
    user_services
        .create_index(IndexModel::builder().keys(doc! { "api_key_id": 1 }).build())
        .await?;
    ensure_named_index(
        &user_services,
        "source_1_source_id_1",
        IndexModel::builder()
            .keys(doc! { "source": 1, "source_id": 1 })
            .options(
                IndexOptions::builder()
                    .unique(true)
                    .partial_filter_expression(doc! {
                        "source_id": { "$type": "string" }
                    })
                    .build(),
            )
            .build(),
    )
    .await?;

    // -- service_pools --
    let service_pools = db.collection::<mongodb::bson::Document>("service_pools");
    service_pools
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "slug": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;

    // Passive ServicePool cooldown state is scoped by effective credential and
    // destination/configuration. TTL bounds retention after a member recovers.
    let service_pool_health =
        db.collection::<mongodb::bson::Document>("service_pool_member_health");
    service_pool_health
        .create_index(
            IndexModel::builder()
                .keys(doc! {
                    "pool_id": 1,
                    "user_service_id": 1,
                    "owner_id": 1,
                    "pool_config_revision": 1,
                    "pool_reset_generation": 1,
                    "member_reset_generation": 1,
                    "credential_identity": 1,
                    "credential_epoch": 1,
                    "destination_fingerprint": 1,
                    "config_fingerprint": 1,
                    "model": 1,
                })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    db.collection::<mongodb::bson::Document>(
        crate::models::pool_recovery_diagnostic::COLLECTION_NAME,
    )
    .create_index(
        IndexModel::builder()
            .keys(doc! {"name":1})
            .options(IndexOptions::builder().unique(true).build())
            .build(),
    )
    .await?;
    db.collection::<mongodb::bson::Document>("service_pool_health_observations")
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Some(std::time::Duration::from_secs(0)))
                        .build(),
                )
                .build(),
        )
        .await?;
    service_pool_health
        .create_index(
            IndexModel::builder()
                .keys(doc! { "pool_id": 1, "user_service_id": 1 })
                .build(),
        )
        .await?;
    service_pool_health
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Some(std::time::Duration::from_secs(0)))
                        .build(),
                )
                .build(),
        )
        .await?;
    service_pools
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "is_active": 1 })
                .build(),
        )
        .await?;
    service_pools
        .create_index(
            IndexModel::builder()
                .keys(doc! { "members.user_service_id": 1 })
                .build(),
        )
        .await?;

    // -- agent_service_bindings --
    let agent_bindings = db.collection::<Document>("agent_service_bindings");
    agent_bindings
        .create_index(
            IndexModel::builder()
                .keys(doc! { "api_key_id": 1, "user_service_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    agent_bindings
        .create_index(IndexModel::builder().keys(doc! { "api_key_id": 1 }).build())
        .await?;
    agent_bindings
        .create_index(IndexModel::builder().keys(doc! { "user_id": 1 }).build())
        .await?;

    db.collection::<mongodb::bson::Document>(crate::models::platform_credential::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! { "provider": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;

    crate::services::openclaw_channel_service::ensure_mapping_index(db).await?;

    // ── channel_bots ──
    db.collection::<mongodb::bson::Document>(crate::models::channel_guest_policy::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"bot_id": 1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    db.collection::<mongodb::bson::Document>(
        crate::models::channel_guest_setup::GuestSetup::COLLECTION_NAME,
    )
    .create_index(IndexModel::builder().keys(doc! {"owner_id": 1}).build())
    .await?;
    crate::services::telegram_new_service::ensure_indexes(db).await?;
    let channel_bots = db.collection::<mongodb::bson::Document>("channel_bots");
    channel_bots
        .create_index(
            IndexModel::builder()
                .keys(doc! {"channel_guest_purge_before_ownership":1,"_id":1})
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(
                            doc! {"channel_guest_purge_before_ownership":{"$gt":0_i64}},
                        )
                        .build(),
                )
                .build(),
        )
        .await?;
    channel_bots
        .create_index(
            IndexModel::builder()
                .keys(doc! {"is_active":1,"channel_guest_data_present":1})
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(
                            doc! {"is_active":false,"channel_guest_data_present":true},
                        )
                        .build(),
                )
                .build(),
        )
        .await?;
    crate::services::channel_adapters::aurinko::ensure_indexes(db).await?;

    channel_bots
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "platform": 1 })
                .build(),
        )
        .await?;
    channel_bots
        .create_index(
            IndexModel::builder()
                .keys(doc! { "platform": 1, "platform_bot_id": 1 })
                .build(),
        )
        .await?;

    channel_bots
        .create_index(
            IndexModel::builder()
                .keys(doc! { "platform": 1, "is_active": 1, "status": 1, "last_polled_at": 1 })
                .build(),
        )
        .await?;

    // Shared signing migrations traverse all dependent bots, including inactive ones.
    channel_bots
        .create_index(
            IndexModel::builder()
                .keys(doc! {"platform":1,"credential_source":1,"_id":1})
                .build(),
        )
        .await?;

    // Bounded Discord Gateway keyset discovery, additive for mixed replicas.
    channel_bots
        .create_index(
            IndexModel::builder()
                .keys(doc! {"platform":1,"is_active":1,"status":1,"_id":1})
                .build(),
        )
        .await?;

    // ── channel_conversations ──
    //
    // Two partial unique indexes cover the two conversation regimes, since
    // device conversations (platform="device") have no `channel_bot_id`:
    //
    //   * Bot conversations:  uniqueness by (bot, conv_id, sender).
    //   * Device conversations: uniqueness by (user, platform_conversation_id),
    //                           since devices have no group/sender concept.
    //
    // The legacy unnamed unique index (created by an earlier version of this
    // file) is dropped by its default name on first boot so the partial
    // indexes below can own the namespace. Subsequent boots see it missing
    // and the drop becomes a cheap no-op.
    let channel_convos = db.collection::<mongodb::bson::Document>("channel_conversations");
    let _ = channel_convos
        .drop_index("channel_bot_id_1_platform_conversation_id_1_platform_sender_id_1")
        .await;
    channel_convos
        .create_index(
            IndexModel::builder()
                .keys(doc! { "channel_bot_id": 1, "platform_conversation_id": 1, "platform_sender_id": 1 })
                .options(
                    IndexOptions::builder()
                        .name("channel_conversations_bot_uniq".to_string())
                        .unique(true)
                        .partial_filter_expression(doc! {
                            "is_active": true,
                            "channel_bot_id": { "$type": "string" },
                        })
                        .build(),
                )
                .build(),
        )
        .await?;
    channel_convos
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "platform_conversation_id": 1 })
                .options(
                    IndexOptions::builder()
                        .name("channel_conversations_device_uniq".to_string())
                        .unique(true)
                        .partial_filter_expression(doc! {
                            "is_active": true,
                            "platform": "device",
                        })
                        .build(),
                )
                .build(),
        )
        .await?;
    channel_convos
        .create_index(
            IndexModel::builder()
                .keys(doc! { "user_id": 1, "platform": 1 })
                .build(),
        )
        .await?;
    channel_convos
        .create_index(
            IndexModel::builder()
                .keys(doc! { "agent_api_key_id": 1 })
                .build(),
        )
        .await?;

    // ── channel_messages ──
    crate::services::channel_activity_service::ensure_indexes(db).await?;
    crate::services::channel_delivery_service::ensure_indexes(db).await?;
    let channel_msgs = db.collection::<mongodb::bson::Document>("channel_messages");
    for (name, keys) in [
        (
            "channel_messages_thread_root_v1",
            doc! {
                "channel_bot_id": 1, "platform_conversation_id": 1,
                "thread_context.root_id": 1, "created_at": -1,
            },
        ),
        (
            "channel_messages_thread_parent_v1",
            doc! {
                "channel_bot_id": 1, "platform_conversation_id": 1,
                "platform_message_id": 1,
            },
        ),
    ] {
        channel_msgs
            .create_index(
                IndexModel::builder()
                    .keys(keys)
                    .options(IndexOptions::builder().name(name.to_string()).build())
                    .build(),
            )
            .await?;
    }
    channel_msgs
        .create_index(
            IndexModel::builder()
                .keys(doc! { "conversation_id": 1, "created_at": -1 })
                .build(),
        )
        .await?;
    channel_msgs
        .create_index(
            IndexModel::builder()
                .keys(doc! { "created_at": 1 })
                // NOTE: To honor CHANNEL_RELAY_MESSAGE_TTL_DAYS, use collMod
                // after startup: db.runCommand({ collMod: "channel_messages",
                // index: { keyPattern: { created_at: 1 }, expireAfterSeconds: N } })
                // ensure_indexes only takes &Database, so the config value
                // cannot be injected here at compile time.
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(30 * 24 * 60 * 60))
                        .build(),
                )
                .build(),
        )
        .await?;
    channel_msgs
        .create_index(
            IndexModel::builder()
                .keys(doc! { "platform": 1, "platform_message_id": 1, "direction": 1 })
                .options(
                    IndexOptions::builder()
                        .name("channel_messages_platform_msg_idx".to_string())
                        .sparse(true)
                        .build(),
                )
                .build(),
        )
        .await?;
    // Reply edits resolve outbound rows by the caller's key, never by the
    // platform message ID alone: Telegram IDs repeat across chats and tenants.
    channel_msgs
        .create_index(
            IndexModel::builder()
                .keys(doc! { "agent_api_key_id": 1, "platform_message_id": 1 })
                .options(
                    IndexOptions::builder()
                        .name("channel_messages_outbound_edit_idx".to_string())
                        .partial_filter_expression(doc! { "direction": "outbound" })
                        .build(),
                )
                .build(),
        )
        .await?;

    crate::services::channel_reply_delivery::ensure_indexes(db).await?;
    crate::services::channel_meta_service::ensure_indexes(db).await?;
    crate::services::channel_text_delivery::ensure_indexes(db).await?;

    // ── reply_token_uses ──
    let reply_token_uses = db.collection::<mongodb::bson::Document>("reply_token_uses");
    reply_token_uses
        .create_index(
            IndexModel::builder()
                .keys(doc! { "exp_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;

    // Metadata-only proactive-send claims: completed and in-flight claims expire after 24h.
    db.collection::<crate::models::channel_send_claim::ChannelSendClaim>(
        crate::models::channel_send_claim::COLLECTION_NAME,
    )
    .create_index(
        IndexModel::builder()
            .keys(doc! { "expires_at": 1 })
            .options(
                IndexOptions::builder()
                    .expire_after(Duration::from_secs(0))
                    .build(),
            )
            .build(),
    )
    .await?;

    // ── channel_event_logs ──
    // ADR-013 metadata-only event forwarding ledger. No payload content is
    // stored; see models::channel_event_log::ChannelEventLog.
    //
    // Important: the (conversation_id, event_id) index is deliberately
    // **non-unique**. The collection is an append-only audit trail, so we
    // want one row per forward attempt — including dedup hits and retries
    // following a transient callback failure. A unique constraint would
    // silently swallow later outcome rows for the same event_id.
    //
    // The new non-unique index carries an explicit name so we can safely
    // drop the legacy default-named unique index without colliding with
    // the new one. After the first boot (which cleans up the legacy name)
    // the drop becomes a cheap no-op returning `IndexNotFound`.
    let channel_event_logs = db.collection::<mongodb::bson::Document>("channel_event_logs");
    let _ = channel_event_logs
        .drop_index("conversation_id_1_event_id_1")
        .await;
    channel_event_logs
        .create_index(
            IndexModel::builder()
                .keys(doc! { "conversation_id": 1, "event_id": 1 })
                .options(
                    IndexOptions::builder()
                        .name("channel_event_logs_convid_eventid_lookup".to_string())
                        .build(),
                )
                .build(),
        )
        .await?;
    channel_event_logs
        .create_index(
            IndexModel::builder()
                .keys(doc! { "conversation_id": 1, "forwarded_at": -1 })
                .build(),
        )
        .await?;
    channel_event_logs
        .create_index(
            IndexModel::builder()
                .keys(doc! { "forwarded_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(30 * 24 * 60 * 60))
                        .build(),
                )
                .build(),
        )
        .await?;

    // ── invite_codes ──
    let invite_codes = db.collection::<mongodb::bson::Document>("invite_codes");
    invite_codes
        .create_index(
            IndexModel::builder()
                .keys(doc! { "code": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;

    // ── org_memberships ──
    let org_memberships = db.collection::<Document>("org_memberships");
    // Lookup: "all active orgs for this member" -- proxy fallback path
    org_memberships
        .create_index(
            IndexModel::builder()
                .keys(doc! { "member_user_id": 1, "revoked_at": 1 })
                .build(),
        )
        .await?;
    // Uniqueness: a person can only have one membership row per org
    org_memberships
        .create_index(
            IndexModel::builder()
                .keys(doc! { "org_user_id": 1, "member_user_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    // Lookup: "list members of this org" (filterable by revoked_at)
    org_memberships
        .create_index(
            IndexModel::builder()
                .keys(doc! { "org_user_id": 1, "revoked_at": 1 })
                .build(),
        )
        .await?;

    // ── org_role_scopes ──
    let org_role_scopes = db.collection::<Document>(crate::models::org_role_scope::COLLECTION_NAME);
    org_role_scopes
        .create_index(
            IndexModel::builder()
                .keys(doc! { "org_user_id": 1, "role": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;

    ensure_feature_flag_indexes(db).await?;
    crate::services::shared_agent_service::ensure_indexes(db).await?;
    crate::services::org_channel_service::ensure_indexes(db).await?;

    let transfers =
        db.collection::<Document>(crate::models::ownership_transfer::PENDING_COLLECTION_NAME);
    for field in [
        "actor_user_id",
        "previous_owner_user_id",
        "new_owner_user_id",
    ] {
        transfers
            .create_index(
                IndexModel::builder()
                    .keys(doc! {field: 1, "expires_at":1})
                    .build(),
            )
            .await?;
    }
    transfers
        .create_index(
            IndexModel::builder()
                .keys(doc! {"invitation_id":1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    transfers
        .create_index(
            IndexModel::builder()
                .keys(doc! {"expires_at":1})
                .options(
                    IndexOptions::builder()
                        .expire_after(std::time::Duration::ZERO)
                        .build(),
                )
                .build(),
        )
        .await?;

    // ── org_invites ──
    let org_invites = db.collection::<Document>("org_invites");
    org_invites
        .create_index(
            IndexModel::builder()
                .keys(doc! { "nonce": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    // Migration: drop the legacy TTL index on `expires_at` if it still
    // exists, then recreate a plain index. Invites are now retained as
    // long-term admin history (issue #407) -- expired and redeemed rows
    // must remain visible in the admin UI and must be distinguishable
    // from unknown nonces at redeem time. The plain index still
    // accelerates the range query in `redeem_invite` and admin filters.
    ensure_named_index(
        &org_invites,
        "expires_at_1",
        IndexModel::builder().keys(doc! { "expires_at": 1 }).build(),
    )
    .await?;
    org_invites
        .create_index(
            IndexModel::builder()
                .keys(doc! { "org_user_id": 1 })
                .build(),
        )
        .await?;

    org_invites
        .create_index(
            IndexModel::builder()
                .keys(doc! {"org_user_id":1, "created_by":1, "redeemed_at":1, "expires_at":1})
                .build(),
        )
        .await?;

    for field in [
        "targeted.recipient.user_id",
        "targeted.recipient.verified_email",
        "targeted.issuer_id",
    ] {
        org_invites
            .create_index(
                IndexModel::builder()
                    .keys(doc! {field: 1, "redeemed_at": 1, "expires_at": 1})
                    .build(),
            )
            .await?;
    }
    org_invites
        .create_index(
            IndexModel::builder()
                .keys(doc! {"expires_at": 1})
                .options(
                    IndexOptions::builder()
                        .name("targeted_invite_expiry".to_owned())
                        .expire_after(std::time::Duration::ZERO)
                        .partial_filter_expression(doc! {"targeted": {"$exists": true}})
                        .build(),
                )
                .build(),
        )
        .await?;

    // ── telemetry erasure queue (docs/TELEMETRY.md §8) ──
    // The drain worker atomically claims the oldest pending job; the
    // `status + created_at` compound index matches that query. `user_id`
    // helps operator queries after dead-lettering.
    let telemetry_erasure_jobs =
        db.collection::<bson::Document>(crate::models::telemetry_erasure_job::COLLECTION_NAME);
    telemetry_erasure_jobs
        .create_index(
            IndexModel::builder()
                .keys(doc! { "status": 1, "created_at": 1 })
                .build(),
        )
        .await?;
    telemetry_erasure_jobs
        .create_index(IndexModel::builder().keys(doc! { "user_id": 1 }).build())
        .await?;

    db.collection::<Document>(crate::services::analytics_dispatch_service::COLLECTION)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"status":1,"created_at":1})
                .build(),
        )
        .await?;
    db.collection::<Document>(crate::services::analytics_dispatch_service::ACCOUNTS)
        .create_index(IndexModel::builder().keys(doc! {"updated_at":1}).build())
        .await?;
    telemetry_erasure_jobs
        .create_index(
            IndexModel::builder()
                .keys(doc! {"status":1,"retry_at":1,"lease_expires_at":1,"created_at":1})
                .build(),
        )
        .await?;
    // Dispatch uncertainty is retained until supported operator reconciliation;
    // no TTL may silently turn an uncertain external effect into completion.
    db.collection::<Document>(crate::services::analytics_dispatch_service::COLLECTION)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"user_id":1,"status":1,"_id":1})
                .build(),
        )
        .await?;
    telemetry_erasure_jobs
        .create_index(
            IndexModel::builder()
                .keys(doc! {"destination_id":1,"inventory_revision":1,"retry_at":1})
                .build(),
        )
        .await?;

    // ── oracle_pools ──
    let oracle_pools = db.collection::<Document>(crate::models::oracle_pool::COLLECTION_NAME);
    oracle_pools
        .create_index(
            IndexModel::builder()
                .keys(doc! { "slug": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    oracle_pools
        .create_index(IndexModel::builder().keys(doc! { "user_id": 1 }).build())
        .await?;

    // ── oracle_tasks ──
    // `pool_id + status + created_at` matches the atomic FIFO claim
    // (oldest queued task per pool) and the pool status counters.
    let oracle_tasks = db.collection::<Document>(crate::models::oracle_task::COLLECTION_NAME);
    oracle_tasks
        .create_index(
            IndexModel::builder()
                .keys(doc! { "pool_id": 1, "status": 1, "created_at": 1 })
                .build(),
        )
        .await?;
    oracle_tasks
        .create_index(
            IndexModel::builder()
                .keys(doc! { "submitter_user_id": 1, "created_at": -1 })
                .build(),
        )
        .await?;
    // Session→worker affinity: the FIFO claim filters queued tasks by
    // `required_worker_label` (null for fresh, the owning account for
    // follow-ups) before sorting by `created_at`.
    oracle_tasks
        .create_index(
            IndexModel::builder()
                .keys(doc! {
                    "pool_id": 1,
                    "status": 1,
                    "required_worker_label": 1,
                    "created_at": 1,
                })
                .build(),
        )
        .await?;
    oracle_tasks
        .create_index(
            IndexModel::builder()
                .keys(doc! { "conversation_id": 1 })
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(doc! {
                            "conversation_id": { "$exists": true }
                        })
                        .build(),
                )
                .build(),
        )
        .await?;
    // Pool + submitter-scoped idempotency: a retried submit with the same
    // `client_ref` must hit the duplicate-key error instead of enqueueing
    // a second task, while allowing the same client_ref in another pool.
    oracle_tasks
        .create_index(
            IndexModel::builder()
                .keys(doc! { "pool_id": 1, "submitter_user_id": 1, "client_ref": 1 })
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(doc! {
                            "client_ref": { "$exists": true }
                        })
                        .build(),
                )
                .build(),
        )
        .await?;
    // TTL retention: `expires_at` is set when a task reaches a terminal
    // status (created_at + ORACLE_TASK_RETENTION_DAYS). Queued/dispatched
    // tasks have no `expires_at` and are never expired by MongoDB.
    oracle_tasks
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;

    crate::services::billing::usage_rollup::ensure_indexes(db).await?;

    db.collection::<Document>(crate::models::usage_meter::POOL_RECOVERY_COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! { "name": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;

    // ── usage_meter ──
    crate::services::billing::usage_delivery::ensure_indexes(db).await?;
    let usage_meter = db.collection::<Document>(crate::models::usage_meter::COLLECTION_NAME);
    usage_meter.create_indexes(billing_hold_indexes()).await?;
    usage_meter
        .create_indexes(crate::services::billing::stuck_requests::indexes())
        .await?;
    usage_meter
        .create_index(
            IndexModel::builder()
                .keys(doc! {"realtime_session.recover_after":1,"_id":1})
                .options(
                    IndexOptions::builder()
                        .name("realtime_session_recovery".to_owned())
                        .partial_filter_expression(doc! {
                            "realtime_session.closed":false, "status":"forwarded", "released":false,
                        })
                        .build(),
                )
                .build(),
        )
        .await?;
    usage_meter.create_index(
        IndexModel::builder()
            .keys(doc! {"usage_checkpoint.recover_after":1,"_id":1})
            .options(IndexOptions::builder()
                .name("usage_checkpoint_recovery".to_owned())
                .partial_filter_expression(doc! {
                    "usage_checkpoint.final_report":true, "usage_checkpoint.recovered":false,
                    "status":"forwarded", "released":false,
                }).build())
            .build(),
    ).await?;
    usage_meter
        .create_index(
            IndexModel::builder()
                .keys(doc! { "billing_request_id": 1 })
                .build(),
        )
        .await?;
    usage_meter
        .create_index(
            IndexModel::builder()
                .keys(doc! { "released": 1, "pool_attempt.lease_until": 1, "_id": 1 })
                .options(
                    IndexOptions::builder()
                        .name("pool_attempt_recovery_page".to_string())
                        .partial_filter_expression(doc! { "pool_attempt": { "$type": "object" } })
                        .build(),
                )
                .build(),
        )
        .await?;
    usage_meter
        .create_index(
            IndexModel::builder()
                .keys(doc! { "transaction_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    usage_meter
        .create_index(
            IndexModel::builder()
                .keys(doc! { "status": 1, "lago_acked": 1, "updated_at": 1 })
                .build(),
        )
        .await?;
    usage_meter
        .create_index(
            IndexModel::builder()
                .keys(doc! {
                    "status": 1,
                    "released": 1,
                    "settlement_next_retry_at": 1,
                    "finalized_at": 1,
                })
                .build(),
        )
        .await?;
    usage_meter
        .create_index(
            IndexModel::builder()
                .keys(doc! { "pending_resale_quantity": 1 })
                .options(IndexOptions::builder().sparse(true).build())
                .build(),
        )
        .await?;
    usage_meter
        .create_index(
            IndexModel::builder()
                .keys(doc! { "billing_owner_id": 1, "created_at": -1 })
                .build(),
        )
        .await?;
    usage_meter
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;

    // Global admin reporting has no owner prefix. One additional non-unique
    // index bounds both finalized/dead-letter branches by the selected window.
    // Trade-off: one extra B-tree update per meter insert/status transition;
    // avoids separate actor, owner and service indexes for this bounded report.
    usage_meter
        .create_index(
            IndexModel::builder()
                .keys(doc! { "status": 1, "created_at": -1 })
                .options(
                    IndexOptions::builder()
                        .name("usage_meter_admin_window".to_string())
                        .build(),
                )
                .build(),
        )
        .await?;

    db.collection::<Document>(crate::models::billing_tax_profile::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! { "owner_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;

    for collection in [
        crate::models::billing_country_tax_state::COLLECTION_NAME,
        crate::models::billing_lago_customer_claim::COLLECTION_NAME,
    ] {
        db.collection::<Document>(collection)
            .create_index(
                IndexModel::builder()
                    .keys(doc! {"owner_id":1})
                    .options(IndexOptions::builder().unique(true).build())
                    .build(),
            )
            .await?;
    }
    db.collection::<Document>(crate::models::billing_country_tax_state::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"status":1,"next_retry_at":1,"_id":1})
                .options(
                    IndexOptions::builder()
                        .name("billing_country_tax_due".to_owned())
                        .build(),
                )
                .build(),
        )
        .await?;
    db.collection::<Document>(crate::models::billing_profile::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"owner_id":1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    db.collection::<Document>(crate::models::billing_fx::RATES)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"base_currency":1,"quote_currency":1,"effective_date":1})
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(doc! {"automatic":true})
                        .build(),
                )
                .build(),
        )
        .await?;
    db.collection::<Document>(crate::models::billing_fx::SNAPSHOTS)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"lago_invoice_id":1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    db.collection::<Document>(crate::models::billing_fx::SNAPSHOTS)
        .create_index(IndexModel::builder().keys(doc! {"owner_id":1}).build())
        .await?;
    let setups = db.collection::<Document>(crate::models::billing_wallet_setup::COLLECTION_NAME);
    setups
        .create_index(
            IndexModel::builder()
                .keys(doc! {"owner_id":1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    setups
        .create_index(
            IndexModel::builder()
                .keys(doc! {"next_attempt_at":1,"_id":1})
                .build(),
        )
        .await?;
    // ── billing_wallet ──
    let billing_wallet = db.collection::<Document>(crate::models::billing_wallet::COLLECTION_NAME);
    billing_wallet
        .create_index(
            IndexModel::builder()
                .keys(doc! { "owner_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    billing_wallet
        .create_index(
            IndexModel::builder()
                .keys(doc! { "lago_customer_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    billing_wallet
        .create_index(
            IndexModel::builder()
                .keys(doc! {
                    "topup_expiry_checked_at": 1,
                    "updated_at": 1,
                    "lago_wallet_id": 1,
                })
                .build(),
        )
        .await?;

    billing_wallet.create_index(
        IndexModel::builder()
            .keys(doc! {"stripe_enrollment.stripe_account_id": 1, "stripe_enrollment.last_verification_attempt": 1, "_id": 1})
            .options(IndexOptions::builder()
                .partial_filter_expression(doc! {"stripe_enrollment.stripe_account_id": {"$type": "string"}})
                .build())
            .build(),
    ).await?;
    billing_wallet
        .create_index(
            IndexModel::builder()
                .keys(doc! {"stripe_enrollment.plan_code": 1})
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(
                            doc! {"stripe_enrollment.plan_code": {"$type": "string"}},
                        )
                        .build(),
                )
                .build(),
        )
        .await?;

    // ── billing_topup_sessions ──
    let billing_topup_sessions = db.collection::<Document>(BILLING_TOPUP_SESSIONS);
    billing_topup_sessions
        .create_index(
            IndexModel::builder()
                .keys(doc! { "owner_id": 1, "idempotency_key": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    billing_topup_sessions
        .create_index(
            IndexModel::builder()
                .keys(doc! { "lago_wallet_transaction_id": 1 })
                // Historical deployments may contain duplicate backfill rows.
                // Lookup performance matters for expiry reconciliation, but a
                // new unique index must not make startup fail on legacy data.
                .options(IndexOptions::builder().sparse(true).build())
                .build(),
        )
        .await?;
    billing_topup_sessions
        .create_index(
            IndexModel::builder()
                .keys(doc! { "owner_id": 1, "created_at": -1 })
                .build(),
        )
        .await?;

    for field in [
        "stripe_purchase.checkout_session_id",
        "stripe_purchase.payment_intent_id",
        "stripe_purchase.used_reversal_decision_ids",
    ] {
        billing_topup_sessions
            .create_index(
                IndexModel::builder()
                    .keys(doc! {field: 1})
                    .options(
                        IndexOptions::builder()
                            .unique(true)
                            .partial_filter_expression(doc! {field: {"$type": "string"}})
                            .build(),
                    )
                    .build(),
            )
            .await?;
    }
    billing_topup_sessions
        .create_index(
            IndexModel::builder()
                .keys(doc! {"stripe_purchase.account_id": 1, "updated_at": 1, "_id": 1})
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(
                            doc! {"stripe_purchase.account_id": {"$type": "string"}},
                        )
                        .build(),
                )
                .build(),
        )
        .await?;

    // ── credit_grants ──
    let credit_grants = db.collection::<Document>(CREDIT_GRANTS);
    credit_grants
        .create_index(
            IndexModel::builder()
                .keys(doc! { "active_settlement.usage_row_id": 1 })
                .options(
                    IndexOptions::builder()
                        .name("credit_grants_settlement_usage".to_string())
                        .sparse(true)
                        .build(),
                )
                .build(),
        )
        .await?;
    credit_grants
        .create_index(
            IndexModel::builder()
                .keys(doc! {
                    "recipient_user_id": 1,
                    "status": 1,
                    "expires_at": 1,
                    "created_at": 1,
                })
                .build(),
        )
        .await?;
    credit_grants
        .create_index(
            IndexModel::builder()
                .keys(doc! { "active_settlement.updated_at": 1 })
                .options(IndexOptions::builder().sparse(true).build())
                .build(),
        )
        .await?;
    credit_grants
        .create_index(
            IndexModel::builder()
                .keys(doc! { "batch_id": 1, "created_at": -1 })
                .build(),
        )
        .await?;
    credit_grants
        .create_index(
            IndexModel::builder()
                .keys(doc! { "status": 1, "expires_at": 1 })
                .build(),
        )
        .await?;
    credit_grants
        .create_index(
            IndexModel::builder()
                .keys(doc! {
                    "issued_ledgered_at": 1,
                    "terminal_ledgered_at": 1,
                    "created_at": 1,
                })
                .build(),
        )
        .await?;
    credit_grants
        .create_index(
            IndexModel::builder()
                .keys(doc! {
                    "schedule_origin.schedule_id": 1,
                    "schedule_origin.period_start": -1,
                })
                .options(
                    IndexOptions::builder()
                        .name("credit_grants_schedule_origin".to_string())
                        .partial_filter_expression(doc! {
                            "schedule_origin.schedule_id": { "$type": "string" },
                            "schedule_origin.period_start": { "$type": "date" },
                        })
                        .build(),
                )
                .build(),
        )
        .await?;

    credit_grants
        .create_index(
            IndexModel::builder()
                .keys(doc! {"transfer_origin.source_grant_id":1})
                .options(IndexOptions::builder().sparse(true).build())
                .build(),
        )
        .await?;
    let transfers =
        db.collection::<Document>(crate::models::billing_credit_transfer::COLLECTION_NAME);
    transfers
        .create_indexes([
            IndexModel::builder()
                .keys(doc! {"actor_user_id":1,"idempotency_key":1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
            IndexModel::builder()
                .keys(doc! {"source_owner_id":1,"created_at":-1,"_id":-1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"destination_owner_id":1,"created_at":-1,"_id":-1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"status":1,"lease_until":1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"funding_link_id":1,"created_at":-1})
                .build(),
        ])
        .await?;

    db.collection::<Document>(crate::models::billing_transferred_purchase_lot::COLLECTION_NAME)
        .create_indexes([
            IndexModel::builder()
                .keys(doc! {"owner_id":1,"expires_at":1,"_id":1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"source_owner_id":1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"dest_lago_txn_id":1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
            IndexModel::builder().keys(doc! {"transfer_id":1}).build(),
            IndexModel::builder()
                .keys(doc! {"expiry_blocked_at":1})
                .build(),
        ])
        .await?;

    db.collection::<Document>(crate::models::billing_funding_link::COLLECTION_NAME)
        .create_indexes([
            IndexModel::builder()
                .keys(doc! {"org_id":1,"updated_at":-1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"org_id":1})
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(doc! {"status":{"$in":["active","paused"]}})
                        .build(),
                )
                .build(),
            IndexModel::builder()
                .keys(doc! {"org_id":1,"donor_user_id":1})
                .options(
                    IndexOptions::builder()
                        .unique(true)
                        .partial_filter_expression(
                            doc! {"status":{"$in":["pending_org_approval","active","paused"]}},
                        )
                        .build(),
                )
                .build(),
            IndexModel::builder()
                .keys(doc! {"donor_user_id":1,"updated_at":-1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"status":1,"last_attempt_at":1})
                .build(),
        ])
        .await?;

    // ── credit_schedules / credit_schedule_periods ──
    db.collection::<Document>(CREDIT_SCHEDULES)
        .create_index(
            IndexModel::builder()
                .keys(doc! { "is_active": 1, "_id": 1 })
                .build(),
        )
        .await?;
    db.collection::<Document>(CREDIT_SCHEDULES)
        .create_index(
            IndexModel::builder()
                .keys(doc! { "timing": 1, "is_active": 1, "target_kind": 1, "target_group_ids": 1 })
                .build(),
        )
        .await?;
    let credit_schedule_periods = db.collection::<Document>(CREDIT_SCHEDULE_PERIODS);
    credit_schedule_periods
        .create_index(
            IndexModel::builder()
                .keys(doc! { "schedule_id": 1, "period_start": -1 })
                .build(),
        )
        .await?;
    credit_schedule_periods
        .create_index(
            IndexModel::builder()
                .keys(doc! { "status": 1, "lease_expires_at": 1 })
                .build(),
        )
        .await?;

    credit_schedule_periods
        .create_index(IndexModel::builder().keys(doc! { "period_end": 1 }).build())
        .await?;

    db.collection::<Document>(crate::models::credit_schedule_recipient::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! { "schedule_id": 1, "recipient_user_id": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    db.collection::<Document>(crate::models::credit_schedule_recipient::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! { "recipient_user_id": 1, "created_at": -1, "_id": -1 })
                .build(),
        )
        .await?;
    db.collection::<Document>(crate::models::credit_schedule_recipient::COLLECTION_NAME)
        .create_index(
            IndexModel::builder()
                .keys(doc! { "schedule_id": 1, "is_eligible": 1, "next_due_at": 1, "_id": 1 })
                .build(),
        )
        .await?;
    // ── usage_allowances / usage_allowance_periods ──
    let usage_allowances = db.collection::<Document>(USAGE_ALLOWANCES);
    usage_allowances
        .create_index(
            IndexModel::builder()
                .keys(doc! { "is_active": 1, "service_id": 1 })
                .build(),
        )
        .await?;
    usage_allowances
        .create_index(
            IndexModel::builder()
                .keys(doc! { "target_user_ids": 1, "is_active": 1 })
                .build(),
        )
        .await?;

    for field in ["target_org_ids", "target_group_ids"] {
        usage_allowances
            .create_index(
                IndexModel::builder()
                    .keys(doc! { field: 1, "is_active": 1 })
                    .build(),
            )
            .await?;
    }
    db.collection::<Document>("users")
        .create_index(
            IndexModel::builder()
                .keys(doc! { "group_ids": 1, "is_active": 1, "_id": 1 })
                .build(),
        )
        .await?;

    usage_allowances
        .create_index(
            IndexModel::builder()
                .keys(doc! { "bundle_id": 1 })
                .options(IndexOptions::builder().sparse(true).build())
                .build(),
        )
        .await?;
    let allowance_periods = db.collection::<Document>(USAGE_ALLOWANCE_PERIODS);
    allowance_periods
        .create_index(
            IndexModel::builder()
                .keys(doc! { "active_settlement.usage_row_id": 1 })
                .options(
                    IndexOptions::builder()
                        .name("usage_allowance_periods_settlement_usage".to_string())
                        .sparse(true)
                        .build(),
                )
                .build(),
        )
        .await?;
    allowance_periods
        .create_index(
            IndexModel::builder()
                .keys(doc! { "allowance_id": 1, "owner_user_id": 1, "period_start": 1 })
                .options(IndexOptions::builder().unique(true).build())
                .build(),
        )
        .await?;
    allowance_periods
        .create_index(
            IndexModel::builder()
                .keys(doc! { "active_settlement.updated_at": 1 })
                .options(IndexOptions::builder().sparse(true).build())
                .build(),
        )
        .await?;
    allowance_periods
        .create_index(
            IndexModel::builder()
                .keys(doc! { "owner_user_id": 1, "period_end": 1 })
                .build(),
        )
        .await?;

    // ── billing_ledger ──
    // The unique seq index is what turns concurrent chain appends into a
    // detectable retry (duplicate key) instead of a fork.
    let billing_ledger = db.collection::<Document>(crate::models::billing_ledger::COLLECTION_NAME);
    billing_ledger
        .create_index(
            IndexModel::builder()
                .keys(doc! { "seq": 1 })
                .options(
                    IndexOptions::builder()
                        .name("billing_ledger_seq_unique".to_string())
                        .unique(true)
                        .build(),
                )
                .build(),
        )
        .await?;
    ensure_billing_ledger_dedupe_index(&billing_ledger).await?;
    for keys in [
        doc! { "event_type": 1, "created_at": 1, "owner_id": 1 },
        doc! { "movement": 1, "created_at": 1, "owner_id": 1 },
    ] {
        billing_ledger
            .create_index(IndexModel::builder().keys(keys).build())
            .await?;
    }
    billing_ledger
        .create_index(
            IndexModel::builder()
                .keys(doc! { "postings.account": 1, "seq": 1 })
                .build(),
        )
        .await?;

    billing_ledger
        .create_index(
            IndexModel::builder()
                .keys(doc! { "owner_id": 1, "created_at": -1 })
                .build(),
        )
        .await?;

    db.collection::<mongodb::bson::Document>("billing_wallet_refresh_requests")
        .create_index(
            IndexModel::builder()
                .keys(doc! { "requested_at": 1 })
                .build(),
        )
        .await?;

    // ── billing_rate_cache ──
    let billing_rate_cache =
        db.collection::<Document>(crate::models::billing_rate_cache::COLLECTION_NAME);
    billing_rate_cache
        .create_index(
            IndexModel::builder()
                .keys(doc! { "lago_metric_code": 1, "model": 1 })
                .build(),
        )
        .await?;
    billing_rate_cache
        .create_index(IndexModel::builder().keys(doc! { "synced_at": -1 }).build())
        .await?;

    // ── oracle_sessions ──
    let oracle_sessions = db.collection::<Document>(crate::models::oracle_session::COLLECTION_NAME);
    oracle_sessions
        .create_index(
            IndexModel::builder()
                .keys(doc! { "pool_id": 1, "updated_at": -1 })
                .build(),
        )
        .await?;
    oracle_sessions
        .create_index(
            IndexModel::builder()
                .keys(doc! { "owner_user_id": 1, "updated_at": -1 })
                .build(),
        )
        .await?;

    // ── oracle_workers ──
    let oracle_workers = db.collection::<Document>(crate::models::oracle_worker::COLLECTION_NAME);
    oracle_workers
        .create_index(
            IndexModel::builder()
                .keys(doc! { "pool_id": 1, "last_seen_at": -1 })
                .build(),
        )
        .await?;

    crate::services::oracle_login_profile_service::ensure_indexes(db).await?;
    crate::services::oracle_worker_enrollment_service::ensure_indexes(db).await?;
    crate::services::call_channels::session::ensure_indexes(db)
        .await
        .map_err(|e| mongodb::error::Error::custom(e.to_string()))?;

    // ── oracle_login_snapshots ──
    let oracle_login_snapshots =
        db.collection::<Document>(crate::models::oracle_login_snapshot::COLLECTION_NAME);
    oracle_login_snapshots
        .create_index(
            IndexModel::builder()
                .keys(doc! { "pool_id": 1, "created_at": -1 })
                .build(),
        )
        .await?;
    oracle_login_snapshots
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;

    crate::services::oracle_pool_service::ensure_lifecycle_indexes(db).await?;

    // ── oracle_worker_commands ──
    let oracle_worker_commands =
        db.collection::<Document>(crate::models::oracle_worker_command::COLLECTION_NAME);
    oracle_worker_commands
        .create_index(
            IndexModel::builder()
                .keys(doc! { "pool_id": 1, "worker_label": 1, "created_at": 1 })
                .build(),
        )
        .await?;
    // Replace the legacy sparse index. Sparse compound indexes still include
    // documents where only worker_label exists, collapsing snapshot-less
    // commands onto the same (null, label) key.
    let _ = oracle_worker_commands
        .drop_index("snapshot_id_1_worker_label_1")
        .await;
    oracle_worker_commands
        .create_index(
            IndexModel::builder()
                .keys(doc! { "snapshot_id": 1, "worker_label": 1 })
                .options(
                    IndexOptions::builder()
                        .name("oracle_worker_snapshot_target_unique".to_string())
                        .unique(true)
                        .partial_filter_expression(doc! { "snapshot_id": { "$type": "string" } })
                        .build(),
                )
                .build(),
        )
        .await?;
    oracle_worker_commands
        .create_index(
            IndexModel::builder()
                .keys(doc! { "pool_id": 1, "worker_label": 1, "status": 1 })
                .options(
                    IndexOptions::builder()
                        .name("oracle_worker_one_delivered_command".to_string())
                        .unique(true)
                        .partial_filter_expression(doc! { "status": "delivered" })
                        .build(),
                )
                .build(),
        )
        .await?;
    oracle_worker_commands
        .create_index(
            IndexModel::builder()
                .keys(doc! { "expires_at": 1 })
                .options(
                    IndexOptions::builder()
                        .expire_after(Duration::from_secs(0))
                        .build(),
                )
                .build(),
        )
        .await?;

    Ok(())
}

pub(crate) async fn backfill_service_endpoint_operation_generations(
    db: &Database,
) -> Result<(), mongodb::error::Error> {
    db.collection::<Document>("service_endpoints")
        .update_many(
            doc! { "operation_generation": { "$exists": false } },
            doc! { "$set": { "operation_generation": 1 } },
        )
        .await?;
    Ok(())
}

pub(crate) fn billing_hold_indexes() -> Vec<IndexModel> {
    [
        (
            doc! {"wallet_id":1,"released":1,"_id":1},
            doc! {"released":false},
        ),
        (
            doc! {"funding.grant_reservations.grant_id":1,"funding.settled":1,"_id":1},
            doc! {"funding.grant_reservations.grant_id":{"$exists":true}},
        ),
        (
            doc! {"funding.allowance_reservations.period_id":1,"funding.settled":1,"_id":1},
            doc! {"funding.allowance_reservations.period_id":{"$exists":true}},
        ),
    ]
    .into_iter()
    .map(|(keys, partial)| {
        IndexModel::builder()
            .keys(keys)
            .options(
                IndexOptions::builder()
                    .partial_filter_expression(partial)
                    .build(),
            )
            .build()
    })
    .collect()
}

async fn ensure_exact_service_semantic_effect_index(
    approval_requests: &mongodb::Collection<Document>,
) -> Result<(), mongodb::error::Error> {
    let expected_keys = doc! {
        "requester_type": 1,
        "requester_id": 1,
        "exact_service.actor_user_id": 1,
        "exact_service.endpoint_id": 1,
        "exact_service.effect_idempotency_key": 1,
    };
    let expected_partial = doc! {
        "exact_service.effect_idempotency_key": { "$type": "string" },
    };
    let existing_indexes: Vec<IndexModel> = approval_requests
        .list_indexes()
        .await?
        .try_collect()
        .await?;
    let existing_named = existing_indexes.iter().find(|index| {
        index
            .options
            .as_ref()
            .and_then(|options| options.name.as_deref())
            == Some("exact_service_semantic_effect_unique")
    });
    if existing_named.is_some_and(|index| {
        index.keys == expected_keys
            && index.options.as_ref().is_some_and(|options| {
                options.unique == Some(true)
                    && options.partial_filter_expression.as_ref() == Some(&expected_partial)
            })
    }) {
        clear_exact_service_semantic_effect_diagnostic(approval_requests).await;
        return Ok(());
    }

    let duplicate_cursor = approval_requests
        .aggregate(vec![
            doc! {
                "$match": {
                    "exact_service.effect_idempotency_key": { "$type": "string" },
                },
            },
            doc! {
                "$group": {
                    "_id": {
                        "requester_type": "$requester_type",
                        "requester_id": "$requester_id",
                        "actor_user_id": "$exact_service.actor_user_id",
                        "endpoint_id": "$exact_service.endpoint_id",
                        "effect_idempotency_key": "$exact_service.effect_idempotency_key",
                    },
                    "sample_request_id": { "$first": "$_id" },
                    "count": { "$sum": 1 },
                },
            },
            doc! { "$match": { "count": { "$gt": 1 } } },
            doc! {
                "$project": {
                    "_id": 0,
                    "sample_request_id": 1,
                    "count": 1,
                },
            },
            doc! { "$limit": 10 },
        ])
        .await?;
    let duplicate_groups: Vec<Document> = duplicate_cursor.try_collect().await?;
    if !duplicate_groups.is_empty() {
        tracing::error!(
            duplicate_groups = duplicate_groups.len(),
            samples = ?duplicate_groups,
            "approval_requests contains duplicate exact-service semantic effect identities; \
             refusing to create the mandatory unique index. Pause exact-approval creates, \
             inspect every duplicate group (including terminal/redeemed effects), reconcile \
             each group to one authoritative request through an audited migration, then restart. \
             Do not blindly delete approval rows."
        );
        persist_exact_service_semantic_effect_diagnostic(
            approval_requests,
            format!(
                "Detected at least {} duplicate semantic-effect group(s) during startup preflight.",
                duplicate_groups.len()
            ),
        )
        .await;
        return Ok(());
    }

    if existing_named.is_some() {
        tracing::warn!(
            "Replacing mismatched exact_service_semantic_effect_unique index after a green \
             duplicate preflight; writes racing the rebuild remain guarded by the index-build \
             duplicate-key failure path"
        );
        approval_requests
            .drop_index("exact_service_semantic_effect_unique")
            .await?;
    }

    let semantic_effect_unique = IndexModel::builder()
        .keys(expected_keys)
        .options(
            IndexOptions::builder()
                .name("exact_service_semantic_effect_unique".to_string())
                .unique(true)
                .partial_filter_expression(expected_partial)
                .build(),
        )
        .build();
    match approval_requests.create_index(semantic_effect_unique).await {
        Ok(_) => {
            // This non-unique rollout index is redundant once the semantic
            // identity is enforced atomically. It may not exist on older DBs.
            let _ = approval_requests
                .drop_index("exact_service_legacy_replay_lookup")
                .await;
            clear_exact_service_semantic_effect_diagnostic(approval_requests).await;
            Ok(())
        }
        Err(error) if is_duplicate_key_error_including_commands(&error) => {
            tracing::error!(
                error = %error,
                "A concurrent exact-approval write introduced duplicate semantic effect \
                 identities while the unique index was being built. Pause exact-approval \
                 creates, run the documented duplicate-group aggregation, reconcile each \
                 group through an audited migration, and restart. No non-unique fallback \
                 index will be installed."
            );
            persist_exact_service_semantic_effect_diagnostic(
                approval_requests,
                "A duplicate semantic-effect write raced the unique-index build.".to_string(),
            )
            .await;
            Ok(())
        }
        Err(error) => Err(error),
    }
}

const EXACT_SERVICE_SEMANTIC_EFFECT_REMEDIATION: &str = "Pause exact-approval creates, inspect every duplicate group including terminal and redeemed effects, reconcile each group to one authoritative request through an audited migration, then restart. Do not blindly delete approval rows.";

fn startup_diagnostics_for(
    collection: &mongodb::Collection<Document>,
) -> mongodb::Collection<Document> {
    let namespace = collection.namespace();
    collection
        .client()
        .database(&namespace.db)
        .collection(STARTUP_DIAGNOSTICS)
}

async fn persist_exact_service_semantic_effect_diagnostic(
    approval_requests: &mongodb::Collection<Document>,
    detail: String,
) {
    let now = mongodb::bson::DateTime::from_chrono(Utc::now());
    let diagnostics = startup_diagnostics_for(approval_requests);
    if let Err(error) = diagnostics
        .update_one(
            doc! { "_id": EXACT_SERVICE_SEMANTIC_EFFECT_INDEX, "active": false },
            doc! { "$set": { "detected_at": now } },
        )
        .await
    {
        tracing::error!(
            error = %error,
            "Failed to reset exact-service semantic-effect diagnostic detection time"
        );
    }
    if let Err(error) = diagnostics
        .update_one(
            doc! { "_id": EXACT_SERVICE_SEMANTIC_EFFECT_INDEX },
            doc! {
                "$set": {
                    "active": true,
                    "severity": "action",
                    "code": EXACT_SERVICE_SEMANTIC_EFFECT_INDEX,
                    "summary": "Exact-approval semantic uniqueness is not enforced by a database index.",
                    "detail": detail,
                    "remediation": EXACT_SERVICE_SEMANTIC_EFFECT_REMEDIATION,
                    "updated_at": now,
                },
                "$setOnInsert": { "detected_at": now },
                "$unset": { "resolved_at": "" },
            },
        )
        .upsert(true)
        .await
    {
        tracing::error!(
            error = %error,
            "Failed to persist exact-service semantic-effect startup diagnostic; startup will continue"
        );
    }
}

async fn clear_exact_service_semantic_effect_diagnostic(
    approval_requests: &mongodb::Collection<Document>,
) {
    let now = mongodb::bson::DateTime::from_chrono(Utc::now());
    if let Err(error) = startup_diagnostics_for(approval_requests)
        .update_one(
            doc! { "_id": EXACT_SERVICE_SEMANTIC_EFFECT_INDEX, "active": true },
            doc! { "$set": { "active": false, "resolved_at": now, "updated_at": now } },
        )
        .await
    {
        tracing::error!(
            error = %error,
            "Failed to resolve exact-service semantic-effect startup diagnostic"
        );
    }
}

async fn ensure_billing_ledger_dedupe_index(
    billing_ledger: &mongodb::Collection<Document>,
) -> Result<(), mongodb::error::Error> {
    let unique = IndexModel::builder()
        .keys(doc! { "dedupe_key": 1 })
        .options(
            IndexOptions::builder()
                .name("billing_ledger_dedupe_unique".to_string())
                .unique(true)
                .sparse(true)
                .build(),
        )
        .build();
    match billing_ledger.create_index(unique).await {
        Ok(_) => Ok(()),
        Err(error) if is_duplicate_key_error_including_commands(&error) => {
            // dedupe_key participates in canonical ledger hashes, so repairing
            // historical duplicates in place would invalidate the chain. Boot
            // with a lookup index and retain best-effort check-then-append
            // behavior until operators investigate the duplicate delivery.
            tracing::error!(
                error = %error,
                "Cannot create unique billing_ledger dedupe index because immutable historical dedupe_key duplicates exist. The server will boot with a non-unique lookup index. Remediation: verify the billing ledger, investigate duplicate Lago webhook delivery, and rebuild the unique index only after an append-only migration; never edit existing ledger rows."
            );
            billing_ledger
                .create_index(
                    IndexModel::builder()
                        .keys(doc! { "dedupe_key": 1 })
                        .options(
                            IndexOptions::builder()
                                .name("billing_ledger_dedupe_lookup".to_string())
                                .sparse(true)
                                .build(),
                        )
                        .build(),
                )
                .await?;
            Ok(())
        }
        Err(error) => Err(error),
    }
}

fn is_duplicate_key_error_including_commands(error: &mongodb::error::Error) -> bool {
    match error.kind.as_ref() {
        mongodb::error::ErrorKind::Command(command) => command.code == 11000,
        mongodb::error::ErrorKind::Write(mongodb::error::WriteFailure::WriteError(write)) => {
            write.code == 11000
        }
        _ => false,
    }
}

/// Name of the `schema_migrations` collection used to track one-off
/// data migrations that are too expensive to replay on every boot.
pub(crate) const SCHEMA_MIGRATIONS: &str = "schema_migrations";

/// Migration marker id for `purge_legacy_channel_message_content`.
const PURGE_CHANNEL_MESSAGE_CONTENT_MIGRATION: &str = "purge_channel_message_content_v1";

/// Enforce ADR-013 on any historical `channel_messages` documents that were
/// written before the metadata-only refactor. Removes message content and
/// legacy attachment objects, retaining the new provider-reference metadata.
///
/// Gated behind a `schema_migrations` marker so the full-collection scan
/// (the `$exists` filter cannot use an index) runs exactly once per
/// deployment. Subsequent boots are a single indexed `find_one` against
/// the marker document.
async fn purge_legacy_channel_message_content(db: &Database) -> Result<(), mongodb::error::Error> {
    let migrations = db.collection::<Document>(SCHEMA_MIGRATIONS);

    // Skip the scan entirely if this migration has already been applied.
    let already_applied = migrations
        .find_one(doc! { "_id": PURGE_CHANNEL_MESSAGE_CONTENT_MIGRATION })
        .await?;
    if already_applied.is_some() {
        return Ok(());
    }

    let messages = db.collection::<Document>("channel_messages");
    let result = messages
        .update_many(
            doc! {
                "$or": [
                    { "text": { "$exists": true } },
                    { "raw_platform_data": { "$exists": true } },
                ],
            },
            doc! {
                "$unset": {
                    "text": "",
                    "raw_platform_data": "",
                },
            },
        )
        .await?;

    // New metadata always has provider_ref. Do not erase it if a migration
    // is retried after this server has already accepted an inbound attachment.
    messages
        .update_many(
            doc! { "attachments": { "$elemMatch": { "provider_ref": { "$exists": false } } } },
            doc! { "$unset": { "attachments": "" } },
        )
        .await?;

    if result.modified_count > 0 {
        tracing::info!(
            count = result.modified_count,
            "Purged legacy content fields from channel_messages (ADR-013)"
        );
    } else {
        tracing::debug!("Legacy channel_messages content purge found no matching rows");
    }

    // Record the marker so future boots skip the scan. If this insert
    // fails (e.g. transient write error), the next boot will re-run the
    // purge — which is idempotent and cheap when no rows match.
    let marker = doc! {
        "_id": PURGE_CHANNEL_MESSAGE_CONTENT_MIGRATION,
        "applied_at": bson::DateTime::now(),
        "modified_count": result.modified_count as i64,
    };
    if let Err(err) = migrations.insert_one(&marker).await {
        tracing::warn!(
            error = %err,
            "Failed to write schema_migrations marker; purge will re-run on next boot"
        );
    }

    Ok(())
}

/// Backfill `user_type = "person"` on legacy user rows that pre-date the
/// org-model migration. Required before creating the partial-unique email
/// index, because the index only matches docs that satisfy the filter --
/// rows missing the field are invisible to the index.
async fn backfill_user_type(db: &Database) -> Result<(), mongodb::error::Error> {
    let users = db.collection::<Document>("users");
    let result = users
        .update_many(
            doc! { "user_type": { "$exists": false } },
            doc! { "$set": { "user_type": "person" } },
        )
        .await?;

    if result.modified_count > 0 {
        tracing::info!(
            count = result.modified_count,
            "Backfilled missing user_type to 'person'"
        );
    }

    Ok(())
}

/// Backfill onboarding state for pre-existing users who already use the
/// product. Anyone with at least one `user_services` row has clearly
/// finished the AI-services flow, so stamp `ai_services_completed_at` to
/// spare them the post-login wizard redirect. Querying the field against
/// `null` matches both missing and explicitly-null documents, so this is
/// idempotent across boots.
async fn backfill_onboarding_state(db: &Database) -> Result<(), mongodb::error::Error> {
    let user_ids = db
        .collection::<Document>("user_services")
        .distinct("user_id", doc! {})
        .await?;

    if user_ids.is_empty() {
        return Ok(());
    }

    let result = db
        .collection::<Document>("users")
        .update_many(
            doc! {
                "_id": { "$in": user_ids },
                "profile_config.onboarding.ai_services_completed_at":
                    mongodb::bson::Bson::Null,
            },
            doc! { "$set": {
                "profile_config.onboarding.ai_services_completed_at":
                    mongodb::bson::DateTime::from_chrono(Utc::now()),
            }},
        )
        .await?;

    if result.modified_count > 0 {
        tracing::info!(
            count = result.modified_count,
            "Backfilled onboarding state for users with existing services"
        );
    }

    Ok(())
}

/// Backfill `slug` on legacy org rows before creating the unique index.
pub async fn migrate_backfill_org_slugs(db: &Database) -> Result<(), mongodb::error::Error> {
    let users = db.collection::<Document>("users");
    let mut cursor = users
        .find(doc! {
            "user_type": "org",
            "$or": [
                { "slug": { "$exists": false } },
                { "slug": mongodb::bson::Bson::Null },
            ],
        })
        .await?;

    let mut updated = 0u64;
    while let Some(row) = cursor.try_next().await? {
        let Ok(org_id) = row.get_str("_id") else {
            continue;
        };
        let display_name = row
            .get_str("display_name")
            .ok()
            .filter(|name| !name.trim().is_empty())
            .unwrap_or("org");
        let base = crate::services::org_slug::slugify(display_name);
        let slug = crate::services::org_slug::reserve_slug_mongo(db, &base, Some(org_id)).await?;
        let result = users
            .update_one(
                doc! { "_id": org_id },
                doc! { "$set": {
                    "slug": slug,
                    "updated_at": mongodb::bson::DateTime::from_chrono(Utc::now()),
                }},
            )
            .await?;
        updated += result.modified_count;
    }

    if updated > 0 {
        tracing::info!(count = updated, "Backfilled missing org slugs");
    }

    Ok(())
}

async fn backfill_downstream_service_types(db: &Database) -> Result<(), mongodb::error::Error> {
    let services = db.collection::<Document>("downstream_services");
    let migration = services
        .update_many(
            doc! { "service_type": { "$exists": false } },
            doc! { "$set": { "service_type": "http" } },
        )
        .await?;

    if migration.modified_count > 0 {
        tracing::info!(
            count = migration.modified_count,
            "Backfilled missing downstream service_type to http"
        );
    }

    Ok(())
}

async fn migrate_legacy_ssh_auth_mode(db: &Database) -> Result<(), mongodb::error::Error> {
    let services = db.collection::<Document>(DOWNSTREAM_SERVICES);
    let cert = services
        .update_many(
            doc! {
                "ssh_config": { "$exists": true },
                "ssh_config.ssh_auth_mode": { "$exists": false },
                "ssh_config.certificate_auth_enabled": true,
            },
            doc! { "$set": { "ssh_config.ssh_auth_mode": SshAuthMode::Cert.as_str() } },
        )
        .await?;
    let proxy_only = services
        .update_many(
            doc! {
                "ssh_config": { "$exists": true },
                "ssh_config.ssh_auth_mode": { "$exists": false },
            },
            doc! { "$set": { "ssh_config.ssh_auth_mode": SshAuthMode::ProxyOnly.as_str() } },
        )
        .await?;

    let user_services = crate::services::service_history::collection::<Document>(db, USER_SERVICES);
    let non_ssh_mode = user_services
        .update_many(
            doc! {
                "service_type": { "$ne": "ssh" },
                "ssh_auth_mode": { "$exists": false },
            },
            doc! {
                "$set": {
                    "ssh_auth_mode": SshAuthMode::ProxyOnly.as_str(),
                }
            },
        )
        .await?;
    let non_ssh_stale = user_services
        .update_many(
            doc! {
                "service_type": { "$ne": "ssh" },
                "ssh_node_keys_stale": { "$exists": false },
            },
            doc! {
                "$set": {
                    "ssh_node_keys_stale": false,
                }
            },
        )
        .await?;

    let mut cursor = user_services
        .find(doc! {
            "service_type": "ssh",
            "$or": [
                { "ssh_auth_mode": { "$exists": false } },
                { "ssh_node_keys_stale": { "$exists": false } },
            ],
        })
        .await?;
    let mut ssh_user_services = 0u64;
    while let Some(row) = cursor.try_next().await? {
        let Ok(user_service_id) = row.get_str("_id") else {
            continue;
        };
        let mode = match row.get_str("catalog_service_id") {
            Ok(catalog_service_id) => services
                .find_one(doc! { "_id": catalog_service_id })
                .await?
                .and_then(|service| legacy_ssh_auth_mode_from_downstream_doc(&service))
                .unwrap_or(SshAuthMode::ProxyOnly),
            Err(_) => SshAuthMode::ProxyOnly,
        };
        let stale = row.get_bool("ssh_node_keys_stale").unwrap_or(false);
        let update = user_services
            .update_one(
                doc! { "_id": user_service_id },
                doc! {
                    "$set": {
                        "ssh_auth_mode": mode.as_str(),
                        "ssh_node_keys_stale": stale,
                    }
                },
            )
            .await?;
        ssh_user_services += update.modified_count;
    }

    let modified = cert.modified_count
        + proxy_only.modified_count
        + non_ssh_mode.modified_count
        + non_ssh_stale.modified_count
        + ssh_user_services;
    if modified > 0 {
        tracing::info!(
            downstream_cert = cert.modified_count,
            downstream_proxy_only = proxy_only.modified_count,
            user_services_non_ssh_mode = non_ssh_mode.modified_count,
            user_services_non_ssh_stale = non_ssh_stale.modified_count,
            user_services_ssh = ssh_user_services,
            "Migrated legacy SSH auth-mode fields"
        );
    }

    Ok(())
}

fn legacy_ssh_auth_mode_from_downstream_doc(service: &Document) -> Option<SshAuthMode> {
    let ssh_config = service.get_document("ssh_config").ok()?;
    if let Ok(mode) = ssh_config.get_str("ssh_auth_mode") {
        return mode.parse().ok();
    }
    let cert_enabled = ssh_config
        .get_bool("certificate_auth_enabled")
        .unwrap_or(false);
    Some(SshAuthMode::from_certificate_auth_enabled(cert_enabled))
}

/// Preserve legacy org member/invite behavior by marking rows that predate
/// `scope_source` as explicit overrides.
async fn backfill_org_scope_sources(db: &Database) -> Result<(), mongodb::error::Error> {
    let memberships = db.collection::<Document>(crate::models::org_membership::COLLECTION_NAME);
    let member_result = memberships
        .update_many(
            doc! { "scope_source": { "$exists": false } },
            doc! { "$set": { "scope_source": "override" } },
        )
        .await?;
    if member_result.modified_count > 0 {
        tracing::info!(
            count = member_result.modified_count,
            "Backfilled missing org_memberships.scope_source to override"
        );
    }

    let invites = db.collection::<Document>(crate::models::org_invite::COLLECTION_NAME);
    let invite_result = invites
        .update_many(
            doc! { "scope_source": { "$exists": false } },
            doc! { "$set": { "scope_source": "override" } },
        )
        .await?;
    if invite_result.modified_count > 0 {
        tracing::info!(
            count = invite_result.modified_count,
            "Backfilled missing org_invites.scope_source to override"
        );
    }

    Ok(())
}

/// Drop role- and member-scoped feature-flag override rows left behind by the
/// removed org self-serve surface. No management surface can list or clear
/// them anymore (the platform-admin API only writes global, per-user, and
/// org-wide targets), so leaving them in place would silently keep affecting
/// resolution with no way to see why. Org-wide rows are kept — they are the
/// platform-admin org rollout targeting.
async fn migrate_remove_org_scoped_feature_flag_overrides(
    db: &Database,
) -> Result<(), mongodb::error::Error> {
    let overrides = db.collection::<Document>("feature_flag_overrides");
    let removed = overrides
        .delete_many(doc! {
            "org_user_id": { "$type": "string" },
            "target_kind": { "$in": ["role", "user"] },
        })
        .await?;
    if removed.deleted_count > 0 {
        tracing::info!(
            count = removed.deleted_count,
            "Removed org role/member feature-flag overrides from the retired org self-serve surface"
        );
    }
    Ok(())
}

/// Migrate legacy `api_spec_url` field to `openapi_spec_url` on downstream_services.
///
/// Documents created before the field rename may have `api_spec_url`. If a later
/// update wrote `openapi_spec_url` without removing `api_spec_url`, the document
/// ends up with both keys, causing a deserialization error (serde alias treats
/// them as the same field). This migration:
/// 1. Removes `api_spec_url` from documents that have both fields (duplicate).
/// 2. Renames `api_spec_url` to `openapi_spec_url` on documents that only have the old field.
async fn migrate_legacy_api_spec_url(db: &Database) -> Result<(), mongodb::error::Error> {
    let services = db.collection::<Document>("downstream_services");

    // Step 1: Remove stale api_spec_url from documents that have both fields
    let dedup = services
        .update_many(
            doc! {
                "api_spec_url": { "$exists": true },
                "openapi_spec_url": { "$exists": true },
            },
            doc! { "$unset": { "api_spec_url": "" } },
        )
        .await?;
    if dedup.modified_count > 0 {
        tracing::info!(
            count = dedup.modified_count,
            "Removed duplicate api_spec_url from downstream services"
        );
    }

    // Step 2: Rename api_spec_url -> openapi_spec_url for remaining legacy documents
    let rename = services
        .update_many(
            doc! { "api_spec_url": { "$exists": true } },
            doc! { "$rename": { "api_spec_url": "openapi_spec_url" } },
        )
        .await?;
    if rename.modified_count > 0 {
        tracing::info!(
            count = rename.modified_count,
            "Renamed api_spec_url to openapi_spec_url on downstream services"
        );
    }

    // Step 3: Post-migration verification -- no documents should have api_spec_url
    let remaining = services
        .count_documents(doc! { "api_spec_url": { "$exists": true } })
        .await?;
    if remaining > 0 {
        tracing::error!(
            count = remaining,
            "Migration incomplete: downstream_services documents still have api_spec_url"
        );
    }

    Ok(())
}

/// Return true if the given MongoDB error is an E11000 unique-index violation.
fn is_duplicate_key_error(e: &mongodb::error::Error) -> bool {
    matches!(
        e.kind.as_ref(),
        mongodb::error::ErrorKind::Write(mongodb::error::WriteFailure::WriteError(we))
            if we.code == 11000
    )
}

/// Migrate existing user data to the new unified collections.
/// Idempotent: uses source + source_id to skip already-migrated records.
pub async fn migrate_to_unified_collections(
    db: &Database,
    keys: &crate::crypto::aes::EncryptionKeys,
) -> Result<(), Box<dyn std::error::Error>> {
    cleanup_duplicate_migration_services(db).await?;
    migrate_provider_tokens(db, keys).await?;
    migrate_service_connections(db, keys).await?;
    migrate_node_service_bindings(db).await?;
    Ok(())
}

/// Remove UserService records that were created by the slug-suffix migration path
/// (e.g., "api-lark-2") when the base slug already had an active record for the
/// same user + catalog_service_id. Only targets suffixed migration artifacts, not
/// legitimate multi-key setups where a user intentionally has two connections to
/// the same provider.
async fn cleanup_duplicate_migration_services(
    db: &Database,
) -> Result<(), Box<dyn std::error::Error>> {
    use crate::services::service_history::{collection, context, transaction};

    // Find active migration-sourced UserService records with suffixed slugs
    // (the "-N" pattern produced by the slug collision resolver).
    let migration_services: Vec<UserService> =
        crate::services::service_history::collection::<UserService>(db, USER_SERVICES)
            .find(doc! {
                "is_active": true,
                "source": { "$regex": "^migration_" },
                "catalog_service_id": { "$ne": null },
            })
            .await?
            .try_collect()
            .await?;

    let mut cleaned = 0u64;
    for svc in &migration_services {
        let csid = match &svc.catalog_service_id {
            Some(id) => id,
            None => continue,
        };

        // Only target slugs that look like migration suffixes (e.g., "api-lark-2").
        // Extract the base slug by stripping a trailing "-N" where N is 2..=100.
        let base_slug = match svc.slug.rfind('-') {
            Some(pos) => {
                let suffix = &svc.slug[pos + 1..];
                match suffix.parse::<u32>() {
                    Ok(n) if (2..=100).contains(&n) => &svc.slug[..pos],
                    _ => continue, // Not a migration suffix
                }
            }
            None => continue, // No hyphen, not a suffixed slug
        };

        let deleted = context::scope(
            context::system("duplicate_migration_cleanup"),
            transaction::run(db, async |session| {
                let services = collection::<UserService>(db, USER_SERVICES);
                // Recheck eligibility and read current backing references in the
                // deletion snapshot. A changed candidate can wait for the next run.
                let Some(current) = services
                    .find_one(doc! {
                        "_id": &svc.id,
                        "user_id": &svc.user_id,
                        "slug": &svc.slug,
                        "source": &svc.source,
                        "catalog_service_id": csid,
                        "is_active": true,
                    })
                    .session(&mut *session)
                    .await?
                else {
                    return Ok(false);
                };
                let base_exists = services
                    .find_one(doc! {
                        "user_id": &current.user_id,
                        "slug": base_slug,
                        "catalog_service_id": csid,
                        "is_active": true,
                    })
                    .session(&mut *session)
                    .await?
                    .is_some();
                if !base_exists {
                    return Ok(false);
                }

                // Keep the references and their cleanup atomic: a restart must
                // never find the service gone with its backing rows left behind.
                services
                    .delete_one(doc! { "_id": &current.id })
                    .session(&mut *session)
                    .await?;
                collection::<UserEndpoint>(db, USER_ENDPOINTS)
                    .delete_one(doc! { "_id": &current.endpoint_id })
                    .session(&mut *session)
                    .await?;
                if let Some(ref ak_id) = current.api_key_id {
                    collection::<UserApiKey>(db, USER_API_KEYS)
                        .delete_one(doc! { "_id": ak_id })
                        .session(&mut *session)
                        .await?;
                }
                Ok(true)
            }),
        )
        .await?;
        if !deleted {
            continue;
        }

        tracing::info!(
            user_id = %svc.user_id,
            slug = %svc.slug,
            base_slug = %base_slug,
            service_id = %svc.id,
            catalog_service_id = %csid,
            "Cleaned up suffixed migration duplicate"
        );
        cleaned += 1;
    }

    if cleaned > 0 {
        tracing::info!(count = cleaned, "Cleaned up duplicate migration services");
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct InheritedIdentityFields {
    identity_propagation_mode: String,
    identity_include_user_id: bool,
    identity_include_email: bool,
    identity_include_name: bool,
    identity_jwt_audience: Option<String>,
    forward_access_token: bool,
    inject_delegation_token: bool,
    delegation_token_scope: String,
}

fn inherited_identity_fields(service: Option<&DownstreamService>) -> InheritedIdentityFields {
    match service {
        Some(service) => InheritedIdentityFields {
            identity_propagation_mode: service.identity_propagation_mode.clone(),
            identity_include_user_id: service.identity_include_user_id,
            identity_include_email: service.identity_include_email,
            identity_include_name: service.identity_include_name,
            identity_jwt_audience: service.identity_jwt_audience.clone(),
            forward_access_token: service.forward_access_token,
            inject_delegation_token: service.inject_delegation_token,
            delegation_token_scope: service.delegation_token_scope.clone(),
        },
        None => InheritedIdentityFields {
            identity_propagation_mode: "none".to_string(),
            identity_include_user_id: false,
            identity_include_email: false,
            identity_include_name: false,
            identity_jwt_audience: None,
            forward_access_token: false,
            inject_delegation_token: false,
            delegation_token_scope: "llm:proxy".to_string(),
        },
    }
}

fn resolve_available_slug_from_existing(
    base_slug: &str,
    active_slugs: &HashSet<String>,
) -> Option<String> {
    if !active_slugs.contains(base_slug) {
        return Some(base_slug.to_string());
    }

    for n in 2..=100 {
        let candidate = format!("{base_slug}-{n}");
        if !active_slugs.contains(&candidate) {
            return Some(candidate);
        }
    }

    None
}

async fn resolve_migration_user_service_slug(
    db: &Database,
    user_id: &str,
    base_slug: &str,
) -> Result<Option<String>, mongodb::error::Error> {
    let mut candidate_slugs = HashSet::new();
    candidate_slugs.insert(base_slug.to_string());
    for n in 2..=100 {
        candidate_slugs.insert(format!("{base_slug}-{n}"));
    }

    let slug_values: Vec<bson::Bson> = candidate_slugs
        .iter()
        .cloned()
        .map(bson::Bson::String)
        .collect();
    let existing: Vec<Document> =
        crate::services::service_history::collection::<Document>(db, USER_SERVICES)
            .find(doc! {
                "user_id": user_id,
                "is_active": true,
                "slug": { "$in": slug_values },
            })
            .await?
            .try_collect()
            .await?;

    let existing_slugs: HashSet<String> = existing
        .into_iter()
        .filter_map(|doc| doc.get_str("slug").ok().map(str::to_owned))
        .collect();

    Ok(resolve_available_slug_from_existing(
        base_slug,
        &existing_slugs,
    ))
}

fn migration_binding_order(a: &NodeServiceBinding, b: &NodeServiceBinding) -> std::cmp::Ordering {
    a.priority.cmp(&b.priority).then_with(|| a.id.cmp(&b.id))
}

async fn primary_migration_binding(
    db: &Database,
    session: &mut mongodb::ClientSession,
    owner: &str,
    catalog: &str,
) -> mongodb::error::Result<Option<NodeServiceBinding>> {
    let mut bindings = db
        .collection::<NodeServiceBinding>(NODE_SERVICE_BINDINGS)
        .find(doc! {"user_id": owner, "service_id": catalog, "is_active": true})
        .session(&mut *session)
        .await?;
    let mut primary = None;
    while let Some(binding) = bindings.next(session).await.transpose()? {
        // Deserialize first: bindings predating the priority field have priority zero.
        if primary
            .as_ref()
            .is_none_or(|p| migration_binding_order(&binding, p).is_lt())
        {
            primary = Some(binding);
        }
    }
    Ok(primary)
}

async fn insert_migrated_connection(
    db: &Database,
    session: &mut crate::services::service_history::transaction::Transaction,
    mut connection: UserService,
) -> mongodb::error::Result<()> {
    if let Some(catalog) = &connection.catalog_service_id
        && let Some(primary) =
            primary_migration_binding(db, session, &connection.user_id, catalog).await?
    {
        connection.node_id = Some(primary.node_id);
        connection.node_priority = primary.priority;
    }
    crate::services::service_history::collection::<UserService>(db, USER_SERVICES)
        .insert_one(&connection)
        .session(session)
        .await?;
    Ok(())
}

/// Migrate UserProviderTokens to the unified UserEndpoint + UserApiKey + UserService model.
pub(crate) async fn migrate_provider_tokens(
    db: &Database,
    keys: &crate::crypto::aes::EncryptionKeys,
) -> Result<(), Box<dyn std::error::Error>> {
    // Keyset pages bound memory and make every source a fresh raw snapshot.
    let mut after: Option<String> = None;
    let mut migrated = 0u64;
    loop {
        let filter = after
            .as_ref()
            .map_or_else(|| doc! {}, |after| doc! {"_id":{"$gt":after}});
        let page: Vec<Document> = db
            .collection::<Document>(USER_PROVIDER_TOKENS)
            .find(filter)
            .sort(doc! {"_id":1})
            .limit(32)
            .await?
            .try_collect()
            .await?;
        if page.is_empty() {
            break;
        }
        after = page
            .last()
            .and_then(|row| row.get_str("_id").ok())
            .map(str::to_owned);
        for raw_token in &page {
            let token: UserProviderToken =
                bson::from_document(raw_token.clone()).map_err(|_| {
                    crate::errors::AppError::Internal("Invalid provider credential storage".into())
                })?;
            let token = &token;
            if matches!(
                token.status.as_str(),
                "revoked" | "failed" | "refresh_failed"
            ) {
                continue;
            }
            // Check idempotency: skip if already migrated. Both collections are
            // checked because `cleanup_duplicate_migration_services` can delete a
            // sibling `user_api_keys` row while leaving the matching
            // `user_services` row in place, leaving stale state that would
            // otherwise re-trigger the insert and hit the unique index.
            let existing_api_key =
                crate::services::service_history::collection::<UserApiKey>(db, USER_API_KEYS)
                    .find_one(doc! {
                        "source": "migration_provider_token",
                        "source_id": &token.id,
                    })
                    .await?;
            if existing_api_key.is_some() {
                continue;
            }
            let existing_service =
                crate::services::service_history::collection::<UserService>(db, USER_SERVICES)
                    .find_one(doc! {
                        "source": "migration_provider_token",
                        "source_id": &token.id,
                    })
                    .await?;
            if existing_service.is_some() {
                continue;
            }

            // Load ProviderConfig for name
            let provider = db
                .collection::<ProviderConfig>(PROVIDER_CONFIGS)
                .find_one(doc! { "_id": &token.provider_config_id })
                .await?;

            // Legacy Google tokens have no product identity. Only the original
            // api-google service is a valid migration target, regardless of the
            // insertion order of products sharing its provider. If it is absent,
            // leave the token alone until that legacy target becomes available.
            let mut service_filter = doc! {
                "provider_config_id": &token.provider_config_id, "is_active": true,
            };
            let legacy_google = provider.as_ref().is_some_and(|p| p.slug == "google");
            if legacy_google {
                service_filter.insert("slug", "api-google");
            }
            let service = db
                .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
                .find_one(service_filter)
                .await?;
            if (legacy_google && service.is_none())
                || service.as_ref().is_some_and(|service| {
                    crate::services::google_workspace::GoogleProduct::from_slug(&service.slug)
                        .is_some()
                })
            {
                // Also reject product rows when the provider is missing or renamed.
                continue;
            }

            let provider_name = provider
                .as_ref()
                .map(|p| p.name.clone())
                .unwrap_or_else(|| "Unknown Provider".to_string());
            let provider_slug = provider
                .as_ref()
                .map(|p| p.slug.clone())
                .unwrap_or_else(|| format!("provider-{}", token.provider_config_id));

            let now = Utc::now();
            let endpoint_id = uuid::Uuid::new_v4().to_string();
            let api_key_id = uuid::Uuid::new_v4().to_string();
            let service_id = uuid::Uuid::new_v4().to_string();

            // Determine endpoint URL and catalog info
            let (endpoint_url, catalog_service_id, slug, auth_method, auth_key_name) =
                if let Some(ref svc) = service {
                    let url = token
                        .gateway_url
                        .as_deref()
                        .filter(|u| !u.is_empty())
                        .unwrap_or(&svc.base_url);
                    (
                        url.to_string(),
                        Some(svc.id.clone()),
                        svc.slug.clone(),
                        svc.auth_method.clone(),
                        svc.auth_key_name.clone(),
                    )
                } else {
                    let url = token
                        .gateway_url
                        .as_deref()
                        .filter(|u| !u.is_empty())
                        .unwrap_or("https://placeholder.invalid");
                    (
                        url.to_string(),
                        None,
                        provider_slug,
                        "bearer".to_string(),
                        "Authorization".to_string(),
                    )
                };

            // Skip if a UserService already exists for this user + catalog service
            // (e.g., created by an earlier token for the same provider)
            if let Some(ref csid) = catalog_service_id {
                let already_has_service =
                    crate::services::service_history::collection::<UserService>(db, USER_SERVICES)
                        .find_one(doc! {
                            "user_id": &token.user_id,
                            "catalog_service_id": csid,
                            "is_active": true,
                        })
                        .await?;
                if already_has_service.is_some() {
                    continue;
                }
            }

            let base_slug = slug;
            let slug = match resolve_migration_user_service_slug(db, &token.user_id, &base_slug)
                .await
            {
                Ok(Some(s)) => s,
                Ok(None) => {
                    tracing::warn!(
                        user_id = %token.user_id,
                        source_id = %token.id,
                        base_slug = %base_slug,
                        "Skipping provider token migration: active user service slug space exhausted"
                    );
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            if slug != base_slug {
                tracing::info!(
                    user_id = %token.user_id,
                    source_id = %token.id,
                    original_slug = %base_slug,
                    resolved_slug = %slug,
                    "Provider token migration resolved active user service slug collision"
                );
            }

            // Create UserEndpoint
            let endpoint = UserEndpoint {
                id: endpoint_id.clone(),
                user_id: token.user_id.clone(),
                label: provider_name.clone(),
                url: endpoint_url,
                catalog_service_id: catalog_service_id.clone(),
                openapi_spec_url: None,
                recommended_skills: None,
                created_at: now,
                updated_at: now,
            };
            // Only the app owner actually recorded on the token can supply BYO
            // material. An unrelated same-owner Custom App must not change lineage.
            let raw_creds = if let Some(owner) = token.credential_user_id.as_deref() {
                db.collection::<Document>(USER_PROVIDER_CREDENTIALS)
                    .find_one(doc! {"user_id":owner,"provider_config_id":&token.provider_config_id})
                    .await?
            } else {
                None
            };
            if token.credential_user_id.is_some() && raw_creds.is_none() {
                continue;
            }
            let user_creds: Option<UserProviderCredentials> = raw_creds
                .as_ref()
                .map(|row| bson::from_document(row.clone()))
                .transpose()
                .map_err(|_| {
                    crate::errors::AppError::Internal("Invalid OAuth app credential storage".into())
                })?;

            // Authenticate each producer field and bind it to the reserved target.
            use crate::services::credential_record_service::{self as records, CredentialRecord};
            let mut versions = Default::default();
            let credential_encrypted = records::rebind_optional(
                keys,
                &CredentialRecord::token(token),
                "api_key_encrypted",
                token.api_key_encrypted.as_deref(),
                records::FieldDestination {
                    collection: USER_API_KEYS,
                    record_id: &api_key_id,
                    owner_id: &token.user_id,
                    field: "credential_encrypted",
                },
                &mut versions,
            )
            .await?;
            let access_token_encrypted = records::rebind_optional(
                keys,
                &CredentialRecord::token(token),
                "access_token_encrypted",
                token.access_token_encrypted.as_deref(),
                records::FieldDestination {
                    collection: USER_API_KEYS,
                    record_id: &api_key_id,
                    owner_id: &token.user_id,
                    field: "access_token_encrypted",
                },
                &mut versions,
            )
            .await?;
            let refresh_token_encrypted = records::rebind_optional(
                keys,
                &CredentialRecord::token(token),
                "refresh_token_encrypted",
                token.refresh_token_encrypted.as_deref(),
                records::FieldDestination {
                    collection: USER_API_KEYS,
                    record_id: &api_key_id,
                    owner_id: &token.user_id,
                    field: "refresh_token_encrypted",
                },
                &mut versions,
            )
            .await?;
            let user_oauth_client_id_encrypted = match &user_creds {
                Some(source) => {
                    records::rebind_optional(
                        keys,
                        &CredentialRecord::user_credentials(source),
                        "client_id_encrypted",
                        source.client_id_encrypted.as_deref(),
                        records::FieldDestination {
                            collection: USER_API_KEYS,
                            record_id: &api_key_id,
                            owner_id: &token.user_id,
                            field: "user_oauth_client_id_encrypted",
                        },
                        &mut versions,
                    )
                    .await?
                }
                None => None,
            };
            let user_oauth_client_secret_encrypted = match &user_creds {
                Some(source) => {
                    records::rebind_optional(
                        keys,
                        &CredentialRecord::user_credentials(source),
                        "client_secret_encrypted",
                        source.client_secret_encrypted.as_deref(),
                        records::FieldDestination {
                            collection: USER_API_KEYS,
                            record_id: &api_key_id,
                            owner_id: &token.user_id,
                            field: "user_oauth_client_secret_encrypted",
                        },
                        &mut versions,
                    )
                    .await?
                }
                None => None,
            };
            // Create UserApiKey -- clean up endpoint on failure
            let api_key = UserApiKey {
                secret_context_versions: versions,
                oauth_app_observation: (token.token_type == "oauth2").then(|| {
                    crate::services::oauth_app_source::OAuthAppSource::from_credential_owner(
                        token.credential_user_id.as_deref(),
                    )
                    .observation(1)
                }),
                credential_source: None,
                id: api_key_id.clone(),
                user_id: token.user_id.clone(),
                label: token.label.clone().unwrap_or(provider_name),
                credential_type: token.token_type.clone(),
                credential_encrypted,
                access_token_encrypted,
                refresh_token_encrypted,
                token_scopes: token.token_scopes.clone(),
                expires_at: token.expires_at,
                provider_config_id: Some(token.provider_config_id.clone()),
                connection_id: token.connection_id.clone(),
                oauth_attempt_nonce: None,
                user_oauth_client_id_encrypted,
                user_oauth_client_secret_encrypted,
                status: token.status.clone(),
                last_used_at: token.last_used_at,
                last_authorized_at: None,
                error_message: token.error_message.clone(),
                source: Some("migration_provider_token".to_string()),
                source_id: Some(token.id.clone()),
                created_at: now,
                updated_at: now,
                credential_epoch: 1,
            };
            // Create UserService -- clean up endpoint + api_key on failure
            let inherited_identity = inherited_identity_fields(service.as_ref());
            let service_type = service
                .as_ref()
                .map(|svc| svc.service_type.clone())
                .unwrap_or_else(|| "http".to_string());
            let ssh_auth_mode = service
                .as_ref()
                .filter(|svc| svc.service_type == "ssh")
                .and_then(|svc| svc.ssh_config.as_ref().map(|ssh| ssh.ssh_auth_mode))
                .unwrap_or(SshAuthMode::ProxyOnly);
            let user_service = UserService {
                deleted_at: None,
                created_by: None,
                last_change: None,
                id: service_id,
                user_id: token.user_id.clone(),
                slug,
                endpoint_id: endpoint_id.clone(),
                api_key_id: Some(api_key_id.clone()),
                credential_binding: None,
                auth_method,
                auth_key_name,
                catalog_service_id,
                icon_url: None,
                node_id: None,
                node_priority: 0,
                service_type,
                ssh_auth_mode,
                admin_only: false,
                ssh_node_keys_stale: false,
                identity_propagation_mode: inherited_identity.identity_propagation_mode,
                identity_include_user_id: inherited_identity.identity_include_user_id,
                identity_include_email: inherited_identity.identity_include_email,
                identity_include_name: inherited_identity.identity_include_name,
                identity_jwt_audience: inherited_identity.identity_jwt_audience,
                forward_access_token: inherited_identity.forward_access_token,
                inject_delegation_token: inherited_identity.inject_delegation_token,
                delegation_token_scope: inherited_identity.delegation_token_scope,
                custom_user_agent: None,
                default_request_headers: None,
                ws_frame_injections: service
                    .as_ref()
                    .map(|svc| svc.ws_frame_injections.clone())
                    .unwrap_or_default(),
                is_active: true,
                source: Some("migration_provider_token".to_string()),
                source_id: Some(token.id.clone()),
                source_app_id: None,
                created_at: now,
                updated_at: now,
                state_version: 1,
                rotation_predecessor_id: None,
                credential_verification: None,
            };
            let transaction_db = db.clone();
            let source_filter = records::exact_source_filter(USER_PROVIDER_TOKENS, raw_token)?;
            let source_id = token.id.clone();
            let token = token.clone();
            let db = db.clone();
            let committed = crate::services::service_history::transaction::run_send(&transaction_db, &keys, move |session, _keys| {
            let db = db.clone();
            let source_filter = source_filter.clone();
            let token = token.clone();
            let raw_creds = raw_creds.clone();
            let endpoint = endpoint.clone();
            let api_key = api_key.clone();
            let user_service = user_service.clone();
            Box::pin(async move {
            let operation:crate::errors::AppResult<bool> = async {
                let source=db.collection::<Document>(USER_PROVIDER_TOKENS).update_one(
                    source_filter,
                    doc! {"$inc":{"credential_copy_fence":1_i64}},
                ).session(&mut **session).await?;
                if source.matched_count != 1 { return Ok(false) }
                crate::services::erasure_admission::credential_change_in_session(&db, &token.user_id, session).await?;
                if let Some(raw) = &raw_creds {
                    let source = db.collection::<Document>(USER_PROVIDER_CREDENTIALS).update_one(
                        records::exact_source_filter(USER_PROVIDER_CREDENTIALS, raw)?,
                        doc! {"$inc":{"credential_copy_fence":1_i64}},
                    ).session(&mut **session).await?;
                    if source.matched_count != 1 {
                        return Err(crate::errors::AppError::Conflict("OAuth app credentials changed during migration".into()));
                    }
                    let owner=raw.get_str("user_id").map_err(|_|crate::errors::AppError::Internal("Invalid OAuth app owner".into()))?;
                    if owner != token.user_id {
                        crate::services::erasure_admission::credential_change_in_session(&db, owner, session).await?;
                    }
                }
                // Recheck reuse in the source-fenced transaction. No partial
                // endpoint/key is published, and rollback needs no cleanup writes.
                let keys_collection=crate::services::service_history::collection::<UserApiKey>(&db,USER_API_KEYS);
                let services=crate::services::service_history::collection::<UserService>(&db,USER_SERVICES);
                if keys_collection.find_one(doc! {"source":"migration_provider_token","source_id":&token.id}).session(&mut *session).await?.is_some()
                    || services.find_one(doc! {"source":"migration_provider_token","source_id":&token.id}).session(&mut *session).await?.is_some() {return Ok(false)}
                if let Some(catalog) = &user_service.catalog_service_id
                    && services.find_one(doc! {"user_id":&token.user_id,"catalog_service_id":catalog,"is_active":true}).session(&mut *session).await?.is_some() { return Ok(false) }
                crate::services::service_history::collection::<UserEndpoint>(&db, USER_ENDPOINTS)
                    .insert_one(&endpoint).session(&mut *session).await?;
                keys_collection.insert_one(&api_key).session(&mut *session).await?;
                insert_migrated_connection(&db, session, user_service).await?;
                Ok(true)
            }.await;
            crate::services::api_key_mutation_service::transaction_result(operation)
            })
        }).await;
            match committed {
                Ok(false) => continue,
                Ok(true) => {}
                Err(error) if is_duplicate_key_error(&error) => continue,
                Err(error) => {
                    match crate::services::api_key_mutation_service::map_transaction_error(error) {
                        crate::errors::AppError::Conflict(_) => {
                            tracing::info!(source_id = %source_id, reason = "owner_or_source_changed",
                                "Provider token migration skipped an ineligible source generation");
                            continue;
                        }
                        error => return Err(error.into()),
                    }
                }
            }

            migrated += 1;
        }
    }

    if migrated > 0 {
        tracing::info!(
            count = migrated,
            "Migrated provider tokens to unified collections"
        );
    }
    Ok(())
}

/// Migrate UserServiceConnections to the unified model.
pub(crate) async fn migrate_service_connections(
    db: &Database,
    keys: &crate::crypto::aes::EncryptionKeys,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut after: Option<String> = None;
    let mut migrated = 0u64;
    loop {
        let mut filter = doc! {"is_active":true};
        if let Some(id) = &after {
            filter.insert("_id", doc! {"$gt":id});
        }
        let sources: Vec<Document> = db
            .collection::<Document>(USER_SERVICE_CONNECTIONS)
            .find(filter)
            .sort(doc! {"_id":1})
            .limit(64)
            .await?
            .try_collect()
            .await?;
        if sources.is_empty() {
            break;
        }
        for source in sources {
            let source_id = source
                .get_str("_id")
                .map_err(|_| {
                    crate::errors::AppError::Internal(
                        "Invalid connection migration identity".into(),
                    )
                })?
                .to_owned();
            after = Some(source_id.clone());
            let conn: UserServiceConnection =
                bson::from_document(source.clone()).map_err(|_| {
                    crate::errors::AppError::Internal("Invalid connection migration source".into())
                })?;
            // Check idempotency. Both collections are checked because
            // `cleanup_duplicate_migration_services` can delete a sibling
            // `user_api_keys` row while leaving the matching `user_services` row
            // in place, leaving stale state that would otherwise re-trigger the
            // insert and hit the unique index.
            let existing_api_key =
                crate::services::service_history::collection::<UserApiKey>(db, USER_API_KEYS)
                    .find_one(doc! {
                        "source": "migration_connection",
                        "source_id": &conn.id,
                    })
                    .await?;
            if existing_api_key.is_some() {
                continue;
            }
            let existing_service =
                crate::services::service_history::collection::<UserService>(db, USER_SERVICES)
                    .find_one(doc! {
                        "source": "migration_connection",
                        "source_id": &conn.id,
                    })
                    .await?;
            if existing_service.is_some() {
                continue;
            }

            // Load the downstream service
            let raw_service = match db
                .collection::<Document>(DOWNSTREAM_SERVICES)
                .find_one(doc! { "_id": &conn.service_id })
                .await?
            {
                Some(s) => s,
                None => {
                    tracing::warn!(
                        conn_id = %conn.id,
                        service_id = %conn.service_id,
                        "Skipping connection migration: downstream service not found"
                    );
                    continue;
                }
            };

            let service: DownstreamService =
                bson::from_document(raw_service.clone()).map_err(|_| {
                    crate::errors::AppError::Internal("Invalid connection catalog source".into())
                })?;

            // Check if already migrated via provider token path
            let already_has_service =
                crate::services::service_history::collection::<UserService>(db, USER_SERVICES)
                    .find_one(doc! {
                        "user_id": &conn.user_id,
                        "catalog_service_id": &service.id,
                        "is_active": true,
                    })
                    .await?;
            if already_has_service.is_some() {
                continue;
            }

            let slug = match resolve_migration_user_service_slug(db, &conn.user_id, &service.slug)
                .await
            {
                Ok(Some(s)) => s,
                Ok(None) => {
                    tracing::warn!(
                        user_id = %conn.user_id,
                        source_id = %conn.id,
                        base_slug = %service.slug,
                        "Skipping service connection migration: active user service slug space exhausted"
                    );
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            if slug != service.slug {
                tracing::info!(
                    user_id = %conn.user_id,
                    source_id = %conn.id,
                    original_slug = %service.slug,
                    resolved_slug = %slug,
                    "Service connection migration resolved active user service slug collision"
                );
            }

            let now = Utc::now();
            let endpoint_id = uuid::Uuid::new_v4().to_string();
            let api_key_id = uuid::Uuid::new_v4().to_string();
            let service_id = uuid::Uuid::new_v4().to_string();

            // Create UserEndpoint
            let endpoint = UserEndpoint {
                id: endpoint_id.clone(),
                user_id: conn.user_id.clone(),
                label: service.name.clone(),
                url: service.base_url.clone(),
                catalog_service_id: Some(service.id.clone()),
                openapi_spec_url: service.openapi_spec_url.clone(),
                recommended_skills: None,
                created_at: now,
                updated_at: now,
            };

            // Create UserApiKey -- clean up endpoint on failure
            let cred_type = conn
                .credential_type
                .clone()
                .or_else(|| service.auth_type.clone())
                .unwrap_or_else(|| "api_key".to_string());
            let mut versions = std::collections::BTreeMap::new();
            let credential_encrypted = if conn.credential_encrypted.is_some() {
                let plaintext =
                    crate::services::connection_record_service::text(keys, &conn).await?;
                let ciphertext = crate::services::credential_record_service::encrypt(
                    keys,
                    USER_API_KEYS,
                    &api_key_id,
                    &conn.user_id,
                    "credential_encrypted",
                    plaintext.as_bytes(),
                )
                .await?;
                crate::services::credential_record_service::mark_version(
                    &mut versions,
                    keys,
                    "credential_encrypted",
                );
                Some(ciphertext)
            } else {
                None
            };
            let api_key = UserApiKey {
                secret_context_versions: versions,
                oauth_app_observation: None,
                credential_source: None,
                id: api_key_id.clone(),
                user_id: conn.user_id.clone(),
                label: conn
                    .credential_label
                    .clone()
                    .unwrap_or_else(|| service.name.clone()),
                credential_type: cred_type,
                credential_encrypted,
                access_token_encrypted: None,
                refresh_token_encrypted: None,
                token_scopes: None,
                expires_at: None,
                provider_config_id: None,
                connection_id: None,
                oauth_attempt_nonce: None,
                user_oauth_client_id_encrypted: None,
                user_oauth_client_secret_encrypted: None,
                status: "active".to_string(),
                last_used_at: None,
                last_authorized_at: None,
                error_message: None,
                source: Some("migration_connection".to_string()),
                source_id: Some(conn.id.clone()),
                created_at: now,
                updated_at: now,
                credential_epoch: 1,
            };
            let inherited_identity = inherited_identity_fields(Some(&service));
            let user_service = UserService {
                deleted_at: None,
                created_by: None,
                last_change: None,
                id: service_id,
                user_id: conn.user_id.clone(),
                slug,
                endpoint_id: endpoint_id.clone(),
                api_key_id: Some(api_key_id.clone()),
                credential_binding: None,
                auth_method: service.auth_method.clone(),
                auth_key_name: service.auth_key_name.clone(),
                catalog_service_id: Some(service.id.clone()),
                icon_url: None,
                node_id: None,
                node_priority: 0,
                service_type: service.service_type.clone(),
                ssh_auth_mode: if service.service_type == "ssh" {
                    service
                        .ssh_config
                        .as_ref()
                        .map(|ssh| ssh.ssh_auth_mode)
                        .unwrap_or(SshAuthMode::ProxyOnly)
                } else {
                    SshAuthMode::ProxyOnly
                },
                admin_only: false,
                ssh_node_keys_stale: false,
                identity_propagation_mode: inherited_identity.identity_propagation_mode,
                identity_include_user_id: inherited_identity.identity_include_user_id,
                identity_include_email: inherited_identity.identity_include_email,
                identity_include_name: inherited_identity.identity_include_name,
                identity_jwt_audience: inherited_identity.identity_jwt_audience,
                forward_access_token: inherited_identity.forward_access_token,
                inject_delegation_token: inherited_identity.inject_delegation_token,
                delegation_token_scope: inherited_identity.delegation_token_scope,
                custom_user_agent: None,
                default_request_headers: None,
                ws_frame_injections: service.ws_frame_injections.clone(),
                is_active: true,
                source: Some("migration_connection".to_string()),
                source_id: Some(conn.id.clone()),
                source_app_id: None,
                created_at: now,
                updated_at: now,
                state_version: 1,
                rotation_predecessor_id: None,
                credential_verification: None,
            };
            let transaction_db = crate::services::transaction_service::durable_database(db);
            let db = transaction_db.clone();
            let committed=crate::services::service_history::transaction::run_send(&transaction_db,&keys,move |session,_keys| {
            let db=db.clone();let source=source.clone();let raw_service=raw_service.clone();
            let conn=conn.clone();let endpoint=endpoint.clone();let api_key=api_key.clone();let user_service=user_service.clone();
            Box::pin(async move {
                let operation:crate::errors::AppResult<bool>=async {
                    let changed=db.collection::<Document>(USER_SERVICE_CONNECTIONS).update_one(
                        crate::services::record_storage::exact_document_predicate(&source),doc!{"$inc":{"credential_copy_fence":1_i64}}).session(&mut **session).await?;
                    if changed.matched_count!=1 {return Ok(false);}
                    let changed=db.collection::<Document>(DOWNSTREAM_SERVICES).update_one(
                        crate::services::record_storage::exact_document_predicate(&raw_service),doc!{"$inc":{"credential_copy_fence":1_i64}}).session(&mut **session).await?;
                    if changed.matched_count!=1 {return Err(crate::errors::AppError::Conflict("Connection catalog source changed during migration".into()));}
                    crate::services::erasure_admission::credential_change_in_session(&db,&conn.user_id,session).await?;
                    let keys=crate::services::service_history::collection::<UserApiKey>(&db,USER_API_KEYS);
                    let services=crate::services::service_history::collection::<UserService>(&db,USER_SERVICES);
                    if keys.find_one(doc!{"source":"migration_connection","source_id":&conn.id}).session(&mut *session).await?.is_some()
                        || services.find_one(doc!{"source":"migration_connection","source_id":&conn.id}).session(&mut *session).await?.is_some()
                        || services.find_one(doc!{"user_id":&conn.user_id,"catalog_service_id":&conn.service_id,"is_active":true}).session(&mut *session).await?.is_some(){return Ok(false);}
                    crate::services::service_history::collection::<UserEndpoint>(&db,USER_ENDPOINTS).insert_one(&endpoint).session(&mut *session).await?;
                    keys.insert_one(&api_key).session(&mut *session).await?;
                    insert_migrated_connection(&db, session, user_service).await?;
                    Ok(true)
                }.await;
                crate::services::api_key_mutation_service::transaction_result(operation)
            })
        }).await;
            match committed {
                Ok(true) => migrated += 1,
                Ok(false) => {}
                Err(error) if is_duplicate_key_error(&error) => {}
                Err(error) => {
                    match crate::services::api_key_mutation_service::map_transaction_error(error) {
                        crate::errors::AppError::Conflict(_) => {
                            tracing::info!(source_id=%source_id,reason="owner_or_source_changed","Connection migration skipped an ineligible source generation")
                        }
                        error => return Err(error.into()),
                    }
                }
            }
        }
    }

    if migrated > 0 {
        tracing::info!(
            count = migrated,
            "Migrated service connections to unified collections"
        );
    }
    Ok(())
}

/// Import a legacy-only owner/catalog. Existing connections own their route, including a clear.
async fn migrate_node_service_bindings(db: &Database) -> Result<(), Box<dyn std::error::Error>> {
    use crate::services::service_history::{collection, context, transaction};

    let mut bindings: Vec<NodeServiceBinding> = db
        .collection::<NodeServiceBinding>(NODE_SERVICE_BINDINGS)
        .find(doc! { "is_active": true })
        .await?
        .try_collect()
        .await?;

    bindings.sort_unstable_by(migration_binding_order);
    let mut seen = HashSet::new();
    let mut created = 0u64;
    let services = collection::<Document>(db, USER_SERVICES);
    for binding in &bindings {
        if !seen.insert((&binding.user_id, &binding.service_id)) {
            continue;
        }
        let active_connection = doc! {
            "user_id": &binding.user_id, "catalog_service_id": &binding.service_id, "is_active": true,
        };
        let source = doc! { "source": "migration_node_binding", "source_id": &binding.id };
        if services
            .find_one(doc! { "$or": [active_connection.clone(), source.clone()] })
            .projection(doc! { "_id": 1 })
            .await?
            .is_some()
            || collection::<Document>(db, USER_API_KEYS)
                .find_one(source)
                .projection(doc! { "_id": 1 })
                .await?
                .is_some()
        {
            continue;
        }

        // Load DownstreamService for this binding
        let service = match db
            .collection::<DownstreamService>(DOWNSTREAM_SERVICES)
            .find_one(doc! { "_id": &binding.service_id })
            .await?
        {
            Some(s) => s,
            None => {
                tracing::warn!(
                    binding_id = %binding.id,
                    service_id = %binding.service_id,
                    "Skipping node binding migration: downstream service not found"
                );
                continue;
            }
        };

        let slug =
            match resolve_migration_user_service_slug(db, &binding.user_id, &service.slug).await {
                Ok(Some(s)) => s,
                Ok(None) => {
                    tracing::warn!(
                        user_id = %binding.user_id,
                        source_id = %binding.id,
                        base_slug = %service.slug,
                        "Skipping node binding migration: active user service slug space exhausted"
                    );
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
        if slug != service.slug {
            tracing::info!(
                user_id = %binding.user_id,
                source_id = %binding.id,
                original_slug = %service.slug,
                resolved_slug = %slug,
                "Node binding migration resolved active user service slug collision"
            );
        }

        let result = context::scope(
            context::system("node_binding_migration"),
            transaction::run(db, async |session| {
                let Some(primary) =
                    primary_migration_binding(db, session, &binding.user_id, &binding.service_id)
                        .await?
                else {
                    return Ok(false);
                };
                let source = doc! { "source": "migration_node_binding", "source_id": &primary.id };
                let keys = collection::<UserApiKey>(db, USER_API_KEYS);
                if keys
                    .find_one(source.clone())
                    .session(&mut *session)
                    .await?
                    .is_some()
                    || services
                        .find_one(doc! {"$or": [source, active_connection.clone()]})
                        .session(&mut *session)
                        .await?
                        .is_some()
                {
                    return Ok(false);
                }
                let (endpoint, api_key, user_service) =
                    node_binding_import_records(&primary, &service, &slug);
                collection::<UserEndpoint>(db, USER_ENDPOINTS)
                    .insert_one(&endpoint)
                    .session(&mut *session)
                    .await?;
                keys.insert_one(&api_key).session(&mut *session).await?;
                collection::<UserService>(db, USER_SERVICES)
                    .insert_one(&user_service)
                    .session(&mut *session)
                    .await?;
                Ok(true)
            }),
        )
        .await;
        match result {
            Ok(true) => created += 1,
            Ok(false) => {}
            Err(error)
                if is_duplicate_key_error(&error)
                    && services
                        .find_one(active_connection)
                        .projection(doc! {"_id": 1})
                        .await?
                        .is_some() => {}
            Err(error) => return Err(error.into()),
        }
    }
    if created > 0 {
        tracing::info!(
            created,
            "Migrated node service bindings to unified collections"
        );
    }
    Ok(())
}

fn node_binding_import_records(
    binding: &NodeServiceBinding,
    service: &DownstreamService,
    slug: &str,
) -> (UserEndpoint, UserApiKey, UserService) {
    let now = Utc::now();
    let endpoint_id = uuid::Uuid::new_v4().to_string();
    let api_key_id = uuid::Uuid::new_v4().to_string();
    let service_id = uuid::Uuid::new_v4().to_string();

    let is_ssh = service.service_type == "ssh";
    let ep_url = if is_ssh {
        service
            .ssh_config
            .as_ref()
            .map(|c| format!("ssh://{}:{}", c.host, c.port))
            .unwrap_or_default()
    } else {
        service.base_url.clone()
    };

    let credential_type = if is_ssh {
        "ssh_certificate".to_string()
    } else {
        "node_managed".to_string()
    };

    // Create UserEndpoint
    let endpoint = UserEndpoint {
        id: endpoint_id.clone(),
        user_id: binding.user_id.clone(),
        label: service.name.clone(),
        url: ep_url,
        catalog_service_id: Some(service.id.clone()),
        openapi_spec_url: service.openapi_spec_url.clone(),
        recommended_skills: None,
        created_at: now,
        updated_at: now,
    };
    // Create UserApiKey (placeholder -- node-managed or SSH certificate)
    let api_key = UserApiKey {
        secret_context_versions: Default::default(),
        oauth_app_observation: None,
        credential_source: None,
        id: api_key_id.clone(),
        user_id: binding.user_id.clone(),
        label: service.name.clone(),
        credential_type,
        credential_encrypted: None,
        access_token_encrypted: None,
        refresh_token_encrypted: None,
        token_scopes: None,
        expires_at: None,
        provider_config_id: None,
        connection_id: None,
        oauth_attempt_nonce: None,
        user_oauth_client_id_encrypted: None,
        user_oauth_client_secret_encrypted: None,
        status: "active".to_string(),
        last_used_at: None,
        last_authorized_at: None,
        error_message: None,
        source: Some("migration_node_binding".to_string()),
        source_id: Some(binding.id.clone()),
        created_at: now,
        updated_at: now,
        credential_epoch: 1,
    };
    // Create UserService with node routing
    let inherited_identity = inherited_identity_fields(Some(service));
    let user_service = UserService {
        deleted_at: None,
        created_by: None,
        last_change: None,
        id: service_id,
        user_id: binding.user_id.clone(),
        slug: slug.to_owned(),
        endpoint_id: endpoint_id.clone(),
        api_key_id: Some(api_key_id.clone()),
        credential_binding: None,
        auth_method: service.auth_method.clone(),
        auth_key_name: service.auth_key_name.clone(),
        catalog_service_id: Some(service.id.clone()),
        icon_url: None,
        node_id: Some(binding.node_id.clone()),
        node_priority: binding.priority,
        service_type: service.service_type.clone(),
        ssh_auth_mode: if service.service_type == "ssh" {
            service
                .ssh_config
                .as_ref()
                .map(|ssh| ssh.ssh_auth_mode)
                .unwrap_or(SshAuthMode::ProxyOnly)
        } else {
            SshAuthMode::ProxyOnly
        },
        admin_only: false,
        ssh_node_keys_stale: false,
        identity_propagation_mode: inherited_identity.identity_propagation_mode,
        identity_include_user_id: inherited_identity.identity_include_user_id,
        identity_include_email: inherited_identity.identity_include_email,
        identity_include_name: inherited_identity.identity_include_name,
        identity_jwt_audience: inherited_identity.identity_jwt_audience,
        forward_access_token: inherited_identity.forward_access_token,
        inject_delegation_token: inherited_identity.inject_delegation_token,
        delegation_token_scope: inherited_identity.delegation_token_scope,
        custom_user_agent: None,
        default_request_headers: None,
        ws_frame_injections: service.ws_frame_injections.clone(),
        is_active: true,
        source: Some("migration_node_binding".to_string()),
        source_id: Some(binding.id.clone()),
        source_app_id: None,
        created_at: now,
        updated_at: now,
        state_version: 1,
        rotation_predecessor_id: None,
        credential_verification: None,
    };
    (endpoint, api_key, user_service)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn feature_flag_indexes_upgrade_legacy_rows_and_allow_distinct_definitions() {
        let db = crate::test_utils::connect_test_database("flag_index_upgrade")
            .await
            .expect("test database");
        let overrides =
            db.collection::<Document>(crate::models::feature_flag_override::COLLECTION_NAME);
        let metadata =
            db.collection::<Document>(crate::models::feature_flag_metadata::COLLECTION_NAME);
        for (collection, keys) in [
            (
                &overrides,
                doc! { "org_user_id": 1, "flag_key": 1, "target_kind": 1, "target_key": 1 },
            ),
            (&metadata, doc! { "flag_key": 1 }),
        ] {
            collection
                .create_index(
                    IndexModel::builder()
                        .keys(keys)
                        .options(IndexOptions::builder().unique(true).build())
                        .build(),
                )
                .await
                .unwrap();
        }
        let legacy_override = doc! { "flag_key": "example_ui", "target_kind": "global" };
        let legacy_metadata = doc! { "flag_key": "example_ui", "description": "Legacy metadata" };
        overrides.insert_one(legacy_override.clone()).await.unwrap();
        metadata.insert_one(legacy_metadata.clone()).await.unwrap();
        ensure_feature_flag_indexes(&db).await.unwrap();
        ensure_feature_flag_indexes(&db).await.unwrap();

        for (collection, legacy) in [(&overrides, legacy_override), (&metadata, legacy_metadata)] {
            let indexes: Vec<_> = collection
                .list_indexes()
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap();
            assert!(indexes.iter().all(|index| {
                index
                    .options
                    .as_ref()
                    .and_then(|options| options.name.as_deref())
                    != Some(if collection.name() == overrides.name() {
                        "org_user_id_1_flag_key_1_target_kind_1_target_key_1"
                    } else {
                        "flag_key_1"
                    })
            }));
            let mut runtime = legacy.clone();
            runtime.insert("definition_id", "runtime-id");
            collection.insert_one(runtime.clone()).await.unwrap();
            assert!(
                collection.insert_one(runtime).await.is_err(),
                "same definition must remain unique"
            );
            let mut builtin = legacy;
            builtin.insert("definition_id", bson::Bson::Null);
            assert!(
                collection.insert_one(builtin).await.is_err(),
                "missing identity remains the built-in identity"
            );
            assert_eq!(collection.count_documents(doc! {}).await.unwrap(), 2);
        }
    }

    #[tokio::test]
    async fn usage_meter_pool_accounting_queries_examine_only_the_current_request() {
        let db =
            crate::test_utils::connect_transaction_test_database("pool_accounting_index").await;
        let meters = db.collection::<Document>(crate::models::usage_meter::COLLECTION_NAME);
        let lease_until = bson::DateTime::from_chrono(Utc::now() + chrono::Duration::minutes(5));
        let mut rows: Vec<_> = (0..4096)
            .map(|index| {
                doc! {
                    "_id": uuid::Uuid::new_v4().to_string(),
                    "transaction_id": format!("historical:{index}"),
                    "billing_request_id": format!("historical-{index}"),
                    "layer": "platform", "released": false,
                    "status": if index % 2 == 0 { "finalized" } else { "forwarded" },
                    "pool_attempt": { "lease_until": lease_until, "completion_cause": bson::Bson::Null },
                }
            })
            .collect();
        for (index, layer) in ["platform", "platform", "resale"].iter().enumerate() {
            rows.push(doc! {
                "_id": uuid::Uuid::new_v4().to_string(),
                "transaction_id": format!("current:{index}"),
                "billing_request_id": "current-request",
                "layer": layer, "released": false,
                "status": if *layer == "resale" { "finalized" } else { "forwarded" },
                "quantity": 7_i64, "model": "test-model",
                "pool_attempt": { "lease_until": lease_until, "completion_cause": bson::Bson::Null },
            });
        }
        meters.insert_many(rows).await.unwrap();
        ensure_indexes(&db).await.unwrap();
        let now = bson::DateTime::now();
        for request_id in ["current-request", "missing-request"] {
            let queries = [
                doc! {
                    "find": meters.name(),
                    "filter": { "billing_request_id": request_id, "pool_attempt": { "$type": "object" } },
                },
                doc! {
                    "update": meters.name(), "updates": [{
                        "q": { "billing_request_id": request_id, "pool_attempt": { "$type": "object" }, "pool_attempt.completion_cause": bson::Bson::Null },
                        "u": { "$set": { "pool_attempt.completion_cause": "complete" } }, "multi": true,
                    }],
                },
                doc! {
                    "update": meters.name(), "updates": [{
                        "q": { "billing_request_id": request_id, "released": false, "pool_attempt.lease_until": { "$gt": now } },
                        "u": { "$max": { "pool_attempt.lease_until": lease_until } }, "multi": true,
                    }],
                },
                doc! {
                    "find": meters.name(),
                    "filter": { "billing_request_id": request_id, "layer": "platform" },
                },
                doc! {
                    "find": meters.name(), "limit": 1, "singleBatch": true,
                    "filter": { "billing_request_id": request_id, "status": "finalized" },
                },
                doc! {
                    "aggregate": meters.name(), "cursor": {},
                    "pipeline": [
                        { "$match": {
                            "billing_request_id": request_id, "layer": "resale",
                            "status": { "$in": ["finalized", "failed", "dead_letter"] },
                            "quantity": 7_i64, "model": "test-model",
                        } },
                        { "$group": { "_id": 1, "n": { "$sum": 1 } } },
                    ],
                },
            ];
            for query in queries {
                let evidence = db
                    .run_command(doc! { "explain": &query, "verbosity": "executionStats" })
                    .await
                    .unwrap();
                let stats = evidence.get_document("executionStats").unwrap_or_else(|_| {
                    evidence.get_array("stages").unwrap()[0]
                        .as_document()
                        .unwrap()
                        .get_document("$cursor")
                        .unwrap()
                        .get_document("executionStats")
                        .unwrap()
                });
                let number = |field| match stats.get(field).unwrap() {
                    bson::Bson::Int32(value) => i64::from(*value),
                    bson::Bson::Int64(value) => *value,
                    value => panic!("unexpected execution statistic {field}: {value:?}"),
                };
                let documents = number("totalDocsExamined");
                let keys = number("totalKeysExamined");
                let (max_documents, max_keys) = if request_id == "current-request" {
                    (3, 4)
                } else {
                    (0, 1)
                };
                assert!(
                    documents <= max_documents,
                    "accounting must not scan unrelated requests: {query:?}"
                );
                assert!(
                    keys <= max_keys,
                    "accounting must seek the current request: {query:?}"
                );
            }
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn google_token_migration_never_infers_a_product_from_provider_id() {
        let db = crate::test_utils::connect_test_database("google_token_product_migration")
            .await
            .expect("MongoDB required");
        let enc = crate::test_utils::test_encryption_keys();
        crate::services::provider_service::seed_default_providers(&db, &enc)
            .await
            .unwrap();
        let provider = db
            .collection::<ProviderConfig>(PROVIDER_CONFIGS)
            .find_one(doc! {"slug":"google"})
            .await
            .unwrap()
            .unwrap();
        let services = db.collection::<DownstreamService>(DOWNSTREAM_SERVICES);
        // Insert the new products first: the old find_one would migrate into Docs.
        for product in ["docs", "sheets", "slides"] {
            let mut service = crate::models::downstream_service::test_helpers::dummy_service();
            service.id = uuid::Uuid::new_v4().to_string();
            service.slug = format!("api-google-{product}");
            service.base_url = format!("https://{product}.googleapis.com");
            service.provider_config_id = Some(provider.id.clone());
            services.insert_one(service).await.unwrap();
        }
        let token_id = uuid::Uuid::new_v4().to_string();
        let owner_id = uuid::Uuid::new_v4().to_string();
        db.collection::<crate::models::user::User>(crate::models::user::COLLECTION_NAME)
            .insert_one(crate::test_utils::test_user(
                &owner_id,
                crate::models::user::UserType::Person,
            ))
            .await
            .unwrap();
        let now = bson::DateTime::now();
        db.collection::<Document>(USER_PROVIDER_TOKENS)
            .insert_one(doc! {
                "_id": &token_id, "user_id": &owner_id, "provider_config_id": &provider.id,
                "token_type": "oauth2", "status": "active", "created_at": now, "updated_at": now,
            })
            .await
            .unwrap();
        migrate_provider_tokens(&db, &enc).await.unwrap();
        for collection in [USER_ENDPOINTS, USER_API_KEYS, USER_SERVICES] {
            assert_eq!(
                db.collection::<Document>(collection)
                    .count_documents(doc! {})
                    .await
                    .unwrap(),
                0,
                "no legacy target: {collection}"
            );
        }
        let mut legacy = crate::models::downstream_service::test_helpers::dummy_service();
        legacy.id = uuid::Uuid::new_v4().to_string();
        legacy.slug = "api-google".into();
        legacy.base_url = "https://www.googleapis.com".into();
        legacy.provider_config_id = Some(provider.id.clone());
        services.insert_one(&legacy).await.unwrap();
        migrate_provider_tokens(&db, &enc).await.unwrap();
        let migrated = db
            .collection::<UserService>(USER_SERVICES)
            .find_one(doc! {"source_id":&token_id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(migrated.slug, "api-google");
        assert_eq!(
            migrated.catalog_service_id.as_deref(),
            Some(legacy.id.as_str())
        );
        let endpoint = db
            .collection::<UserEndpoint>(USER_ENDPOINTS)
            .find_one(doc! {"_id":&migrated.endpoint_id})
            .await
            .unwrap()
            .unwrap();
        assert_eq!(endpoint.url, "https://www.googleapis.com");
        // Repeat migration must not rewrite, retarget or clone any existing row.
        let mut snapshots = Vec::new();
        for collection in [
            DOWNSTREAM_SERVICES,
            USER_ENDPOINTS,
            USER_API_KEYS,
            USER_SERVICES,
        ] {
            let rows: Vec<Document> = db
                .collection::<Document>(collection)
                .find(doc! {})
                .sort(doc! {"_id":1})
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap();
            snapshots.push((collection, rows));
        }
        migrate_provider_tokens(&db, &enc).await.unwrap();
        for (collection, original) in snapshots {
            let rows: Vec<Document> = db
                .collection::<Document>(collection)
                .find(doc! {})
                .sort(doc! {"_id":1})
                .await
                .unwrap()
                .try_collect()
                .await
                .unwrap();
            assert_eq!(rows, original, "migration altered {collection}");
        }
    }

    #[tokio::test]
    async fn channel_media_migration_preserves_provider_metadata_and_purges_legacy_content() {
        let Some(db) = crate::test_utils::connect_test_database("channel_media_migration").await
        else {
            eprintln!("no local MongoDB available");
            return;
        };
        let rows = db.collection::<Document>("channel_messages");
        rows.insert_many([
            doc! {"_id":"legacy", "text":"private", "raw_platform_data":{"text":"private"}, "attachments":[{"url":"old"}]},
            doc! {"_id":"new", "attachments":[{"content_type":"file", "provider_ref":"file-id"}]},
        ]).await.unwrap();
        purge_legacy_channel_message_content(&db).await.unwrap();
        let legacy = rows.find_one(doc! {"_id":"legacy"}).await.unwrap().unwrap();
        for key in ["text", "raw_platform_data", "attachments"] {
            assert!(!legacy.contains_key(key));
        }
        let current = rows.find_one(doc! {"_id":"new"}).await.unwrap().unwrap();
        assert_eq!(current.get_array("attachments").unwrap().len(), 1);
        purge_legacy_channel_message_content(&db).await.unwrap();
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn billing_ledger_dedupe_index_falls_back_on_historical_duplicates() {
        let Some(db) =
            crate::test_utils::connect_test_database("ledger_dedupe_index_fallback").await
        else {
            return;
        };
        let ledger = db.collection::<Document>(crate::models::billing_ledger::COLLECTION_NAME);
        ledger
            .insert_many([
                doc! { "_id": "legacy-1", "dedupe_key": "invoice:duplicate" },
                doc! { "_id": "legacy-2", "dedupe_key": "invoice:duplicate" },
            ])
            .await
            .expect("insert historical duplicates");

        ensure_billing_ledger_dedupe_index(&ledger)
            .await
            .expect("fallback index must keep startup viable");

        let indexes: Vec<IndexModel> = ledger
            .list_indexes()
            .await
            .expect("list indexes")
            .try_collect()
            .await
            .expect("collect indexes");
        let fallback = indexes
            .iter()
            .find(|index| {
                index
                    .options
                    .as_ref()
                    .and_then(|options| options.name.as_deref())
                    == Some("billing_ledger_dedupe_lookup")
            })
            .expect("non-unique fallback index");
        assert_ne!(
            fallback.options.as_ref().and_then(|options| options.unique),
            Some(true)
        );
        assert!(indexes.iter().all(|index| {
            index
                .options
                .as_ref()
                .and_then(|options| options.name.as_deref())
                != Some("billing_ledger_dedupe_unique")
        }));
    }

    fn sample_downstream_service() -> DownstreamService {
        DownstreamService {
            secret_context_versions: Default::default(),
            offering_kind: Default::default(),
            topics: Vec::new(),
            supplier: None,
            import_source: None,
            destination_targets: Default::default(),
            owner_user_id: None,
            recommended_skill_refs: None,
            skills_revision: 0,
            id: "svc-1".to_string(),
            name: "Test".to_string(),
            slug: "test".to_string(),
            description: None,
            base_url: "https://example.com".to_string(),
            service_type: "http".to_string(),
            visibility: "public".to_string(),
            auth_method: "header".to_string(),
            auth_key_name: "Authorization".to_string(),
            credential_encrypted: vec![],
            platform_key: None,
            auth_type: None,
            auth_scheme: None,
            openapi_spec_url: None,
            asyncapi_spec_url: None,
            streaming_supported: false,
            ssh_config: None,
            oauth_client_id: None,
            service_category: "connection".to_string(),
            requires_user_credential: true,
            is_active: true,
            created_by: "system".to_string(),
            caller_token_approved_destinations: Default::default(),
            approved_private_base_url: None,
            catalog_manager_created: false,
            tools_manager_created: false,
            icon_url: None,
            tools_credential_frozen: false,
            identity_propagation_mode: "both".to_string(),
            identity_include_user_id: true,
            identity_include_email: true,
            identity_include_name: false,
            identity_jwt_audience: Some("https://aud.example.com".to_string()),
            forward_access_token: false,
            inject_delegation_token: true,
            delegation_token_scope: "proxy:* llm:status".to_string(),
            provider_config_id: None,
            homepage_url: None,
            repository_url: None,
            issues_url: None,
            capabilities: None,
            inference: None,
            git_http: None,
            concurrency_policy: None,
            inference_admin_modified: false,
            credential_verification: None,
            credential_verification_admin_modified: false,
            billing: None,
            auth_notes: None,
            known_limitations: None,
            required_permissions: None,
            examples_url: None,
            recommended_skills: None,
            custom_user_agent: None,
            default_request_headers: None,
            ws_frame_injections: Vec::new(),
            developer_app_ids: None,
            introspection_client_ids: None,
            token_exchange_config: None,
            anonymous_endpoints: Vec::new(),
            proxy_operation_policy: None,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        }
    }

    #[test]
    fn inherited_identity_fields_default_when_catalog_service_missing() {
        let fields = inherited_identity_fields(None);
        assert_eq!(fields.identity_propagation_mode, "none");
        assert!(!fields.identity_include_user_id);
        assert!(!fields.forward_access_token);
        assert!(!fields.inject_delegation_token);
        assert_eq!(fields.delegation_token_scope, "llm:proxy");
    }

    #[test]
    fn inherited_identity_fields_preserve_catalog_settings() {
        let service = sample_downstream_service();

        let fields = inherited_identity_fields(Some(&service));
        assert_eq!(fields.identity_propagation_mode, "both");
        assert!(fields.identity_include_user_id);
        assert!(fields.identity_include_email);
        assert_eq!(
            fields.identity_jwt_audience.as_deref(),
            Some("https://aud.example.com")
        );
        assert!(!fields.forward_access_token);
        assert!(fields.inject_delegation_token);
        assert_eq!(fields.delegation_token_scope, "proxy:* llm:status");
    }

    #[test]
    fn resolve_available_slug_uses_base_when_available() {
        let resolved = resolve_available_slug_from_existing("llm-openai", &HashSet::new());
        assert_eq!(resolved.as_deref(), Some("llm-openai"));
    }

    #[test]
    fn resolve_available_slug_suffixes_from_active_conflicts() {
        let active_slugs = HashSet::from([
            "llm-openai".to_string(),
            "llm-openai-2".to_string(),
            "llm-openai-4".to_string(),
        ]);

        let resolved = resolve_available_slug_from_existing("llm-openai", &active_slugs);
        assert_eq!(resolved.as_deref(), Some("llm-openai-3"));
    }

    #[test]
    fn resolve_available_slug_returns_none_when_suffix_space_exhausted() {
        let active_slugs: HashSet<String> = std::iter::once("llm-openai".to_string())
            .chain((2..=100).map(|n| format!("llm-openai-{n}")))
            .collect();

        let resolved = resolve_available_slug_from_existing("llm-openai", &active_slugs);
        assert!(resolved.is_none());
    }

    #[tokio::test]
    async fn ensure_indexes_runs_without_error_on_fresh_db() {
        let Some(db) = crate::test_utils::connect_test_database("db_infra_indexes").await else {
            eprintln!("skipping db infra test: no local MongoDB available");
            return;
        };
        ensure_indexes(&db)
            .await
            .expect("ensure_indexes should succeed on a fresh database");
        ensure_indexes(&db)
            .await
            .expect("ensure_indexes should be idempotent on second call");

        let notification_indexes: Vec<IndexModel> = db
            .collection::<Document>("mcp_session_notifications")
            .list_indexes()
            .await
            .expect("list MCP notification indexes")
            .try_collect()
            .await
            .expect("collect MCP notification indexes");
        let ordered_outbox = notification_indexes
            .iter()
            .find(|index| index.keys == doc! { "session_id": 1, "sequence": 1 })
            .expect("ordered MCP notification index");
        assert_eq!(
            ordered_outbox
                .options
                .as_ref()
                .and_then(|options| options.unique),
            Some(true)
        );
        let notification_ttl = notification_indexes
            .iter()
            .find(|index| index.keys == doc! { "expires_at": 1 })
            .expect("MCP notification TTL index");
        assert_eq!(
            notification_ttl
                .options
                .as_ref()
                .and_then(|options| options.expire_after),
            Some(Duration::from_secs(0))
        );

        let approval_indexes: Vec<IndexModel> = db
            .collection::<Document>("approval_requests")
            .list_indexes()
            .await
            .expect("list approval indexes")
            .try_collect()
            .await
            .expect("collect approval indexes");
        let semantic_effect = approval_indexes
            .iter()
            .find(|index| {
                index
                    .options
                    .as_ref()
                    .and_then(|options| options.name.as_deref())
                    == Some("exact_service_semantic_effect_unique")
            })
            .expect("semantic effect unique index");
        assert_eq!(
            semantic_effect.keys,
            doc! {
                "requester_type": 1,
                "requester_id": 1,
                "exact_service.actor_user_id": 1,
                "exact_service.endpoint_id": 1,
                "exact_service.effect_idempotency_key": 1,
            }
        );
        let semantic_effect_options = semantic_effect.options.as_ref().unwrap();
        assert_eq!(semantic_effect_options.unique, Some(true));
        assert_eq!(
            semantic_effect_options.partial_filter_expression.as_ref(),
            Some(&doc! {
                "exact_service.effect_idempotency_key": { "$type": "string" },
            })
        );

        let worker_commands =
            db.collection::<Document>(crate::models::oracle_worker_command::COLLECTION_NAME);
        let command_indexes: Vec<IndexModel> = worker_commands
            .list_indexes()
            .await
            .expect("list Oracle worker command indexes")
            .try_collect()
            .await
            .expect("collect Oracle worker command indexes");
        let snapshot_target = command_indexes
            .iter()
            .find(|index| {
                index
                    .options
                    .as_ref()
                    .and_then(|options| options.name.as_deref())
                    == Some("oracle_worker_snapshot_target_unique")
            })
            .expect("Oracle login snapshot target index");
        let snapshot_options = snapshot_target.options.as_ref().unwrap();
        assert_eq!(snapshot_options.unique, Some(true));
        assert_eq!(
            snapshot_options.partial_filter_expression.as_ref(),
            Some(&doc! { "snapshot_id": { "$type": "string" } })
        );

        worker_commands
            .insert_many([
                doc! { "_id": "ordinary-a", "pool_id": "pool-a", "worker_label": "worker-1" },
                doc! { "_id": "ordinary-b", "pool_id": "pool-b", "worker_label": "worker-1" },
            ])
            .await
            .expect("snapshot-less commands must not collide");
        worker_commands
            .insert_one(doc! {
                "_id": "snapshot-a",
                "pool_id": "pool-a",
                "worker_label": "worker-1",
                "snapshot_id": "snapshot-1",
            })
            .await
            .expect("insert snapshot command");
        assert!(
            worker_commands
                .insert_one(doc! {
                    "_id": "snapshot-b",
                    "pool_id": "pool-b",
                    "worker_label": "worker-1",
                    "snapshot_id": "snapshot-1",
                })
                .await
                .is_err(),
            "one snapshot may target a worker label only once"
        );
    }

    #[tokio::test]
    async fn exact_service_semantic_effect_index_records_duplicates_and_continues() {
        let Some(db) =
            crate::test_utils::connect_test_database("db_exact_semantic_duplicates").await
        else {
            return;
        };
        let approval_requests = db.collection::<Document>("approval_requests");
        approval_requests
            .insert_many([
                doc! {
                    "_id": "request-old",
                    "requester_type": "delegated",
                    "requester_id": "client-alpha",
                    "exact_service": {
                        "request_key": "old-caller-generation-key",
                        "actor_user_id": "user-alpha",
                        "endpoint_id": "endpoint-alpha",
                        "operation_id": "operation-alpha",
                        "operation_generation": 2,
                        "producer_generation_bound": false,
                        "effect_idempotency_key": "effect-alpha",
                    },
                },
                doc! {
                    "_id": "request-new",
                    "requester_type": "delegated",
                    "requester_id": "client-alpha",
                    "exact_service": {
                        "request_key": "new-producer-generation-key",
                        "actor_user_id": "user-alpha",
                        "endpoint_id": "endpoint-alpha",
                        "operation_id": "operation-alpha",
                        "operation_generation": 3,
                        "producer_generation_bound": true,
                        "effect_idempotency_key": "effect-alpha",
                    },
                },
            ])
            .await
            .expect("insert duplicate semantic effect fixtures");

        ensure_exact_service_semantic_effect_index(&approval_requests)
            .await
            .expect("duplicate semantic effects must not block startup");
        let indexes: Vec<IndexModel> = approval_requests
            .list_indexes()
            .await
            .expect("list indexes after refused rollout")
            .try_collect()
            .await
            .expect("collect indexes after refused rollout");
        assert!(indexes.iter().all(|index| {
            index
                .options
                .as_ref()
                .and_then(|options| options.name.as_deref())
                != Some("exact_service_semantic_effect_unique")
        }));
        let diagnostic = db
            .collection::<crate::models::startup_diagnostic::StartupDiagnostic>(
                crate::models::startup_diagnostic::COLLECTION_NAME,
            )
            .find_one(mongodb::bson::doc! {
                "_id": crate::models::startup_diagnostic::EXACT_SERVICE_SEMANTIC_EFFECT_INDEX,
            })
            .await
            .expect("load startup diagnostic")
            .expect("duplicate data persists an operator diagnostic");
        assert!(diagnostic.active);
        assert!(
            diagnostic
                .detail
                .contains("duplicate semantic-effect group")
        );
        assert!(diagnostic.remediation.contains("audited migration"));
    }

    #[tokio::test]
    async fn exact_service_semantic_effect_diagnostic_preserves_and_resets_detection_time() {
        let Some(db) =
            crate::test_utils::connect_test_database("db_exact_semantic_diagnostic_time").await
        else {
            return;
        };
        let approval_requests = db.collection::<Document>("approval_requests");
        let diagnostics = startup_diagnostics_for(&approval_requests);
        let first_detected_at = mongodb::bson::DateTime::from_millis(1_700_000_000_000);
        diagnostics
            .insert_one(doc! {
                "_id": EXACT_SERVICE_SEMANTIC_EFFECT_INDEX,
                "active": true,
                "code": EXACT_SERVICE_SEMANTIC_EFFECT_INDEX,
                "summary": "old summary",
                "detail": "first occurrence",
                "remediation": "old remediation",
                "detected_at": first_detected_at,
                "updated_at": first_detected_at,
            })
            .await
            .expect("seed active startup diagnostic");

        persist_exact_service_semantic_effect_diagnostic(
            &approval_requests,
            "repeated while active".to_string(),
        )
        .await;
        let active = diagnostics
            .find_one(doc! { "_id": EXACT_SERVICE_SEMANTIC_EFFECT_INDEX })
            .await
            .expect("load repeated startup diagnostic")
            .expect("repeated startup diagnostic");
        assert_eq!(active.get_str("severity").unwrap(), "action");
        assert_eq!(
            active.get_datetime("detected_at").unwrap(),
            &first_detected_at,
            "an active diagnostic retains its first-detection time"
        );
        assert_eq!(active.get_str("detail").unwrap(), "repeated while active");

        clear_exact_service_semantic_effect_diagnostic(&approval_requests).await;
        let resolved = diagnostics
            .find_one(doc! { "_id": EXACT_SERVICE_SEMANTIC_EFFECT_INDEX })
            .await
            .expect("load resolved startup diagnostic")
            .expect("resolved startup diagnostic");
        assert!(!resolved.get_bool("active").unwrap());
        assert!(resolved.contains_key("resolved_at"));

        persist_exact_service_semantic_effect_diagnostic(
            &approval_requests,
            "recurring after resolution".to_string(),
        )
        .await;
        let recurring = diagnostics
            .find_one(doc! { "_id": EXACT_SERVICE_SEMANTIC_EFFECT_INDEX })
            .await
            .expect("load recurring startup diagnostic")
            .expect("recurring startup diagnostic");
        assert!(recurring.get_bool("active").unwrap());
        assert!(recurring.get_datetime("detected_at").unwrap() > &first_detected_at);
        assert_eq!(
            recurring.get_str("detail").unwrap(),
            "recurring after resolution"
        );
        assert!(!recurring.contains_key("resolved_at"));
    }

    #[tokio::test]
    async fn operation_generation_backfill_only_ratifies_missing_legacy_rows() {
        let Some(db) =
            crate::test_utils::connect_test_database("db_operation_generation_backfill").await
        else {
            return;
        };
        let endpoints = db.collection::<Document>("service_endpoints");
        endpoints
            .insert_many([
                doc! { "_id": "missing", "service_id": "service" },
                doc! { "_id": "zero", "service_id": "service", "operation_generation": 0 },
                doc! { "_id": "negative", "service_id": "service", "operation_generation": -7 },
                doc! { "_id": "positive", "service_id": "service", "operation_generation": 9 },
            ])
            .await
            .expect("insert generation backfill fixtures");

        backfill_service_endpoint_operation_generations(&db)
            .await
            .expect("run operation generation backfill");
        let first: Vec<Document> = endpoints
            .find(doc! {})
            .sort(doc! { "_id": 1 })
            .await
            .expect("load first backfill result")
            .try_collect()
            .await
            .expect("collect first backfill result");
        assert_eq!(
            first
                .iter()
                .map(|row| {
                    let generation = match row.get("operation_generation").unwrap() {
                        mongodb::bson::Bson::Int32(value) => i64::from(*value),
                        mongodb::bson::Bson::Int64(value) => *value,
                        other => panic!("unexpected generation BSON: {other:?}"),
                    };
                    (row.get_str("_id").unwrap(), generation)
                })
                .collect::<Vec<_>>(),
            vec![
                ("missing", 1),
                ("negative", -7),
                ("positive", 9),
                ("zero", 0)
            ]
        );

        backfill_service_endpoint_operation_generations(&db)
            .await
            .expect("repeat operation generation backfill");
        let second: Vec<Document> = endpoints
            .find(doc! {})
            .sort(doc! { "_id": 1 })
            .await
            .expect("load repeated backfill result")
            .try_collect()
            .await
            .expect("collect repeated backfill result");
        assert_eq!(second, first, "the second backfill must be a no-op");
    }

    #[tokio::test]
    async fn backfill_user_type_sets_person_on_legacy_rows() {
        let Some(db) = crate::test_utils::connect_test_database("db_infra_user_type").await else {
            eprintln!("skipping db infra test: no local MongoDB available");
            return;
        };
        let users = db.collection::<Document>("users");
        let legacy_id = uuid::Uuid::new_v4().to_string();
        users
            .insert_one(doc! {
                "_id": &legacy_id,
                "email": format!("legacy-{}@test.com", &legacy_id[..8]),
                "display_name": "Legacy User",
            })
            .await
            .expect("insert legacy user");

        backfill_user_type(&db)
            .await
            .expect("backfill_user_type should succeed");

        let updated = users
            .find_one(doc! { "_id": &legacy_id })
            .await
            .expect("find user")
            .expect("user should exist");
        assert_eq!(
            updated.get_str("user_type").expect("user_type field"),
            "person"
        );
    }

    #[tokio::test]
    async fn backfill_downstream_service_types_sets_http_default() {
        let Some(db) = crate::test_utils::connect_test_database("db_infra_service_types").await
        else {
            eprintln!("skipping db infra test: no local MongoDB available");
            return;
        };
        let services = db.collection::<Document>("downstream_services");
        let svc_id = uuid::Uuid::new_v4().to_string();
        services
            .insert_one(doc! {
                "_id": &svc_id,
                "name": "test-svc",
                "slug": format!("test-svc-{}", &svc_id[..8]),
                "is_active": true,
            })
            .await
            .expect("insert legacy service");

        backfill_downstream_service_types(&db)
            .await
            .expect("backfill should succeed");

        let updated = services
            .find_one(doc! { "_id": &svc_id })
            .await
            .expect("find service")
            .expect("service should exist");
        assert_eq!(
            updated.get_str("service_type").expect("service_type field"),
            "http"
        );
    }

    // ── legacy_ssh_auth_mode_from_downstream_doc ──

    #[test]
    fn legacy_ssh_auth_mode_returns_none_when_no_ssh_config() {
        let doc = doc! { "name": "plain-service" };
        assert_eq!(legacy_ssh_auth_mode_from_downstream_doc(&doc), None);
    }

    #[test]
    fn legacy_ssh_auth_mode_prefers_explicit_ssh_auth_mode_cert() {
        let doc = doc! {
            "ssh_config": {
                "ssh_auth_mode": "cert",
                "certificate_auth_enabled": false, // should be ignored
            }
        };
        assert_eq!(
            legacy_ssh_auth_mode_from_downstream_doc(&doc),
            Some(SshAuthMode::Cert)
        );
    }

    #[test]
    fn legacy_ssh_auth_mode_prefers_explicit_ssh_auth_mode_node_key() {
        let doc = doc! {
            "ssh_config": {
                "ssh_auth_mode": "node_key",
            }
        };
        assert_eq!(
            legacy_ssh_auth_mode_from_downstream_doc(&doc),
            Some(SshAuthMode::NodeKey)
        );
    }

    #[test]
    fn legacy_ssh_auth_mode_prefers_explicit_ssh_auth_mode_proxy_only() {
        let doc = doc! {
            "ssh_config": {
                "ssh_auth_mode": "proxy_only",
            }
        };
        assert_eq!(
            legacy_ssh_auth_mode_from_downstream_doc(&doc),
            Some(SshAuthMode::ProxyOnly)
        );
    }

    #[test]
    fn legacy_ssh_auth_mode_falls_back_to_cert_enabled_true() {
        let doc = doc! {
            "ssh_config": {
                "certificate_auth_enabled": true,
            }
        };
        assert_eq!(
            legacy_ssh_auth_mode_from_downstream_doc(&doc),
            Some(SshAuthMode::Cert)
        );
    }

    #[test]
    fn legacy_ssh_auth_mode_falls_back_to_cert_enabled_false() {
        let doc = doc! {
            "ssh_config": {
                "certificate_auth_enabled": false,
            }
        };
        assert_eq!(
            legacy_ssh_auth_mode_from_downstream_doc(&doc),
            Some(SshAuthMode::ProxyOnly)
        );
    }

    #[test]
    fn legacy_ssh_auth_mode_missing_cert_enabled_defaults_to_proxy_only() {
        // ssh_config exists but has neither ssh_auth_mode nor
        // certificate_auth_enabled -- defaults to false -> ProxyOnly
        let doc = doc! {
            "ssh_config": {
                "some_other_field": "value",
            }
        };
        assert_eq!(
            legacy_ssh_auth_mode_from_downstream_doc(&doc),
            Some(SshAuthMode::ProxyOnly)
        );
    }

    #[test]
    fn legacy_ssh_auth_mode_returns_none_for_invalid_ssh_auth_mode_string() {
        // When ssh_auth_mode field exists but is not a valid variant,
        // parse().ok() returns None and that None is returned immediately
        // (the return on line 1684 always fires when the field exists).
        let doc = doc! {
            "ssh_config": {
                "ssh_auth_mode": "invalid_value",
                "certificate_auth_enabled": true,
            }
        };
        assert_eq!(legacy_ssh_auth_mode_from_downstream_doc(&doc), None);
    }

    #[test]
    fn legacy_ssh_auth_mode_empty_ssh_config_gives_proxy_only() {
        let doc = doc! { "ssh_config": {} };
        assert_eq!(
            legacy_ssh_auth_mode_from_downstream_doc(&doc),
            Some(SshAuthMode::ProxyOnly)
        );
    }

    // ── resolve_available_slug_from_existing (additional edge cases) ──

    #[test]
    fn resolve_available_slug_returns_base_even_when_suffixed_slugs_exist() {
        // Base is free but suffixed variants are taken
        let active_slugs = HashSet::from(["svc-2".to_string(), "svc-3".to_string()]);
        let resolved = resolve_available_slug_from_existing("svc", &active_slugs);
        assert_eq!(resolved.as_deref(), Some("svc"));
    }

    #[test]
    fn resolve_available_slug_finds_first_gap_in_sequence() {
        // base and 2 are taken, 3 is available
        let active_slugs = HashSet::from(["api".to_string(), "api-2".to_string()]);
        let resolved = resolve_available_slug_from_existing("api", &active_slugs);
        assert_eq!(resolved.as_deref(), Some("api-3"));
    }

    #[test]
    fn resolve_available_slug_returns_suffix_2_when_only_base_taken() {
        let active_slugs = HashSet::from(["openai".to_string()]);
        let resolved = resolve_available_slug_from_existing("openai", &active_slugs);
        assert_eq!(resolved.as_deref(), Some("openai-2"));
    }

    #[test]
    fn resolve_available_slug_handles_empty_base_slug() {
        let resolved = resolve_available_slug_from_existing("", &HashSet::new());
        assert_eq!(resolved.as_deref(), Some(""));
    }

    #[test]
    fn resolve_available_slug_handles_empty_base_slug_when_taken() {
        let active_slugs = HashSet::from(["".to_string()]);
        let resolved = resolve_available_slug_from_existing("", &active_slugs);
        assert_eq!(resolved.as_deref(), Some("-2"));
    }

    // ── inherited_identity_fields (additional edge cases) ──

    #[test]
    fn inherited_identity_fields_none_returns_all_defaults() {
        let fields = inherited_identity_fields(None);
        assert_eq!(
            fields,
            InheritedIdentityFields {
                identity_propagation_mode: "none".to_string(),
                identity_include_user_id: false,
                identity_include_email: false,
                identity_include_name: false,
                identity_jwt_audience: None,
                forward_access_token: false,
                inject_delegation_token: false,
                delegation_token_scope: "llm:proxy".to_string(),
            }
        );
    }

    #[test]
    fn inherited_identity_fields_preserves_none_jwt_audience() {
        let mut service = sample_downstream_service();
        service.identity_jwt_audience = None;
        let fields = inherited_identity_fields(Some(&service));
        assert_eq!(fields.identity_jwt_audience, None);
    }

    #[test]
    fn inherited_identity_fields_preserves_all_true_flags() {
        let mut service = sample_downstream_service();
        service.identity_include_user_id = true;
        service.identity_include_email = true;
        service.identity_include_name = true;
        service.forward_access_token = true;
        service.inject_delegation_token = true;
        let fields = inherited_identity_fields(Some(&service));
        assert!(fields.identity_include_user_id);
        assert!(fields.identity_include_email);
        assert!(fields.identity_include_name);
        assert!(fields.forward_access_token);
        assert!(fields.inject_delegation_token);
    }

    #[test]
    fn inherited_identity_fields_preserves_all_false_flags() {
        let mut service = sample_downstream_service();
        service.identity_include_user_id = false;
        service.identity_include_email = false;
        service.identity_include_name = false;
        service.forward_access_token = false;
        service.inject_delegation_token = false;
        let fields = inherited_identity_fields(Some(&service));
        assert!(!fields.identity_include_user_id);
        assert!(!fields.identity_include_email);
        assert!(!fields.identity_include_name);
        assert!(!fields.forward_access_token);
        assert!(!fields.inject_delegation_token);
    }

    #[test]
    fn inherited_identity_fields_preserves_custom_propagation_mode() {
        let mut service = sample_downstream_service();
        service.identity_propagation_mode = "header".to_string();
        service.delegation_token_scope = "custom:scope".to_string();
        let fields = inherited_identity_fields(Some(&service));
        assert_eq!(fields.identity_propagation_mode, "header");
        assert_eq!(fields.delegation_token_scope, "custom:scope");
    }
}

#[cfg(test)]
mod startup_migration_tests;
