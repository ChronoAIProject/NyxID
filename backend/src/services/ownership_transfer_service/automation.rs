//! Personal automation review and publication. Admission writes the trigger
//! and schedule claims write the job we retire in the same transaction.
use super::*;
use crate::{
    crypto::{aes::EncryptionKeys, token::hash_token},
    models::{
        assistant_agent::COLLECTION_NAME as AGENTS,
        ownership_transfer::PendingTransfer,
        trigger::{
            AssistantTargetOwner, COLLECTION_NAME as TRIGGERS, Trigger, TriggerDelivery,
            TriggerStatus, TriggerVerification,
        },
        trigger_schedule::{
            AutomationPolicyReset, ConfirmationPolicy, DeliverTo, ScheduleState, ThreadPolicy,
            TransferSetup, TriggerSource,
        },
        user_service::UserService,
    },
    services::{
        assistant_team_service,
        audit_service::{self, AuditActor},
        erasure_admission, feature_flag_service as flags, security_readiness_service,
        trigger_record_service, trigger_schedule as schedules, trigger_service,
    },
};

const BUSY: &str = "Automation work is still pending. Wait for it to finish and retry.";
fn changed() -> AppError {
    AppError::Conflict("The automation changed. Request a new transfer.".into())
}

#[derive(Clone, Serialize, utoipa::ToSchema)]
pub(crate) struct Manifest {
    pub webhook: bool,
    pub reset_policies: Vec<AutomationPolicyReset>,
    was_active: bool,
    instruction: String,
    schedule: Option<serde_json::Value>,
    verification: serde_json::Value,
    confirmation_policy: serde_json::Value,
    thread_policy: serde_json::Value,
    overlap: serde_json::Value,
    occurrences: u32,
    chat_cleared: bool,
    notification: bool,
    pub(super) nyxbot: bool,
    connection: bool,
    pub(super) connection_slug: Option<String>,
    pub(super) choose_agent: Option<bool>,
    pub(super) reconnect: Option<bool>,
}

impl std::fmt::Debug for Manifest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AutomationManifest").finish_non_exhaustive()
    }
}

pub(crate) async fn gate(db: &Database, actor: &str) -> AppResult<()> {
    if !flags::personal_flag_enabled(db, actor, flags::AUTOMATION_TRANSFER).await? {
        return Err(AppError::Forbidden(
            "Automation transfers are unavailable.".into(),
        ));
    }
    security_readiness_service::require_serving(db, flags::AUTOMATION_TRANSFER).await
}

/// Bind the reviewed configuration. Acceptance reads progress from the
/// trigger it deletes, so a settled occurrence cannot invalidate consent.
/// Delivery binds agent_id. Admission may backfill the derived
/// assistant_target_owner on a legacy row without changing that target.
pub(super) fn source_version(raw: &Document) -> Document {
    let mut version = Document::new();
    for field in [
        "_id",
        "user_id",
        "label",
        "source",
        "status",
        "user_service_id",
        "schedule",
        "overlap",
        "verification",
        "delivery",
    ] {
        if let Some(value) = raw.get(field) {
            version.insert(field, value.clone());
        }
    }
    version
}

pub(super) fn source(raw: &Document) -> AppResult<Trigger> {
    bson::from_document(raw.clone()).map_err(|_| changed())
}

async fn work_pending(db: &Database, tx: &mut ClientSession, id: &str) -> AppResult<bool> {
    for (collection, filter) in [
        (
            crate::models::trigger_run::COLLECTION_NAME,
            doc! {"trigger_id":id, "outcome":{"$nin":["completed","failed","skipped"]}},
        ),
        (
            crate::models::trigger_delivery::COLLECTION_NAME,
            doc! {"trigger_id":id,"status":"pending"},
        ),
        (
            schedules::WORK,
            doc! {"trigger_id":id,"$or":[
                {"_id":{"$ne":format!("schedule:{id}")}},
                {"kind":{"$ne":"schedule"}},{"fence":{"$ne":""}}
            ]},
        ),
    ] {
        if db
            .collection::<Document>(collection)
            .find_one(filter)
            .projection(doc! {"_id":1})
            .session(&mut *tx)
            .await?
            .is_some()
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) async fn review(
    db: &Database,
    tx: &mut ClientSession,
    trigger: &Trigger,
    destination: &User,
    handover: bool,
    blockers: &mut Vec<String>,
    version: &mut Vec<Document>,
) -> AppResult<Option<Manifest>> {
    if destination.user_type != UserType::Person {
        blockers.push("Organizations cannot run automations. They lack an execution principal, funding and delivery policy.".into());
    }
    let TriggerDelivery::Assistant {
        agent_id,
        instruction,
        confirmation_policy,
        thread_policy,
        deliver_to,
    } = &trigger.delivery
    else {
        blockers.push("Recreate this Developer trigger under the new owner. Only assistant delivery can transfer.".into());
        return Ok(None);
    };
    if trigger.reminder.is_some() {
        blockers
            .push("Reminders belong to the original person and chat and cannot transfer.".into());
        return Ok(None);
    }
    if trigger.schedule_state.transfer_setup.is_some() {
        blockers.push("Finish reviewing this automation before transferring it again.".into());
    }
    if work_pending(db, tx, &trigger.id).await? {
        if !handover {
            return Err(AppError::Conflict(BUSY.into()));
        }
        blockers.push(BUSY.into());
    }
    let nyxbot = db
        .collection::<Document>(AGENTS)
        .find_one(
            doc! {"_id":agent_id,"kind":"nyxbot","user_id":&trigger.user_id,"destroyed_at":null},
        )
        .projection(doc! {"_id":1})
        .session(&mut *tx)
        .await?
        .is_some();
    let slug = if let Some(id) = &trigger.user_service_id {
        db.collection::<Document>(USER_SERVICES)
            .find_one(doc! {"_id":id,"user_id":&trigger.user_id})
            .projection(doc! {"slug":1})
            .session(&mut *tx)
            .await?
            .and_then(|row| {
                row.get_str("slug")
                    .ok()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
    } else {
        None
    };
    version.push(doc!{"automation":true,"person":destination.user_type==UserType::Person,"nyxbot":nyxbot,"slug":&slug});
    let webhook = trigger.source == TriggerSource::Webhook;
    if webhook == matches!(trigger.verification, TriggerVerification::Schedule)
        || webhook == trigger.schedule.is_some()
    {
        return Err(changed());
    }
    let schedule = trigger.schedule.as_ref().map(|spec| {
        use crate::models::trigger_schedule::ScheduleKind;
        let mut json = serde_json::json!(spec);
        match &spec.timing {
            ScheduleKind::At { at } => json["at"] = at.to_rfc3339().into(),
            ScheduleKind::Every { anchor, .. } => json["anchor"] = anchor.to_rfc3339().into(),
            ScheduleKind::Cron { .. } => {}
        }
        json["start"] = serde_json::json!(spec.start);
        json["end"] = serde_json::json!(spec.end);
        json
    });
    let mut reset_policies = Vec::new();
    if webhook {
        if *thread_policy == Some(ThreadPolicy::Home) {
            reset_policies.push(AutomationPolicyReset::ThreadPolicy);
        }
        if *confirmation_policy == ConfirmationPolicy::Destructive {
            reset_policies.push(AutomationPolicyReset::ConfirmationPolicy);
        }
    }
    Ok(Some(Manifest {
        webhook,
        reset_policies,
        was_active: trigger.status == TriggerStatus::Active,
        instruction: instruction.clone(),
        schedule,
        nyxbot,
        verification: serde_json::json!(trigger.verification),
        confirmation_policy: serde_json::json!(confirmation_policy),
        thread_policy: serde_json::json!(thread_policy),
        overlap: serde_json::json!(trigger.overlap),
        occurrences: trigger.schedule_state.occurrences,
        chat_cleared: matches!(deliver_to, DeliverTo::Chat { .. }),
        notification: matches!(deliver_to, DeliverTo::Notification),
        connection: trigger.user_service_id.is_some(),
        connection_slug: slug,
        choose_agent: None,
        reconnect: None,
    }))
}

async fn specialist_target(
    db: &Database,
    tx: &mut ClientSession,
    source: &Trigger,
    destination: &str,
) -> AppResult<Option<String>> {
    let TriggerDelivery::Assistant { agent_id, .. } = &source.delivery else {
        return Err(changed());
    };
    let Some(id) = db
        .collection::<OwnershipTransfer>(TRANSFERS)
        .find_one(doc! {
            "$or":[
                {"resource_kind":"specialist","resource_id":agent_id},
                {"resource_kind":"handover","handover.items":{"$elemMatch":{"kind":"specialist","source_id":agent_id}}}
            ],
            "previous_owner_user_id":&source.user_id,"actor_user_id":&source.user_id,
            "new_owner_user_id":destination,"accepted_by":destination,
        })
        .session(&mut *tx)
        .await?
        .and_then(|r| match r.resource_kind.as_str(){
            "specialist"=>r.destination_agent_id,
            "handover"=>r.handover?.items.into_iter().find(|i|i.kind=="specialist" && i.source_id==*agent_id)?.destination_id,
            _=>None,
        })
    else {
        return Ok(None);
    };
    let live = db
        .collection::<Document>(AGENTS)
        .find_one(doc! {"_id":&id,"kind":"specialist","user_id":destination,"destroyed_at":null})
        .projection(doc! {"_id":1})
        .session(tx)
        .await?
        .is_some();
    Ok(live.then_some(id))
}

pub(crate) async fn connection_target(
    db: &Database,
    tx: &mut ClientSession,
    owner: &str,
    slug: Option<&str>,
) -> AppResult<Option<String>> {
    let Some(slug) = slug else { return Ok(None) };
    let Some(target) = db
        .collection::<UserService>(USER_SERVICES)
        .find_one(doc! {"user_id":owner,"slug":slug,"is_active":true,"deleted_at":null})
        .session(&mut *tx)
        .await?
    else {
        return Ok(None);
    };
    Ok((target.slug == slug && specialist::eligible(db, tx, &target).await?).then_some(target.id))
}

pub(crate) async fn incoming(
    db: &Database,
    row: &PendingTransfer,
    person: &str,
) -> AppResult<Manifest> {
    if row.new_owner_user_id != person
        || row.actor_user_id != row.previous_owner_user_id
        || !row.first_party_human
        || row.actor_session_id.is_none()
    {
        return Err(changed());
    }
    gate(db, &row.actor_user_id).await?;
    let mut tx = db.client().start_session().await?;
    tx.start_transaction().await?;
    let preview = super::inspect(
        db,
        &mut tx,
        None,
        ResourceKind::Automation,
        &row.resource_id,
        person,
        None,
        &Default::default(),
        &[],
    )
    .await?;
    if preview.version != row.preview_version
        || !preview.blockers.is_empty()
        || preview.previous_owner_user_id != row.actor_user_id
    {
        return Err(changed());
    }
    let mut manifest = preview.automation.ok_or_else(changed)?;
    let source = db
        .collection::<Trigger>(TRIGGERS)
        .find_one(doc! {"_id":&row.resource_id})
        .session(&mut tx)
        .await?
        .ok_or_else(changed)?;
    manifest.choose_agent = Some(
        !manifest.nyxbot
            && specialist_target(db, &mut tx, &source, person)
                .await?
                .is_none(),
    );
    manifest.reconnect = Some(
        manifest.connection
            && connection_target(db, &mut tx, person, manifest.connection_slug.as_deref())
                .await?
                .is_none(),
    );
    tx.abort_transaction().await?;
    Ok(manifest)
}

pub(super) async fn fence_acceptance(
    db: &Database,
    tx: &mut ClientSession,
    preview: &TransferPreview,
    recipient: &AuditActor,
    session: Option<&str>,
) -> AppResult<()> {
    let owner = &preview.new_owner_user_id;
    if recipient.user_id != *owner
        || recipient.api_key_id.is_some()
        || preview.destination_type != "person"
    {
        return Err(AppError::Forbidden(
            "Only the recipient can accept this automation.".into(),
        ));
    }
    #[cfg(test)]
    crate::services::durable_wake_tests::after("automation_transfer_after_drain").await;
    let session_required = || {
        AppError::Forbidden(
            "A live recipient session is required to accept this automation.".into(),
        )
    };
    let sid = session.ok_or_else(session_required)?;
    if db.collection::<Document>(crate::models::session::COLLECTION_NAME)
        .update_one(doc!{"_id":sid,"user_id":owner,"revoked":false,"expires_at":{"$gt":bson::DateTime::now()}},
            doc!{"$inc":{"ownership_transfer_revision":1_i64}})
        .session(&mut *tx).await?.matched_count!=1 { return Err(session_required()) }
    for account in [&preview.previous_owner_user_id, owner] {
        erasure_admission::fence_in_session(db, account, tx).await?;
    }
    Ok(())
}

pub(super) async fn stage(
    db: &Database,
    tx: &mut ClientSession,
    keys: Option<&EncryptionKeys>,
    preview: &TransferPreview,
    now: bson::DateTime,
    mappings: Option<&super::handover::Mappings>,
) -> AppResult<String> {
    let manifest = preview.automation.as_ref().ok_or_else(changed)?;
    let owner = &preview.new_owner_user_id;
    let old = &preview.resource_id;
    let triggers = db.collection::<Trigger>(TRIGGERS);
    let source = triggers
        .find_one_and_delete(doc! {"_id":old,"user_id":&preview.previous_owner_user_id})
        .session(&mut *tx)
        .await?
        .ok_or_else(changed)?;
    db.collection::<Document>(schedules::WORK)
        .delete_one(
            doc! {"_id":format!("schedule:{old}"),"trigger_id":old,"kind":"schedule","fence":""},
        )
        .session(&mut *tx)
        .await?;
    if !manifest.webhook {
        trigger_service::reserve_schedule(db, owner, tx).await?;
    }
    let target = if manifest.nyxbot {
        Some(
            assistant_team_service::ensure_nyxbot_in_session(db, owner, tx)
                .await?
                .id,
        )
    } else if let Some(map) = mappings {
        let TriggerDelivery::Assistant { agent_id, .. } = &source.delivery else {
            return Err(changed());
        };
        map.specialists.get(agent_id).cloned()
    } else {
        specialist_target(db, tx, &source, owner).await?
    };
    let service = if let Some(map) = mappings {
        source
            .user_service_id
            .as_ref()
            .and_then(|id| map.connections.get(id))
            .cloned()
    } else {
        connection_target(db, tx, owner, manifest.connection_slug.as_deref()).await?
    };
    let TriggerDelivery::Assistant {
        confirmation_policy,
        thread_policy,
        instruction,
        ..
    } = source.delivery
    else {
        return Err(changed());
    };
    let id = Uuid::new_v4().to_string();
    let mut versions = Default::default();
    let mut encrypted = None;
    let secret_hash = if manifest.webhook {
        let raw = trigger_service::new_secret(trigger_service::TRIGGER_SECRET_PREFIX);
        if matches!(source.verification, TriggerVerification::HmacSha256 { .. }) {
            let keys = keys.ok_or_else(changed)?;
            let field = "verification_secret_encrypted";
            encrypted = Some(
                trigger_record_service::encrypt_secret(keys, &id, owner, field, raw.as_bytes())
                    .await?,
            );
            crate::services::credential_record_service::mark_version(&mut versions, keys, field);
        }
        hash_token(&raw)
    } else {
        format!("schedule:{id}")
    };
    let thread_policy = if manifest
        .reset_policies
        .contains(&AutomationPolicyReset::ThreadPolicy)
    {
        Some(ThreadPolicy::Dedicated)
    } else {
        thread_policy
    };
    let confirmation_policy = if manifest
        .reset_policies
        .contains(&AutomationPolicyReset::ConfirmationPolicy)
    {
        ConfirmationPolicy::Changes
    } else {
        confirmation_policy
    };
    let setup = TransferSetup {
        reset_policies: manifest.reset_policies.clone(),
        was_active: manifest.was_active,
        choose_delivery: manifest.chat_cleared,
        rotate_webhook: manifest.webhook,
        connection_slug: manifest.connection_slug.clone(),
        connection_missing: manifest.connection && service.is_none(),
        handover_invitation: mappings.and_then(|m| m.invitation.clone()).filter(|_| {
            manifest.connection && service.is_none() && manifest.connection_slug.is_some()
        }),
    };
    let destination = Trigger {
        id: id.clone(),
        user_id: owner.clone(),
        label: source.label,
        source: source.source,
        verification: source.verification,
        secret_hash,
        verification_secret_encrypted: encrypted,
        secret_context_versions: versions,
        delivery_secret_encrypted: None,
        delivery_key_id: None,
        setup_watch_id: None,
        user_service_id: service,
        status: TriggerStatus::Disabled,
        schedule: source.schedule,
        overlap: source.overlap,
        schedule_state: ScheduleState {
            occurrences: source.schedule_state.occurrences,
            next_due_at: source.schedule_state.next_due_at,
            pause_reason: Some("ownership_transferred".into()),
            transfer_setup: Some(setup),
            ..Default::default()
        },
        reminder: None,
        assistant_target_owner: target.clone().map(|agent_id| AssistantTargetOwner {
            agent_id,
            owner_id: owner.clone(),
            eligibility_revision: 0,
        }),
        delivery: TriggerDelivery::Assistant {
            agent_id: target.unwrap_or_default(),
            confirmation_policy,
            thread_policy,
            instruction,
            deliver_to: if manifest.notification {
                DeliverTo::Notification
            } else {
                DeliverTo::Thread
            },
        },
        created_at: now.to_chrono(),
        updated_at: now.to_chrono(),
    };
    if mappings.is_none() {
        gate(db, &preview.previous_owner_user_id).await?;
    }
    triggers.insert_one(destination).session(tx).await?;
    Ok(id)
}

pub(super) async fn audit(
    db: &Database,
    tx: &mut ClientSession,
    receipt: &OwnershipTransfer,
    sender: Option<&AuditActor>,
    decision: &TransferDecision,
) -> AppResult<()> {
    let TransferDecision::Accept { recipient, .. } = decision else {
        return Err(changed());
    };
    for actor in [sender.ok_or_else(changed)?, recipient] {
        audit_service::log_actor_event_in_transaction(db,tx,actor,"admin_ownership_transferred",
            serde_json::json!({"owner_user_id":actor.user_id,"transfer_id":receipt.id,"resource_kind":"automation",
            "resource_id":receipt.resource_id,"destination_automation_id":receipt.destination_automation_id,
            "previous_owner_user_id":receipt.previous_owner_user_id,"new_owner_user_id":receipt.new_owner_user_id,
            "accepted_by":receipt.accepted_by,"retired_routes":0,"outcome":"accepted"})).await?;
    }
    Ok(())
}

pub(crate) async fn replay(
    db: &Database,
    id: &str,
    person: &str,
) -> AppResult<Option<OwnershipTransfer>> {
    Ok(db
        .collection::<OwnershipTransfer>(TRANSFERS)
        .find_one(doc! {"invitation_id":id,"resource_kind":"automation",
        "new_owner_user_id":person,"accepted_by":person})
        .await?)
}
