use mongodb::{Database, bson::doc};

use crate::{
    errors::{AppError, AppResult},
    models::{
        billing_wallet::{BillingWallet, COLLECTION_NAME as WALLETS, CollectionState},
        usage_meter::CredentialClass,
        user::{COLLECTION_NAME as USERS, User},
    },
    services::feature_flag_service,
};

use super::super::{BillingIngress, BillingRouteContext, NodeIntent, lago_client::LagoApi};
use super::{BillingService, METRICS, unavailable};

impl BillingService {
    /// The exclusion message is part of CMA's exact quote-refusal contract.
    /// Resolve exclusion before any paid-billing dependency; only this flag
    /// authorizes CMA to proceed unbilled, never a generic provider failure.
    pub(in crate::services::billing) async fn require_sandbox_rollout(
        &self,
        owner_id: &str,
    ) -> AppResult<()> {
        if !feature_flag_service::personal_flag_enabled(
            &self.db,
            owner_id,
            feature_flag_service::CMA_SANDBOX_BILLING_FLAG_KEY,
        )
        .await?
        {
            return Err(unavailable("Sandbox owner is outside the billing rollout"));
        }
        Ok(())
    }

    pub(in crate::services::billing) async fn sandbox_wallet(
        &self,
        owner_id: &str,
    ) -> AppResult<BillingWallet> {
        let owner = self
            .db
            .collection::<User>(USERS)
            .find_one(
                doc! {"_id":owner_id,"is_active":true,"deletion_requested_at":mongodb::bson::Bson::Null},
            )
            .await?
            .ok_or_else(|| AppError::Forbidden("Sandbox owner is unavailable".into()))?;
        require_billing_owner_rollout(&self.db, &owner).await?;
        let wallet = self
            .db
            .collection::<BillingWallet>(WALLETS)
            .find_one(doc! {"owner_id":owner_id})
            .await?
            .ok_or_else(|| unavailable("Sandbox billing requires an existing wallet"))?;
        require_paid_wallet(&wallet)?;
        Ok(wallet)
    }
}

pub(in crate::services::billing) async fn require_billing_owner_rollout(
    db: &Database,
    owner: &User,
) -> AppResult<()> {
    if owner.user_type.is_org()
        || !feature_flag_service::billing_recipient_rollout_enabled(db, owner).await?
    {
        return Err(unavailable(
            "Sandbox owner is not eligible for paid billing",
        ));
    }
    Ok(())
}

pub(in crate::services::billing) fn wallet_on_hold(wallet: &BillingWallet) -> bool {
    wallet.is_suspended() || wallet.collection_state != CollectionState::Good
}

pub(in crate::services::billing) fn require_paid_wallet(wallet: &BillingWallet) -> AppResult<()> {
    if wallet_on_hold(wallet) {
        return Err(AppError::WalletSuspended);
    }
    require_provisioned_wallet(wallet)
}

pub(in crate::services::billing) fn require_provisioned_wallet(
    wallet: &BillingWallet,
) -> AppResult<()> {
    if wallet
        .lago_subscription_id
        .as_deref()
        .is_none_or(str::is_empty)
        || wallet.lago_wallet_id.as_deref().is_none_or(str::is_empty)
        || wallet.lago_customer_id.is_empty()
    {
        return Err(unavailable("Sandbox wallet is not fully provisioned"));
    }
    Ok(())
}

pub(in crate::services::billing) async fn require_sandbox_entitlement(
    lago: &dyn LagoApi,
    subscription_id: &str,
    context: &BillingRouteContext,
) -> AppResult<()> {
    let entitlements = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        lago.entitlements(subscription_id),
    )
    .await
    .map_err(|_| unavailable("Sandbox entitlement verification timed out"))??;
    if !super::super::reservation::is_entitled(context, &entitlements) {
        return Err(AppError::PlanEntitlementRequired(
            "Sandbox service is not included in this subscription".into(),
        ));
    }
    Ok(())
}

pub(in crate::services::billing) fn sandbox_route_context(
    owner_id: &str,
    producer_id: &str,
    service_id: &str,
    service_slug: &str,
    request_id: String,
) -> BillingRouteContext {
    BillingRouteContext::new(
        BillingIngress::Proxy,
        request_id,
        owner_id.to_owned(),
        producer_id.to_owned(),
        None,
        None,
        Some(service_id.to_owned()),
        Some(service_slug.to_owned()),
        NodeIntent::Direct,
        "service_account".into(),
        CredentialClass::NyxidManagedMaster,
        METRICS[0],
        None,
        false,
    )
}
