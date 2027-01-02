use crate::{Failure, Result, Turn, limits};
use program_engine::{CodeId, Data, Engine, Entry, Limits, Program};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, Weak},
    time::Duration,
};
use tokio::sync::Semaphore;

struct Pool {
    workers: Arc<Semaphore>,
    queue: Semaphore,
    callers: Mutex<HashMap<String, Weak<Semaphore>>>,
}
static POOL: LazyLock<Pool> = LazyLock::new(|| {
    let n = std::thread::available_parallelism()
        .map_or(2, usize::from)
        .clamp(2, 8);
    Pool {
        workers: Arc::new(Semaphore::new(n)),
        queue: Semaphore::new(limits::DEFAULT.queue),
        callers: Mutex::default(),
    }
});

pub(crate) async fn blocking<T: Send + 'static>(
    caller: &str,
    policy: &crate::Limits,
    job: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    POOL.run(caller, policy, job).await
}

impl Pool {
    async fn run<T: Send + 'static>(
        &self,
        caller: &str,
        policy: &crate::Limits,
        job: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let busy = Failure("capacity_limit");
        let lane = {
            let mut callers = self.callers.lock().map_err(|_| busy)?;
            callers.retain(|_, sem| sem.strong_count() > 0);
            callers
                .get(caller)
                .and_then(Weak::upgrade)
                .unwrap_or_else(|| {
                    let lane = Arc::new(Semaphore::new(1));
                    callers.insert(caller.into(), Arc::downgrade(&lane));
                    lane
                })
        };
        let permits = tokio::time::timeout(Duration::from_millis(policy.queue_ms), async {
            let one = lane.acquire_owned().await.map_err(|_| busy)?;
            // Check the lower host cap against the same process-wide queue.
            // Release the headroom immediately, retaining one waiting place.
            let headroom = limits::DEFAULT.queue - policy.queue;
            let mut waiting = self
                .queue
                .try_acquire_many(1 + headroom as u32)
                .map_err(|_| busy)?;
            drop(waiting.split(headroom));
            let worker = self
                .workers
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| busy)?;
            // Tuple fields drop in order. Return the worker before the next
            // job for this caller can acquire the lane and take another worker.
            Ok((worker, one))
        })
        .await
        .map_err(|_| busy)??;
        tokio::task::spawn_blocking(move || {
            let _permits = permits;
            job()
        })
        .await
        .map_err(|_| Failure("engine_unavailable"))?
    }
}

pub(crate) async fn replay(
    caller: &str,
    program: &Program,
    input: &Data,
    entries: &[Entry],
    limits: Limits,
    policy: &crate::Limits,
) -> Result<(CodeId, Turn)> {
    let (program, input, entries) = (program.clone(), input.clone(), entries.to_vec());
    blocking(caller, policy, move || {
        static ENGINE: LazyLock<std::result::Result<Engine, program_engine::Error>> =
            LazyLock::new(Engine::new);
        let engine = ENGINE.as_ref().map_err(|_| Failure("engine_unavailable"))?;
        let id = engine.code_id(&program, limits);
        Ok((id, engine.replay(&program, &input, &entries, limits)))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lower_queue_limit_and_timeout_release_the_shared_place() {
        let pool = Pool {
            workers: Arc::new(Semaphore::new(0)),
            queue: Semaphore::new(limits::DEFAULT.queue),
            callers: Mutex::default(),
        };
        let policy = crate::Limits {
            queue: 1,
            queue_ms: 5,
            ..limits::DEFAULT
        };
        let held = pool.queue.acquire().await.unwrap();
        assert_eq!(
            pool.run("other", &policy, || Ok(())).await,
            Err(Failure("capacity_limit"))
        );
        drop(held);
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            pool.run("owner", &policy, || Ok(())),
        )
        .await;
        assert_eq!(result.unwrap(), Err(Failure("capacity_limit")));
        assert_eq!(pool.queue.available_permits(), limits::DEFAULT.queue);
        pool.workers.add_permits(1);
        assert_eq!(pool.run("owner", &policy, || Ok(())).await, Ok(()));
    }

    #[tokio::test]
    async fn queued_timeout_cancellation_and_per_caller_fairness() {
        let pool = Arc::new(Pool {
            workers: Arc::new(Semaphore::new(2)),
            queue: Semaphore::new(limits::DEFAULT.queue),
            callers: Mutex::default(),
        });
        let (started, entered) = tokio::sync::oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let first = pool.clone();
        let task = tokio::spawn(async move {
            first
                .run("caller", &limits::DEFAULT, move || {
                    started.send(()).unwrap();
                    gate.recv_timeout(Duration::from_secs(10)).unwrap();
                    Ok(())
                })
                .await
        });
        entered.await.unwrap();
        task.abort();
        let _ = task.await;
        let mut queue = Vec::new();
        for _ in 0..limits::DEFAULT.queue + 2 {
            let worker = pool.clone();
            queue.push(tokio::spawn(async move {
                worker.run("caller", &limits::DEFAULT, || Ok(())).await
            }));
        }
        tokio::task::yield_now().await;
        assert_eq!(pool.workers.available_permits(), 1);
        assert!(pool.run("other", &limits::DEFAULT, || Ok(())).await.is_ok());
        assert_eq!(pool.queue.available_permits(), limits::DEFAULT.queue);
        let held = pool.workers.acquire().await.unwrap();
        for i in 0..limits::DEFAULT.queue {
            let worker = pool.clone();
            queue.push(tokio::spawn(async move {
                worker
                    .run(&format!("owner-{i}"), &limits::DEFAULT, || Ok(()))
                    .await
            }));
        }
        let worker = pool.clone();
        let last =
            tokio::spawn(async move { worker.run("caller", &limits::DEFAULT, || Ok(())).await });
        tokio::task::yield_now().await;
        assert_eq!(pool.queue.available_permits(), 0);
        assert_eq!(
            pool.run("extra", &limits::DEFAULT, || Ok(())).await,
            Err(Failure("capacity_limit"))
        );
        for task in queue {
            task.abort();
            let _ = task.await;
        }
        drop(held);
        assert_eq!(last.await.unwrap(), Err(Failure("capacity_limit")));
        assert_eq!(pool.queue.available_permits(), limits::DEFAULT.queue);
        assert_eq!(pool.workers.available_permits(), 1);
        release.send(()).unwrap();
        pool.run("caller", &limits::DEFAULT, || Ok(()))
            .await
            .unwrap();
        // The first job gives the worker back a moment after its caller's place.
        drop(
            tokio::time::timeout(Duration::from_secs(60), pool.workers.acquire_many(2))
                .await
                .unwrap()
                .unwrap(),
        );
        assert_eq!(pool.workers.available_permits(), 2);
    }
}
