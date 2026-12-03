//! The last in-process owner hands unfinished ordinary work to durable recovery.
use super::*;
use std::sync::atomic::{AtomicU8, Ordering};

const RESERVED: u8 = 0;
const FORWARDED: u8 = 1;
const RESOLVED: u8 = 2;

#[derive(Debug)]
pub(crate) struct HoldLease {
    db: mongodb::Database,
    request: String,
    generation: Option<String>,
    state: AtomicU8,
}

impl MeteredProxyContext {
    /// Only a newly minted, freshly inserted ordinary request may own cleanup.
    /// Dedicated protocols, upgrades and contexts owned by MeterGuard never call this.
    pub(crate) fn with_hold_lease(mut self, db: &mongodb::Database) -> Self {
        use super::super::route_inventory::BillingIngress;
        if self.hold_lease.is_some() {
            return self;
        }
        let Some(ctx) = self.route.as_ref().filter(|ctx| {
            self.fresh
                && matches!(
                    ctx.ingress,
                    BillingIngress::Proxy
                        | BillingIngress::LlmGateway
                        | BillingIngress::LlmProvider
                        | BillingIngress::Mcp
                        | BillingIngress::SshExec
                )
                && ctx.pool_attempt.is_none()
                && ctx.public_admission.is_none()
                && ctx.managed_admission.is_none()
                && ctx.model_tariff.is_none()
                && ctx.machine_usage.is_none()
                && ctx.requested_voice_seconds == 0
                && !ctx.platform_specs().any(|(m, _)| {
                    m.is_runtime_allocation()
                        || m == crate::models::service_billing::BillingMetric::VoiceSeconds
                })
        }) else {
            return self;
        };
        self.hold_lease = Some(std::sync::Arc::new(HoldLease {
            db: db.clone(),
            request: ctx.billing_request_id.clone(),
            generation: crate::services::security_readiness_service::local_generation()
                .map(str::to_owned),
            state: AtomicU8::new(RESERVED),
        }));
        self
    }

    pub(super) fn lease_forwarded(&self) {
        if let Some(lease) = &self.hold_lease {
            let _ = lease.state.compare_exchange(
                RESERVED,
                FORWARDED,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }
    pub(super) fn lease_resolved(&self) {
        if let Some(lease) = &self.hold_lease {
            lease.state.store(RESOLVED, Ordering::Release);
        }
    }
    pub(super) fn lease_failed_before_send(&self) {
        if let Some(lease) = &self.hold_lease {
            let _ = lease.state.compare_exchange(
                RESERVED,
                RESOLVED,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }
}

impl Drop for HoldLease {
    fn drop(&mut self) {
        let state = self.state.load(Ordering::Acquire);
        if state == RESOLVED || tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        let (db, request, generation) = (
            self.db.clone(),
            self.request.clone(),
            self.generation.clone(),
        );
        crate::services::shutdown::process().spawn_cleanup(async move {
            let result: AppResult<()> = async {
                // Also covers a cancelled/failed mark whose database write did not commit.
                reservation::release_unforwarded_rows(&db, &request, UsageStatus::Failed,
                    Some("request_dropped_before_forward")).await?;
                if state == FORWARDED && let Some(generation) = generation {
                    let updated = db.collection::<bson::Document>(USAGE_METER).update_many(
                        doc! {"billing_request_id": &request, "status": "forwarded", "released": false,
                            "quantity": Bson::Null, "pending_platform_usage": Bson::Null,
                            "pending_resale_quantity": Bson::Null, "forwarded_owner.generation_id": generation},
                        vec![doc! {"$set": {"forwarded_owner.exited_at": "$$NOW"}}],
                    ).await?;
                    if updated.matched_count > 0 {
                        super::super::stuck_requests::end_exited_request(&db, &request).await?;
                    }
                }
                Ok(())
            }.await;
            if result.is_err() {
                tracing::warn!(billing_request_id = %request, "Request exit recovery deferred to reconciliation");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::billing::{
        BillingIngress, model_tariffs,
        route_context::{ManagedBillingAdmission, PublicBillingAdmission},
    };

    #[tokio::test]
    async fn credit_holds_dedicated_protocols_and_nonfresh_contexts_never_arm() {
        let f = crate::billing_integration_tests::usage_checkpoints::Fixture::new().await;
        let original = f.open(false).await;
        let route = original.route.as_ref().unwrap();
        let mut excluded = Vec::new();
        let mut pool = route.clone();
        pool.pool_attempt = Some(crate::models::usage_meter::PoolAttemptAccounting {
            pool_id: "pool".into(),
            member_id: "member".into(),
            attempt: 1,
            lease_until: Utc::now(),
            outcome: None,
            completion_cause: None,
        });
        excluded.push(pool);
        let mut public = route.clone();
        public.public_admission = Some(PublicBillingAdmission {
            call_id: "call".into(),
            model_id: "model".into(),
            expires_at: Utc::now(),
        });
        excluded.push(public);
        let mut managed = route.clone();
        managed.managed_admission = Some(ManagedBillingAdmission {
            execution_id: "execution".into(),
            route_digest: "digest".into(),
            expires_at: Utc::now(),
        });
        excluded.push(managed);
        let mut voice = route.clone();
        voice.requested_voice_seconds = 30;
        excluded.push(voice);
        let mut runtime = route.clone();
        runtime.platform_metric =
            crate::models::service_billing::BillingMetric::MachineRunningSeconds;
        excluded.push(runtime);
        for ingress in [
            BillingIngress::SshTunnel,
            BillingIngress::SshWebTerminal,
            BillingIngress::ChannelInbound,
            BillingIngress::ChannelOutbound,
        ] {
            let mut session = route.clone();
            session.ingress = ingress;
            excluded.push(session);
        }
        let (service, tariff, rates) = model_tariffs::tests::fixture();
        let selected = model_tariffs::select(
            &service,
            &tariff.model_id,
            crate::models::usage_meter::CredentialClass::NyxidManagedMaster,
            &tariff.variant,
            std::slice::from_ref(&tariff),
            &rates,
            Utc::now(),
            900,
        )
        .unwrap();
        let mut certified = route.clone();
        certified.model_tariff = Some(Box::new(selected));
        excluded.push(certified);
        f.count();
        for route in excluded {
            let metered = MeteredProxyContext::from_route(&route)
                .with_fresh(true)
                .with_hold_lease(&f.db);
            assert!(metered.hold_lease.is_none());
        }
        assert!(
            MeteredProxyContext::from_route(route)
                .with_hold_lease(&f.db)
                .hold_lease
                .is_none()
        );
        tokio::task::yield_now().await;
        assert_eq!(f.count(), 0);
        f.db.drop().await.unwrap();
    }
}
