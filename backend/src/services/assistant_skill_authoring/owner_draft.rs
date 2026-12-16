use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftSelection {
    pub expected_revision: i64,
    pub version: String,
    pub sha256: String,
}

pub async fn create_improve_draft(
    state: &AppState,
    chat: &ChatAuthority,
    agent_id: &str,
    skill_id: &str,
    reader: &impl crate::services::agent_skill_service::OrnnReader,
    validator: &impl crate::services::agent_skill_service::OrnnReader,
) -> AppResult<Value> {
    improve_draft(state, chat, agent_id, skill_id, (reader, validator), None).await
}

pub async fn open_improve_draft(
    state: &AppState,
    chat: &ChatAuthority,
    agent_id: &str,
    skill_id: &str,
    selection: &DraftSelection,
    reader: &impl crate::services::agent_skill_service::OrnnReader,
) -> AppResult<Value> {
    improve_draft(
        state,
        chat,
        agent_id,
        skill_id,
        (reader, reader),
        Some(selection),
    )
    .await
}

async fn improve_draft(
    state: &AppState,
    chat: &ChatAuthority,
    agent_id: &str,
    skill_id: &str,
    (reader, validator): (
        &impl crate::services::agent_skill_service::OrnnReader,
        &impl crate::services::agent_skill_service::OrnnReader,
    ),
    selection: Option<&DraftSelection>,
) -> AppResult<Value> {
    require_author(&state.db, chat).await?;
    let agent = team::maintained_agent(&state.db, &chat.user_id, agent_id).await?;
    if agent.destroyed_at.is_some() {
        return Err(AppError::NotFound("Agent not found".into()));
    }
    if agent.user_id != chat.user_id {
        return Err(AppError::Conflict("owner_binding_unavailable: Ornn currently publishes person-owned skills only. Ask an organization maintainer to attach an existing approved skill; no personal publication fallback is allowed".into()));
    }
    let pin = agent
        .skills
        .iter()
        .find(|pin| pin.skill_id == skill_id && pin.source == "ornn")
        .cloned()
        .ok_or_else(|| AppError::NotFound("Attached skill not found".into()))?;
    if let Some(selection) = selection
        && (pin.disabled
            || agent.skills_revision != selection.expected_revision
            || pin.version != selection.version
            || pin.sha256 != selection.sha256)
    {
        return Err(AppError::Conflict(
            "The attached skill changed; reload before editing".into(),
        ));
    }
    if !pin.dependencies.is_empty() {
        return Err(AppError::Conflict(
            "skill_dependencies_unsupported: skills with pinned dependencies cannot be improved here; draft the improvement from the agent's chat".into(),
        ));
    }
    let mut files = crate::services::agent_skill_service::pinned_files(reader, &pin).await?;
    let skill_md = files
        .remove("SKILL.md")
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .ok_or_else(|| {
            AppError::Conflict("source_skill_unavailable: SKILL.md is not text".into())
        })?;
    let mut extra = Vec::new();
    for (path, bytes) in files {
        let content = String::from_utf8(bytes).ok().filter(|_| {
            (path.ends_with(".md") || path.ends_with(".txt")) && !path.contains(['\\', ':'])
        });
        let Some(content) = content else {
            return Err(AppError::Conflict(
                "skill_files_unsupported: only .md and .txt text files can be edited here; draft the improvement from the agent's chat".into(),
            ));
        };
        // The owner reviews the paths Ornn will receive.
        let path =
            crate::services::assistant_learning_publication::package_path(&path).into_owned();
        extra.push(GeneratedFile { path, content });
    }
    let description = agent
        .skill_metadata
        .get(&pin.skill_id)
        .map(|meta| meta.description.trim().to_owned())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| format!("Improved version of {}", pin.name));
    let body = GeneratedProposal {
        schema_version: 1,
        kind: "improve".into(),
        name: pin.name.clone(),
        description,
        skill_md: without_frontmatter(&skill_md).to_owned(),
        files: extra,
        base_skill: Some(crate::models::catalog_skill_revision::SkillPin {
            source: pin.source.clone(),
            skill_id: pin.skill_id.clone(),
            name: pin.name.clone(),
            version: pin.version.clone(),
            sha256: pin.sha256.clone(),
        }),
        rationale: String::new(),
        safety_notes: String::new(),
    };
    let seed = format!(
        "skill-improve:{}:{}:{}",
        agent.id, pin.skill_id, pin.version
    );
    submit_owner_draft(
        state,
        chat,
        &agent,
        body,
        (reader, validator),
        |fingerprint| Ok(format!("{seed}:{fingerprint}")),
        if selection.is_some() {
            PublicationMode::ReviewOnly
        } else {
            PublicationMode::FollowAccessMode
        },
    )
    .await
}

/// Published SKILL.md starts with NyxID's generated YAML frontmatter; the
/// editable guidance is what follows it.
fn without_frontmatter(text: &str) -> &str {
    text.strip_prefix("---\n")
        .and_then(|rest| rest.find("\n---\n").map(|end| &rest[end + 5..]))
        .map_or(text, |body| body.trim_start_matches('\n'))
}

/// Validate, store (idempotently, keyed by `seed(fingerprint)`) and raise the
/// owner review card for a draft the owner starts in the app. Unlike NyxBot
/// drafts (`claims`), there is no initiating turn to bind a claim to.
async fn submit_owner_draft(
    state: &AppState,
    chat: &ChatAuthority,
    agent: &crate::models::assistant_agent::AssistantAgent,
    body: GeneratedProposal,
    (reader, validator): (
        &impl crate::services::agent_skill_service::OrnnReader,
        &impl crate::services::agent_skill_service::OrnnReader,
    ),
    seed: impl FnOnce(&str) -> AppResult<String>,
    mode: PublicationMode,
) -> AppResult<Value> {
    let agent = agent.clone();
    let encoded = validate_body(&body)?;
    validation::ornn_rules(&body)?;
    review::validate_proposal_base(&state.db, &agent, &body, ProposalSource::Authored).await?;
    ornn_preflight(validator, &body).await?;
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(state.audit_chain_hmac_key.as_slice())
        .expect("HMAC key");
    mac.update(b"nyxid-authored-skill-v1\0");
    mac.update(agent.id.as_bytes());
    mac.update(&encoded);
    let fingerprint = hex::encode(mac.finalize().into_bytes());
    let id = Uuid::new_v5(&Uuid::NAMESPACE_OID, seed(&fingerprint)?.as_bytes()).to_string();
    let collection = state
        .db
        .collection::<AssistantAgentLearningProposal>(PROPOSALS_COLLECTION_NAME);
    if mode == PublicationMode::ReviewOnly
        && let Some(existing) = collection.find_one(doc! {"_id": &id}).await?
    {
        if existing.owner_id != chat.user_id
            || existing.agent_id != agent.id
            || existing.source != ProposalSource::Authored
            || !matches!(existing.status.as_str(), "pending" | "publication_failed")
            || existing
                .publication
                .as_ref()
                .is_some_and(|p| !review::non_effective(p, Utc::now()))
        {
            return Err(AppError::Conflict(
                "The skill draft can no longer be edited; review its current status".into(),
            ));
        }
        let bytes =
            crate::services::assistant_learning_record::body(&state.encryption_keys, &existing)
                .await?;
        let saved = review::decode_draft(&existing, &bytes)?;
        if saved.base_skill != body.base_skill {
            return Err(AppError::Conflict("The skill draft base changed".into()));
        }
        let card = state
            .db
            .collection::<AssistantAcknowledgement>(ACKNOWLEDGEMENTS_COLLECTION_NAME)
            .find_one(doc! {
                "user_id": &chat.user_id,
                "tool_name": review::TOOL,
                "authored_skill.proposal_id": &existing.id,
                "authored_skill.revision": existing.revision,
            })
            .await?;
        if card.is_none() {
            // A prior save or open can commit the draft before review preparation fails.
            return raise_review_card(state, chat, &agent.id, &existing.id, reader, mode).await;
        }
        // Reopening retains the saved revision and its original review card.
        tracing::debug!(agent_id = %agent.id, proposal_id = %existing.id, revision = existing.revision, "Resumed owner skill draft");
        return Ok(serde_json::json!({"proposal_id": existing.id}));
    }
    let mut inserted = false;
    if collection.find_one(doc! {"_id":&id}).await?.is_none() {
        if collection
            .count_documents(doc! {"agent_id":&agent.id,"status":"pending"})
            .await?
            >= 16
        {
            return Err(AppError::Conflict(
                "Review pending skill drafts before creating more".into(),
            ));
        }
        let now = Utc::now();
        let (body_encrypted, body_context_version) = Field::Body
            .seal(
                &state.encryption_keys,
                &id,
                &agent.user_id,
                &agent.id,
                &encoded,
            )
            .await?;
        let row = AssistantAgentLearningProposal {
            authoring_origin: None,
            source: ProposalSource::Authored,
            id: id.clone(),
            agent_id: agent.id.clone(),
            owner_id: agent.user_id.clone(),
            run_id: String::new(),
            status: "pending".into(),
            revision: 0,
            config_revision: 0,
            agent_skills_revision: agent.skills_revision,
            fingerprint,
            input_digest: String::new(),
            model_contract: "authored-skill-v1".into(),
            publication: None,
            failure_code: None,
            failure_rules: Vec::new(),
            scope_encrypted: None,
            scope_context_version: None,
            scope_digest: None,
            evidence: Vec::new(),
            body_encrypted,
            body_context_version,
            body_bytes: encoded.len() as i64,
            created_at: now,
            updated_at: now,
        };
        inserted = state
            .db
            .collection::<bson::Document>(PROPOSALS_COLLECTION_NAME)
            .update_one(
                doc! {"_id":&id},
                doc! {"$setOnInsert": bson::to_document(&row).map_err(|_| AppError::Internal("Skill proposal encoding failed".into()))?},
            )
            .upsert(true)
            .await?
            .upserted_id
            .is_some();
    }
    let binding = review::approval_binding_typed(
        state,
        &chat.user_id,
        &agent.id,
        &id,
        0,
        agent.skills_revision,
        reader,
    )
    .await;
    let binding = match binding {
        Ok(binding) => binding,
        Err(failure) => {
            if inserted {
                collection
                    .delete_one(doc! {"_id":&id,"status":"pending","revision":0,"publication":bson::Bson::Null})
                    .await?;
            }
            if body.base_skill.is_some()
                && matches!(
                    failure.code,
                    Some(
                        review::PublicationFailureCode::OrnnUnavailable
                            | review::PublicationFailureCode::NyxidRefused
                    )
                )
            {
                return Err(AppError::Conflict("source_skill_unavailable: NyxID could not read the source skill from Ornn. Approve any pending Ornn request, then draft again.".into()));
            }
            return Err(failure.error);
        }
    };
    // App Edit is independently authored, including when the home's latest
    // input came from an inbox. Do not select that input as its source.
    let app_origin = acks::RequestOrigin {
        initiating_input_id: None,
        meta_contexts: Vec::new(),
        invocation_id: None,
        creation_turn_id: None,
        requested_turn_id: None,
        voice_request_id: None,
        trigger_run_id: None,
        routing: Some(crate::models::assistant_acknowledgement::CardRouting::NotInvolved),
    };
    if mode == PublicationMode::FollowAccessMode
        && !chat.guest
        && acks::effective_access_mode(&state.db, chat).await?
            == crate::models::assistant_settings::AccessMode::Autopilot
    {
        return publish_automatically_from_origin(
            state,
            chat,
            &agent,
            &id,
            &binding,
            reader,
            Some(&app_origin),
            false,
        )
        .await;
    }
    acks::expire(&state.db, &chat.user_id, &chat.conversation_id).await?;
    let (card, activity) = crate::services::transaction_service::run_db_only(
        &state.db,
        &(&state.db, chat, &binding, &app_origin),
        |session, &(db, chat, binding, origin)| {
            Box::pin(acks::request_in_session(
                db,
                chat,
                acks::Request {
                    kind: "action",
                    service: None,
                    tool: Some(review::TOOL),
                    arguments: Some(binding),
                    summary: CARD_SUMMARY,
                    platform: false,
                },
                Some(origin),
                chat.approval_options(),
                session,
            ))
        },
    )
    .await?;
    if let Some(activity) = activity {
        activity.publish_after_commit();
    }
    Ok(draft_result(state, &card, &id, &agent.id))
}
