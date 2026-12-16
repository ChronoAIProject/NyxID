use mongodb::Database;

use crate::{
    errors::AppError,
    models::{credits::Credits, user::User},
    services::billing::{
        BillingService,
        sandbox_runtime::eligibility::{
            require_billing_owner_rollout, require_sandbox_entitlement, sandbox_route_context,
        },
        sandbox_settings::CMA_SLUG,
    },
};

use super::super::hold::{Hold, Reason};
use super::{Error, Proof, provider};

impl BillingService {
    pub(super) async fn prove_raw_debit(
        &self,
        db: &Database,
        proof: &Proof,
        receipt_id: &str,
    ) -> Result<Credits, Error> {
        async {
            self.require_sandbox_rollout(&proof.owner_id).await?;
            let wallet = self.sandbox_wallet(&proof.owner_id).await?;
            let (lago, target) = async {
                let target = proof.target.as_ref().ok_or(Error::Unavailable)?;
                if provider::target(&wallet, &target.plan_code)? != *target {
                    return Err(Error::Unavailable);
                }
                let lago = self.lago.as_deref().ok_or(Error::Unavailable)?;
                provider::verify_wallet(lago, target).await?;
                for card in proof.cards.values() {
                    provider::verify_card(db, lago, target, card).await?;
                }
                Ok::<_, Error>((lago, target))
            }
            .await
            .hold(Reason::ProviderUnproven)?;
            let context = sandbox_route_context(
                &proof.owner_id,
                &proof.producer_id,
                &proof.service_id,
                CMA_SLUG,
                receipt_id.to_owned(),
            );
            let entitlement =
                require_sandbox_entitlement(lago, &target.subscription_id, &context).await;
            let reason = match &entitlement {
                Err(AppError::PlanEntitlementRequired(_)) => Reason::DebitIneligible,
                _ => Reason::ProviderUnproven,
            };
            entitlement.hold(reason)?;
            Ok(proof.prepaid.buffer)
        }
        .await
        .hold(Reason::DebitIneligible)
    }

    pub(super) async fn recheck_raw_debit_rollout(
        &self,
        db: &Database,
        owner: &User,
    ) -> Result<(), Error> {
        self.require_sandbox_rollout(&owner.id).await?;
        require_billing_owner_rollout(db, owner).await?;
        Ok(())
    }
}
