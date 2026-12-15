use super::*;
use crate::services::machine_desktop_admission::ReadyDesktop;
use nyxid_machine::desktop::DesktopInputRecoveryV1;
use std::time::Instant;

pub(super) async fn live_session(state: &AppState, actor: &str, id: uuid::Uuid) -> AppResult<bool> {
    use crate::models::{
        session::{COLLECTION_NAME as SESSIONS, Session},
        user::{COLLECTION_NAME as USERS, User, UserType},
    };
    use mongodb::bson::doc;
    let Some(user) = state
        .db
        .collection::<User>(USERS)
        .find_one(doc! {"_id": actor, "is_active": true})
        .await?
    else {
        return Ok(false);
    };
    let Some(session) = state
        .db
        .collection::<Session>(SESSIONS)
        .find_one(crate::services::session_authority::authenticated(doc! {
            "_id": id.to_string(), "user_id": actor, "revoked": false,
            "expires_at": {"$gt": bson::DateTime::from_chrono(Utc::now())}
        }))
        .await?
    else {
        return Ok(false);
    };
    Ok(user.user_type == UserType::Person
        && (!user.mfa_enabled || crate::services::session_authority::satisfies_mfa(&session)))
}

pub(super) const AUTHORITY_INTERVAL: Duration = Duration::from_secs(10);
pub(super) const AUTHORITY_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) struct DesktopAuthority<'a> {
    pub(super) state: &'a AppState,
    actor: &'a str,
    session: Option<uuid::Uuid>,
    pub(super) identity: MachineDesktop,
    checked: tokio::sync::watch::Sender<Instant>,
    failed: std::sync::atomic::AtomicBool,
}

impl<'a> DesktopAuthority<'a> {
    pub(super) fn new(
        state: &'a AppState,
        actor: &'a str,
        session: Option<uuid::Uuid>,
        row: &MachineDesktop,
    ) -> Self {
        Self {
            state,
            actor,
            session,
            identity: row.clone(),
            checked: tokio::sync::watch::channel(Instant::now()).0,
            failed: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub(super) async fn check(&self) -> AppResult<()> {
        self.check_node(true).await.map(|_| ())
    }

    pub(super) fn failed(&self) -> bool {
        self.failed.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub(super) async fn check_node(&self, require_capability: bool) -> AppResult<Node> {
        if self.failed() {
            return Err(AppError::MachineNotAllowed);
        }
        let result = tokio::time::timeout(AUTHORITY_TIMEOUT, async {
            let id = self.session.ok_or(AppError::MachineNotAllowed)?;
            if !live_session(self.state, self.actor, id).await? {
                return Err(AppError::Unauthorized("Desktop session ended".into()));
            }
            let node = node_service::get_node_by_id(&self.state.db, &self.identity.node_id)
                .await?
                .ok_or(AppError::MachineNotAllowed)?;
            if !org_service::resolve_owner_access(&self.state.db, self.actor, &node.user_id)
                .await?
                .can_write()
            {
                return Err(AppError::MachineNotAllowed);
            }
            authorized_context(
                self.state,
                &node,
                self.actor,
                self.identity.context_id.as_deref(),
            )
            .await?;
            if require_capability {
                crate::services::machine_service::capable(&node, Operation::DesktopOpen)?;
                if self.identity.display == nyxid_machine::desktop::Display::Dev
                    && !node.machine.as_ref().is_some_and(|m| m.browser_tools)
                {
                    return Err(AppError::MachineNotAllowed);
                }
            }
            if desktop::current_row(&self.state.db, &self.identity)
                .await?
                .is_none()
            {
                return Err(AppError::MachineNotAllowed);
            }
            Ok(node)
        })
        .await
        .unwrap_or(Err(AppError::MachineNotAllowed));
        if result.is_err() {
            self.failed
                .store(true, std::sync::atomic::Ordering::Relaxed);
        } else {
            self.checked.send_replace(Instant::now());
        }
        result
    }

    pub(super) async fn fresh(&self) -> AppResult<()> {
        if self.failed.load(std::sync::atomic::Ordering::Relaxed) {
            return Err(AppError::MachineNotAllowed);
        }
        let stale = self.checked.borrow().elapsed() >= AUTHORITY_INTERVAL;
        if stale {
            self.check().await?;
        }
        Ok(())
    }

    pub(super) async fn command(
        &self,
        ready: &ReadyDesktop,
        operation: Operation,
        parameters: Value,
        secret: &[u8],
    ) -> AppResult<Option<DesktopInputRecoveryV1>> {
        self.fresh().await?;
        let takeover = if ready.takeover_correlation && operation == Operation::DesktopControl {
            parameters["takeover_id"]
                .as_str()
                .map(|id| (id.to_owned(), parameters["revision"].as_i64()))
        } else {
            None
        };
        let request = signed(&self.identity.node_id, operation, parameters, secret);
        let result = self
            .state
            .node_dispatch
            .desktop_command_on(ready, request)
            .await?;
        if let Some((id, revision)) = takeover
            && result.result.get("error").is_none()
            && (result.result["takeover_id"] != id
                || result.result["controller"] != "owner"
                || result.result["grant_id"]
                    .as_str()
                    .and_then(|s| s.parse::<i64>().ok())
                    != revision)
        {
            return Err(AppError::MachineBrowserUnavailable);
        }
        super::recovery::command_result(
            operation,
            result.result,
            &ready.runtime_id,
            &self.identity.session_id,
        )
    }
}
