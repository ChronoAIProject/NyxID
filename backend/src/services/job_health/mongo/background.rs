//! Static worker names for the private MongoDB command counter.
use super::COMMANDS;
use std::{
    fmt::Write,
    sync::{
        OnceLock,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
};

macro_rules! workers {
    ($($worker:ident => $label:literal,)+) => {
        #[derive(Clone, Copy)]
        pub(crate) enum DbJob { $($worker,)+ }
        pub(super) const LABELS: &[&str] = &[$($label,)+];
        const _: () = assert!(LABELS.len() <= 64);
    };
}

workers! {
    BrokerPolicy => "broker_policy",
    Catalog => "catalog",
    SecurityReadiness => "security_readiness",
    CrashReports => "crash_reports",
    NodeCredentials => "node_credentials",
    AssistantLive => "assistant_live",
    Enrollment => "enrollment",
    AuthMaintenance => "auth_maintenance",
    ChannelLinks => "channel_links",
    PlatformCleanup => "platform_cleanup",
    McpSessions => "mcp_sessions",
    Approvals => "approvals",
    MetaChannels => "meta_channels",
    DiscordDiscovery => "discord_discovery",
    ChannelPolls => "channel_polls",
    Telegram => "telegram",
    NodeLease => "node_lease",
    NodeHeartbeat => "node_heartbeat",
    SecurityMaintenance => "security_maintenance",
    WorkspaceSync => "workspace_sync",
    WorkspaceListener => "workspace_listener",
    WorkspaceEligibility => "workspace_eligibility",
    WorkspaceWork => "workspace_work",
    WorkspaceSetup => "workspace_setup",
    Learning => "learning",
    PersonalErasure => "personal_erasure",
    TurnListener => "turn_listener",
    TurnRestart => "turn_restart",
    AssistantMaintenance => "assistant_maintenance",
    TurnSweep => "turn_sweep",
    Uploads => "uploads",
    LateDelivery => "late_delivery",
    MachineUpdate => "machine_update",
    Calls => "calls",
    IdentityEvents => "identity_events",
    Voice => "voice",
    Schedules => "schedules",
    WatchEvents => "watch_events",
    MachineRevocations => "machine_revocations",
    MachineRenewal => "machine_renewal",
    MachineMigration => "machine_migration",
    ExternalSources => "external_sources",
    GatewayRelease => "gateway_release",
    Notifications => "notifications",
    ChainVerify => "chain_verify",
    BillingReconcile => "billing_reconcile",
    BillingAccounts => "billing_accounts",
    BillingUsage => "billing_usage",
    FundingLinks => "funding_links",
    WalletDiscovery => "wallet_discovery",
    WalletRefresh => "wallet_refresh",
    SandboxStanding => "sandbox_standing",
    SandboxValidation => "sandbox_validation",
    LiveGroupResolution => "live_group_resolution",
    PlatformManager => "platform_manager",
    GroupRetry => "group_retry",
    Watches => "watches",
    ChannelDelivery => "channel_delivery",
    TransportSwitch => "transport_switch",
    ExternalLeases => "external_leases",
    PoolHealth => "pool_health",
    SandboxDebit => "sandbox_debit",
    Collaboration => "collaboration",
}

tokio::task_local! {
    static WORKER: Option<DbJob>;
}

pub(crate) fn current_worker() -> Option<&'static str> {
    WORKER
        .try_with(|job| job.map(|worker| LABELS[worker as usize]))
        .ok()
        .flatten()
}

impl DbJob {
    // Independent of the phase cell. A nested phase does not lose attribution
    // and a more specific worker replaces its parent for this future only.
    pub(crate) fn scope<F: Future>(self, future: F) -> impl Future<Output = F::Output> {
        WORKER.scope(Some(self), super::scope(future))
    }
}

// Capture at spawn time. A child owns its own phase usage, never the parent's.
pub(crate) fn inherit<F: Future>(future: F) -> impl Future<Output = F::Output> {
    WORKER.scope(WORKER.try_with(|job| *job).ok().flatten(), future)
}

type Counts = [AtomicU64; COMMANDS.len()];

#[derive(Default)]
pub(super) struct Background(OnceLock<Box<[Counts]>>);

impl Background {
    pub(super) fn command(&self, op: usize) {
        if let Ok(Some(worker)) = WORKER.try_with(|job| *job) {
            let counts = self
                .0
                .get_or_init(|| (0..LABELS.len()).map(|_| Counts::default()).collect());
            counts[worker as usize][op].fetch_add(1, Relaxed);
        }
    }

    pub(super) fn render(&self, text: &mut String) {
        let Some(rows) = self.0.get() else { return };
        let name = "nyxid_background_mongodb_commands_total";
        writeln!(text, "# HELP {name} Completed MongoDB command attempts by background worker.\n# TYPE {name} counter").unwrap();
        for (worker, row) in LABELS.iter().zip(rows.iter()) {
            for (command, count) in COMMANDS.iter().zip(row) {
                let n = count.load(Relaxed);
                if n != 0 {
                    writeln!(
                        text,
                        r#"{name}{{worker="{worker}",command="{command}"}} {n}"#
                    )
                    .unwrap();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Metrics, Usage, scope};
    use super::*;
    use std::{sync::Arc, time::Duration};

    #[tokio::test]
    async fn background_commands_follow_the_innermost_worker_and_tracked_children() {
        let metrics = Arc::new(Metrics::default());
        assert_eq!(
            LABELS
                .iter()
                .collect::<std::collections::HashSet<_>>()
                .len(),
            LABELS.len()
        );
        let pass = DbJob::WalletDiscovery.scope(async {
            let child = metrics.clone();
            let handle = crate::services::shutdown::Runtime::default().spawn(async move {
                child.command(None, "find", false, Duration::ZERO);
            });
            scope(async {
                metrics.command(None, "find", false, Duration::ZERO);
                assert_eq!(Usage::current().commands, 1);
            })
            .await;
            DbJob::GroupRetry
                .scope(async {
                    metrics.command(None, "custom", true, Duration::ZERO);
                })
                .await;
            handle.await.unwrap();
            metrics.command(None, "find", true, Duration::ZERO);
            assert_eq!(Usage::current().commands, 1);
        });
        let cancelled = DbJob::ChannelDelivery.scope(async {
            metrics.command(None, "find", false, Duration::ZERO);
            std::future::pending::<()>().await
        });
        let () = tokio::select! {biased; () = cancelled => panic!(), () = pass => ()};
        metrics.command(None, "find", false, Duration::ZERO);
        let mut text = String::new();
        metrics.render(&mut text);
        assert_eq!(
            text.matches("nyxid_background_mongodb_commands_total{")
                .count(),
            3
        );
        for expected in [
            r#"worker="wallet_discovery",command="find"} 3"#,
            r#"worker="channel_delivery",command="find"} 1"#,
            r#"worker="group_retry",command="other"} 1"#,
        ] {
            assert!(text.contains(expected));
        }
        assert_eq!(Usage::current(), Usage::default());
    }
}
