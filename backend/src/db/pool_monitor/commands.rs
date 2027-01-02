use super::{ClientOptions, Duration, EventHandler, HashMap, Instant, Monitor, ServerAddress};
use crate::slow_log::WarningLimiter;
use mongodb::event::command::{CommandEvent, CommandStartedEvent};
use std::collections::BTreeMap;

// One outstanding wire request per socket. The request id protects a newer
// command on the same socket from a late completion.
#[derive(Default)]
pub(super) struct Active(HashMap<u32, Command>);

struct Command {
    request: i32,
    start: Instant,
    name: String,
    db: String,
    collection: Option<String>,
    stages: Option<String>,
}

fn collection(event: &CommandStartedEvent) -> Option<String> {
    // Only read known namespace positions. The first value of an arbitrary
    // command can be a payload, cursor id or credential.
    let field = match event.command_name.as_str() {
        "getMore" => "collection",
        "find" | "aggregate" | "count" | "distinct" | "insert" | "update" | "delete"
        | "findAndModify" | "killCursors" | "create" | "drop" | "createIndexes" | "listIndexes"
        | "dropIndexes" | "collMod" | "collStats" => &event.command_name,
        _ => return None,
    };
    event.command.get_str(field).ok().map(str::to_owned)
}

fn aggregate_stages(command: &mongodb::bson::Document) -> Option<String> {
    let pipeline = command.get_array("pipeline").ok()?;
    let mut stages = String::new();
    for stage in pipeline.iter().take(2) {
        let stage = stage.as_document()?;
        let name = stage.keys().next()?;
        let operator = name.strip_prefix('$')?;
        if stage.len() != 1
            || operator.is_empty()
            || operator.len() > 32
            || !operator.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            return None;
        }
        if !stages.is_empty() {
            stages.push(',');
        }
        stages.push_str(name);
    }
    (!stages.is_empty()).then_some(stages)
}

impl Active {
    pub(super) fn contains(&self, socket: u32) -> bool {
        self.0.contains_key(&socket)
    }

    fn start(&mut self, socket: u32, command: Command, max: usize) {
        self.release(socket);
        if self.0.len() >= max
            && let Some((&oldest, _)) = self.0.iter().min_by_key(|(_, c)| c.start)
        {
            self.release(oldest);
        }
        self.0.insert(socket, command);
    }

    pub(super) fn release(&mut self, socket: u32) {
        self.0.remove(&socket);
    }

    fn finish(&mut self, socket: u32, request: i32) -> Option<Command> {
        if self.0.get(&socket)?.request == request {
            self.0.remove(&socket)
        } else {
            None
        }
    }

    pub(super) fn snapshot(&self, now: Instant) -> (BTreeMap<String, usize>, serde_json::Value) {
        let mut counts = BTreeMap::new();
        let mut active: Vec<_> = self.0.values().collect();
        for command in &active {
            *counts.entry(command.name.clone()).or_default() += 1;
        }
        active.sort_unstable_by_key(|c| c.start);
        let oldest = active
            .into_iter()
            .take(10)
            .map(|c| {
                serde_json::json!({
                    "name": c.name,
                    "database": c.db,
                    "collection": c.collection,
                    "age_ms": now.saturating_duration_since(c.start).as_millis() as u64,
                })
            })
            .collect();
        (counts, serde_json::Value::Array(oldest))
    }
}

// Driver duration covers send to reply, excluding the wait reported by CMAP
// checkout warnings. Keep replies, command documents and errors out of scope.
// `getMore` is skipped: change streams and tailable cursors use it to wait for
// new data up to their await time, so its duration is not a slow-query signal.
fn warn_slow_command(
    limiter: &WarningLimiter,
    duration: Duration,
    command_name: &str,
    outcome: &str,
    server: &ServerAddress,
    request_id: i32,
    command: Option<&Command>,
) {
    if command_name != "getMore"
        && duration >= Duration::from_millis(500)
        && let Some(suppressed) = limiter.admit()
    {
        let collection = command
            .and_then(|c| c.collection.as_deref())
            .filter(|name| {
                !name.is_empty()
                    && name.len() <= 96
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
            });
        tracing::warn!(
            command_name,
            worker = crate::services::job_health::mongo::current_worker(),
            collection,
            stages = command.and_then(|c| c.stages.as_deref()),
            duration_ms = duration.as_millis(),
            outcome,
            %server,
            request_id,
            suppressed,
            "MongoDB command was slow"
        );
    }
}

pub(super) fn install(options: &mut ClientOptions, monitor: Monitor, max: u32) {
    static WARNINGS: WarningLimiter = WarningLimiter::new();
    // MongoDB treats zero as unlimited. Still bound diagnostic storage.
    let max = if max == 0 { 1024 } else { max as usize };
    options.command_event_handler = Some(EventHandler::callback(move |event| {
        let (connection, request, name, duration, failed) = match event {
            CommandEvent::Started(e) => {
                let collection = collection(&e);
                let stages = if e.command_name == "aggregate" {
                    aggregate_stages(&e.command)
                } else {
                    None
                };
                let mut pools = monitor.pools.lock().unwrap_or_else(|e| e.into_inner());
                pools
                    .entry(e.connection.address)
                    .or_default()
                    .commands
                    .start(
                        e.connection.id,
                        Command {
                            request: e.request_id,
                            start: Instant::now(),
                            name: e.command_name,
                            db: e.db,
                            collection,
                            stages,
                        },
                        max,
                    );
                return;
            }
            CommandEvent::Succeeded(e) => {
                monitor.completed();
                (
                    e.connection,
                    e.request_id,
                    e.command_name,
                    e.duration,
                    false,
                )
            }
            CommandEvent::Failed(e) => {
                (e.connection, e.request_id, e.command_name, e.duration, true)
            }
            _ => return,
        };
        let command = monitor
            .pools
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_mut(&connection.address)
            .and_then(|pool| pool.commands.finish(connection.id, request));
        warn_slow_command(
            &WARNINGS,
            duration,
            &name,
            if failed { "failed" } else { "succeeded" },
            &connection.address,
            request,
            command.as_ref(),
        );
        monitor.metrics.command(
            command.as_ref().and_then(|c| c.collection.as_deref()),
            &name,
            failed,
            duration,
        );
    }));
}

#[cfg(test)]
mod tests {
    use super::super::Pool;
    use super::*;
    use futures::StreamExt;

    // The driver's success and failure events are non-exhaustive.
    #[tokio::test(start_paused = true)]
    async fn slow_command_logs_only_bounded_metadata() {
        let limiter = WarningLimiter::new();
        let server = ServerAddress::parse("mongo.internal:27018").unwrap();
        let mut command = Command {
            request: 3,
            start: Instant::now(),
            name: "find".into(),
            db: "private".into(),
            collection: Some("usage_meter".into()),
            stages: None,
        };
        let logs = crate::slow_log::capture_warnings(async {
            let log = |ms, outcome, id| {
                warn_slow_command(
                    &limiter,
                    Duration::from_millis(ms),
                    "find",
                    outcome,
                    &server,
                    id,
                    Some(&command),
                );
            };
            log(499, "failed", 1);
            log(499, "succeeded", 2);
            // A change-stream wait neither logs nor takes the once-per-second
            // slot, and it is not counted as suppressed.
            warn_slow_command(
                &limiter,
                Duration::from_millis(1000),
                "getMore",
                "succeeded",
                &server,
                9,
                None,
            );
            crate::services::job_health::mongo::DbJob::BillingReconcile
                .scope(async { log(500, "succeeded", 3); })
                .await;
            log(700, "failed", 4);
            tokio::time::advance(Duration::from_secs(1)).await;
            command.name = "aggregate".into();
            command.stages = aggregate_stages(&mongodb::bson::doc! {
                "pipeline": [{"$match": {"private": "value"}}, {"$group": {"_id": "$private"}}, {"$sort": {"private": 1}}]
            });
            warn_slow_command(&limiter, Duration::from_millis(501), "aggregate", "failed", &server, 5, Some(&command));
            tokio::time::advance(Duration::from_secs(1)).await;
            command.collection = Some("unsafe\nname".into());
            command.stages = aggregate_stages(&mongodb::bson::doc! {"pipeline": [{"$unsafe value": 1}]});
            warn_slow_command(&limiter, Duration::from_millis(502), "aggregate", "failed", &server, 6, Some(&command));
        })
        .await;
        assert_eq!(
            logs,
            concat!(
                " WARN MongoDB command was slow command_name=\"find\" worker=\"billing_reconcile\" collection=\"usage_meter\" duration_ms=500 outcome=\"succeeded\" server=mongo.internal:27018 request_id=3 suppressed=0\n",
                " WARN MongoDB command was slow command_name=\"aggregate\" collection=\"usage_meter\" stages=\"$match,$group\" duration_ms=501 outcome=\"failed\" server=mongo.internal:27018 request_id=5 suppressed=1\n",
                " WARN MongoDB command was slow command_name=\"aggregate\" duration_ms=502 outcome=\"failed\" server=mongo.internal:27018 request_id=6 suppressed=0\n",
            )
        );
    }

    #[tokio::test]
    async fn two_get_more_commands_are_visible_until_completion() {
        let mut options = ClientOptions::parse(std::env::var("NYXID_TEST_DATABASE_URL").unwrap())
            .await
            .unwrap();
        options.max_pool_size = Some(2);
        let monitor = Monitor::default();
        let pools = monitor.pools.clone();
        install(&mut options, monitor, 2);
        let client = mongodb::Client::with_options(options).unwrap();
        let db = client.database(&format!("commands_{}", uuid::Uuid::new_v4().simple()));
        let rows = db.collection::<mongodb::bson::Document>("rows");
        db.create_collection("rows").await.unwrap();
        let mut watchers = tokio::task::JoinSet::new();
        for _ in 0..2 {
            let mut stream = rows
                .watch()
                .max_await_time(Duration::from_secs(20))
                .await
                .unwrap();
            watchers.spawn(async move { stream.next().await });
        }
        let oldest = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                for pool in pools.lock().unwrap().values() {
                    let (counts, oldest) = pool.commands.snapshot(Instant::now());
                    if counts.get("getMore") == Some(&2) {
                        return oldest;
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(oldest.as_array().unwrap().len(), 2);
        for entry in oldest.as_array().unwrap() {
            assert_eq!(entry["name"], "getMore");
            assert_eq!(entry["database"], db.name());
            assert_eq!(entry["collection"], "rows");
            assert!(entry["age_ms"].is_u64());
            assert_eq!(entry.as_object().unwrap().len(), 4);
        }
        let writer =
            mongodb::Client::with_uri_str(std::env::var("NYXID_TEST_DATABASE_URL").unwrap())
                .await
                .unwrap();
        writer
            .database(db.name())
            .collection::<mongodb::bson::Document>("rows")
            .insert_one(mongodb::bson::doc! {"marker":"private"})
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(event) = watchers.join_next().await {
                event.unwrap().unwrap().unwrap();
            }
        })
        .await
        .unwrap();
        db.drop().await.unwrap();
        assert!(pools.lock().unwrap().values().all(|pool| {
            !pool
                .commands
                .snapshot(Instant::now())
                .0
                .contains_key("getMore")
        }));
    }

    #[test]
    fn checked_out_socket_with_command_is_excluded_until_the_command_finishes() {
        let mut pool = Pool::default();
        let now = Instant::now();
        pool.acquire(1, 2, now);
        pool.acquire(2, 2, now);
        pool.commands.start(
            1,
            Command {
                request: 42,
                start: now,
                name: "getMore".into(),
                db: "db".into(),
                collection: None,
                stages: None,
            },
            2,
        );
        let (count, held) = pool.without_command(now + Duration::from_secs(2));
        assert_eq!(count, 1);
        assert_eq!(
            held,
            serde_json::json!([{"connection_id":2, "age_ms":2000}])
        );
        pool.commands.finish(1, 42);
        assert_eq!(pool.without_command(now).0, 2);
    }

    #[test]
    fn lost_and_late_completions_cannot_grow_or_clear_newer_entries() {
        let now = Instant::now();
        let mut active = Active::default();
        for id in 0..14 {
            active.start(
                id,
                Command {
                    start: now + Duration::from_millis(u64::from(id)),
                    request: id as i32,
                    name: "find".into(),
                    db: "database".into(),
                    collection: None,
                    stages: None,
                },
                12,
            );
        }
        active.finish(2, 1);
        let (counts, oldest) = active.snapshot(now + Duration::from_millis(20));
        assert_eq!(counts["find"], 12);
        assert_eq!(oldest.as_array().unwrap().len(), 10);
        assert_eq!(oldest[0]["age_ms"], 18);
        active.finish(2, 2);
        active.release(3);
        assert_eq!(active.0.len(), 10);
    }
}
