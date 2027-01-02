//! The signed push supplies references, never an address or authority.
//! One leased link owns creation, steering and idle admission across replicas.
mod access;
pub(super) use access::private;
pub(crate) use access::scheduled_destination;

pub(crate) async fn answer_chat(
    db: &Database,
    thread: &AssistantConversation,
    channel: Option<&Destination>,
) -> AppResult<bool> {
    let Some(agent) = thread.agent_id.as_deref() else {
        return Ok(false);
    };
    if !access::private(thread, false)
        || chat::is_phone_call_conversation(thread)
        || !registration::agent(db, &thread.user_id, agent)
            .await?
            .is_some_and(|a| {
                (a.kind == crate::models::assistant_agent::AgentKind::Specialist)
                    == thread.is_subagent()
            })
    {
        return Ok(false);
    }
    // The home thread follows the last writer. Only the actual incoming
    // route and the saved binding identify the original private chat.
    let Some(d) = channel else {
        return Ok(true);
    };
    match access::destination(db, &thread.user_id, &d.origin).await {
        Ok(now) => Ok(now.binding_hash == d.binding_hash),
        Err(AppError::AssistantTurnRequired) => Ok(false),
        Err(e) => Err(e),
    }
}
pub(super) mod answers;
mod children;
mod contacts;
pub(crate) mod create;
mod delivery;
pub(crate) mod goals;
mod outgoing;
mod part;
mod revisions;
pub(super) use revisions::reconcile_list;
mod render;
mod store;
#[cfg(test)]
pub(crate) mod tests;

use super::{directory::Directory, limits, registration, routing::digest, worker};
use crate::{
    AppState,
    errors::{AppError, AppResult},
    models::{
        assistant_conversation::{self, AssistantConversation, TurnOrigin},
        guild_event::{Identity, Route},
        guild_link::{self, Delivery, Destination, Link, Parent},
        guild_run::{self, Run},
        guild_share::{self, Share, Tools},
        guild_turn::{Continuation, Creator, Input},
    },
    services::{
        assistant_nyxagent as chat, assistant_team_service as team, erasure_admission,
        transaction_service,
    },
};
use chrono::Utc;
use guild_client::{
    Client,
    contract::{
        common::{Actor, Assignee, Party},
        ids::{AgentId, WorkspaceId},
        work::*,
    },
};
use mongodb::{
    ClientSession, Database,
    bson::{self, DateTime, Document, doc},
    options::ReturnDocument,
};
use serde_json::{Value, json};
use std::time::Duration;
pub(super) use store::release;
use store::{links, owned};
use uuid::Uuid;

pub(super) use access::department_member;
pub(crate) use access::report_only;
pub(crate) use children::{Batch, carry};
pub(super) use children::{actionable, consume, resume};
pub(crate) use delivery::{Admission, admit, before_publish, check_turn, settled, steering};
pub(super) use render::directed;
pub(crate) use render::{answer_url, choice_prompt};
pub(super) use store::{acquire, ensure_indexes, signal};

fn invalid() -> AppError {
    AppError::AssistantTurnRequired
}
fn deferred() -> AppError {
    AppError::Internal("Workspace delivery deferred".into())
}

pub(crate) async fn live(db: &Database) -> AppResult<bool> {
    registration::capability_ready(db, super::LIVE_READINESS).await
}
async fn ready_parts(db: &Database) -> AppResult<bool> {
    #[cfg(test)]
    if registration::TEST_READY.try_with(|_| ()).is_ok() {
        return Ok(true);
    }
    crate::services::security_readiness_service::require_with_optional(
        db,
        super::REQUESTER_READINESS,
        super::PART_REVISIONS_READINESS,
    )
    .await
}
async fn ready(db: &Database) -> AppResult<()> {
    #[cfg(test)]
    if registration::TEST_READY.try_with(|_| ()).is_ok() {
        return Ok(());
    }
    crate::services::security_readiness_service::require_serving(db, super::REQUESTER_READINESS)
        .await
}

pub(super) async fn drive(state: &AppState, db: &Database, row: Link, engine: &dyn worker::Engine) {
    let work = async {
        let revisions = if row.parent.is_some() && row.communication.is_none() {
            ready_parts(db).await?
        } else {
            ready(db).await?;
            false
        };
        if row.communication.is_some() {
            if !live(db).await? {
                return Err(deferred());
            }
            if row.phase == "sending" {
                return Box::pin(outgoing::send(state, db, &row)).await;
            }
            if row.check_answer {
                return Box::pin(answers::refresh(state, db, &row)).await;
            }
        }
        if row.phase == "creating" {
            return Box::pin(create::send(state, db, &row, false))
                .await
                .map(|(retry, _)| retry);
        }
        Box::pin(delivery::process(state, db, &row, engine, revisions)).await
    };
    let renew = async {
        loop {
            tokio::time::sleep(Duration::from_secs(limits::LOCAL_RENEW_SECONDS)).await;
            if !matches!(links(db).update_one(owned(&row),vec![doc!{"$set":{"lease_until":{"$add":["$$NOW",limits::LOCAL_LEASE_MS]}}}]).await,Ok(r) if r.matched_count==1)
            {
                return;
            }
        }
    };
    tokio::select! {
        biased;
        ()=renew=>tracing::warn!("Workspace delivery lease lost"),
        result=work=>{
            let outcome=match result{
                Ok(next)=>release(db,&row,next).await,
                Err(AppError::AssistantTurnRequired | AppError::NotFound(_))=>store::close(db,&row,"access_lost").await,
                Err(_) if matches!(row.phase.as_str(),"creating"|"sending")=>release(db,&row,Some(create::retry(&row,Duration::ZERO))).await,
                Err(AppError::RateLimitedWithRetry{retry_after}) if row.parent.is_some() =>
                    release(db,&row,Some(limits::RETURN_RETRY.max(Duration::from_secs(retry_after)))).await,
                Err(_)=>release(db,&row,Some(limits::RETURN_RETRY)).await
            };
            if outcome.is_err(){tracing::warn!("Workspace delivery checkpoint deferred")}
        }
    }
}
