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
        queue: Semaphore::new(limits::QUEUE),
        callers: Mutex::default(),
    }
});

pub(crate) async fn blocking<T: Send + 'static>(
    caller: &str,
    job: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    POOL.run(caller, job).await
}

impl Pool {
    async fn run<T: Send + 'static>(
        &self,
        caller: &str,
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
        let permits = tokio::time::timeout(Duration::from_millis(limits::QUEUE_MS), async {
            let one = lane.acquire_owned().await.map_err(|_| busy)?;
            let _waiting = self.queue.try_acquire().map_err(|_| busy)?;
            let worker = self
                .workers
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| busy)?;
            Ok((one, worker))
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
) -> Result<(CodeId, Turn)> {
    let (program, input, entries) = (program.clone(), input.clone(), entries.to_vec());
    blocking(caller, move || {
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
    async fn queued_timeout_cancellation_and_per_caller_fairness() {
        let pool = Arc::new(Pool {
            workers: Arc::new(Semaphore::new(2)),
            queue: Semaphore::new(limits::QUEUE),
            callers: Mutex::default(),
        });
        let (started, entered) = tokio::sync::oneshot::channel();
        let (release, gate) = std::sync::mpsc::channel();
        let first = pool.clone();
        let task = tokio::spawn(async move {
            first
                .run("caller", move || {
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
        for _ in 0..limits::QUEUE + 2 {
            let worker = pool.clone();
            queue.push(tokio::spawn(async move {
                worker.run("caller", || Ok(())).await
            }));
        }
        tokio::task::yield_now().await;
        assert_eq!(pool.workers.available_permits(), 1);
        assert!(pool.run("other", || Ok(())).await.is_ok());
        assert_eq!(pool.queue.available_permits(), limits::QUEUE);
        let held = pool.workers.acquire().await.unwrap();
        for i in 0..limits::QUEUE {
            let worker = pool.clone();
            queue.push(tokio::spawn(async move {
                worker.run(&format!("owner-{i}"), || Ok(())).await
            }));
        }
        let worker = pool.clone();
        let last = tokio::spawn(async move { worker.run("caller", || Ok(())).await });
        tokio::task::yield_now().await;
        assert_eq!(pool.queue.available_permits(), 0);
        assert_eq!(
            pool.run("extra", || Ok(())).await,
            Err(Failure("capacity_limit"))
        );
        for task in queue {
            task.abort();
            let _ = task.await;
        }
        drop(held);
        assert_eq!(last.await.unwrap(), Err(Failure("capacity_limit")));
        assert_eq!(pool.queue.available_permits(), limits::QUEUE);
        assert_eq!(pool.workers.available_permits(), 1);
        release.send(()).unwrap();
        pool.run("caller", || Ok(())).await.unwrap();
        assert_eq!(pool.workers.available_permits(), 2);
    }
}
