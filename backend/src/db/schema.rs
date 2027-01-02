//! Domain initializers shared by production startup and scoped integration fixtures.
//!
//! The production caller keeps the original migration/index order. Scoped fixtures
//! opt into complete domain definitions here, never a second set of test indexes.
use super::*;

pub(super) async fn ensure_assistant_execution_indexes(
    db: &Database,
) -> mongodb::error::Result<()> {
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
            IndexModel::builder().keys(doc! {"notice_due_at":1,"created_at":1})
                .options(IndexOptions::builder().name("assistant_notice_due".to_owned())
                    .partial_filter_expression(doc! {"pending":true}).build()).build(),
        ]).await?;
    Ok(())
}

pub(super) async fn ensure_users_indexes(db: &Database) -> mongodb::error::Result<()> {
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
    Ok(())
}

pub(super) async fn ensure_agent_keys_indexes(db: &Database) -> mongodb::error::Result<()> {
    // ── api_keys ──
    let api_keys = db.collection::<mongodb::bson::Document>("api_keys");
    for (name, fields, filter) in [
        (
            "api_keys_client_retire_at",
            doc! {"client_ownership.retire_at":1},
            doc! {"is_active":true, "client_ownership.retire_at":{"$type":"date"}},
        ),
        (
            "api_keys_client_created",
            doc! {"client_ownership.client_id":1,"created_at":-1},
            doc! {"is_active":true, "client_ownership.client_id":{"$type":"string"}},
        ),
        (
            "api_keys_client_cleanup",
            doc! {"_id":1,"client_ownership.client_id":1},
            doc! {"is_active":true, "client_ownership.client_id":{"$type":"string"}},
        ),
        (
            "api_keys_client_owner_created",
            doc! {"client_ownership.client_id":1,"user_id":1,"created_at":-1},
            doc! {"is_active":true, "client_ownership.client_id":{"$type":"string"}},
        ),
    ] {
        api_keys
            .create_index(
                IndexModel::builder()
                    .keys(fields)
                    .options(
                        IndexOptions::builder()
                            .name(name.to_owned())
                            .partial_filter_expression(filter)
                            .build(),
                    )
                    .build(),
            )
            .await?;
    }
    api_keys
        .create_index(IndexModel::builder().keys(doc! { "key_hash": 1 }).build())
        .await?;
    api_keys
        .create_index(IndexModel::builder().keys(doc! { "user_id": 1 }).build())
        .await?;
    api_keys
        .create_index(
            IndexModel::builder()
                .keys(doc! {"client_ownership.slot":1,"client_ownership.attempt":1})
                .options(
                    IndexOptions::builder()
                        .name("api_keys_client_slot_attempt".to_string())
                        .unique(true)
                        .partial_filter_expression(
                            doc! {"client_ownership.slot":{"$type":"string"}},
                        )
                        .build(),
                )
                .build(),
        )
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
    Ok(())
}

pub(super) async fn ensure_catalog_indexes(db: &Database) -> mongodb::error::Result<()> {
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
    crate::services::catalog_deactivation_service::ensure_downstream_service_index(db).await?;
    Ok(())
}

pub(super) async fn ensure_audit_indexes(db: &Database) -> mongodb::error::Result<()> {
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
    Ok(())
}

pub(super) async fn ensure_catalog_grants_indexes(db: &Database) -> mongodb::error::Result<()> {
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
    Ok(())
}

pub(super) async fn ensure_operations_indexes(db: &Database) -> mongodb::error::Result<()> {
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
    Ok(())
}

pub(super) async fn ensure_providers_indexes(db: &Database) -> mongodb::error::Result<()> {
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
    Ok(())
}

pub(super) async fn ensure_authorization_indexes(db: &Database) -> mongodb::error::Result<()> {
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
    Ok(())
}

pub(super) async fn ensure_approvals_indexes(db: &Database) -> mongodb::error::Result<()> {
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
    Ok(())
}

pub(super) async fn ensure_nodes_indexes(db: &Database) -> mongodb::error::Result<()> {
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
    Ok(())
}

pub(super) async fn ensure_connections_and_pools_indexes(
    db: &Database,
) -> mongodb::error::Result<()> {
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
    Ok(())
}

pub(super) async fn ensure_organization_authorization_indexes(
    db: &Database,
) -> mongodb::error::Result<()> {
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
    Ok(())
}

pub(super) async fn ensure_billing_indexes(db: &Database) -> mongodb::error::Result<()> {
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
    // Match recover_pending_resale_intents even when no snapshots are pending.
    // The coordinator leaves this index when materialization unsets the snapshot.
    usage_meter
        .create_index(
            IndexModel::builder()
                .keys(doc! { "pending_platform_usage": 1 })
                .options(
                    IndexOptions::builder()
                        .name("pending_platform_usage_recovery".to_owned())
                        .partial_filter_expression(doc! {
                            "pending_platform_usage": { "$type": "object" }
                        })
                        .build(),
                )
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

    use crate::models::credit_offer;
    let offers = db.collection::<Document>(credit_offer::COLLECTION_NAME);
    let claims = db.collection::<Document>(credit_offer::CLAIMS_COLLECTION_NAME);
    offers
        .create_indexes([
            IndexModel::builder()
                .keys(doc! {"state":1,"ends_at":1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"created_at":-1,"_id":-1})
                .build(),
        ])
        .await?;
    claims
        .create_indexes([
            IndexModel::builder()
                .keys(doc! {"offer_id":1,"user_id":1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
            IndexModel::builder()
                .keys(doc! {"offer_id":1,"claimed_at":-1,"_id":-1})
                .build(),
            IndexModel::builder()
                .keys(doc! {"user_id":1,"claimed_at":-1,"_id":-1})
                .build(),
        ])
        .await?;

    use crate::models::credit_refill;
    db.collection::<Document>(credit_refill::COLLECTION_NAME)
        .create_indexes([
            IndexModel::builder().keys(doc! {"state":1,"_id":1}).build(),
            IndexModel::builder()
                .keys(doc! {"created_by":1,"_id":1})
                .build(),
        ])
        .await?;
    db.collection::<Document>(credit_refill::ITEMS_COLLECTION_NAME)
        .create_indexes([
            IndexModel::builder()
                .keys(doc! {"refill_id":1,"user_id":1})
                .options(IndexOptions::builder().unique(true).build())
                .build(),
            IndexModel::builder()
                .keys(doc! {"user_id":1,"created_at":-1,"_id":-1})
                .build(),
        ])
        .await?;
    db.collection::<Document>(CREDIT_GRANTS)
        .create_index(
            IndexModel::builder()
                .keys(doc! {"refill_origin.base_grant_id":1})
                .options(
                    IndexOptions::builder()
                        .partial_filter_expression(
                            doc! {"refill_origin.base_grant_id":{"$exists":true}},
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
    Ok(())
}

pub(super) async fn ensure_invocation_diagnostic_indexes(
    db: &Database,
) -> mongodb::error::Result<()> {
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
    Ok(())
}

/// Dependencies exercised by service-pool routing, inspection, operation scopes,
/// assistant policy, org authorization, approval, audit and funded failover tests.
/// Deliberately excludes channel delivery, uploads, machine lifecycle, Oracle,
/// and assistant transcript migrations. Every test still owns a fresh database.
#[cfg(test)]
pub(crate) async fn ensure_service_pool_test_indexes(db: &Database) -> mongodb::error::Result<()> {
    Box::pin(ensure_assistant_execution_indexes(db)).await?;
    Box::pin(ensure_users_indexes(db)).await?;
    Box::pin(ensure_agent_keys_indexes(db)).await?;
    Box::pin(ensure_catalog_indexes(db)).await?;
    Box::pin(ensure_audit_indexes(db)).await?;
    Box::pin(ensure_catalog_grants_indexes(db)).await?;
    Box::pin(ensure_operations_indexes(db)).await?;
    Box::pin(ensure_providers_indexes(db)).await?;
    Box::pin(ensure_authorization_indexes(db)).await?;
    Box::pin(ensure_approvals_indexes(db)).await?;
    Box::pin(ensure_nodes_indexes(db)).await?;
    Box::pin(ensure_invocation_diagnostic_indexes(db)).await?;
    Box::pin(ensure_connections_and_pools_indexes(db)).await?;
    Box::pin(ensure_organization_authorization_indexes(db)).await?;
    Box::pin(ensure_billing_indexes(db)).await?;
    crate::services::assistant_nyxagent::ensure_authority_indexes(db).await?;
    super::ensure_feature_flag_indexes(db).await?;
    crate::services::security_effect_service::ensure_indexes(db).await?;
    crate::services::identity_event_service::ensure_indexes(db).await?;
    crate::services::coordination_service::ensure_indexes(db).await?;
    crate::services::service_concurrency_service::ensure_indexes(db).await?;
    Ok(())
}

#[cfg(test)]
#[path = "schema_tests.rs"]
mod tests;
