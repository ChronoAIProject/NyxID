use std::{sync::Mutex, time::Duration};
use tokio::time::Instant;

/// One process-wide limiter per request phase timing message.
pub(crate) struct WarningLimiter(Mutex<State>);

struct State {
    last: Option<Instant>,
    suppressed: u64,
}

impl WarningLimiter {
    pub(crate) const fn new() -> Self {
        Self(Mutex::new(State {
            last: None,
            suppressed: 0,
        }))
    }

    /// Call only after the duration and other filters pass.
    pub(crate) fn admit(&self) -> Option<u64> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if state
            .last
            .is_some_and(|last| now.duration_since(last) < Duration::from_secs(1))
        {
            state.suppressed += 1;
            return None;
        }
        state.last = Some(now);
        Some(std::mem::take(&mut state.suppressed))
    }
}

#[cfg(test)]
pub(crate) async fn capture_warnings(run: impl Future<Output = ()>) -> String {
    use tracing::instrument::WithSubscriber;
    let captured = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_target(false)
        .with_max_level(tracing::Level::WARN)
        .with_writer(captured.reopen().unwrap())
        .finish();
    run.with_subscriber(subscriber).await;
    std::fs::read_to_string(captured.path()).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn counts_and_resets_suppressed_warnings_per_message() {
        let first = WarningLimiter::new();
        let second = WarningLimiter::new();
        assert_eq!(first.admit(), Some(0));
        assert_eq!(first.admit(), None);
        tokio::time::advance(Duration::from_millis(999)).await;
        assert_eq!(first.admit(), None);
        assert_eq!(second.admit(), Some(0));
        tokio::time::advance(Duration::from_millis(1)).await;
        assert_eq!(first.admit(), Some(2));
        assert_eq!(second.admit(), None);
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(first.admit(), Some(0));
        assert_eq!(second.admit(), Some(1));
    }
}
