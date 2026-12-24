//! Content-free pool diagnostics. CMAP has no request id or cancellation event,
//! so this deliberately reports saturation, never an invented queue length.
mod commands;
mod restart;
pub(crate) use restart::{RESTART_DRAIN, restart_exit_code};

use mongodb::{
    event::{EventHandler, cmap::CmapEvent, sdam::SdamEvent},
    options::{ClientOptions, ServerAddress},
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const SLOW: Duration = Duration::from_secs(1);
const LOG_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Clone, Default)]
pub(crate) struct Monitor {
    pub(crate) metrics: Arc<crate::services::job_health::mongo::Metrics>,
    pools: Arc<Mutex<HashMap<ServerAddress, Pool>>>,
    local: tokio::sync::watch::Sender<Progress>,
}

#[derive(Default)]
struct Progress {
    successes: u64,
    withdrawn: bool,
}

impl Monitor {
    pub(crate) fn locally_stalled(&self) -> bool {
        self.local.borrow().withdrawn
    }

    fn completed(&self) {
        // A successful command invalidates even a lease request still in flight.
        self.local.send_if_modified(|progress| {
            progress.successes = progress.successes.wrapping_add(1);
            std::mem::take(&mut progress.withdrawn)
        });
    }

    fn withdraw(&self, expected: u64) -> bool {
        self.local.send_if_modified(|progress| {
            progress.withdrawn = progress.successes == expected;
            progress.withdrawn
        })
    }

    pub(crate) async fn wait_for_local_stall(&self) {
        let mut local = self.local.subscribe();
        let _local = local
            .wait_for(|progress| progress.withdrawn)
            .await
            .expect("monitor owns sender");
    }

    #[cfg(test)]
    pub(crate) fn simulate_saturation(&self, full: bool) {
        self.local.send_modify(|progress| progress.withdrawn = full);
    }
}

#[derive(Default)]
struct Pool {
    checked_out: HashMap<u32, Instant>,
    saturated_since: Option<Instant>,
    last_warning: Option<Instant>,
    created: HashMap<u32, Instant>,
    commands: commands::Active,
    heartbeat_ok: Option<Instant>,
    heartbeat_failed: Option<Instant>,
}

impl Pool {
    fn acquire(&mut self, id: u32, max: u32, now: Instant) {
        let limit = if max == 0 { 1024 } else { max as usize };
        if self.checked_out.len() >= limit
            && !self.checked_out.contains_key(&id)
            && let Some((&oldest, _)) = self.checked_out.iter().min_by_key(|(_, at)| **at)
        {
            self.release(oldest, max);
        }
        self.checked_out.insert(id, now);
        if max != 0 && self.checked_out.len() >= max as usize {
            self.saturated_since.get_or_insert(now);
        }
    }
    fn release(&mut self, id: u32, max: u32) {
        self.commands.release(id);
        self.checked_out.remove(&id);
        if self.checked_out.len() < max as usize {
            self.saturated_since = None;
        }
    }
    fn without_command(&self, now: Instant) -> (usize, serde_json::Value) {
        let mut held: Vec<_> = self
            .checked_out
            .iter()
            .filter(|(id, _)| !self.commands.contains(**id))
            .map(|(&id, &start)| (start, id))
            .collect();
        held.sort_unstable();
        let count = held.len();
        let oldest = held
            .into_iter()
            .take(10)
            .map(|(start, id)| {
                serde_json::json!({
                    "connection_id": id,
                    "age_ms": now.saturating_duration_since(start).as_millis() as u64,
                })
            })
            .collect();
        (count, serde_json::Value::Array(oldest))
    }
    fn summary(
        &self,
        server: &ServerAddress,
        now: Instant,
        failing_since: Option<Instant>,
    ) -> serde_json::Value {
        let elapsed_ms = |at| now.saturating_duration_since(at).as_millis() as u64;
        let (counts, oldest) = self.commands.snapshot(now);
        let (held, sockets) = self.without_command(now);
        let age = self.checked_out.values().min().copied().map(elapsed_ms);
        serde_json::json!({
            "server": server.to_string(), "checked_out": self.checked_out.len(),
            "last_heartbeat_success_ms_ago": self.heartbeat_ok.map(elapsed_ms),
            "last_heartbeat_failure_ms_ago": self.heartbeat_failed.map(elapsed_ms),
            "heartbeat_succeeded_since_first_failed_probe": failing_since.map(|since| self.heartbeat_ok.is_some_and(|at| at >= since)),
            "oldest_checkout_ms": age, "command_counts": counts, "oldest_commands": oldest,
            "checked_out_without_command": held, "oldest_without_command": sockets,
        })
    }

    fn warning(&mut self, now: Instant, duration: Duration) -> bool {
        if duration < SLOW
            || self
                .last_warning
                .is_some_and(|last| now.saturating_duration_since(last) < LOG_INTERVAL)
        {
            return false;
        }
        self.last_warning = Some(now);
        true
    }
    fn stalled(&mut self, now: Instant) -> Option<Duration> {
        let duration = now.saturating_duration_since(self.saturated_since?);
        self.warning(now, duration).then_some(duration)
    }
}

fn checked_out(pools: &HashMap<ServerAddress, Pool>) -> usize {
    pools.values().map(|pool| pool.checked_out.len()).sum()
}

/// One monitor per client, with independent accounting for each server pool.
/// Dropping the client releases its handler; the weak timer then exits.
pub(super) fn install(options: &mut ClientOptions) -> Monitor {
    let max = options
        .max_pool_size
        .expect("NyxID configures its pool size");
    let monitor = Monitor::default();
    let pools = monitor.pools.clone();
    // Preserve the opt-in test trace handler.
    if options.command_event_handler.is_none() {
        commands::install(options, monitor.clone(), max);
    }
    let server_metrics = monitor.metrics.clone();
    let heartbeats = pools.clone();
    options.sdam_event_handler = Some(EventHandler::callback(move |event| {
        let (server, ok) = match event {
            SdamEvent::ServerHeartbeatSucceeded(e) => (e.server_address, true),
            SdamEvent::ServerHeartbeatFailed(e) => (e.server_address, false),
            SdamEvent::ServerClosed(e) => {
                let mut pools = heartbeats.lock().unwrap_or_else(|e| e.into_inner());
                pools.remove(&e.address);
                server_metrics.set_in_use(checked_out(&pools));
                return;
            }
            _ => return,
        };
        // Two timestamps per monitored server. Drop the hello reply and error.
        let mut pools = heartbeats.lock().unwrap_or_else(|e| e.into_inner());
        let pool = pools.entry(server).or_default();
        if ok {
            pool.heartbeat_ok = Some(Instant::now());
        } else {
            pool.heartbeat_failed = Some(Instant::now());
        }
    }));
    let metrics = monitor.metrics.clone();
    let events = pools.clone();
    options.cmap_event_handler = Some(EventHandler::callback(move |event| {
        let now = Instant::now();
        let mut pools = events.lock().unwrap_or_else(|e| e.into_inner());
        let slow = match event {
            CmapEvent::ConnectionCreated(e) => {
                let pool = pools.entry(e.address).or_default();
                let limit = if max == 0 { 1024 } else { max as usize };
                if pool.created.len() >= limit
                    && let Some((&oldest, _)) = pool.created.iter().min_by_key(|(_, at)| **at)
                {
                    pool.created.remove(&oldest);
                }
                pool.created.insert(e.connection_id, now);
                None
            }
            CmapEvent::ConnectionCheckedOut(e) => {
                metrics.checkout(false, e.duration);
                let pool = pools.entry(e.address).or_default();
                pool.acquire(e.connection_id, max, now);
                let _ = restart::PROBE_AGE.try_with(|age| {
                    age.set(
                        pool.created
                            .get(&e.connection_id)
                            .map(|at| now.saturating_duration_since(*at).as_millis() as u64),
                    );
                });
                pool.warning(now, e.duration).then_some(e.duration)
            }
            CmapEvent::ConnectionCheckoutFailed(e) => {
                metrics.checkout(true, e.duration);
                pools
                    .entry(e.address)
                    .or_default()
                    .warning(now, e.duration)
                    .then_some(e.duration)
            }
            CmapEvent::ConnectionCheckedIn(e) => {
                if let Some(pool) = pools.get_mut(&e.address) {
                    pool.release(e.connection_id, max);
                }
                None
            }
            CmapEvent::ConnectionClosed(e) => {
                if let Some(pool) = pools.get_mut(&e.address) {
                    pool.created.remove(&e.connection_id);
                    pool.release(e.connection_id, max);
                }
                None
            }
            CmapEvent::PoolClosed(e) => {
                pools.remove(&e.address);
                None
            }
            _ => None,
        };
        // Publish under the existing lock so close/check-in cannot race a stale gauge.
        metrics.set_in_use(checked_out(&pools));
        drop(pools);
        if let Some(duration) = slow {
            tracing::warn!(
                max_pool_size = max,
                checkout_ms = duration.as_millis() as u64,
                "MongoDB connection checkout was slow"
            );
        }
    }));
    let weak = Arc::downgrade(&pools);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(SLOW);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tick.tick().await;
            let Some(pools) = weak.upgrade() else {
                break;
            };
            let mut pools = pools.lock().unwrap_or_else(|e| e.into_inner());
            let warnings: Vec<_> = pools
                .iter_mut()
                .filter_map(|(address, pool)| {
                    let now = Instant::now();
                    let duration = pool.stalled(now)?;
                    Some((duration, pool.summary(address, now, None)))
                })
                .collect();
            drop(pools);
            for (duration, summary) in warnings {
                tracing::warn!(
                    max_pool_size = max,
                    saturated_ms = duration.as_millis() as u64,
                    pool = %summary,
                    "MongoDB connection pool remains fully occupied"
                );
            }
        }
    });
    monitor
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn heartbeat_summary_distinguishes_success_before_and_after_failed_probes() {
        let server = ServerAddress::parse("localhost").unwrap();
        let start = Instant::now();
        let mut pool = Pool {
            heartbeat_ok: Some(start),
            heartbeat_failed: Some(start + SLOW),
            ..Default::default()
        };
        let summary = |pool: &Pool| pool.summary(&server, start + SLOW * 3, Some(start + SLOW));
        let key = "heartbeat_succeeded_since_first_failed_probe";
        assert_eq!(summary(&pool)[key], false);
        pool.heartbeat_ok = Some(start + SLOW * 2);
        let report = summary(&pool);
        assert_eq!(report[key], true);
        assert_eq!(report["last_heartbeat_success_ms_ago"], 1000);
        assert_eq!(report["last_heartbeat_failure_ms_ago"], 2000);
    }
    #[test]
    fn checkouts_without_commands_report_only_ten_oldest_socket_ids_and_ages() {
        let mut pool = Pool::default();
        let at = Instant::now();
        for id in 0..14 {
            pool.acquire(id, 12, at + Duration::from_millis(u64::from(id)));
        }
        let (count, held) = pool.without_command(at + Duration::from_millis(20));
        assert_eq!(count, 12);
        assert_eq!(held.as_array().unwrap().len(), 10);
        assert_eq!(held[0], serde_json::json!({"connection_id":2,"age_ms":18}));
        assert_eq!(held[9], serde_json::json!({"connection_id":11,"age_ms":9}));
        pool.release(2, 12);
        assert_eq!(pool.without_command(at).0, 11);
    }
    #[test]
    fn warns_during_saturation_without_waiting_for_a_checkout_to_finish() {
        let at = Instant::now();
        let mut pool = Pool::default();
        pool.acquire(1, 2, at);
        assert_eq!(pool.stalled(at + SLOW), None);
        pool.acquire(2, 2, at);
        assert_eq!(pool.stalled(at + SLOW / 2), None);
        assert_eq!(pool.stalled(at + SLOW), Some(SLOW));
        assert_eq!(pool.stalled(at + SLOW * 2), None);
        assert_eq!(
            pool.stalled(at + SLOW + LOG_INTERVAL),
            Some(SLOW + LOG_INTERVAL)
        );
        pool.release(1, 2);
        assert_eq!(pool.stalled(at + LOG_INTERVAL * 2), None);
    }
    #[test]
    fn cancellation_is_not_counted_as_an_infinite_queue_and_closed_sockets_release() {
        let at = Instant::now();
        let mut pool = Pool::default();
        pool.acquire(1, 1, at);
        // CMAP checkout-start/cancellation does not change occupancy at all.
        pool.release(1, 1);
        pool.release(1, 1); // Closed/check-in notifications cannot underflow.
        assert!(pool.checked_out.is_empty());
        assert!(pool.stalled(at + LOG_INTERVAL).is_none());
    }
    #[test]
    fn slow_checkout_logging_is_rate_limited_across_saturation_episodes() {
        let at = Instant::now();
        let mut pool = Pool::default();
        assert!(!pool.warning(at, SLOW / 2));
        assert!(pool.warning(at, SLOW));
        assert!(!pool.warning(at + SLOW, SLOW * 2));
        assert!(pool.warning(at + LOG_INTERVAL, SLOW));
    }
}
