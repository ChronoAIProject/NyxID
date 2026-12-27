//! The native key cache uses real time even when a test pauses Tokio's request clock.

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) use std::time::{Instant as KeyInstant, SystemTime, UNIX_EPOCH};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) use tokio::{
    spawn,
    time::{Instant, timeout},
};

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) use web::*;

#[cfg(feature = "device-sign-in")]
pub(crate) async fn sleep(delay: std::time::Duration) {
    let _ = timeout(delay, std::future::pending::<()>()).await;
}

pub(crate) fn now() -> i64 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(since.as_secs()).unwrap_or(i64::MAX)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod web {
    use std::{pin::pin, time::Duration};

    use futures_util::future::{Either, select};
    use gloo_timers::future::TimeoutFuture;
    use tokio::sync::oneshot;
    pub(crate) use wasm_bindgen_futures::spawn_local as spawn;
    pub(crate) use web_time::{Instant, Instant as KeyInstant, SystemTime, UNIX_EPOCH};

    /// Only the receiver crosses the task boundary. Check cancellation first so that
    /// work dropped before the first JavaScript turn never starts a request.
    pub(crate) fn run_local<T: Send + 'static>(
        work: impl Future<Output = T> + 'static,
    ) -> oneshot::Receiver<T> {
        let (mut send, receive) = oneshot::channel();
        spawn(async move {
            let value = match select(pin!(send.closed()), pin!(work)).await {
                Either::Left(_) => return,
                Either::Right((value, _)) => value,
            };
            let _ = send.send(value);
        });
        receive
    }

    pub(crate) async fn timeout<F: Future>(limit: Duration, work: F) -> Result<F::Output, ()> {
        let start = Instant::now();
        let timer = run_local(async move {
            // JavaScript accepts a signed 32-bit delay. Round up and recheck the clock
            // for longer deadlines and for timers that fire a fraction early.
            loop {
                let left = limit.saturating_sub(start.elapsed());
                if left.is_zero() {
                    return;
                }
                let millis = left.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128);
                TimeoutFuture::new(millis as u32).await;
            }
        });
        match select(pin!(work), timer).await {
            Either::Left((value, _)) => Ok(value),
            Either::Right(_) => Err(()),
        }
    }
}
