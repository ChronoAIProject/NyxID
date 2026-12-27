use chrono::Utc;
use futures::TryStreamExt;
use mongodb::bson::{self, doc};
use uuid::Uuid;

use crate::errors::{AppError, AppResult};
use crate::models::service_endpoint::{
    COLLECTION_NAME, EndpointRisk, OperationResponseContract, ServiceEndpoint,
};
use crate::services::content_type::normalize_content_type;

/// Input for creating or upserting a single endpoint.
#[derive(Clone)]
pub struct EndpointInput {
    pub data_scope: Option<crate::models::service_endpoint::DataScope>,
    pub cost_class: Option<crate::models::service_endpoint::CostClass>,
    pub execution: crate::models::service_endpoint::ExecutionKind,

    pub async_operation: Option<crate::models::async_service_operation::AsyncOperationContract>,
    pub name: String,
    pub description: Option<String>,
    pub method: String,
    pub path: String,
    pub target_id: Option<String>,
    pub parameters: Option<serde_json::Value>,
    pub request_body_schema: Option<serde_json::Value>,
    pub request_content_type: Option<String>,
    pub request_body_required: bool,
    pub response_description: Option<String>,
    pub response: OperationResponseContract,
    pub risk: Option<EndpointRisk>,
    pub supports_idempotency_key: bool,
}

/// Fields that can be updated on an existing endpoint.
#[derive(Clone, Default)]
pub struct EndpointUpdate {
    pub data_scope: Option<Option<crate::models::service_endpoint::DataScope>>,
    pub cost_class: Option<Option<crate::models::service_endpoint::CostClass>>,
    pub execution: Option<crate::models::service_endpoint::ExecutionKind>,

    pub name: Option<String>,
    pub description: Option<Option<String>>,
    pub method: Option<String>,
    pub path: Option<String>,
    pub target_id: Option<Option<String>>,
    pub parameters: Option<Option<serde_json::Value>>,
    pub request_body_schema: Option<Option<serde_json::Value>>,
    pub request_content_type: Option<Option<String>>,
    pub request_body_required: Option<bool>,
    pub response_description: Option<Option<String>>,
    pub response: Option<OperationResponseContract>,
    pub risk: Option<Option<EndpointRisk>>,
    pub supports_idempotency_key: Option<bool>,
    pub is_active: Option<bool>,
}

#[derive(Clone)]
pub enum Mutation {
    Create(EndpointInput),
    Update(String, EndpointUpdate),
    Delete(String),
    Reconcile {
        inputs: Vec<EndpointInput>,
        authoritative: bool,
    },
    SpecSync {
        inputs: Vec<EndpointInput>,
        require_empty: bool,
    },
}

fn route_shape_changed(fields: &bson::Document) -> bool {
    ["name", "method", "path", "target_id"]
        .iter()
        .any(|key| fields.contains_key(*key))
}

fn only_withdraws_operation(fields: &bson::Document) -> bool {
    fields.get_bool("is_active") == Ok(false)
        && fields.keys().all(|key| {
            key == "is_active" || (key == "publication" && fields.get_str(key) == Ok("draft"))
        })
}

enum CommitOutcome {
    Complete(Vec<ServiceEndpoint>, Vec<String>),
    ParentChanged,
}

pub async fn commit_mutation(
    db: &mongodb::Database,
    observed: &crate::models::downstream_service::DownstreamService,
    authority: Option<&super::catalog_mutation_service::Authority>,
    mutation: Mutation,
    audit_key: &[u8],
) -> AppResult<(Vec<ServiceEndpoint>, Vec<String>)> {
    match commit_mutation_inner(db, observed, authority, mutation, audit_key).await? {
        CommitOutcome::Complete(rows, withdrawn) => Ok((rows, withdrawn)),
        CommitOutcome::ParentChanged => Err(AppError::Conflict(
            "Service changed during spec sync".into(),
        )),
    }
}

/// False means the fetched parent was superseded and the caller should reload it.
/// Existing legacy endpoints are a completed no-op, not a retry.
pub(super) async fn commit_spec_sync(
    db: &mongodb::Database,
    observed: &crate::models::downstream_service::DownstreamService,
    inputs: Vec<EndpointInput>,
    require_empty: bool,
    audit_key: &[u8],
) -> AppResult<bool> {
    Ok(matches!(
        commit_mutation_inner(
            db,
            observed,
            None,
            Mutation::SpecSync {
                inputs,
                require_empty
            },
            audit_key
        )
        .await?,
        CommitOutcome::Complete(..)
    ))
}

/// Bind every publication decision to the same live parent/authority snapshot
/// as the operation write. Background sync uses the same kind fence.
async fn commit_mutation_inner(
    db: &mongodb::Database,
    observed: &crate::models::downstream_service::DownstreamService,
    authority: Option<&super::catalog_mutation_service::Authority>,
    mutation: Mutation,
    audit_key: &[u8],
) -> AppResult<CommitOutcome> {
    use crate::models::{downstream_service::OfferingKind, service_endpoint::PublicationState};
    let db = db.clone();
    let observed = observed.clone();
    let authority = authority.cloned();
    let key = zeroize::Zeroizing::new(audit_key.to_vec());
    let mut session = db.client().start_session().await?;
    session.start_transaction().and_run2(async move |session| {
        let result = async {
            let (parent, admin) = match super::catalog_mutation_service::validate_parent(&db, session, &observed, authority.as_ref()).await {
                Err(AppError::Conflict(_)) if matches!(&mutation, Mutation::SpecSync { .. }) => return Ok(CommitOutcome::ParentChanged),
                result => result?,
            };
            let tool = parent.offering_kind == OfferingKind::Tool;
            let coll = db.collection::<ServiceEndpoint>(COLLECTION_NAME);
            let rows: Vec<ServiceEndpoint> = coll.find(doc! {"service_id": &parent.id}).session(&mut *session).await?.stream(&mut *session).try_collect().await?;
            if let Mutation::SpecSync { require_empty, .. } = &mutation {
                if *require_empty && !rows.is_empty() {
                    return Ok(CommitOutcome::Complete(rows, Vec::new()));
                }
                if parent.openapi_spec_url != observed.openapi_spec_url
                    || parent.updated_at.timestamp_millis() != observed.updated_at.timestamp_millis()
                {
                    return Ok(CommitOutcome::ParentChanged);
                }
            }
            let mut inserts = Vec::new();
            let mut updates = Vec::new();
            let mut deleted = None;
            let mut withdrawn = Vec::new();
            let mut contract_changed = false;
            let initial = if tool {PublicationState::Draft} else {PublicationState::Published};
            match &mutation {
                Mutation::Create(input) => inserts.push(endpoint_from_input(&parent.id, input.clone(), initial)),
                Mutation::Update(id, input) => {
                    if tool && input.is_active.is_some() { return Err(AppError::ValidationError("Use the publication route to enable or pause tool operations".into())); }
                    let row = rows.iter().find(|row| &row.id == id).ok_or_else(|| AppError::NotFound("Endpoint not found".into()))?;
                    let fields = endpoint_update_fields(row, input.clone())?;
                    if !fields.is_empty() { contract_changed |= route_shape_changed(&fields); updates.push((row, fields)); }
                }
                Mutation::Delete(id) => {
                    if tool && (!admin || authority.is_none()) { return Err(AppError::Forbidden("Only a human Admin may delete Tool operations".into())); }
                    deleted = Some(rows.iter().find(|row| &row.id == id).ok_or_else(|| AppError::NotFound("Endpoint not found".into()))?);
                    contract_changed = true;
                }
                Mutation::Reconcile {inputs, ..} | Mutation::SpecSync {inputs, ..} => {
                    let authoritative = matches!(&mutation, Mutation::Reconcile {authoritative: true, ..});
                    let github_startup = matches!(&mutation, Mutation::Reconcile {authoritative: false, ..})
                        && authority.is_none() && parent.created_by == "system" && !parent.tools_manager_created
                        && super::catalog_spec_registry::spec_key_for_slug(&parent.slug) == Some("github");
                    let mut names = std::collections::HashSet::new();
                    for input in inputs {
                        if !names.insert(input.name.as_str()) { return Err(AppError::ValidationError("Spec contains duplicate operation names".into())); }
                        if let Some(row) = rows.iter().find(|row| row.name == input.name) {
                            let mut update = update_from_input(input.clone());
                            if github_startup && !super::catalog_spec_sync::github_stock_description(&row.name, row.description.as_deref()) {
                                update.description = None;
                            }
                            if !tool && authoritative { update.is_active = Some(true); }
                            let mut fields = endpoint_update_fields(row, update)?;
                            if row.async_operation != input.async_operation {
                                fields.insert("async_operation", bson::to_bson(&input.async_operation).map_err(|e| AppError::Internal(e.to_string()))?);
                            }
                            if !fields.is_empty() { contract_changed |= route_shape_changed(&fields); updates.push((row, fields)); }
                        } else { inserts.push(endpoint_from_input(&parent.id, input.clone(), initial)); }
                    }
                    if authoritative {
                        for row in rows.iter().filter(|row| !names.contains(row.name.as_str())) {
                            if (tool && row.publication == PublicationState::Published) || (!tool && row.is_active) {
                                let mut fields = doc! {"is_active": false};
                                if tool { fields.insert("publication", "draft"); withdrawn.push(row.name.clone()); }
                                updates.push((row, fields));
                            }
                        }
                    }
                }
            }
            if inserts.is_empty() && updates.is_empty() && deleted.is_none() { return Ok(CommitOutcome::Complete(rows, withdrawn)); }
            super::catalog_mutation_service::fence(&db, session, &observed, authority.as_ref()).await?;
            // Validate targets and names against the transaction's parent.
            for target in inserts.iter().filter_map(|row| row.target_id.as_deref())
                .chain(updates.iter().filter_map(|(_, fields)| fields.get_str("target_id").ok())) {
                super::destination_routing::validate_target_id(target)?;
                if !parent.destination_targets.contains_key(target) { return Err(AppError::ValidationError("Endpoint target is absent from the parent destination map".into())); }
                if tool && authority.is_some() && !admin { return Err(AppError::Forbidden("Tool destinations require Admin authority".into())); }
            }
            for row in &inserts {
                if rows.iter().any(|before| before.name == row.name) { return Err(AppError::Conflict("Operation name already exists".into())); }
            }
            for (row, fields) in &updates {
                // Withdrawal can disable an already-invalid operation without
                // ratifying its generation. Contract edits and reactivation
                // still require a valid generation with room to advance.
                if !only_withdraws_operation(fields) {
                    ensure_writable_operation_generation(row)?;
                    if row.operation_generation == i64::MAX { return Err(AppError::Conflict("Operation generation exhausted".into())); }
                }
                if let Ok(name) = fields.get_str("name")
                    && rows.iter().any(|before| before.id != row.id && before.name == name) {
                    return Err(AppError::Conflict("Operation name already exists".into()));
                }
            }
            let system = super::audit_service::AuditActor {user_id:"system".into(), ip_address:None, user_agent:None, api_key_id:None, api_key_name:None};
            let actor = authority.as_ref().map(|a| &a.actor).unwrap_or(&system);
            if tool && contract_changed {
                demote_tool_in_session(&db, session, &parent.id, None, Some((actor, &key))).await?;
            }
            for (row, mut fields) in updates {
                fields.insert("updated_at", bson::DateTime::now());
                if tool { fields.insert("publication", "draft"); fields.insert("is_active", false); }
                // A published row already advanced during conservative demotion.
                if row.operation_generation > 0 && row.operation_generation < i64::MAX {
                    fields.insert("operation_generation", row.operation_generation + 1);
                }
                coll.update_one(doc! {"_id": &row.id}, doc! {"$set": fields}).session(&mut *session).await?;
                if tool && withdrawn.contains(&row.name) {
                    super::audit_service::log_actor_event_in_session(&db, session, &key, actor, "tool_operation_withdrawn", serde_json::json!({"service_id":parent.id,"endpoint_id":row.id,"name":row.name,"reason":"absent_from_spec"})).await?;
                }
            }
            for row in inserts { coll.insert_one(row).session(&mut *session).await?; }
            if let Some(row) = deleted {
                coll.delete_one(doc! {"_id": &row.id}).session(&mut *session).await?;
                if tool { super::audit_service::log_actor_event_in_session(&db, session, &key, actor, "tool_operation_deleted", serde_json::json!({"service_id":parent.id,"endpoint_id":row.id,"name":row.name})).await?; }
            } else if tool {
                let event = if matches!(mutation, Mutation::Reconcile { .. } | Mutation::SpecSync { .. }) {"tool_operations_discovered"} else {"tools_manager_operations_updated"};
                super::audit_service::log_actor_event_in_session(&db, session, &key, actor, event, serde_json::json!({"service_id":parent.id,"authority":if admin {"admin"} else if authority.is_some() {"tools_manager"} else {"system"}})).await?;
            }
            Ok(CommitOutcome::Complete(coll.find(doc! {"service_id": &parent.id}).session(&mut *session).await?.stream(&mut *session).try_collect().await?, withdrawn))
        }.await;
        super::api_key_mutation_service::transaction_result(result)
    }).await.map_err(super::api_key_mutation_service::map_transaction_error)
}

/// Validate a request content type value for storage on an endpoint.
pub fn validate_request_content_type(content_type: &str) -> AppResult<()> {
    if content_type.trim().is_empty() {
        return Err(AppError::ValidationError(
            "request_content_type must not be empty".to_string(),
        ));
    }

    reqwest::header::HeaderValue::from_str(content_type).map_err(|_| {
        AppError::ValidationError("request_content_type must be a valid HTTP content type".into())
    })?;

    Ok(())
}

/// Validate the response contract's media types for storage on an endpoint.
pub fn validate_response_contract(response: &OperationResponseContract) -> AppResult<()> {
    for content_type in &response.content_types {
        if content_type.trim().is_empty()
            || reqwest::header::HeaderValue::from_str(content_type).is_err()
        {
            return Err(AppError::ValidationError(
                "response.content_types must contain valid HTTP content types".to_string(),
            ));
        }
    }
    Ok(())
}

fn normalize_response(mut response: OperationResponseContract) -> OperationResponseContract {
    response.content_types = response
        .content_types
        .into_iter()
        .map(|content_type| normalize_content_type(&content_type))
        .collect();
    response.content_types.sort_unstable();
    response.content_types.dedup();
    response
}

fn ensure_writable_operation_generation(endpoint: &ServiceEndpoint) -> AppResult<()> {
    if endpoint.operation_generation <= 0 {
        return Err(AppError::Conflict(format!(
            "Endpoint {} has an invalid operation_generation",
            endpoint.id
        )));
    }
    Ok(())
}

/// List all active endpoints for a given service.
pub async fn list_endpoints(
    db: &mongodb::Database,
    service_id: &str,
) -> AppResult<Vec<ServiceEndpoint>> {
    let coll = db.collection::<ServiceEndpoint>(COLLECTION_NAME);
    let cursor = coll
        .find(doc! { "service_id": service_id, "is_active": true })
        .await?;
    let endpoints: Vec<ServiceEndpoint> = cursor.try_collect().await?;
    Ok(endpoints)
}

pub async fn list_all_endpoints(
    db: &mongodb::Database,
    service_id: &str,
) -> AppResult<Vec<ServiceEndpoint>> {
    Ok(db
        .collection::<ServiceEndpoint>(COLLECTION_NAME)
        .find(doc! {"service_id": service_id})
        .await?
        .try_collect()
        .await?)
}

pub(crate) async fn demote_tool_in_session(
    db: &mongodb::Database,
    session: &mut mongodb::ClientSession,
    service_id: &str,
    except: Option<&str>,
    audit: Option<(&super::audit_service::AuditActor, &[u8])>,
) -> AppResult<()> {
    let coll = db.collection::<ServiceEndpoint>(COLLECTION_NAME);
    let mut filter = doc! {"service_id":service_id,"$or":[{"publication":"published"},{"publication":{"$exists":false},"is_active":true}]};
    if let Some(id) = except {
        filter.insert("_id", doc! {"$ne":id});
    }
    let rows: Vec<ServiceEndpoint> = coll
        .find(filter.clone())
        .session(&mut *session)
        .await?
        .stream(&mut *session)
        .try_collect()
        .await?;
    if rows
        .iter()
        .any(|e| e.operation_generation <= 0 || e.operation_generation == i64::MAX)
    {
        return Err(AppError::Conflict(
            "Tool operation generation invalid or exhausted".into(),
        ));
    }
    coll.update_many(filter,vec![doc! {"$set":{
        "publication":"draft","is_active":false,"updated_at":bson::DateTime::from_chrono(Utc::now()),
        "operation_generation":{"$add":[{"$ifNull":["$operation_generation",1_i64]},1_i64]}
    }}]).session(&mut *session).await?;
    let system_actor = super::audit_service::AuditActor {
        user_id: "system".into(),
        ip_address: None,
        user_agent: None,
        api_key_id: None,
        api_key_name: None,
    };
    let audit = match audit {
        Some(audit) => Some(audit),
        None => super::audit_service::audit_chain_hmac_key().map(|key| (&system_actor, key)),
    };
    if !rows.is_empty()
        && let Some((actor, key)) = audit
    {
        super::audit_service::log_actor_event_in_session(db,session,key,actor,"tool_contract_publication_demoted",serde_json::json!({"service_id":service_id,"endpoint_ids":rows.iter().map(|e|&e.id).collect::<Vec<_>>(),"reason":"contract_changed"})).await?;
    }
    Ok(())
}

pub fn endpoint_update_fields(
    existing: &ServiceEndpoint,
    updates: EndpointUpdate,
) -> AppResult<bson::Document> {
    let mut set_doc = bson::Document::new();

    if let Some(value) = updates.data_scope
        && existing.data_scope != value
    {
        set_doc.insert(
            "data_scope",
            bson::to_bson(&value).map_err(|e| AppError::Internal(e.to_string()))?,
        );
    }
    if let Some(value) = updates.cost_class
        && existing.cost_class != value
    {
        set_doc.insert(
            "cost_class",
            bson::to_bson(&value).map_err(|e| AppError::Internal(e.to_string()))?,
        );
    }
    if let Some(value) = updates.execution
        && existing.execution != value
    {
        set_doc.insert(
            "execution",
            bson::to_bson(&value).map_err(|e| AppError::Internal(e.to_string()))?,
        );
    }
    if let Some(name) = updates.name
        && existing.name != name
    {
        set_doc.insert("name", name);
    }
    if let Some(description) = updates.description
        && existing.description != description
    {
        match description {
            Some(d) => set_doc.insert("description", d),
            None => set_doc.insert("description", bson::Bson::Null),
        };
    }
    if let Some(method) = updates.method {
        let method = method.to_uppercase();
        if existing.method != method {
            set_doc.insert("method", method);
        }
    }
    if let Some(path) = updates.path
        && existing.path != path
    {
        set_doc.insert("path", path);
    }
    if let Some(target_id) = updates.target_id
        && existing.target_id != target_id
    {
        set_doc.insert("target_id", target_id);
    }
    if let Some(parameters) = updates.parameters
        && existing.parameters != parameters
    {
        match parameters {
            Some(p) => {
                let bson_val = bson::to_bson(&p)
                    .map_err(|e| AppError::Internal(format!("BSON serialization error: {e}")))?;
                set_doc.insert("parameters", bson_val);
            }
            None => {
                set_doc.insert("parameters", bson::Bson::Null);
            }
        }
    }
    if let Some(request_body_schema) = updates.request_body_schema
        && existing.request_body_schema != request_body_schema
    {
        match request_body_schema {
            Some(s) => {
                let bson_val = bson::to_bson(&s)
                    .map_err(|e| AppError::Internal(format!("BSON serialization error: {e}")))?;
                set_doc.insert("request_body_schema", bson_val);
            }
            None => {
                set_doc.insert("request_body_schema", bson::Bson::Null);
            }
        }
    }
    if let Some(request_content_type) = updates.request_content_type
        && existing.request_content_type != request_content_type
    {
        match request_content_type {
            Some(content_type) => {
                set_doc.insert("request_content_type", content_type);
            }
            None => {
                set_doc.insert("request_content_type", bson::Bson::Null);
            }
        }
    }
    if let Some(request_body_required) = updates.request_body_required
        && existing.request_body_required != request_body_required
    {
        set_doc.insert("request_body_required", request_body_required);
    }
    if let Some(response_description) = updates.response_description
        && existing.response_description != response_description
    {
        match response_description {
            Some(d) => set_doc.insert("response_description", d),
            None => set_doc.insert("response_description", bson::Bson::Null),
        };
    }
    if let Some(response) = updates.response {
        let response = normalize_response(response);
        if existing.response != response {
            let bson_val = bson::to_bson(&response)
                .map_err(|e| AppError::Internal(format!("BSON serialization error: {e}")))?;
            set_doc.insert("response", bson_val);
        }
    }
    if let Some(risk) = updates.risk
        && existing.risk != risk
    {
        match risk {
            Some(risk) => {
                set_doc.insert(
                    "risk",
                    bson::to_bson(&risk).map_err(|error| {
                        AppError::Internal(format!("BSON serialization error: {error}"))
                    })?,
                );
            }
            None => {
                set_doc.insert("risk", bson::Bson::Null);
            }
        }
    }
    if let Some(supports_idempotency_key) = updates.supports_idempotency_key
        && existing.supports_idempotency_key != supports_idempotency_key
    {
        set_doc.insert("supports_idempotency_key", supports_idempotency_key);
    }
    if let Some(is_active) = updates.is_active
        && existing.is_active != is_active
    {
        set_doc.insert("is_active", is_active);
    }

    Ok(set_doc)
}

pub fn endpoint_from_input(
    service_id: &str,
    input: EndpointInput,
    publication: crate::models::service_endpoint::PublicationState,
) -> ServiceEndpoint {
    let now = Utc::now();
    ServiceEndpoint {
        data_scope: input.data_scope,
        cost_class: input.cost_class,
        execution: input.execution,
        publication,
        async_operation: input.async_operation.clone(),
        target_id: input.target_id.clone(),
        id: Uuid::new_v4().to_string(),
        service_id: service_id.to_string(),
        name: input.name,
        description: input.description,
        method: input.method.to_uppercase(),
        path: input.path,
        parameters: input.parameters,
        request_body_schema: input.request_body_schema,
        request_content_type: input.request_content_type,
        request_body_required: input.request_body_required,
        response_description: input.response_description,
        response: normalize_response(input.response),
        risk: input.risk,
        supports_idempotency_key: input.supports_idempotency_key,
        is_active: publication == crate::models::service_endpoint::PublicationState::Published,
        operation_generation: 1,
        created_at: now,
        updated_at: now,
    }
}

pub fn update_from_input(input: EndpointInput) -> EndpointUpdate {
    EndpointUpdate {
        data_scope: Some(input.data_scope),
        cost_class: Some(input.cost_class),
        execution: Some(input.execution),
        target_id: Some(input.target_id),
        name: Some(input.name),
        description: Some(input.description),
        method: Some(input.method),
        path: Some(input.path),
        parameters: Some(input.parameters),
        request_body_schema: Some(input.request_body_schema),
        request_content_type: Some(input.request_content_type),
        request_body_required: Some(input.request_body_required),
        response_description: Some(input.response_description),
        response: Some(input.response),
        risk: Some(input.risk),
        supports_idempotency_key: Some(input.supports_idempotency_key),
        is_active: None,
    }
}

/// Delete a Tool blocker only with live Admin authority, withdrawing the entire
/// published contract in the same transaction so broader routes cannot open.
/// Fixtures invoke the production transaction; no legacy unfenced writer is
/// retained. Older endpoint tests supply their otherwise implicit parent here.
#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    pub async fn parent(
        db: &mongodb::Database,
        id: &str,
    ) -> crate::models::downstream_service::DownstreamService {
        use crate::models::downstream_service::{
            COLLECTION_NAME, DownstreamService, test_helpers::dummy_service,
        };
        let coll = db.collection::<DownstreamService>(COLLECTION_NAME);
        if let Some(row) = coll.find_one(doc! {"_id":id}).await.unwrap() {
            return row;
        }
        let mut row = dummy_service();
        row.id = id.into();
        row.slug = id.into();
        coll.insert_one(&row).await.unwrap();
        coll.find_one(doc! {"_id":id}).await.unwrap().unwrap()
    }
    pub async fn create_endpoint(
        db: &mongodb::Database,
        id: &str,
        input: EndpointInput,
    ) -> AppResult<ServiceEndpoint> {
        let name = input.name.clone();
        let rows = commit_mutation(
            db,
            &parent(db, id).await,
            None,
            Mutation::Create(input),
            &[0; 32],
        )
        .await?
        .0;
        Ok(rows.into_iter().find(|row| row.name == name).unwrap())
    }
    pub async fn update_endpoint(
        db: &mongodb::Database,
        id: &str,
        endpoint: &str,
        input: EndpointUpdate,
    ) -> AppResult<()> {
        commit_mutation(
            db,
            &parent(db, id).await,
            None,
            Mutation::Update(endpoint.into(), input),
            &[0; 32],
        )
        .await
        .map(|_| ())
    }
    pub async fn delete_endpoint(
        db: &mongodb::Database,
        id: &str,
        endpoint: &str,
    ) -> AppResult<()> {
        commit_mutation(
            db,
            &parent(db, id).await,
            None,
            Mutation::Delete(endpoint.into()),
            &[0; 32],
        )
        .await
        .map(|_| ())
    }
    async fn reconcile(
        db: &mongodb::Database,
        id: &str,
        inputs: Vec<EndpointInput>,
        authoritative: bool,
    ) -> AppResult<Vec<ServiceEndpoint>> {
        let names: Vec<_> = inputs.iter().map(|input| input.name.clone()).collect();
        let rows = commit_mutation(
            db,
            &parent(db, id).await,
            None,
            Mutation::Reconcile {
                inputs,
                authoritative,
            },
            &[0; 32],
        )
        .await?
        .0;
        Ok(rows
            .into_iter()
            .filter(|row| names.contains(&row.name))
            .collect())
    }
    pub async fn bulk_upsert_endpoints(
        db: &mongodb::Database,
        id: &str,
        inputs: Vec<EndpointInput>,
    ) -> AppResult<Vec<ServiceEndpoint>> {
        reconcile(db, id, inputs, true).await
    }
    pub async fn upsert_endpoints_additive(
        db: &mongodb::Database,
        id: &str,
        inputs: Vec<EndpointInput>,
    ) -> AppResult<Vec<ServiceEndpoint>> {
        reconcile(db, id, inputs, false).await
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use crate::test_utils::*;

    #[tokio::test]
    async fn tool_inserts_are_drafts_and_discovery_preserves_publication() {
        let Some(db) = connect_test_database("tool_endpoint_defaults").await else {
            return;
        };
        let mut service = crate::models::downstream_service::test_helpers::dummy_service();
        service.offering_kind = crate::models::downstream_service::OfferingKind::Tool;
        db.collection::<crate::models::downstream_service::DownstreamService>(
            crate::models::downstream_service::COLLECTION_NAME,
        )
        .insert_one(&service)
        .await
        .unwrap();
        let created = create_endpoint(&db, &service.id, make_input("manual", "GET", "/manual"))
            .await
            .unwrap();
        assert_eq!(
            created.publication,
            crate::models::service_endpoint::PublicationState::Draft
        );
        assert!(!created.is_active);
        let inputs = vec![make_input("discovered", "GET", "/discovered")];
        let discovered = bulk_upsert_endpoints(&db, &service.id, inputs.clone())
            .await
            .unwrap();
        assert!(!discovered[0].is_active);
        assert_eq!(
            discovered[0].publication,
            crate::models::service_endpoint::PublicationState::Draft
        );
        db.collection::<ServiceEndpoint>(COLLECTION_NAME)
            .update_one(
                doc! {"_id": &discovered[0].id},
                doc! {"$set": {"publication": "paused"}},
            )
            .await
            .unwrap();
        let repeated = bulk_upsert_endpoints(&db, &service.id, inputs)
            .await
            .unwrap();
        assert_eq!(
            repeated[0].publication,
            crate::models::service_endpoint::PublicationState::Paused
        );
        assert!(!repeated[0].is_active);
        assert!(
            db.collection::<ServiceEndpoint>(COLLECTION_NAME)
                .find_one(doc! {"_id": &created.id})
                .await
                .unwrap()
                .is_some()
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn endpoint_reconciliation_serializes_identity_and_preserves_activation() {
        let db = connect_test_database("endpoint_reconcile_identity")
            .await
            .unwrap();
        let coll = db.collection::<ServiceEndpoint>(COLLECTION_NAME);
        coll.create_index(
            mongodb::IndexModel::builder()
                .keys(doc! {"service_id":1,"name":1})
                .options(
                    mongodb::options::IndexOptions::builder()
                        .unique(true)
                        .build(),
                )
                .build(),
        )
        .await
        .unwrap();
        let old = create_endpoint(&db, "service", make_input("same", "GET", "/old"))
            .await
            .unwrap();
        coll.update_one(doc! {"_id":&old.id}, doc! {"$set":{"is_active":false}})
            .await
            .unwrap();
        let parent = parent(&db, "service").await;
        let change = Mutation::Reconcile {
            inputs: vec![make_input("same", "PATCH", "/new")],
            authoritative: false,
        };
        let (first, second) = tokio::join!(
            commit_mutation(&db, &parent, None, change.clone(), &[0; 32]),
            commit_mutation(&db, &parent, None, change, &[0; 32])
        );
        let first = first.unwrap().0;
        let second = second.unwrap().0;
        assert_eq!(first[0].operation_generation, old.operation_generation + 1);
        assert!(!first[0].is_active);
        assert_eq!(
            bson::to_document(&first[0]).unwrap(),
            bson::to_document(&second[0]).unwrap()
        );
        assert_eq!(coll.count_documents(doc! {}).await.unwrap(), 1);
        coll.create_index(
            mongodb::IndexModel::builder()
                .keys(doc! {"path":1})
                .options(
                    mongodb::options::IndexOptions::builder()
                        .unique(true)
                        .build(),
                )
                .build(),
        )
        .await
        .unwrap();
        assert!(matches!(
            upsert_endpoints_additive(&db, "service", vec![make_input("different", "GET", "/new")])
                .await,
            Err(AppError::DatabaseError(_))
        ));
        let activated =
            bulk_upsert_endpoints(&db, "service", vec![make_input("same", "PATCH", "/new")])
                .await
                .unwrap();
        assert!(activated[0].is_active);
        assert_eq!(
            activated[0].operation_generation,
            old.operation_generation + 2
        );
        db.drop().await.unwrap();
    }

    fn make_input(name: &str, method: &str, path: &str) -> EndpointInput {
        EndpointInput {
            data_scope: None,
            cost_class: None,
            execution: Default::default(),
            async_operation: None,
            target_id: None,
            name: name.to_string(),
            description: Some(format!("{name} endpoint")),
            method: method.to_string(),
            path: path.to_string(),
            parameters: None,
            request_body_schema: None,
            request_content_type: None,
            request_body_required: false,
            response_description: None,
            response: OperationResponseContract::default(),
            risk: None,
            supports_idempotency_key: false,
        }
    }

    fn empty_update() -> EndpointUpdate {
        EndpointUpdate {
            data_scope: None,
            cost_class: None,
            execution: None,
            target_id: None,
            name: None,
            description: None,
            method: None,
            path: None,
            parameters: None,
            request_body_schema: None,
            request_content_type: None,
            request_body_required: None,
            response_description: None,
            response: None,
            risk: None,
            supports_idempotency_key: None,
            is_active: None,
        }
    }

    async fn load_endpoint(db: &mongodb::Database, endpoint_id: &str) -> ServiceEndpoint {
        db.collection::<ServiceEndpoint>(COLLECTION_NAME)
            .find_one(doc! { "_id": endpoint_id })
            .await
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn test_create_endpoint() {
        let Some(db) = connect_test_database("svc_endpoint").await else {
            return;
        };
        let service_id = Uuid::new_v4().to_string();

        let ep = create_endpoint(&db, &service_id, make_input("list_users", "get", "/users"))
            .await
            .unwrap();

        assert_eq!(ep.service_id, service_id);
        assert_eq!(ep.name, "list_users");
        assert_eq!(ep.method, "GET");
        assert_eq!(ep.path, "/users");
        assert!(ep.is_active);
        assert_eq!(ep.operation_generation, 1);
    }

    #[tokio::test]
    async fn operation_generation_tracks_only_semantic_endpoint_changes() {
        let Some(db) = connect_test_database("svc_endpoint_generation_lifecycle").await else {
            return;
        };
        let service_id = Uuid::new_v4().to_string();
        let endpoint = create_endpoint(&db, &service_id, make_input("generation", "get", "/items"))
            .await
            .unwrap();
        assert_eq!(endpoint.operation_generation, 1);

        let mut no_op = empty_update();
        no_op.path = Some("/items".to_string());
        update_endpoint(&db, &service_id, &endpoint.id, no_op)
            .await
            .unwrap();
        assert_eq!(
            load_endpoint(&db, &endpoint.id).await.operation_generation,
            1
        );

        let mut semantic = empty_update();
        semantic.supports_idempotency_key = Some(true);
        update_endpoint(&db, &service_id, &endpoint.id, semantic)
            .await
            .unwrap();
        assert_eq!(
            load_endpoint(&db, &endpoint.id).await.operation_generation,
            2
        );

        let mut deactivate = empty_update();
        deactivate.is_active = Some(false);
        update_endpoint(&db, &service_id, &endpoint.id, deactivate)
            .await
            .unwrap();
        assert_eq!(
            load_endpoint(&db, &endpoint.id).await.operation_generation,
            3
        );

        let mut reactivate = empty_update();
        reactivate.is_active = Some(true);
        update_endpoint(&db, &service_id, &endpoint.id, reactivate)
            .await
            .unwrap();
        assert_eq!(
            load_endpoint(&db, &endpoint.id).await.operation_generation,
            4
        );

        let mut repeated_reactivation = empty_update();
        repeated_reactivation.is_active = Some(true);
        update_endpoint(&db, &service_id, &endpoint.id, repeated_reactivation)
            .await
            .unwrap();
        assert_eq!(
            load_endpoint(&db, &endpoint.id).await.operation_generation,
            4
        );
    }

    #[tokio::test]
    async fn legacy_missing_generation_advances_from_one_to_two_on_semantic_writes() {
        let Some(db) = connect_test_database("svc_endpoint_legacy_generation_write").await else {
            return;
        };
        let direct_service_id = Uuid::new_v4().to_string();
        let direct = create_endpoint(
            &db,
            &direct_service_id,
            make_input("direct_legacy", "get", "/direct"),
        )
        .await
        .unwrap();
        let coll = db.collection::<ServiceEndpoint>(COLLECTION_NAME);
        coll.update_one(
            doc! { "_id": &direct.id },
            doc! { "$unset": { "operation_generation": "" } },
        )
        .await
        .unwrap();

        let mut direct_update = empty_update();
        direct_update.description = Some(Some("$direct-literal".to_string()));
        update_endpoint(&db, &direct_service_id, &direct.id, direct_update)
            .await
            .unwrap();
        let direct = load_endpoint(&db, &direct.id).await;
        assert_eq!(direct.operation_generation, 2);
        assert_eq!(direct.description.as_deref(), Some("$direct-literal"));

        let bulk_service_id = Uuid::new_v4().to_string();
        let original = make_input("bulk_legacy", "get", "/bulk");
        let bulk = create_endpoint(&db, &bulk_service_id, original.clone())
            .await
            .unwrap();
        coll.update_one(
            doc! { "_id": &bulk.id },
            doc! { "$unset": { "operation_generation": "" } },
        )
        .await
        .unwrap();
        let mut changed = original;
        changed.description = Some("$bulk-literal".to_string());
        changed.path = "/bulk-v2".to_string();

        let updated = bulk_upsert_endpoints(&db, &bulk_service_id, vec![changed])
            .await
            .unwrap()
            .remove(0);
        assert_eq!(updated.operation_generation, 2);
        assert_eq!(updated.description.as_deref(), Some("$bulk-literal"));
        assert_eq!(updated.path, "/bulk-v2");
    }

    #[tokio::test]
    async fn explicit_invalid_generation_is_never_ratified_by_endpoint_writes() {
        let Some(db) = connect_test_database("svc_endpoint_invalid_generation_write").await else {
            return;
        };
        let service_id = Uuid::new_v4().to_string();
        let endpoint = create_endpoint(
            &db,
            &service_id,
            make_input("invalid_generation", "get", "/original"),
        )
        .await
        .unwrap();
        db.collection::<ServiceEndpoint>(COLLECTION_NAME)
            .update_one(
                doc! { "_id": &endpoint.id },
                doc! { "$set": { "operation_generation": 0_i64 } },
            )
            .await
            .unwrap();

        let mut update = empty_update();
        update.path = Some("/must-not-apply".to_string());
        let error = update_endpoint(&db, &service_id, &endpoint.id, update)
            .await
            .unwrap_err();
        assert!(matches!(error, AppError::Conflict(_)));
        let unchanged = load_endpoint(&db, &endpoint.id).await;
        assert_eq!(unchanged.path, "/original");
        assert_eq!(unchanged.operation_generation, 0);

        bulk_upsert_endpoints(&db, &service_id, Vec::new())
            .await
            .unwrap();
        let deactivated = load_endpoint(&db, &endpoint.id).await;
        assert!(!deactivated.is_active);
        assert_eq!(deactivated.operation_generation, 0);
    }

    #[tokio::test]
    async fn operation_generation_is_stable_across_bulk_and_additive_reconciliation() {
        let Some(db) = connect_test_database("svc_endpoint_generation_reconcile").await else {
            return;
        };
        let service_id = Uuid::new_v4().to_string();
        let original = make_input("generation", "get", "/items");
        let created = bulk_upsert_endpoints(&db, &service_id, vec![original.clone()])
            .await
            .unwrap()
            .remove(0);
        assert_eq!(created.operation_generation, 1);

        let unchanged = bulk_upsert_endpoints(&db, &service_id, vec![original.clone()])
            .await
            .unwrap()
            .remove(0);
        assert_eq!(unchanged.operation_generation, 1);

        let mut changed = original.clone();
        changed.path = "/items-v2".to_string();
        let updated = bulk_upsert_endpoints(&db, &service_id, vec![changed.clone()])
            .await
            .unwrap()
            .remove(0);
        assert_eq!(updated.operation_generation, 2);
        let stable = upsert_endpoints_additive(&db, &service_id, vec![changed.clone()])
            .await
            .unwrap()
            .remove(0);
        assert_eq!(stable.operation_generation, 2);

        bulk_upsert_endpoints(&db, &service_id, Vec::new())
            .await
            .unwrap();
        bulk_upsert_endpoints(&db, &service_id, Vec::new())
            .await
            .unwrap();
        let inactive = db
            .collection::<ServiceEndpoint>(COLLECTION_NAME)
            .find_one(doc! { "_id": &created.id })
            .await
            .unwrap()
            .unwrap();
        assert!(!inactive.is_active);
        assert_eq!(inactive.operation_generation, 3);

        let reactivated = bulk_upsert_endpoints(&db, &service_id, vec![changed.clone()])
            .await
            .unwrap()
            .remove(0);
        assert!(reactivated.is_active);
        assert_eq!(reactivated.operation_generation, 4);
        let stable = upsert_endpoints_additive(&db, &service_id, vec![changed])
            .await
            .unwrap()
            .remove(0);
        assert_eq!(stable.operation_generation, 4);
    }

    #[tokio::test]
    async fn test_list_endpoints_filters_inactive() {
        let Some(db) = connect_test_database("svc_endpoint").await else {
            return;
        };
        let service_id = Uuid::new_v4().to_string();

        create_endpoint(&db, &service_id, make_input("active_ep", "get", "/a"))
            .await
            .unwrap();
        let inactive = create_endpoint(&db, &service_id, make_input("inactive_ep", "post", "/b"))
            .await
            .unwrap();

        db.collection::<ServiceEndpoint>(COLLECTION_NAME)
            .update_one(
                doc! { "_id": &inactive.id },
                doc! { "$set": { "is_active": false } },
            )
            .await
            .unwrap();

        let endpoints = list_endpoints(&db, &service_id).await.unwrap();
        assert_eq!(endpoints.len(), 1);
        assert_eq!(endpoints[0].name, "active_ep");
    }

    #[tokio::test]
    async fn test_update_endpoint_partial() {
        let Some(db) = connect_test_database("svc_endpoint").await else {
            return;
        };
        let service_id = Uuid::new_v4().to_string();

        let ep = create_endpoint(&db, &service_id, make_input("ep1", "get", "/old"))
            .await
            .unwrap();

        update_endpoint(
            &db,
            &service_id,
            &ep.id,
            EndpointUpdate {
                data_scope: None,
                cost_class: None,
                execution: None,
                target_id: None,
                name: Some("ep1_renamed".to_string()),
                description: None,
                method: Some("post".to_string()),
                path: Some("/new".to_string()),
                parameters: None,
                request_body_schema: None,
                request_content_type: None,
                request_body_required: None,
                response_description: None,
                response: None,
                risk: None,
                supports_idempotency_key: None,
                is_active: None,
            },
        )
        .await
        .unwrap();

        let updated = db
            .collection::<ServiceEndpoint>(COLLECTION_NAME)
            .find_one(doc! { "_id": &ep.id })
            .await
            .unwrap()
            .unwrap();

        assert_eq!(updated.name, "ep1_renamed");
        assert_eq!(updated.method, "POST");
        assert_eq!(updated.path, "/new");
    }

    #[tokio::test]
    async fn test_update_endpoint_not_found() {
        let Some(db) = connect_test_database("svc_endpoint").await else {
            return;
        };

        let result = update_endpoint(
            &db,
            "service-alpha",
            "nonexistent-id",
            EndpointUpdate {
                data_scope: None,
                cost_class: None,
                execution: None,
                target_id: None,
                name: Some("x".to_string()),
                description: None,
                method: None,
                path: None,
                parameters: None,
                request_body_schema: None,
                request_content_type: None,
                request_body_required: None,
                response_description: None,
                response: None,
                risk: None,
                supports_idempotency_key: None,
                is_active: None,
            },
        )
        .await;

        assert!(result.is_err());
    }

    #[tokio::test]
    async fn update_endpoint_rejects_endpoint_owned_by_another_service() {
        let Some(db) = connect_test_database("svc_endpoint_update_owner").await else {
            return;
        };
        let owner_service_id = Uuid::new_v4().to_string();
        let other_service_id = Uuid::new_v4().to_string();
        let endpoint = create_endpoint(
            &db,
            &other_service_id,
            make_input("other_endpoint", "get", "/original"),
        )
        .await
        .unwrap();

        let result = update_endpoint(
            &db,
            &owner_service_id,
            &endpoint.id,
            EndpointUpdate {
                data_scope: None,
                cost_class: None,
                execution: None,
                target_id: None,
                name: None,
                description: None,
                method: None,
                path: Some("/unauthorized".to_string()),
                parameters: None,
                request_body_schema: None,
                request_content_type: None,
                request_body_required: None,
                response_description: None,
                response: None,
                risk: None,
                supports_idempotency_key: None,
                is_active: None,
            },
        )
        .await;

        assert!(matches!(result, Err(AppError::NotFound(_))));
        let persisted = db
            .collection::<ServiceEndpoint>(COLLECTION_NAME)
            .find_one(doc! { "_id": &endpoint.id })
            .await
            .unwrap()
            .unwrap();
        assert_eq!(persisted.path, "/original");
        assert_eq!(persisted.operation_generation, 1);
    }

    #[tokio::test]
    async fn test_delete_endpoint() {
        let Some(db) = connect_test_database("svc_endpoint").await else {
            return;
        };
        let service_id = Uuid::new_v4().to_string();

        let ep = create_endpoint(&db, &service_id, make_input("to_delete", "delete", "/x"))
            .await
            .unwrap();
        delete_endpoint(&db, &service_id, &ep.id).await.unwrap();

        let count = db
            .collection::<ServiceEndpoint>(COLLECTION_NAME)
            .count_documents(doc! { "_id": &ep.id })
            .await
            .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn delete_and_recreate_gets_a_new_producer_identity() {
        let Some(db) = connect_test_database("svc_endpoint_generation_recreate").await else {
            return;
        };
        let service_id = Uuid::new_v4().to_string();
        let first = create_endpoint(&db, &service_id, make_input("recreated", "get", "/items"))
            .await
            .unwrap();
        delete_endpoint(&db, &service_id, &first.id).await.unwrap();
        let second = create_endpoint(&db, &service_id, make_input("recreated", "get", "/items"))
            .await
            .unwrap();

        assert_ne!(first.id, second.id, "delete/recreate must not form an ABA");
        assert_eq!(first.operation_generation, 1);
        assert_eq!(second.operation_generation, 1);
    }

    #[tokio::test]
    async fn test_delete_endpoint_not_found() {
        let Some(db) = connect_test_database("svc_endpoint").await else {
            return;
        };

        let result = delete_endpoint(&db, "service-alpha", "nonexistent-id").await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn delete_endpoint_rejects_endpoint_owned_by_another_service() {
        let Some(db) = connect_test_database("svc_endpoint_delete_owner").await else {
            return;
        };
        let owner_service_id = Uuid::new_v4().to_string();
        let other_service_id = Uuid::new_v4().to_string();
        let endpoint = create_endpoint(
            &db,
            &other_service_id,
            make_input("other_endpoint", "get", "/original"),
        )
        .await
        .unwrap();

        let result = delete_endpoint(&db, &owner_service_id, &endpoint.id).await;

        assert!(matches!(result, Err(AppError::NotFound(_))));
        assert_eq!(
            db.collection::<ServiceEndpoint>(COLLECTION_NAME)
                .count_documents(doc! { "_id": &endpoint.id })
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn test_bulk_upsert_endpoints() {
        let Some(db) = connect_test_database("svc_endpoint").await else {
            return;
        };
        let service_id = Uuid::new_v4().to_string();

        create_endpoint(&db, &service_id, make_input("ep_a", "get", "/a"))
            .await
            .unwrap();
        create_endpoint(&db, &service_id, make_input("ep_b", "get", "/b"))
            .await
            .unwrap();
        create_endpoint(&db, &service_id, make_input("ep_c", "get", "/c"))
            .await
            .unwrap();

        let inputs = vec![
            make_input("ep_a", "put", "/a_updated"),
            make_input("ep_d", "post", "/d_new"),
        ];
        let results = bulk_upsert_endpoints(&db, &service_id, inputs)
            .await
            .unwrap();

        assert_eq!(results.len(), 2);
        assert_eq!(results[0].name, "ep_a");
        assert_eq!(results[0].method, "PUT");
        assert_eq!(results[0].path, "/a_updated");
        assert_eq!(results[1].name, "ep_d");

        let active = list_endpoints(&db, &service_id).await.unwrap();
        let active_names: Vec<&str> = active.iter().map(|e| e.name.as_str()).collect();
        assert!(active_names.contains(&"ep_a"));
        assert!(active_names.contains(&"ep_d"));
        assert!(!active_names.contains(&"ep_b"));
        assert!(!active_names.contains(&"ep_c"));
    }

    #[tokio::test]
    async fn empty_bulk_reconcile_deactivates_all_endpoints_and_bumps_generation_once() {
        let Some(db) = connect_test_database("svc_endpoint_bulk_empty").await else {
            return;
        };
        let service_id = Uuid::new_v4().to_string();
        let first = create_endpoint(&db, &service_id, make_input("ep_a", "get", "/a"))
            .await
            .unwrap();
        let second = create_endpoint(&db, &service_id, make_input("ep_b", "post", "/b"))
            .await
            .unwrap();

        let result = bulk_upsert_endpoints(&db, &service_id, Vec::new())
            .await
            .unwrap();

        assert!(result.is_empty());
        let mut persisted = db
            .collection::<ServiceEndpoint>(COLLECTION_NAME)
            .find(doc! { "_id": { "$in": [&first.id, &second.id] } })
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        persisted.sort_by(|left, right| left.id.cmp(&right.id));
        assert_eq!(persisted.len(), 2);
        assert!(persisted.iter().all(|endpoint| !endpoint.is_active));
        assert!(
            persisted
                .iter()
                .all(|endpoint| endpoint.operation_generation == 2)
        );

        bulk_upsert_endpoints(&db, &service_id, Vec::new())
            .await
            .unwrap();
        let generations = db
            .collection::<ServiceEndpoint>(COLLECTION_NAME)
            .find(doc! { "_id": { "$in": [&first.id, &second.id] } })
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert!(
            generations
                .iter()
                .all(|endpoint| endpoint.operation_generation == 2),
            "already inactive rows must not churn generation on repeat reconcile"
        );
    }

    #[tokio::test]
    async fn bulk_upsert_reactivates_on_admin_reconcile() {
        let Some(db) = connect_test_database("svc_endpoint_bulk_reactivate").await else {
            return;
        };
        let service_id = Uuid::new_v4().to_string();
        let endpoint = create_endpoint(&db, &service_id, make_input("reactivate", "get", "/old"))
            .await
            .unwrap();

        db.collection::<ServiceEndpoint>(COLLECTION_NAME)
            .update_one(
                doc! { "_id": &endpoint.id },
                doc! { "$set": { "is_active": false } },
            )
            .await
            .unwrap();

        let results = bulk_upsert_endpoints(
            &db,
            &service_id,
            vec![make_input("reactivate", "get", "/updated")],
        )
        .await
        .unwrap();
        assert!(results[0].is_active);

        let stored = db
            .collection::<ServiceEndpoint>(COLLECTION_NAME)
            .find_one(doc! { "_id": &endpoint.id })
            .await
            .unwrap()
            .unwrap();
        assert!(stored.is_active);
    }

    #[tokio::test]
    async fn preserve_existing_returns_stored_activation() {
        let Some(db) = connect_test_database("svc_endpoint_preserve_activation").await else {
            return;
        };
        let service_id = Uuid::new_v4().to_string();
        let endpoint = create_endpoint(&db, &service_id, make_input("preserve", "get", "/old"))
            .await
            .unwrap();

        db.collection::<ServiceEndpoint>(COLLECTION_NAME)
            .update_one(
                doc! { "_id": &endpoint.id },
                doc! { "$set": { "is_active": false } },
            )
            .await
            .unwrap();

        let results = upsert_endpoints_additive(
            &db,
            &service_id,
            vec![make_input("preserve", "get", "/refreshed")],
        )
        .await
        .unwrap();
        assert!(!results[0].is_active);

        let stored = db
            .collection::<ServiceEndpoint>(COLLECTION_NAME)
            .find_one(doc! { "_id": &endpoint.id })
            .await
            .unwrap()
            .unwrap();
        assert!(!stored.is_active);
        assert_eq!(stored.path, "/refreshed");
    }
}
