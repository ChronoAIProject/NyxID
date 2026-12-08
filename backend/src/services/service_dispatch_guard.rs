//! Service-independent checks at the final HTTP dispatch boundary.
use crate::errors::AppResult;

/// Protected requests must be buffered so the guard can bind their exact bytes.
#[async_trait::async_trait]
#[expect(
    clippy::double_must_use,
    reason = "async_trait adds must_use to its generated boxed futures"
)]
pub(crate) trait ServiceDispatchGuard: Send + Sync {
    /// Each physical send must have its own durable dispatch record.
    fn requires_single_attempt(&self) -> bool {
        false
    }

    async fn before_send(&self, request: &reqwest::Request) -> AppResult<()>;

    async fn prepare_request(&self, request: &mut reqwest::Request) -> AppResult<()> {
        self.before_send(request).await
    }

    async fn observe_response(&self, response: reqwest::Response) -> AppResult<reqwest::Response>;
}
