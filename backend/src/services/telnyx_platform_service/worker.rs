use super::*;
use crate::services::{
    assistant_service_execution::OwnedHttpEgressGuard,
    managed_execution_service as managed,
    proxy_service::{self, ForwardRequestError},
    service_concurrency_service::Lease,
};
use futures::future::BoxFuture;
use zeroize::Zeroize;

pub(super) struct SecretTarget(pub ProxyTarget);
impl std::ops::Deref for SecretTarget {
    type Target = ProxyTarget;
    fn deref(&self) -> &ProxyTarget {
        &self.0
    }
}
impl Drop for SecretTarget {
    fn drop(&mut self) {
        self.0.credential.zeroize();
    }
}

pub(super) struct Exchange {
    // The detached worker does not inherit the caller's task locals.
    pub program: bool,
    pub db: Database,
    pub billing: Arc<BillingService>,
    pub target: SecretTarget,
    pub contract: ManagedExecutionContract,
    pub body: Bytes,
    pub handle: managed::ManagedExecutionHandle,
    pub proof: ManagedEgressProof,
    pub lease: Option<Lease>,
    pub guard: OwnedHttpEgressGuard,
    #[cfg(test)]
    pub hooks: Option<TestHooks>,
}

// Keep construction and polling of the guarded exchange outside the already
// large HTTP/MCP dispatch frames, including when there is no assistant guard.
pub(super) fn run(
    exchange: Exchange,
) -> BoxFuture<'static, Result<ManagedResponse, ManagedExecutionError>> {
    Box::pin(run_inner(exchange))
}

async fn run_inner(exchange: Exchange) -> Result<ManagedResponse, ManagedExecutionError> {
    let mut rejected = None;
    let attempt = exchange.attempt(&mut rejected);
    let bounded = async {
        match &exchange.lease {
            Some(lease) => lease.run(attempt).await,
            None => attempt.await,
        }
    };
    let authority = async {
        let Some(binding) = exchange.guard.shared_execution() else {
            return std::future::pending::<AppResult<ManagedResponse>>().await;
        };
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
        loop {
            tick.tick().await;
            crate::services::shared_agent_transport::revalidate(&exchange.db, binding).await?;
        }
    };
    let result = tokio::time::timeout(std::time::Duration::from_secs(120), async {
        let shutdown = crate::services::shutdown::process();
        tokio::select! {
            () = shutdown.stopped() => Err(AppError::ClientDisconnected),
            value = bounded => value,
            value = authority => value,
        }
    })
    .await;
    // The proof lives outside both cancellation boundaries. Neither a timeout
    // nor lease loss may erase a refusal already returned by the final sender.
    if let Some(error) = rejected {
        if managed::reject_before_send(&exchange.db, &exchange.handle)
            .await
            .is_ok()
        {
            return Err(ManagedExecutionError::Rejected(error));
        }
        tracing::error!(execution_id = %exchange.handle.execution_id(),
            "Managed pre-send refusal cleanup requires durable recovery");
        // If the durable cancellation marker committed, reconcile completes
        // cleanup. Otherwise preserve the hold rather than guess its outcome.
    } else if let Ok(Ok(response)) = result {
        return Ok(response);
    }
    if managed::cancel_unforwarded(&exchange.db, &exchange.handle)
        .await
        .is_err()
        || managed::mark_pending(
            &exchange.db,
            &exchange.handle,
            "provider_outcome_unverified",
        )
        .await
        .is_err()
    {
        tracing::error!(execution_id = %exchange.handle.execution_id(),
            "Managed outcome requires durable recovery");
    }
    Err(ManagedExecutionError::OutcomeUnknown(
        AppError::ManagedExecutionPending(exchange.handle.execution_id().to_owned()),
    ))
}

impl Exchange {
    fn attempt<'a>(
        &'a self,
        rejected: &'a mut Option<AppError>,
    ) -> BoxFuture<'a, AppResult<ManagedResponse>> {
        Box::pin(self.attempt_inner(rejected))
    }

    async fn attempt_inner(&self, rejected: &mut Option<AppError>) -> AppResult<ManagedResponse> {
        #[cfg(test)]
        if let Some(pause) = self.hooks.as_ref().and_then(|h| h.funded.as_ref()) {
            pause.wait().await;
        }
        let guard = self.guard.borrowed(&self.target);
        if let Err(error) = guard.revalidate().await {
            *rejected = Some(error);
            return Err(invalid("authority rejected before dispatch"));
        }
        if let Err(error) = managed::admit_dispatch(&self.db, &self.handle).await {
            if self.program {
                *rejected = Some(error);
                return Err(invalid("managed reservation rejected before dispatch"));
            }
            return Err(error);
        }
        #[cfg(test)]
        if let Some(pause) = self.hooks.as_ref().and_then(|h| h.admitted.as_ref()) {
            pause.wait().await;
        }
        let tokens = crate::services::provider_token_exchange_service::TokenExchangeCache::new();
        let responses = crate::services::cloud_response_cache::CloudResponseCache::new(0);
        let forward = proxy_service::forward_request_with_egress_guard(
            proxy_service::Redirects::Return,
            &self.target,
            reqwest::Method::POST,
            CHAT_PATH,
            None,
            reqwest::header::HeaderMap::from_iter([(
                reqwest::header::CONTENT_TYPE,
                reqwest::header::HeaderValue::from_static("application/json"),
            )]),
            ProxyBody::Buffered(Some(self.body.clone())),
            Vec::new().into(),
            Vec::new(),
            None,
            &tokens,
            &responses,
            Vec::new().into(),
            crate::services::billing::route_inventory::managed_execution_permit(self.proof),
            Some(&guard),
        );
        #[cfg(test)]
        let response = if let Some(hooks) = &self.hooks {
            crate::services::channel_media_service::TEST_PINNED_TRANSPORT
                .scope(hooks.transport.clone(), forward)
                .await
        } else {
            forward.await
        };
        #[cfg(not(test))]
        let response = forward.await;
        let mut response = match response {
            Ok(response) => response,
            Err(ForwardRequestError::PreDispatchRejected(error)) => {
                *rejected = Some(error);
                return Err(invalid("authority rejected before dispatch"));
            }
            Err(
                ForwardRequestError::Preparation(error)
                | ForwardRequestError::TokenExchangeRejected(error),
            ) if self.program => {
                *rejected = Some(error);
                return Err(invalid("request rejected before dispatch"));
            }
            Err(ForwardRequestError::Transport(error))
                if self.program && (error.is_builder() || error.is_connect()) =>
            {
                *rejected = Some(invalid("provider unreachable before dispatch"));
                return Err(invalid("provider unreachable before dispatch"));
            }
            Err(_) => return Err(invalid("provider outcome is pending")),
        };
        let status = response.status().as_u16();
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| invalid("provider response is incomplete"))?
        {
            if bytes.len().saturating_add(chunk.len()) as u64 > self.contract.max_response_bytes {
                return Err(invalid("provider response exceeded its bound"));
            }
            bytes.extend_from_slice(&chunk);
        }
        if !(200..300).contains(&status) {
            return Err(invalid("provider returned an unverified error outcome"));
        }
        let (usage, provider_id) = validate_usage(&self.contract, &bytes, self.body.len())?;
        managed::complete(
            &self.db,
            &self.billing,
            &self.handle,
            usage,
            Some(&provider_id),
        )
        .await?;
        #[cfg(test)]
        if let Some(completed) = self.hooks.as_ref().and_then(|h| h.completed.as_ref()) {
            completed.notify_one();
        }
        Ok(ManagedResponse {
            execution_id: self.handle.execution_id().to_owned(),
            status,
            body: Bytes::from(bytes),
        })
    }
}

#[cfg(test)]
#[derive(Clone)]
pub(crate) struct Pause {
    pub entered: Arc<tokio::sync::Notify>,
    pub resume: Arc<tokio::sync::Notify>,
}
#[cfg(test)]
impl Pause {
    async fn wait(&self) {
        self.entered.notify_one();
        self.resume.notified().await;
    }
}
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct TestHooks {
    pub transport: crate::services::channel_media_service::TestPinnedTransport,
    pub funded: Option<Pause>,
    pub admitted: Option<Pause>,
    pub completed: Option<Arc<tokio::sync::Notify>>,
}
#[cfg(test)]
tokio::task_local! { pub(crate) static TEST_HOOKS: TestHooks; }
