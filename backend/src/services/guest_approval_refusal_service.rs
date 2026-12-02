use bson::{Document, doc};
use chrono::Duration;
use futures::TryStreamExt;
use mongodb::Database;

use super::{
    assistant_acknowledgement_service::ChatAuthority,
    assistant_notification_service as notifications,
    operation_descriptor::OperationDescriptor,
    proxy_authorization::{self, CanonicalPath},
};
use crate::{
    errors::{AppError, AppResult},
    models::{
        assistant_agent::COLLECTION_NAME as AGENTS,
        guest_approval_refusal::GuestApprovalRefusal,
        service_endpoint::{COLLECTION_NAME as ENDPOINTS, ServiceEndpoint},
    },
};

pub(crate) const REASON: &str = "guest_approval_required";
const INTERVAL: Duration = Duration::minutes(10);

/// Only a declared operation template can cross into owner-visible metadata.
async fn template(
    db: &Database,
    connection: &str,
    catalog: &str,
    method: &str,
    resource: &str,
) -> AppResult<Option<String>> {
    let Ok(path) = CanonicalPath::from_typed_endpoint(resource) else {
        return Ok(None);
    };
    let catalog_row = db
        .collection::<Document>(crate::models::downstream_service::COLLECTION_NAME)
        .find_one(doc! {"_id": catalog})
        .projection(doc! {"slug": 1})
        .await?;
    if let Some(template) = catalog_row
        .as_ref()
        .and_then(|row| row.get_str("slug").ok())
        .and_then(|slug| super::catalog_spec_registry::matched_template(slug, method, &path))
    {
        return Ok(Some(template.into()));
    }
    let mut endpoints = db
        .collection::<ServiceEndpoint>(ENDPOINTS)
        .find(doc! {"service_id": {"$in": [connection, catalog]}, "is_active": true})
        .sort(doc! {"_id": 1})
        .await?;
    while let Some(endpoint) = endpoints.try_next().await? {
        if endpoint.method.eq_ignore_ascii_case(method)
            && proxy_authorization::rule_from_endpoint(
                &endpoint.method,
                &endpoint.path,
                endpoint.parameters.as_ref(),
            )
            .is_ok_and(|rule| proxy_authorization::rule_matches(&rule, method, &path))
        {
            return Ok(Some(endpoint.path));
        }
    }
    Ok(None)
}

/// Failure to publish diagnostics must preserve the original guest refusal.
pub(crate) async fn record(
    db: &Database,
    chat: Option<&ChatAuthority>,
    connection: Option<&str>,
    catalog: &str,
    service_name: &str,
    operation: &OperationDescriptor,
    outcome: &super::approval_service::ApprovalOutcome,
) {
    let Some(chat) = chat.filter(|c| c.guest && c.turn_live && !c.is_orchestrator()) else {
        return;
    };
    let service = connection.unwrap_or(catalog);
    // Service IDs become MongoDB field names. Older fixtures and custom IDs can be non-UUIDs.
    if service.is_empty() || service.contains(['.', '$', '\0']) {
        return;
    }
    use super::{approval_policy::GlobalApprovalMode, approval_service::ApprovalOutcome};
    let reason = match outcome {
        ApprovalOutcome::NeedsApproval(pending) => match pending.resolution.global_mode {
            Some(GlobalApprovalMode::WritesOnly) => "writes_only",
            Some(GlobalApprovalMode::All) => "all_requests",
            _ => "service_rule",
        },
        ApprovalOutcome::Allowed { required: true } => "owner_grant",
        _ => return,
    };
    let method = operation
        .method
        .as_deref()
        .filter(|method| {
            matches!(
                *method,
                "GET"
                    | "POST"
                    | "PUT"
                    | "PATCH"
                    | "DELETE"
                    | "HEAD"
                    | "OPTIONS"
                    | "TRACE"
                    | "CONNECT"
            )
        })
        .unwrap_or("OTHER");
    let result = save(
        db,
        chat,
        connection,
        catalog,
        service_name,
        operation,
        (method, reason),
    )
    .await;
    if let Err(error) = result {
        tracing::warn!(
            code = error.error_code(),
            "Could not record guest approval refusal"
        );
    }
}

async fn save(
    db: &Database,
    chat: &ChatAuthority,
    connection: Option<&str>,
    catalog: &str,
    service_name: &str,
    operation: &OperationDescriptor,
    policy: (&str, &str),
) -> AppResult<()> {
    let service = connection.unwrap_or(catalog);
    let (method, reason) = policy;
    let path_template = template(
        db,
        service,
        catalog,
        method,
        operation.resource.as_deref().unwrap_or_default(),
    )
    .await?;
    let owner = chat
        .org_agent_access
        .as_ref()
        .map_or(chat.user_id.as_str(), |access| access.owner());
    let now = bson::DateTime::now();
    let signal = GuestApprovalRefusal {
        method: method.into(),
        path_template,
        service_name: service_name.chars().take(128).collect(),
        reason: reason.into(),
        last_refused_at: now,
        last_signal_at: now,
    };
    let context = (
        db.clone(),
        owner.to_owned(),
        chat.agent_id.clone(),
        service.to_owned(),
        catalog.to_owned(),
        signal,
    );
    super::transaction_service::run_db_only(
        db,
        &context,
        |tx, (db, owner, agent, service, catalog, signal)| {
            Box::pin(save_in_session(
                db, tx, owner, agent, service, catalog, signal,
            ))
        },
    )
    .await
}

async fn save_in_session(
    db: &Database,
    tx: &mut mongodb::ClientSession,
    owner: &str,
    agent: &str,
    connection: &str,
    catalog: &str,
    signal: &GuestApprovalRefusal,
) -> AppResult<()> {
    let agents = db.collection::<Document>(AGENTS);
    let filter = doc! {"_id": agent, "user_id": owner, "kind": "specialist", "destroyed_at": null};
    let Some(current) = agents
        .find_one(filter.clone())
        .projection(doc! {"grants": 1, "guest_approval_refusals": 1})
        .session(&mut *tx)
        .await?
    else {
        return Ok(());
    };
    let Ok(grants) = current.get_document("grants") else {
        return Ok(());
    };
    let granted = |field: &str, id: &str| {
        grants
            .get_array(field)
            .is_ok_and(|ids| ids.iter().any(|value| value.as_str() == Some(id)))
    };
    let service = if granted("service_ids", connection) {
        connection
    } else if granted("platform_service_ids", catalog) {
        catalog
    } else {
        return Ok(());
    };
    let mut next = signal.clone();
    let previous = current
        .get_document("guest_approval_refusals")
        .ok()
        .and_then(|map| map.get_document(service).ok());
    if previous
        .and_then(|row| row.get_datetime("last_refused_at").ok())
        .is_some_and(|at| *at > next.last_refused_at)
    {
        return Ok(());
    }
    let previous_signal = previous.and_then(|row| row.get_datetime("last_signal_at").ok());
    let throttled =
        previous_signal.filter(|at| at.to_chrono() > next.last_refused_at.to_chrono() - INTERVAL);
    if let Some(at) = throttled {
        next.last_signal_at = *at;
    }
    let metadata = bson::to_bson(&next)
        .map_err(|_| AppError::Internal("Invalid guest refusal metadata".into()))?;
    agents
        .update_one(
            filter,
            doc! {"$set": {format!("guest_approval_refusals.{service}"): metadata}},
        )
        .session(&mut *tx)
        .await?;
    if throttled.is_some() {
        return Ok(());
    }
    let Some(user) = db
        .collection::<Document>(crate::models::user::COLLECTION_NAME)
        .find_one(doc! {"_id": owner, "is_active": true})
        .projection(doc! {"user_type": 1})
        .session(&mut *tx)
        .await?
    else {
        return Ok(());
    };
    let recipients = if user.get_str("user_type").ok() == Some("org") {
        super::org_service::list_admin_user_ids(db, owner).await?
    } else {
        vec![owner.to_owned()]
    };
    for recipient in recipients {
        if notifications::enabled(db, &recipient).await?
            && !super::erasure_admission::is_erasure_accepted(db, &recipient).await?
        {
            super::erasure_admission::fence_in_session(db, &recipient, tx).await?;
            notifications::record_guest_refusal(db, tx, &recipient, agent, service).await?;
        }
    }
    Ok(())
}
