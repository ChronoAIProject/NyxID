use super::*;
use crate::models::async_service_operation::AsyncServiceOperation;

enum Projection<'a> {
    Execution,
    Action(&'a acks::ChatAuthority),
    ModelComparison(Option<&'a acks::ChatAuthority>),
    Workspace(Workspace<'a>),
}

enum Workspace<'a> {
    Poll(&'a AsyncServiceOperation),
    Checkpoint(&'a AsyncServiceOperation),
}

/// A digest only: no key material, downstream arguments or internal authority
/// metadata is exposed to the model or forwarded to a provider.
fn connection_projection<'a>(
    db: &'a Database,
    id: &'a str,
    api_key_id: &'a str,
    purpose: Projection<'a>,
) -> futures::future::BoxFuture<'a, AppResult<Value>> {
    Box::pin(async move {
        let chat = match &purpose {
            Projection::ModelComparison(Some(chat)) if chat.api_key_id == api_key_id => Some(*chat),
            _ => None,
        };
        let (service, inputs) = current_connection(db, id, chat)
            .await?
            .ok_or_else(|| AppError::NotFound("Service connection unavailable".into()))?;
        projection_for_service(db, service, api_key_id, purpose, inputs).await
    })
}

/// Catalog inputs for one projection. The platform comparison also reads
/// the current key and thread in the same command. An override credential,
/// when present, is still loaded separately.
#[derive(serde::Deserialize)]
struct CatalogInputs {
    endpoint: UserEndpoint,
    catalog: Document,
    binding: Option<Document>,
    nodes: Vec<crate::models::node_service_binding::NodeServiceBinding>,
}

pub(super) struct ComparisonInputs {
    catalog: CatalogInputs,
    actor: (ApiKey, Box<acks::BoundThread>),
}

#[derive(serde::Deserialize)]
struct JoinedComparison {
    service: UserService,
    inputs: CatalogInputs,
    actor: acks::ModelThread,
}

/// The result belongs only to this comparison. Join from the active connection
/// and validate the exact thread as in the standalone reader. A missing join,
/// oversized document or non-personal route falls back to the full readers.
pub(super) async fn current_connection(
    db: &Database,
    id: &str,
    chat: Option<&acks::ChatAuthority>,
) -> AppResult<Option<(UserService, Option<Box<ComparisonInputs>>)>> {
    if let Some(chat) = chat.filter(|c| personal_reader(c)) {
        let user = &chat.user_id;
        let key = &chat.api_key_id;
        let pipeline = [
            doc! {"$match":{"_id":id,"is_active":true,"user_id":user,
            "catalog_service_id":{"$type":"string"},"endpoint_id":{"$type":"string"},
            "$or":[{"credential_binding":"platform"},{"credential_binding":null,"api_key_id":null,
              "source":crate::models::user_service::AUTO_PROVISION_SOURCE}]}},
            doc! {"$replaceWith":{"service":"$$ROOT"}},
            doc! {"$lookup":{"from":"downstream_services","localField":"service.catalog_service_id",
            "foreignField":"_id","let":{"ep":"$service.endpoint_id","cat":"$service.catalog_service_id"},
            "pipeline":catalog_pipeline(user,id,key),"as":"inputs"}},
            doc! {"$unwind":"$inputs"},
            doc! {"$lookup":{"from":"assistant_agent_credentials",
            "pipeline":acks::binding_pipeline(user,key),"as":"actor"}},
            doc! {"$unwind":"$actor"},
            doc! {"$match":{"$expr":{"$lt":[{"$bsonSize":"$$ROOT"},16*1024*1024]}}},
        ];
        if let Some(row) = db
            .collection::<Document>("user_services")
            .aggregate(pipeline)
            .with_type::<JoinedComparison>()
            .await?
            .try_next()
            .await?
            && row.service.user_id == *user
            && crate::services::platform_key_service::binding(&row.service) == "platform"
            && let Some(actor) = acks::validate_binding(db, user, key, row.actor).await?
        {
            return Ok(Some((
                row.service,
                Some(Box::new(ComparisonInputs {
                    catalog: row.inputs,
                    actor,
                })),
            )));
        }
    }
    Ok(
        crate::services::user_service_service::find_user_service_by_id(db, id)
            .await?
            .map(|s| (s, None)),
    )
}

fn catalog_pipeline(user: &str, id: &str, key: &str) -> Vec<Document> {
    vec![
        doc! {"$match":{"is_active":true}},
        doc! {"$project":{"execution_dispatch_fence":0}},
        doc! {"$replaceWith":{"catalog":"$$ROOT"}},
        doc! {"$lookup":{"from":"user_endpoints","pipeline":[
            {"$match":{"user_id":user,"$expr":{"$eq":["$_id","$$ep"]}}}
        ],"as":"endpoint"}},
        doc! {"$unwind":"$endpoint"},
        doc! {"$lookup":{"from":"agent_service_bindings","pipeline":[
            {"$match":{"api_key_id":key,"user_service_id":id}},
            {"$limit":1},{"$project":{"execution_dispatch_fence":0}}
        ],"as":"bindings"}},
        doc! {"$lookup":{"from":"node_service_bindings","pipeline":[
            {"$match":{"user_id":user,"$expr":{"$eq":["$service_id","$$cat"]},"is_active":true}},
            {"$sort":{"priority":1}},{"$limit":65}
        ],"as":"nodes"}},
        doc! {"$project":{"catalog":1,"endpoint":1,"nodes":1,
        "binding":{"$arrayElemAt":["$bindings",0]}}},
        // Oversized projections and long node lists use the original readers.
        // Never hash a truncated route or return a document above BSON's limit.
        doc! {"$match":{"nodes.64":{"$exists":false},
        "$expr":{"$lt":[{"$bsonSize":"$$ROOT"},16 * 1024 * 1024]}}},
    ]
}

async fn catalog_inputs(
    db: &Database,
    service: &UserService,
    catalog: &str,
    key: &str,
) -> AppResult<Option<CatalogInputs>> {
    let mut pipeline = catalog_pipeline(&service.user_id, &service.id, key);
    pipeline[0] = doc! {"$match":{"_id":catalog,"is_active":true}};
    Ok(db
        .collection::<Document>("downstream_services")
        .aggregate(pipeline)
        .let_vars(doc! {"ep":{"$literal":&service.endpoint_id},"cat":{"$literal":catalog}})
        .with_type::<CatalogInputs>()
        .await?
        .try_next()
        .await?)
}

fn projection_for_service<'a>(
    db: &'a Database,
    service: UserService,
    api_key_id: &'a str,
    purpose: Projection<'a>,
    comparison: Option<Box<ComparisonInputs>>,
) -> futures::future::BoxFuture<'a, AppResult<Value>> {
    Box::pin(async move {
        let (joined, actor_inputs) = comparison
            .map(|v| (Some(v.catalog), Some(v.actor)))
            .unwrap_or_default();
        let id = service.id.as_str();
        let endpoint = async {
            crate::services::service_history::collection::<UserEndpoint>(db, "user_endpoints")
                .find_one(doc! {"_id": &service.endpoint_id, "user_id": &service.user_id})
                .await?
                .ok_or_else(|| AppError::NotFound("Service destination unavailable".into()))
        };
        // Switching to a platform key deliberately retains the saved BYOK key.
        // That inactive credential must not block or invalidate the selected
        // platform route when it is subsequently deleted or rotated.
        let platform = crate::services::platform_key_service::binding(&service) == "platform";
        let credential = async {
            Ok::<_, AppError>(if let Some(key) = active_user_key(&service) {
                let key = db
                    .collection::<UserApiKey>("user_api_keys")
                    .find_one(doc! {"_id": key, "user_id": &service.user_id})
                    .await?
                    .ok_or_else(|| AppError::NotFound("Service credential unavailable".into()))?;
                json!({"id": key.id, "owner": key.user_id, "epoch": key.credential_epoch,
            "provider": key.provider_config_id, "connection": key.connection_id, "source": key.credential_source})
            } else {
                Value::Null
            })
        };
        // Catalog updates, including destination/policy/publication/credential changes,
        // invalidate pending consent. Lazy OAuth refresh is intentionally absent.
        let catalog = async {
            Ok::<_, AppError>(if let Some(id) = &service.catalog_service_id {
                db.collection::<Document>("downstream_services")
                    .find_one(doc! {"_id": id, "is_active": true})
                    // The coordinator writes this transaction lock on every
                    // admitted effect. It is not a change to execution authority.
                    .projection(doc! {"execution_dispatch_fence": 0})
                    .await?
                    .ok_or_else(|| AppError::NotFound("Catalog service unavailable".into()))?
            } else {
                Document::new()
            })
        };
        let agent_binding = async {
            db.collection::<Document>("agent_service_bindings")
                .find_one(doc! {
                    "api_key_id": api_key_id, "user_service_id": id,
                })
                .projection(doc! {"execution_dispatch_fence": 0})
                .await
                .map_err(AppError::from)
        };
        // For a linked service the active row above already proves the first
        // (same owner) branch of find_effective_service_owner.
        let configured_nodes = async {
            use crate::services::node_routing_service;
            if let Some(catalog_id) = &service.catalog_service_id {
                node_routing_service::configured_nodes_for_owner(db, &service.user_id, catalog_id)
                    .await
            } else {
                node_routing_service::list_configured_binding_node_ids(db, &service.user_id, id)
                    .await
            }
        };
        // Read the active credential once, concurrently with the inputs
        // that can be joined. An oversized route falls back to complete
        // readers without reloading the credential or truncating the digest.
        let inputs = async {
            if !matches!(purpose, Projection::Workspace(_))
                && let Some(catalog_id) = service.catalog_service_id.as_deref()
                && let Some(rows) = match joined {
                    Some(rows) => Some(rows),
                    None => Box::pin(catalog_inputs(db, &service, catalog_id, api_key_id)).await?,
                }
            {
                return Ok((
                    rows.endpoint,
                    rows.catalog,
                    rows.binding,
                    crate::services::node_routing_service::collect_ordered_node_ids(
                        None, rows.nodes,
                    ),
                ));
            }
            tokio::try_join!(endpoint, catalog, agent_binding, configured_nodes)
        };
        let (credential, (endpoint, catalog, agent_binding, configured_nodes)) =
            tokio::try_join!(credential, Box::pin(inputs))?;
        let override_key = if let Some(key) = agent_binding
            .as_ref()
            .and_then(|row| row.get_str("user_api_key_id").ok())
        {
            db.collection::<Document>("user_api_keys").find_one(doc! {"_id": key}).projection(doc! {
            "_id": 1, "user_id": 1, "credential_epoch": 1, "provider_config_id": 1, "connection_id": 1,
        }).await?
        } else {
            None
        };
        // Select the reader before doing any speculative credential work.
        // The authenticated chat is only a hint. The join independently
        // checks ownership, key class, active state and thread identity.
        let actor = match &purpose {
            Projection::Action(chat) => Some(*chat),
            Projection::ModelComparison(chat) if platform => *chat,
            _ => None,
        };
        let personal = if actor_inputs.is_some() {
            actor_inputs
        } else if let Some(chat) = actor
            && personal_reader(chat)
            && chat.api_key_id == api_key_id
            && service.user_id == chat.user_id
        {
            Box::pin(acks::model_binding_inputs(db, &service.user_id, api_key_id)).await?
        } else {
            None
        };
        let (key, thread) = match personal {
            Some((key, thread)) => (key, Some(thread)),
            None => (
                db.collection::<ApiKey>("api_keys")
                    .find_one(doc! {"_id":api_key_id,"is_active":true})
                    .await?
                    .ok_or_else(|| AppError::Forbidden("Assistant credential revoked".into()))?,
                None,
            ),
        };
        crate::services::key_service::client_keys::require_current(db, &key).await?;
        if key.expires_at.is_some_and(|at| at <= Utc::now()) {
            return Err(AppError::Forbidden("Assistant credential expired".into()));
        }
        let (access, mode) = if let Projection::Workspace(watch) = purpose {
            use crate::services::guild::worker::service_jobs;
            let agent = match watch {
                Workspace::Poll(w) => service_jobs::polling_thread(db, w, &key).await?.1,
                Workspace::Checkpoint(w) => service_jobs::watch_agent(db, w, &key).await?,
            };
            let mode = match agent.access_mode_override {
                Some(mode) => mode,
                None => {
                    crate::services::assistant_settings_service::get(db, &key.user_id)
                        .await?
                        .access_mode
                }
            };
            (None, Some(mode))
        } else {
            let access =
                crate::services::org_agent_service::resolve_credential_access(db, &key).await?;
            // model_projection_matches replaces the mode before hashing each
            // compatible binding. Actions and persisted digests still need it.
            let personal_model = matches!(purpose, Projection::ModelComparison(_))
                && platform
                && service.user_id == key.user_id
                && access.is_none();
            let mode = acks::binding_access_mode(db, &key, personal_model, thread).await?;
            (access, mode)
        };
        let allowed = crate::services::key_service::effective_allowed_service_ids_with_access(
            db,
            &key,
            access.as_deref(),
        )
        .await?;
        let nodes =
            crate::services::org_agent_service::key_nodes(db, &key, access.as_deref()).await?;
        let shared_policy = if access.as_ref().is_some_and(|a| a.shared().is_some()) {
            let approval: Vec<Document> = db.collection("service_approval_configs")
                .find(doc! {"user_id": {"$in": [&service.user_id, &key.user_id]}, "service_id": {"$in": [Some(service.id.as_str()), service.catalog_service_id.as_deref()]}})
                .projection(doc! {"execution_dispatch_fence": 0})
                .sort(doc! {"_id": 1}).await?.try_collect().await?;
            let notifications: Vec<Document> = db
                .collection("notification_channels")
                .find(doc! {"user_id": {"$in": [&service.user_id, &key.user_id]}})
                .projection(doc! {"_id": 1, "approval_required": 1})
                .sort(doc! {"_id": 1})
                .await?
                .try_collect()
                .await?;
            let endpoints: Vec<Document> = db.collection("service_endpoints")
                .find(doc! {"service_id": service.catalog_service_id.as_deref().unwrap_or(id)})
                .projection(doc! {"_id": 1, "method": 1, "path": 1, "risk": 1, "destructive": 1, "changes_existing": 1, "operation_generation": 1, "is_active": 1, "publication": 1})
                .sort(doc! {"_id": 1}).await?.try_collect().await?;
            json!({"approval": approval, "notifications": notifications, "operations": endpoints})
        } else {
            Value::Null
        };
        let authority = json!({"owner":key.user_id,"expires":key.expires_at,"scopes":key.assistant_operation_scopes,
        "allowed":allowed,"all_services":key.allow_all_services,"nodes":nodes,"mode":mode});
        let mut service = serde_json::to_value(&service)
            .map_err(|_| AppError::Internal("Connection projection failed".into()))?;
        if platform {
            service["api_key_id"] = Value::Null;
        }
        let mut endpoint = serde_json::to_value(endpoint)
            .map_err(|_| AppError::Internal("Connection projection failed".into()))?;
        let mut catalog = catalog;
        for field in [
            "created_at",
            "updated_at",
            "name",
            "description",
            "icon_url",
            "logo_url",
        ] {
            service.as_object_mut().expect("service").remove(field);
            endpoint.as_object_mut().expect("endpoint").remove(field);
            catalog.remove(field);
        }
        let mut projection = json!({"service": service, "endpoint": endpoint, "credential": credential,
        "catalog": catalog, "authority":authority, "agent_binding": agent_binding, "override_key": override_key,
        "configured_nodes": configured_nodes});
        // Preserve the existing binding byte-for-byte for unrelated lanes.
        if !shared_policy.is_null() {
            projection["shared_policy"] = shared_policy;
        }
        Ok(projection)
    })
}

// Rebuild the same digest without borrowing a later model turn's authority.
pub(crate) async fn watch_binding(db: &Database, w: &AsyncServiceOperation) -> AppResult<String> {
    let purpose = if w.workspace_run_id.is_some() {
        Projection::Workspace(Workspace::Poll(w))
    } else {
        Projection::Execution
    };
    Ok(digest(
        connection_projection(db, &w.service_id, &w.api_key_id, purpose).await?,
    ))
}

// A stored result needs a fresh authority comparison even when there is
// no live polling lease. This check grants no permission to send.
pub(crate) async fn checkpoint_binding_matches(
    db: &Database,
    w: &AsyncServiceOperation,
) -> AppResult<bool> {
    let Some(binding) = &w.execution_binding else {
        return Ok(false);
    };
    let projection = connection_projection(
        db,
        &w.service_id,
        &w.api_key_id,
        Projection::Workspace(Workspace::Checkpoint(w)),
    )
    .await?;
    Ok(&digest(projection) == binding)
}

/// Both sides of credential resolution and the final direct-owner check
/// use a new live key/thread snapshot. Action digests always include mode.
pub(super) async fn action_binding(
    db: &Database,
    chat: &acks::ChatAuthority,
    id: &str,
) -> AppResult<String> {
    Ok(digest(
        connection_projection(db, id, &chat.api_key_id, Projection::Action(chat)).await?,
    ))
}

/// Preserve the persisted action/consent digest for rolling compatibility.
pub fn connection_binding<'a>(
    db: &'a Database,
    id: &'a str,
    api_key_id: &'a str,
) -> futures::future::BoxFuture<'a, AppResult<String>> {
    Box::pin(async move {
        Ok(digest(
            connection_projection(db, id, api_key_id, Projection::Execution).await?,
        ))
    })
}

/// Bind the decision and validate any stored consent before asking for
/// approval or recording a selection. No grant can supply its own authority.
pub(super) async fn admission_bindings(
    db: &Database,
    chat: &acks::ChatAuthority,
    id: &str,
    consent: &ModelConsent,
    instruction_covered: bool,
) -> AppResult<(String, String)> {
    admission_projection(
        db,
        chat,
        id,
        consent,
        instruction_covered,
        Projection::Execution,
    )
    .await
}

/// The first model grant needs the confirmation mode. The action reader
/// joins key and thread but, unlike comparison, preserves that mode.
pub(super) async fn model_admission_bindings(
    db: &Database,
    chat: &acks::ChatAuthority,
    id: &str,
    consent: &ModelConsent,
) -> AppResult<(String, String)> {
    admission_projection(db, chat, id, consent, false, Projection::Action(chat)).await
}

async fn admission_projection(
    db: &Database,
    chat: &acks::ChatAuthority,
    id: &str,
    consent: &ModelConsent,
    instruction_covered: bool,
    purpose: Projection<'_>,
) -> AppResult<(String, String)> {
    let workspace = chat
        .org_agent_access
        .as_ref()
        .is_some_and(|a| a.workspace().is_some());
    let projection = connection_projection(db, id, &chat.api_key_id, purpose).await?;
    let binding = if let ModelConsent::Stored(expected) = consent {
        let current = digest(projection.clone());
        if current != *expected
            && (is_shared_chat(chat) || !model_projection_matches(projection, &[expected]))
        {
            return Err(AppError::AssistantModelAuthorityChanged);
        }
        // Raw inference never uses an organization instruction card.
        current
    } else if instruction_covered && !workspace {
        return Ok((digest(projection.clone()), org_card_digest(projection)));
    } else {
        digest(projection)
    };
    let approval = if workspace {
        workspace_connection(db, &chat.user_id, id)
            .await?
            .ok_or(AppError::AssistantTurnRequired)?
    } else {
        binding.clone()
    };
    Ok((binding, approval))
}

/// A resumed selection accepts either persisted card format. Both
/// comparisons must use the same current credential generation.
pub(super) async fn card_binding_matches(
    db: &Database,
    id: &str,
    key: &str,
    stored: &str,
) -> AppResult<bool> {
    let projection = connection_projection(db, id, key, Projection::Execution).await?;
    Ok(stored == digest(projection.clone()) || stored == org_card_digest(projection))
}

/// Identity of an organization-instruction card. It omits only the access-mode
/// preference, so a pending org card stays redeemable across a mode switch.
/// Execution admissions keep the mode-sensitive `connection_binding`, so a
/// mode change after admission still fences the action before egress.
fn org_card_digest(mut projection: Value) -> String {
    if let Some(authority) = projection["authority"].as_object_mut() {
        authority.remove("mode");
        authority.insert("binding_version".into(), json!(2));
    }
    digest(projection)
}

pub(super) fn personal_reader(chat: &acks::ChatAuthority) -> bool {
    chat.is_orchestrator()
        && !chat.guest
        && chat.channel_guest.is_none()
        && chat.org_agent_access.is_none()
        && !chat.collaboration_thread
        && chat.guild.is_none()
        && chat.execution_group_id.is_none()
}

/// Canonicalize the ephemeral before/after digest to a single supported
/// mode. It can then be compared alongside the original consent digest
/// using the same live projection, without persisting a new digest format.
pub(super) async fn model_resolution_digest(
    db: &Database,
    id: &str,
    chat: &acks::ChatAuthority,
    platform: bool,
) -> AppResult<String> {
    // The resolved target only selects a reader. Both paths load the live binding.
    let mut projection = connection_projection(
        db,
        id,
        &chat.api_key_id,
        Projection::ModelComparison(platform.then_some(chat)),
    )
    .await?;
    if !is_shared_chat(chat) && projection.get("shared_policy").is_none() {
        projection["authority"]["mode"] = json!("nyxmode");
    }
    Ok(digest(projection))
}

/// Non-shared model consent is independent of confirmation mode. Compare
/// legacy digests against the same live projection under the three known modes;
/// every other authority field must still match. No approval or tool path uses this.
pub(super) async fn model_bindings_match(
    db: &Database,
    id: &str,
    chat: &acks::ChatAuthority,
    bindings: &[&str],
) -> AppResult<bool> {
    let projection =
        connection_projection(db, id, &chat.api_key_id, Projection::ModelComparison(None)).await?;
    Ok(model_projection_matches(projection, bindings))
}

/// Direct owner access is local. The active row just loaded is also the
/// first input of this revalidation's live projection.
pub(super) async fn direct_binding_matches(
    db: &Database,
    service: UserService,
    chat: &acks::ChatAuthority,
    model: bool,
    inputs: Option<Box<ComparisonInputs>>,
    bindings: &[&str],
) -> AppResult<bool> {
    let purpose = if model {
        Projection::ModelComparison(Some(chat))
    } else {
        Projection::Action(chat)
    };
    let projection = projection_for_service(db, service, &chat.api_key_id, purpose, inputs).await?;
    Ok(if model {
        model_projection_matches(projection, bindings)
    } else {
        bindings == [digest(projection).as_str()]
    })
}

fn model_projection_matches(mut projection: Value, bindings: &[&str]) -> bool {
    // The live policy is present only for shared credentials. Never accept
    // a different confirmation mode for them, even on a later comparison.
    if projection.get("shared_policy").is_some() {
        let exact = digest(projection);
        return bindings.iter().all(|binding| *binding == exact);
    }
    let mut accepted = Vec::new();
    for mode in ["nyxmode", "autopilot", "ask_every_time"] {
        projection["authority"]["mode"] = json!(mode);
        accepted.push(digest(projection.clone()));
    }
    bindings
        .iter()
        .all(|binding| accepted.iter().any(|candidate| candidate == binding))
}
