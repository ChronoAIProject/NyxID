use std::{future::Future, time::Duration};

use chrono::Utc;
use mongodb::Database;
use nyxid_machine::{MachineProfile, Operation, desktop::Display};
use tokio::time::{Instant, sleep_until, timeout_at};

use crate::{
    errors::{AppError, AppResult},
    models::node::{Node, NodeStatus},
    services::{machine_desktop_service, node_owner_service, node_service},
};

use node_owner_service::NodeOwnerFence;

pub(crate) const STARTUP_BUDGET: Duration = Duration::from_secs(2);
const POLL_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Copy)]
pub(crate) struct DesktopSelection {
    pub(crate) display: Display,
    pub(crate) separated: bool,
}

pub(crate) enum DesktopAdmission {
    Starting(NodeOwnerFence),
    Ready(ReadyDesktop),
    Offline,
    Replaced,
    Refused,
}

pub(crate) struct ReadyDesktop {
    pub(crate) owner_paste_chunks: bool,
    pub(crate) runtime_id: String,
    pub(crate) takeover_correlation: bool,
    fence: NodeOwnerFence,
    selection: DesktopSelection,
}

impl ReadyDesktop {
    pub(crate) fn fence(&self) -> &NodeOwnerFence {
        &self.fence
    }

    pub(crate) fn revalidate(&self, node: Option<&Node>) -> DesktopAdmission {
        match classify(node, self.selection, Some(&self.fence)) {
            DesktopAdmission::Ready(current) if current.runtime_id != self.runtime_id => {
                DesktopAdmission::Replaced
            }
            outcome => outcome,
        }
    }
}

pub(crate) fn projected_machine(node: &Node) -> Option<MachineProfile> {
    let mut profile = node.machine.clone()?;
    if node_owner_service::live_owner(node, Utc::now())
        .is_some_and(|owner| !owner.capabilities_resolved)
    {
        profile.computer_ready = false;
    }
    Some(profile)
}

pub(crate) fn classify(
    node: Option<&Node>,
    selection: DesktopSelection,
    expected: Option<&NodeOwnerFence>,
) -> DesktopAdmission {
    let Some(node) =
        node.filter(|node| node.is_active && !node_service::is_retired_hosted_node(node))
    else {
        return DesktopAdmission::Refused;
    };
    let Some(owner) = node_owner_service::live_owner(node, Utc::now())
        .filter(|_| node.status == NodeStatus::Online)
    else {
        return DesktopAdmission::Offline;
    };
    let fence = NodeOwnerFence::from_owner(&node.id, owner);
    if expected.is_some_and(|expected| *expected != fence) {
        return DesktopAdmission::Replaced;
    }
    if !owner.capabilities_resolved {
        return DesktopAdmission::Starting(fence);
    }
    let Some(profile) = node.machine.as_ref() else {
        return DesktopAdmission::Refused;
    };
    if !Operation::DesktopOpen.allowed(profile)
        || (selection.display == Display::Dev && !profile.browser_tools)
        || (selection.separated && !machine_desktop_service::supports_context_desktop(node))
    {
        return DesktopAdmission::Refused;
    }
    DesktopAdmission::Ready(ReadyDesktop {
        fence,
        selection,
        owner_paste_chunks: profile.owner_paste_chunks,
        runtime_id: profile.runtime_id.clone(),
        takeover_correlation: profile.takeover_correlation,
    })
}

pub(crate) async fn read(
    db: &Database,
    node_id: &str,
    selection: DesktopSelection,
    expected: Option<&NodeOwnerFence>,
) -> AppResult<DesktopAdmission> {
    let node = node_service::get_node_by_id(db, node_id).await?;
    Ok(classify(node.as_ref(), selection, expected))
}

pub(crate) async fn wait_for_profile<F, Fut>(
    deadline: Instant,
    fence: &NodeOwnerFence,
    mut read: F,
) -> AppResult<DesktopAdmission>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = AppResult<DesktopAdmission>>,
{
    loop {
        sleep_until((Instant::now() + POLL_INTERVAL).min(deadline)).await;
        if Instant::now() >= deadline {
            return Ok(DesktopAdmission::Starting(fence.clone()));
        }
        let admission = timeout_at(deadline, read())
            .await
            .map_err(|_| AppError::NodeProxyTimeout)??;
        if !matches!(admission, DesktopAdmission::Starting(_)) {
            return Ok(admission);
        }
    }
}

#[cfg(test)]
mod tests;
