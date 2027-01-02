//! One temporary setup step for the owner's single held Sandbox creation.
use super::{Presentation, wake_event};
use crate::{
    errors::AppResult,
    models::{
        assistant_cma_creation::{self, AssistantCmaCreation},
        assistant_cma_sandbox::{self, AssistantCmaSandbox},
        assistant_conversation::AgentEvent,
        async_service_operation::{AsyncServiceOperation as Watch, COLLECTION_NAME},
        user_service,
    },
    services::{
        assistant_cma_gateway::credential_setup_deployment,
        assistant_cma_sandbox_service::{self as sandboxes, SandboxSetupRequirement},
    },
};
use mongodb::{
    Database,
    bson::{self, doc},
};

pub(crate) struct Setup {
    pub watch_id: String,
    pub requirement: Option<SandboxSetupRequirement>,
    pub progress: Option<&'static str>,
}

fn candidate(w: &Watch) -> bool {
    (w.state == "waiting" || w.reason.as_deref() == Some("timeout"))
        && w.shared_execution.is_none()
        && w.delivery.group_id.is_none()
        && w.operation_id.is_some()
        && w.cma.as_ref().is_some_and(|c| {
            c.kind == Presentation::Provisioning
                && c.agent_id.is_none()
                && c.status.as_deref() == Some("waiting_for_connection")
        })
}

/// Check one held parent per page, independent of the number of old receipts.
/// A timed-out watch remains terminal. Only its presentation follows recovery.
pub(crate) async fn current(db: &Database, watches: &[Watch]) -> AppResult<Option<Setup>> {
    let Some(first) = watches.iter().find(|w| candidate(w)) else {
        return Ok(None);
    };
    let mut filter = sandboxes::created_filter(&first.user_id);
    filter.insert("occupies_account_slot", true);
    let Some(parent) = db
        .collection::<AssistantCmaSandbox>(assistant_cma_sandbox::COLLECTION_NAME)
        .find_one(filter)
        .projection(doc! {"request_ciphertext":0})
        .await?
    else {
        return Ok(None);
    };
    let Some(w) = watches.iter().find(|w| {
        candidate(w)
            && w.user_id == parent.user_id
            && w.operation_id == parent.operation_id
            && w.cma
                .as_ref()
                .and_then(|c| c.idempotency_key.as_ref())
                .is_none_or(|k| Some(k) == parent.idempotency_key.as_ref())
    }) else {
        return Ok(None);
    };
    if db
        .collection::<bson::Document>(user_service::COLLECTION_NAME)
        .find_one(doc! {
            "_id":&w.service_id, "user_id":&w.user_id,"catalog_service_id":&parent.cma_service_id,
            "is_active":true,"deleted_at":null
        })
        .projection(doc! {"_id":1})
        .await?
        .is_none()
    {
        return Ok(None);
    }
    let Some(creation) = db
        .collection::<AssistantCmaCreation>(assistant_cma_creation::COLLECTION_NAME)
        .find_one(
            doc! {"user_id":&w.user_id,"cma_service_id":&parent.cma_service_id,
            "sandbox_ref_id":&parent.id,"sandbox_generation":parent.generation,
            "idempotency_key":&parent.idempotency_key,"creates_sandbox":true,
            "path":"/api/v1/agents","operation_id":&w.operation_id},
        )
        .projection(doc! {"request_ciphertext":0,"covered_key":0})
        .await?
    else {
        return Ok(None);
    };
    let requirement = sandboxes::dto_with_creation(db, &parent, &creation)
        .await
        .setup_requirement;
    let progress = if w.reason.as_deref() == Some("timeout")
        && requirement.is_none()
        && credential_setup_deployment(db, &w.user_id)
            .await
            .is_some_and(|(fingerprint, _)| fingerprint == creation.deployment_fingerprint)
    {
        Some(
            if creation.cma_agent_id.is_some() && creation.submission_state == "confirmed" {
                "created"
            } else {
                "pending"
            },
        )
    } else {
        None
    };
    Ok(Some(Setup {
        watch_id: w.id.clone(),
        requirement,
        progress,
    }))
}

pub(crate) async fn timeout_notice(db: &Database, w: &Watch) -> Option<String> {
    if !candidate(w) {
        return None;
    }
    let setup = current(db, std::slice::from_ref(w)).await.ok().flatten();
    let guidance = match setup.and_then(|s| s.requirement) {
        Some(SandboxSetupRequirement::CmaCredentials { login_url }) => format!(
            "The Sandbox is waiting for sign-in. Tell the user to open {login_url}, sign in to CMA once, then ask NyxBot for the result here."
        ),
        Some(SandboxSetupRequirement::CmaConsent {
            login_url: Some(login_url),
            ..
        }) => {
            format!(
                "Ask the owner to review the services on the Sandbox card in NyxID or sign in to CMA at {login_url}."
            )
        }
        Some(SandboxSetupRequirement::CmaConsent {
            login_url: None, ..
        }) => "Ask the owner to review the services on the Sandbox card in NyxID.".to_owned(),
        None => "Tell the user to ask NyxBot for the result here.".to_owned(),
    };
    let operation = super::identifier(w.operation_id.as_deref(), None)?;
    Some(format!(
        "Automatic tracking ended for CMA lifecycle {operation}. {guidance} Do not claim that CMA is running or submit the task again."
    ))
}

fn event_id(watch: &str) -> String {
    uuid::Uuid::new_v5(
        &uuid::Uuid::NAMESPACE_OID,
        format!("nyxid:cma-signin:{watch}").as_bytes(),
    )
    .to_string()
}

pub(crate) fn is_notice(event: &AgentEvent, watch: &str) -> bool {
    event.kind == super::APPROVAL_EVENT_KIND && event.id == event_id(watch)
}

fn notice(w: &Watch, requirement: &SandboxSetupRequirement) -> AgentEvent {
    let message = match requirement {
        SandboxSetupRequirement::CmaCredentials { login_url } => format!(
            "The Sandbox is waiting for a sign-in to CMA. Tell the user in their language in one sentence with this exact link: Sign in to CMA once at {login_url} and your Sandbox will continue automatically. No retry or recovery is needed."
        ),
        SandboxSetupRequirement::CmaConsent { login_url: Some(login_url), .. } => format!(
            "Tell the user in their language in one sentence that they can review access on the Sandbox card or sign in to CMA at {login_url} and their Sandbox will continue automatically. No retry or recovery is needed."
        ),
        SandboxSetupRequirement::CmaConsent { login_url: None, .. } =>
            "Tell the user in their language that they can review access on the Sandbox card in NyxID. No retry or recovery is needed.".to_owned(),
    };
    wake_event(w, event_id(&w.id), message)
}

pub(super) async fn observe(
    db: &Database,
    w: &Watch,
    cma: &super::CmaOperation,
) -> AppResult<bool> {
    let mut observed = w.clone();
    observed.cma = Some(cma.clone());
    let setup = current(db, std::slice::from_ref(&observed)).await?;
    if let Some(requirement) = setup.and_then(|s| s.requirement) {
        if w.cma_signin_notified {
            return Ok(false);
        }
        return super::publish_wake(
            db,
            w,
            cma,
            doc! {"cma_signin_notified":{"$ne":true}},
            doc! {"cma_signin_notified":true},
            vec![notice(w, &requirement)],
        )
        .await;
    }
    if w.cma_signin_notified {
        db.collection::<bson::Document>(crate::models::assistant_conversation::COLLECTION_NAME)
            .update_one(doc!{"_id":&w.conversation_id,"user_id":&w.user_id},
                doc!{"$pull":{"pending_events":{"kind":super::APPROVAL_EVENT_KIND,"id":event_id(&w.id)}}}).await?;
    }
    Ok(false)
}

/// Recheck after a busy thread frees up. Reconciliation can advance the journal
/// between watch polls, including when another replica owns the watch.
pub(crate) async fn prune(
    db: &Database,
    row: &mut crate::models::assistant_conversation::AssistantConversation,
) -> AppResult<()> {
    for index in (0..row.pending_events.len()).rev() {
        let event = &row.pending_events[index];
        let Some(id) = super::super::async_service_operation::cma_notice_watch(event) else {
            continue;
        };
        if let Some(w) = db
            .collection::<Watch>(COLLECTION_NAME)
            .find_one(doc! {
                "_id":id,"user_id":&row.user_id,"conversation_id":&row.id,"state":"waiting",
                "deadline":{"$gt":bson::DateTime::now()},"cma.kind":"cma_provisioning"
            })
            .await?
        {
            if super::first_task::is_notice(event, id) {
                if w.cma.as_ref().and_then(|c| c.first_task.as_deref()) == Some("waiting_approval")
                {
                    continue;
                }
            } else if w.cma_signin_notified
                && let Some(requirement) = current(db, std::slice::from_ref(&w))
                    .await?
                    .and_then(|s| s.requirement)
                && notice(&w, &requirement).text == event.text
            {
                continue;
            }
        }
        row.pending_events.remove(index);
    }
    Ok(())
}
