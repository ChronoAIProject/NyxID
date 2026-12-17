use super::{Duration, Monitor};
use crate::{
    config::AppConfig,
    models::coordination::CoordinationHolder,
    services::coordination_service::{LeaseStore, LeaseToken},
};
use mongodb::{Client, Database, bson::doc};
use std::cell::Cell;
use tokio::time::{Instant, MissedTickBehavior, timeout};

const PROBE_INTERVAL: Duration = Duration::from_secs(5);
const PROBE_BUDGET: Duration = Duration::from_secs(2);
const RESTART_AFTER: Duration = Duration::from_secs(60);
pub(crate) const RESTART_DRAIN: Duration = Duration::from_secs(180);
const LEASE_TTL: Duration = Duration::from_secs(600);
// Allow for the renewal response and final shared ping before draining.
const _: () = assert!(2 * PROBE_BUDGET.as_secs() + RESTART_DRAIN.as_secs() < LEASE_TTL.as_secs());
const LEASE: &str = "mongodb:pool_restart";

tokio::task_local! {
    // CMAP checkout runs in the caller's future. A queue timeout has no age.
    pub(super) static PROBE_AGE: Cell<Option<u64>>;
}

pub(crate) async fn restart_exit_code(deadline: Instant, drain: impl Future<Output = ()>) -> i32 {
    let _ = tokio::time::timeout_at(deadline, drain).await;
    1
}

trait Probes {
    async fn shared(&mut self) -> bool;
    async fn session(&mut self) -> bool;
    async fn independent(&mut self) -> bool;
    async fn acquire(&mut self) -> bool;
    async fn renew(&mut self) -> bool;
    async fn release(&mut self);
    async fn close(&mut self);
}

struct MongoProbes<'a> {
    shared: &'a Database,
    uri: &'a str,
    holder: CoordinationHolder,
    independent: Option<Database>,
    lease: Option<LeaseToken>,
}

impl Probes for MongoProbes<'_> {
    async fn shared(&mut self) -> bool {
        self.shared.run_command(doc! {"ping":1}).await.is_ok()
    }

    async fn session(&mut self) -> bool {
        self.shared.client().start_session().await.is_ok()
    }

    async fn independent(&mut self) -> bool {
        if self.independent.is_none() {
            let Ok(options) = crate::db::client_options(self.uri, 1).await else {
                return false;
            };
            let Ok(client) = Client::with_options(options) else {
                return false;
            };
            self.independent = Some(client.database(self.shared.name()));
        }
        self.independent
            .as_ref()
            .unwrap()
            .run_command(doc! {"ping":1})
            .await
            .is_ok()
    }

    async fn acquire(&mut self) -> bool {
        let db = self.independent.as_ref().unwrap();
        self.lease = LeaseStore::acquire(db, LEASE, &self.holder, LEASE_TTL)
            .await
            .ok()
            .flatten();
        self.lease.is_some()
    }

    async fn renew(&mut self) -> bool {
        let Some(token) = &self.lease else {
            return false;
        };
        LeaseStore::renew(self.independent.as_ref().unwrap(), token, LEASE_TTL)
            .await
            .unwrap_or(false)
    }

    async fn release(&mut self) {
        if let Some(token) = self.lease.take() {
            let _ = LeaseStore::release(self.independent.as_ref().unwrap(), &token).await;
        }
    }

    async fn close(&mut self) {
        if let Some(db) = self.independent.take() {
            let client = db.client().clone();
            drop(db);
            client.shutdown().immediate(true).await;
        }
    }
}

async fn shared_ping(probes: &mut impl Probes) -> (bool, Option<u64>) {
    PROBE_AGE
        .scope(Cell::new(None), async {
            let healthy = timeout(PROBE_BUDGET, probes.shared())
                .await
                .unwrap_or(false);
            (healthy, PROBE_AGE.with(Cell::get))
        })
        .await
}

impl Monitor {
    fn summaries(&self, since: std::time::Instant) -> serde_json::Value {
        let pools = self.pools.lock().unwrap_or_else(|e| e.into_inner());
        let now = std::time::Instant::now();
        serde_json::Value::Array(
            pools
                .iter()
                .map(|(server, pool)| pool.summary(server, now, Some(since)))
                .collect(),
        )
    }

    /// Polled alongside OS signals only after listener binding.
    pub(crate) async fn restart_when_stuck(
        &self,
        shared: &Database,
        config: &AppConfig,
        holder: CoordinationHolder,
    ) -> Database {
        let mut probes = MongoProbes {
            shared,
            uri: &config.database_url,
            holder,
            independent: None,
            lease: None,
        };
        self.watch_until_restart(&mut probes, config.database_stall_restart_enabled)
            .await;
        // Keep the lease through process replacement. Only the independent client drains.
        probes
            .independent
            .expect("restart requires an independent ping")
    }

    async fn watch_until_restart(&self, probes: &mut impl Probes, enabled: bool) {
        let mut tick = tokio::time::interval(PROBE_INTERVAL);
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut ages = [None; 3];
        let mut failures = 0usize;
        let mut successes = 0;
        let mut first = std::time::Instant::now();
        let mut withdrawn_at = None;
        let mut ping_warned = false;
        let mut lease_warned = false;
        let mut reported = false;

        loop {
            tick.tick().await;
            if failures == 0 {
                successes = self.local.borrow().successes;
                first = std::time::Instant::now();
            }
            let progressed = || self.local.borrow().successes != successes;
            let (healthy, age) = shared_ping(probes).await;
            if healthy || progressed() {
                if failures == ages.len() {
                    self.restore(probes, &mut withdrawn_at).await;
                    let _ = timeout(PROBE_BUDGET, probes.close()).await;
                }
                failures = 0;
                ping_warned = false;
                lease_warned = false;
                reported = false;
                continue;
            }
            ages.rotate_left(1);
            ages[2] = age;
            failures = (failures + 1).min(ages.len());
            if failures < ages.len() {
                continue;
            }
            if !timeout(PROBE_BUDGET, probes.independent())
                .await
                .unwrap_or(false)
            {
                self.restore(probes, &mut withdrawn_at).await;
                if !ping_warned {
                    tracing::warn!(failed_probe_connection_ages_ms = ?ages, pools = %self.summaries(first),
                        "Shared and independent MongoDB probes failed; remaining in rotation");
                    ping_warned = true;
                }
                continue;
            }
            if progressed() {
                continue;
            }

            if enabled && withdrawn_at.is_none() {
                if timeout(PROBE_BUDGET, probes.acquire())
                    .await
                    .unwrap_or(false)
                {
                    if !self.withdraw(successes) {
                        let _ = timeout(PROBE_BUDGET, probes.release()).await;
                        continue;
                    }
                    withdrawn_at = Some(Instant::now());
                } else if !lease_warned {
                    tracing::warn!("MongoDB restart lease unavailable; remaining in rotation");
                    lease_warned = true;
                }
            }
            if !reported {
                let pools = self.summaries(first);
                let session_checkout = match timeout(Duration::from_secs(1), probes.session()).await
                {
                    Ok(true) => "succeeded",
                    Ok(false) => "failed",
                    Err(_) => "timed_out",
                };
                tracing::warn!(failed_probe_connection_ages_ms = ?ages, %pools, session_checkout,
                    enabled, withdrawn = self.locally_stalled(),
                    "Shared MongoDB client stalled; independent ping succeeded");
                reported = true;
            }

            let Some(since) = withdrawn_at else { continue };
            if since.elapsed() < RESTART_AFTER {
                continue;
            }
            if !timeout(PROBE_BUDGET, probes.renew()).await.unwrap_or(false) {
                self.restore(probes, &mut withdrawn_at).await;
                continue;
            }
            if shared_ping(probes).await.0 || progressed() {
                self.restore(probes, &mut withdrawn_at).await;
                let _ = timeout(PROBE_BUDGET, probes.close()).await;
                failures = 0;
                reported = false;
                ping_warned = false;
                lease_warned = false;
                continue;
            }
            tracing::error!(local_stall_ms = since.elapsed().as_millis() as u64,
                fresh_ping = "success", restart_lease = "renewed", failed_probe_connection_ages_ms = ?ages,
                pools = %self.summaries(first), "Shared MongoDB client stalled; draining for restart");
            return;
        }
    }

    async fn restore(&self, probes: &mut impl Probes, withdrawn_at: &mut Option<Instant>) {
        if withdrawn_at.take().is_some() {
            self.local
                .send_modify(|progress| progress.withdrawn = false);
            let _ = timeout(PROBE_BUDGET, probes.release()).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[derive(Default)]
    struct Fake {
        owner: Rc<Cell<bool>>,
        progress: Option<Monitor>,
        shared_ok: bool,
        fresh_failure: bool,
        busy: bool,
        lease_timeout: bool,
        lose_lease: bool,
        recover_at_exit: bool,
        shared_calls: usize,
        diagnostics: usize,
        renewals: usize,
        attempts: usize,
        releases: usize,
        closes: usize,
    }
    impl Probes for Fake {
        async fn shared(&mut self) -> bool {
            self.shared_calls += 1;
            if self.busy {
                self.progress.as_ref().unwrap().completed();
                return std::future::pending().await;
            }
            if self.renewals != 0 {
                if let Some(monitor) = &self.progress {
                    monitor.completed();
                    assert!(!monitor.locally_stalled());
                }
                return self.recover_at_exit;
            }
            self.shared_ok
        }
        async fn session(&mut self) -> bool {
            self.diagnostics += 1;
            std::future::pending().await
        }
        async fn independent(&mut self) -> bool {
            !self.fresh_failure
        }
        async fn acquire(&mut self) -> bool {
            self.attempts += 1;
            if self.lease_timeout {
                return std::future::pending().await;
            }
            !self.owner.replace(true)
        }
        async fn renew(&mut self) -> bool {
            self.renewals += 1;
            !self.lose_lease
        }
        async fn release(&mut self) {
            self.owner.set(false);
            self.releases += 1;
        }
        async fn close(&mut self) {
            self.closes += 1;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn busy_full_pool_with_successful_commands_and_queued_pings_stays_ready() {
        let monitor = Monitor::default();
        monitor
            .pools
            .lock()
            .unwrap()
            .entry(mongodb::options::ServerAddress::parse("localhost").unwrap())
            .or_default()
            .acquire(1, 1, std::time::Instant::now());
        let mut db = Fake {
            busy: true,
            progress: Some(monitor.clone()),
            ..Default::default()
        };
        assert!(
            timeout(
                RESTART_AFTER * 2,
                monitor.watch_until_restart(&mut db, true)
            )
            .await
            .is_err()
        );
        assert!(db.shared_calls >= 24);
        assert_eq!((db.attempts, db.diagnostics), (0, 0));
        assert!(!monitor.locally_stalled());
    }

    #[tokio::test(start_paused = true)]
    async fn healthy_shared_or_failed_independent_probe_never_withdraws() {
        for healthy in [true, false] {
            let monitor = Monitor::default();
            let mut db = Fake {
                shared_ok: healthy,
                fresh_failure: !healthy,
                ..Default::default()
            };
            assert!(
                timeout(
                    RESTART_AFTER * 2,
                    monitor.watch_until_restart(&mut db, true)
                )
                .await
                .is_err()
            );
            assert_eq!(db.attempts, 0);
            assert!(!monitor.locally_stalled());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn slow_startup_does_not_count_toward_probe_failures() {
        let monitor = Monitor::default();
        let mut db = Fake::default();
        let detector = monitor.watch_until_restart(&mut db, true);
        tokio::time::advance(Duration::from_secs(3600)).await;
        let bound = Instant::now();
        tokio::pin!(detector);
        assert!(
            timeout(Duration::from_secs(9), &mut detector)
                .await
                .is_err()
        );
        assert!(!monitor.locally_stalled());
        assert!(
            timeout(Duration::from_secs(3), &mut detector)
                .await
                .is_err()
        );
        assert!(monitor.locally_stalled());
        detector.await;
        assert_eq!(bound.elapsed(), RESTART_AFTER + PROBE_INTERVAL * 2);
    }

    #[tokio::test(start_paused = true)]
    async fn only_one_replica_withdraws_and_restarts() {
        let first = Monitor::default();
        let second = Monitor::default();
        let mut a = Fake::default();
        let mut b = Fake {
            owner: a.owner.clone(),
            ..Default::default()
        };
        let (a_exit, b_exit) = tokio::join!(
            timeout(RESTART_AFTER * 2, first.watch_until_restart(&mut a, true)),
            timeout(RESTART_AFTER * 2, second.watch_until_restart(&mut b, true))
        );
        assert_ne!(a_exit.is_ok(), b_exit.is_ok());
        assert_eq!(first.locally_stalled(), a_exit.is_ok());
        assert_eq!(second.locally_stalled(), b_exit.is_ok());
        assert_eq!(a.renewals + b.renewals, 1);
        assert_eq!(a.releases + b.releases, 0);
        assert_eq!((a.diagnostics, b.diagnostics), (1, 1));
    }

    #[tokio::test(start_paused = true)]
    async fn lease_denial_or_timeout_never_withdraws_or_exits() {
        for lease_timeout in [false, true] {
            let monitor = Monitor::default();
            let mut db = Fake {
                lease_timeout,
                ..Default::default()
            };
            db.owner.set(true);
            assert!(
                timeout(
                    RESTART_AFTER * 2,
                    monitor.watch_until_restart(&mut db, true)
                )
                .await
                .is_err()
            );
            assert!(!monitor.locally_stalled());
            assert!(db.attempts > 1);
            assert_eq!((db.renewals, db.releases), (0, 0));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn disabled_setting_preserves_diagnostics_and_never_acquires() {
        let monitor = Monitor::default();
        let mut db = Fake::default();
        assert!(
            timeout(
                RESTART_AFTER * 2,
                monitor.watch_until_restart(&mut db, false)
            )
            .await
            .is_err()
        );
        assert_eq!((db.attempts, db.diagnostics), (0, 1));
        assert!(!monitor.locally_stalled());
    }

    #[tokio::test(start_paused = true)]
    async fn last_probe_recovery_or_progress_or_lost_lease_cancels_exit() {
        for scenario in 0..3 {
            let monitor = Monitor::default();
            let mut db = Fake {
                recover_at_exit: scenario == 0,
                progress: (scenario == 1).then(|| monitor.clone()),
                lose_lease: scenario == 2,
                ..Default::default()
            };
            assert!(
                timeout(
                    Duration::from_secs(71),
                    monitor.watch_until_restart(&mut db, true)
                )
                .await
                .is_err()
            );
            assert!(!monitor.locally_stalled());
            assert_eq!((db.renewals, db.releases), (1, 1));
            assert!(!db.owner.get());
            if !db.lose_lease {
                assert_eq!(db.closes, 1);
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn hung_database_call_cannot_prevent_exit_after_lease() {
        let monitor = Monitor::default();
        let mut db = Fake::default();
        monitor.watch_until_restart(&mut db, true).await;
        assert!(db.owner.get());
        let mut state = crate::test_utils::test_app_state_no_db().await;
        state.config.shutdown_drain_timeout_secs = 3540;
        let _request = state.shutdown.request();
        let drain = crate::services::shutdown::drain::Drain::begin(
            &state,
            RESTART_DRAIN,
            "mongodb_pool_saturation",
        )
        .unwrap();
        let exit = restart_exit_code(drain.deadline, async {
            let _ = drain
                .wait(&state, drain.work_deadline(), std::future::pending())
                .await;
            std::future::pending::<()>().await;
        })
        .await;
        assert_eq!(exit, 1);
        assert_eq!(drain.started.elapsed(), Duration::from_secs(180));
        assert_eq!(
            drain.work_deadline() - drain.started,
            Duration::from_secs(175)
        );
    }

    #[tokio::test]
    async fn independent_client_is_reused_and_exact_lease_excludes_competitors() {
        let uri = std::env::var("NYXID_TEST_DATABASE_URL").unwrap();
        let db = crate::test_utils::connect_transaction_test_database("pool_restart").await;
        let holder = |id: &str| CoordinationHolder {
            instance_id: id.into(),
            generation_id: id.into(),
        };
        let mut probes = MongoProbes {
            shared: &db,
            uri: &uri,
            holder: holder("first"),
            independent: None,
            lease: None,
        };
        assert!(probes.independent().await);
        assert!(probes.acquire().await);
        assert!(probes.independent().await);
        assert!(probes.renew().await);
        assert!(
            LeaseStore::acquire(&db, LEASE, &holder("second"), LEASE_TTL)
                .await
                .unwrap()
                .is_none()
        );
        probes.release().await;
        probes.close().await;
        assert!(probes.independent.is_none());
        assert!(
            LeaseStore::acquire(&db, LEASE, &holder("second"), LEASE_TTL)
                .await
                .unwrap()
                .is_some()
        );
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn probe_captures_driver_connection_creation_age() {
        let uri = std::env::var("NYXID_TEST_DATABASE_URL").unwrap();
        let (db, monitor) = crate::db::connect(&uri, 1).await.unwrap();
        let before = monitor.local.borrow().successes;
        PROBE_AGE
            .scope(Cell::new(None), async {
                db.run_command(doc! {"ping":1}).await.unwrap();
                assert!(PROBE_AGE.with(Cell::get).is_some());
            })
            .await;
        assert!(monitor.local.borrow().successes > before);
    }
}
