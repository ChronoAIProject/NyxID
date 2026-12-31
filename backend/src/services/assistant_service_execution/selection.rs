use super::*;

pub fn live_authority<'a>(
    db: &'a Database,
    original: &'a acks::ChatAuthority,
    route: &'a str,
) -> futures::future::BoxFuture<'a, AppResult<acks::ChatAuthority>> {
    Box::pin(async move { reload_authority(db, original, route, None, false, false, true).await })
}

/// Personal legacy execution retains the default-off rollout contract. An
/// admission captured in a live turn always keeps its mandatory same-turn fence;
/// an idle snapshot cannot borrow a later turn or its selection/consent.
pub(crate) fn personal_authority<'a>(
    db: &'a Database,
    original: &'a acks::ChatAuthority,
    route: &'a str,
    connection: Option<&'a str>,
    require_service_grant: bool,
) -> futures::future::BoxFuture<'a, AppResult<acks::ChatAuthority>> {
    Box::pin(async move {
        reload_authority(
            db,
            original,
            route,
            connection,
            require_service_grant,
            false,
            false,
        )
        .await
    })
}

/// A bound Ornn package read may use the owner's exact connection even when
/// the specialist key does not carry an ordinary Ornn service grant.  This is
/// narrower than the model transport exception: it still runs the normal
/// owner/org authority, key, turn and revocation fences and is only installed
/// by the server's bound-skill reader.
pub(crate) fn bound_skill_authority<'a>(
    db: &'a Database,
    original: &'a acks::ChatAuthority,
    route: &'a str,
    connection: Option<&'a str>,
) -> futures::future::BoxFuture<'a, AppResult<acks::ChatAuthority>> {
    Box::pin(
        async move { reload_authority(db, original, route, connection, false, true, true).await },
    )
}

async fn reload_authority(
    db: &Database,
    original: &acks::ChatAuthority,
    route: &str,
    connection: Option<&str>,
    require_service_grant: bool,
    bound_skill_read: bool,
    require_live: bool,
) -> AppResult<acks::ChatAuthority> {
    let key =
        crate::services::key_service::get_api_key(db, &original.user_id, &original.api_key_id)
            .await?;
    if key.expires_at.is_some_and(|at| at <= Utc::now()) {
        return Err(AppError::Forbidden("Assistant credential expired".into()));
    }
    // With an unrestricted owner key both the ordinary tool grant and the
    // model transport check below are local. Reuse only this authentication's
    // verified thread, never an earlier request's execution permission.
    let personal_execution = !bound_skill_read
        && connection.is_some()
        && key.allow_all_services
        && key.assistant_agent_owner_id.is_none()
        && key.assistant_group_id.is_none()
        && original.is_orchestrator()
        && original.org_agent_access.is_none()
        && !original.guest
        && original.channel_guest.is_none();
    let auth = if personal_execution {
        Box::pin(
            crate::mw::auth::api_key_auth_user_for_execution_revalidation(
                db,
                &key,
                original.key_version,
            ),
        )
        .await?
    } else {
        Box::pin(crate::mw::auth::api_key_auth_user(
            db, &key, None, None, None,
        ))
        .await?
    };
    // Only server-admitted model transport may retain the proxy's implicit
    // scope exception. Explicit grants still use the organization resource
    // boundary; ordinary MCP/native actions and targetless calls never skip it.
    let implicit_model_transport = !require_service_grant
        && !bound_skill_read
        && !auth.allow_all_services
        && connection
            .is_some_and(|id| !auth.allowed_service_ids.iter().any(|allowed| allowed == id));
    if implicit_model_transport {
        let service = crate::services::user_service_service::find_user_service_by_id(
            db,
            connection.expect("implicit model transport has an exact connection"),
        )
        .await?
        .filter(|row| row.is_active)
        .ok_or_else(|| AppError::ApiKeyScopeForbidden("Model connection unavailable".into()))?;
        if auth
            .org_agent_access
            .as_ref()
            .is_some_and(|a| a.shared().is_some())
            && service.user_id != original.user_id
        {
            return Err(AppError::Forbidden(
                "Shared model transport cannot borrow owner credentials".into(),
            ));
        }
        let catalog = service.catalog_service_id.as_deref().ok_or_else(|| {
            AppError::ApiKeyScopeForbidden("Model transport requires an inference catalog".into())
        })?;
        if db
            .collection::<crate::models::downstream_service::DownstreamService>(
                "downstream_services",
            )
            .find_one(doc! {"_id":catalog,"is_active":true})
            .await?
            .is_none_or(|catalog| catalog.inference.is_none())
        {
            return Err(AppError::ApiKeyScopeForbidden(
                "Model transport scope revoked".into(),
            ));
        }
    } else {
        crate::services::org_agent_service::authorize_execution(db, &auth, connection).await?;
    }
    if require_service_grant
        && let Some(connection) = connection
        && !auth.allow_all_services
        && !auth.allowed_service_ids.iter().any(|id| id == connection)
    {
        return Err(AppError::ApiKeyScopeForbidden(
            "Service grant revoked".into(),
        ));
    }
    // For an unrestricted personal NyxBot key, service grants and direct
    // authorization above are local. Authentication just loaded this same
    // thread and agent. Never substitute a newer key for the original version.
    let authenticated = auth.assistant_chat.filter(|chat| {
        personal_execution
            && auth.org_agent_access.is_none()
            && chat.org_agent_access.is_none()
            && !chat.guest
            && chat.channel_guest.is_none()
            && chat.is_orchestrator()
            && chat.key_version == original.key_version
    });
    let live = if let Some(chat) = authenticated {
        let mut chat = std::sync::Arc::unwrap_or_clone(chat);
        // Match chat_for_key_version: authentication's dispatch context
        // belongs to that request and cannot supply an egress permit.
        chat.execution_permission = None;
        chat
    } else {
        acks::chat_for_key_version(
            db,
            &original.user_id,
            Some(&original.api_key_id),
            original.key_version,
            auth.org_agent_access.as_ref(),
        )
        .await?
        .ok_or(AppError::AssistantTurnRequired)?
    };
    if live.conversation_id != original.conversation_id
        || live.agent_id != original.agent_id
        || live.turn_id != original.turn_id
        || live.invocation_id != original.invocation_id
        || live.invocation_controlled != original.invocation_controlled
        || if require_live || original.turn_live {
            !live.turn_live || live.turn_stopped
        } else {
            live.turn_live || live.turn_stopped != original.turn_stopped
        }
    {
        return Err(AppError::AssistantTurnRequired);
    }
    live.ensure_live_turn(db, None, None, route).await?;
    Ok(live)
}

pub(super) async fn selected(
    db: &Database,
    chat: &acks::ChatAuthority,
) -> AppResult<Option<Document>> {
    if !chat.turn_live || chat.turn_stopped {
        return Ok(None);
    }
    let mut filter = scope(chat)?;
    filter.insert("kind", "selection");
    Ok(db
        .collection::<Document>(COLLECTION)
        .find_one(filter)
        .await?)
}

pub(super) fn scope(chat: &acks::ChatAuthority) -> AppResult<Document> {
    if !chat.turn_live || chat.turn_stopped {
        return Err(AppError::AssistantTurnRequired);
    }
    Ok(
        doc! {"user_id": &chat.user_id, "conversation_id": &chat.conversation_id,
        "api_key_id": &chat.api_key_id, "turn_id": chat.turn_id.as_deref().ok_or(AppError::AssistantTurnRequired)?,
        "expires_at": {"$gt": bson::DateTime::now()}},
    )
}

/// Closed syntax, interpreted only on admission of an authenticated owner's
/// message. Quoted text, model arguments and webhook input cannot select.
pub fn owner_selector(text: &str) -> Option<&str> {
    let value = owner_selector_args(text)?.split_whitespace().next()?;
    (value.len() <= 128).then_some(value)
}

fn owner_selector_args(text: &str) -> Option<&str> {
    let rest = text.lines().next()?.strip_prefix("/service")?;
    (rest.is_empty() || rest.starts_with(char::is_whitespace)).then_some(rest)
}

/// Selection is distinct from consent and lasts for this one admitted turn.
pub async fn bind_owner_selection(
    db: &Database,
    session: &mut ClientSession,
    row: &crate::models::assistant_conversation::AssistantConversation,
    start: &crate::services::assistant_nyxagent::TurnStart,
    admitted_text: &str,
) -> AppResult<()> {
    use crate::models::assistant_conversation::TurnOrigin;
    let turn = row
        .active_turn
        .as_ref()
        .ok_or(AppError::AssistantTurnRequired)?;
    // Persisted by the admission transaction, independently of transcript role.
    // Events, assignments, groups and automations are legitimate model inputs;
    // their payloads never acquire human selection authority.
    db.collection::<Document>(COLLECTION)
        .insert_one(doc! {
            "_id": uuid::Uuid::new_v4().to_string(), "kind": "input_admission",
            "user_id": &row.user_id, "conversation_id": &row.id,
            "api_key_id": &row.credential_api_key_id, "turn_id": &turn.turn_id,
            "input_admission": digest(json!({"turn_id": turn.turn_id, "origin": start.origin,
                "text": admitted_text, "guest": start.guest})),
            "expires_at": bson::DateTime::from_chrono(Utc::now() + Duration::minutes(35)),
        })
        .session(&mut *session)
        .await?;
    if start.guest
        || start.trigger.is_some()
        || !matches!(start.origin, TurnOrigin::User | TurnOrigin::Channel)
    {
        return Ok(());
    }
    if let Some(id) = start.acknowledgement_id.as_deref() {
        let card = db.collection::<Document>("assistant_acknowledgements").find_one(doc! {
            "_id": id, "user_id": &row.user_id, "conversation_id": &row.id,
            "api_key_id": &row.credential_api_key_id, "tool_name": "nyxid.service_execution", "status": "allowed",
            "decided_by": "user", "expires_at": {"$gt": bson::DateTime::now()},
        }).session(&mut *session).await?;
        let binding = db.collection::<Document>(COLLECTION).find_one(doc! {"_id": id,
            "user_id": &row.user_id, "conversation_id": &row.id, "api_key_id": &row.credential_api_key_id,
            "expires_at": {"$gt": bson::DateTime::now()}}).session(&mut *session).await?;
        if let (Some(_), Some(mut binding)) = (card, binding) {
            let connection_id = binding
                .get_str("connection_id")
                .map_err(|_| AppError::Conflict("Invalid service confirmation".into()))?;
            // Organization cards store the mode-free card identity; every
            // other card stores the mode-sensitive connection binding.
            let stored = binding.get_str("binding").unwrap_or_default();
            if stored
                != connection_binding(db, connection_id, &row.credential_api_key_id)
                    .await?
                    .as_str()
                && stored
                    != super::authority::org_card_binding(
                        db,
                        connection_id,
                        &row.credential_api_key_id,
                    )
                    .await?
                    .as_str()
            {
                return Err(AppError::Conflict(
                    "Confirmed service changed; request a new confirmation".into(),
                ));
            }
            binding.insert("_id", uuid::Uuid::new_v4().to_string());
            binding.insert("kind", "selection");
            binding.insert("acknowledgement_id", id);
            binding.insert(
                "turn_id",
                &row.active_turn
                    .as_ref()
                    .ok_or(AppError::AssistantTurnRequired)?
                    .turn_id,
            );
            db.collection::<Document>(COLLECTION)
                .insert_one(binding)
                .session(session)
                .await?;
        }
        return Ok(());
    }
    // Shared channel messages carry a server-added sender prefix in `text`.
    // `question` is the bounded original message, supplied by the verified
    // channel ingress. Never read it for web turns or untrusted event/guest input.
    let selector_text = if start.origin == TurnOrigin::Channel {
        start.question.as_deref().unwrap_or(&start.text)
    } else {
        &start.text
    };
    let Some(reference) = owner_selector(selector_text) else {
        if owner_selector_args(selector_text).is_some() {
            return Err(AppError::ServiceSelectionInvalid {
                reason: "invalid_selector",
                message: "Put a connection UUID or unambiguous connection slug (at most 128 bytes) after /service on the first line, then add your request on that line or the next. No account was selected.",
            });
        }
        return Ok(());
    };
    let memberships =
        crate::services::org_service::list_memberships_for_member(db, &row.user_id, false).await?;
    let mut visible =
        crate::services::user_service_service::list_user_services_with_sources_including_disabled(
            db,
            &row.user_id,
            &memberships,
        )
        .await?;
    let shared = if row.shared_agent_thread {
        let agent = row
            .agent_id
            .as_ref()
            .ok_or_else(crate::services::shared_agent_service::missing)?;
        let access = crate::services::shared_agent_service::load(
            db,
            &row.user_id,
            Some(std::slice::from_ref(agent)),
        )
        .await?
        .agents
        .remove(agent)
        .ok_or_else(crate::services::shared_agent_service::missing)?;
        // Shared selection is restricted to the request snapshot. The extra
        // candidates are owner connections or actor same-catalog alternatives;
        // no unrelated actor connection may enter this turn.
        visible.retain(|item| access.allows_resolution(&item.service));
        for service in access.connections().values() {
            if !visible.iter().any(|item| item.service.id == service.id) {
                visible.push(
                    crate::services::user_service_service::UserServiceWithSource {
                        service: service.clone(),
                        source: crate::services::user_service_service::CredentialSource::Personal,
                    },
                );
            }
        }
        Some(access)
    } else {
        None
    };
    let choices: Vec<_> =
        if let Some(exact) = visible.iter().find(|item| item.service.id == reference) {
            vec![exact]
        } else {
            // Preserve legacy unambiguous active-slug selection. Disabled or denied
            // rows are considered only to explain a choice that cannot be used.
            let matching: Vec<_> = visible
                .iter()
                .filter(|item| item.service.slug == reference)
                .collect();
            let usable: Vec<_> = matching
                .iter()
                .copied()
                .filter(|item| {
                    item.service.is_active
                        && !matches!(
                            item.source,
                            crate::services::user_service_service::CredentialSource::Org {
                                allowed: false,
                                ..
                            }
                        )
                })
                .collect();
            if usable.is_empty() { matching } else { usable }
        };
    if choices.is_empty() {
        if let Some(access) = shared
            && let Some(refusal) = access.selection_refusal(db, reference).await?
        {
            return Err(refusal);
        }
        return Err(AppError::ServiceSelectionInvalid {
            reason: "connection_unavailable",
            message: "The selected connection no longer exists or is not accessible. Reconnect it or restore access in Connections. Use the connection ID, not a credential key or catalog service ID; no other account was selected.",
        });
    }
    if choices.len() > 1 {
        return Err(AppError::ServiceSelectionInvalid {
            reason: "ambiguous_selection",
            message: "This connection name identifies multiple accounts. Choose the exact connection UUID from Connections; no account was selected.",
        });
    }
    if matches!(
        choices[0].source,
        crate::services::user_service_service::CredentialSource::Org { allowed: false, .. }
    ) {
        return Err(AppError::ServiceSelectionInvalid {
            reason: "connection_access_denied",
            message: "Your current organization role does not allow using this connection. Ask an organization admin to restore access or explicitly choose an accessible account.",
        });
    }
    if !choices[0].service.is_active {
        return Err(AppError::ServiceSelectionInvalid {
            reason: "connection_disabled",
            message: "The selected connection is disabled. Enable it in Connections or explicitly choose a different account; no other account was selected.",
        });
    }
    let turn = row
        .active_turn
        .as_ref()
        .ok_or(AppError::AssistantTurnRequired)?;
    let connection = &choices[0].service;
    // Identity choice is not consent. Keep it throughout the bounded logical
    // turn, including automatic continuations that renew the active lease.
    // Old replicas enforce this unchanged schema and the same live turn fence.
    let selection_lifetime =
        Duration::from_std(crate::services::assistant_nyxagent_runtime::STREAM_BOUNDS.turn_cap)
            .expect("bounded turn duration")
            + Duration::seconds(crate::services::assistant_nyxagent::ACTIVE_TURN_TTL_SECS);
    // A human selector chooses an identity, not an execution/credential grant.
    // In particular the conversation key can still be uncommitted here. Bind
    // owner and catalog identity now; concrete execution gets its full live
    // authority digest after this admission transaction commits.
    db.collection::<Document>(COLLECTION).insert_one(doc! {
        "_id": uuid::Uuid::new_v4().to_string(), "kind": "selection", "user_id": &row.user_id,
        "conversation_id": &row.id, "api_key_id": &row.credential_api_key_id, "turn_id": &turn.turn_id,
        "connection_id": &connection.id, "selection_source": "owner",
        "owner_instruction_version": if start.owner_instruction_source.is_some()
            && !start.guest && start.trigger.is_none() && start.group_request_id.is_none()
            && start.group_id.is_none() && row.group_request_id.is_none() && row.group_id.is_none()
            && match start.owner_instruction_source {
                Some(crate::services::assistant_nyxagent::OwnerInstructionSource::FirstPartyOwner) => start.origin == TurnOrigin::User,
                Some(crate::services::assistant_nyxagent::OwnerInstructionSource::VerifiedPrivateChannel) => start.origin == TurnOrigin::Channel,
                None => false,
            } { 1 } else { 0 },
        "owner_id": &connection.user_id, "catalog_service_id": &connection.catalog_service_id,
        "expires_at": bson::DateTime::from_chrono(Utc::now() + selection_lifetime),
    }).session(session).await?;
    Ok(())
}

/// Legacy catalog-only execution cannot escape an exact connection selected for
/// the same catalog, including a connection that has since been deleted.
pub(crate) async fn require_catalog_only_selection(
    db: &Database,
    chat: &acks::ChatAuthority,
    catalog: &str,
) -> AppResult<()> {
    if !chat.turn_live || chat.turn_stopped {
        return Ok(());
    }
    let mut filter = scope(chat)?;
    filter.extend(doc! {"kind":"selection","catalog_service_id":catalog});
    if db
        .collection::<Document>(COLLECTION)
        .find_one(filter)
        .await?
        .is_some()
    {
        return Err(AppError::Conflict(
            "Use the exact selected SSH connection; catalog fallback is unavailable".into(),
        ));
    }
    Ok(())
}
