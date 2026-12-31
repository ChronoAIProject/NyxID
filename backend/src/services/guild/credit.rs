//! Only the failed execution stores a wait. Funding writes, settlements and
//! released holds do not depend on Workspaces being configured or reachable.
use super::organization::Payer;
use crate::{
    errors::{AppError, AppResult},
    models::{
        billing_tax_profile::{self, BillingTaxProfile},
        billing_wallet::PlanKind,
        credits::Credits,
        guild_answer, guild_run,
        service_billing::BillingMetric,
        usage_allowance_period::{self, UsageAllowancePeriod},
        usage_meter::BillingLayer,
    },
    services::billing::{self, BillingRouteContext, reservation::LayerReservation},
};
use chrono::Utc;
use mongodb::{
    Database, IndexModel,
    bson::{self, Document, doc},
    options::IndexOptions,
};
use serde::{Deserialize, Serialize};

// A local hint opens the listener. The indexed waiter and its due time
// survive a lost hint, a replica change and a restart.
static WAITING: tokio::sync::Notify = tokio::sync::Notify::const_new();

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Reason {
    AddCredits,
    Suspended,
    Review,
    Setup,
    Retry,
}
impl Reason {
    pub(crate) fn from_error(error: &AppError) -> Option<Self> {
        match error {
            AppError::InsufficientCredits => Some(Self::AddCredits),
            AppError::WalletSuspended => Some(Self::Suspended),
            AppError::WalletPaymentReview => Some(Self::Review),
            AppError::BillingProviderUnavailable(_) => Some(Self::Retry),
            AppError::PlanEntitlementRequired(_) | AppError::BillingNotConfigured(_) => {
                Some(Self::Setup)
            }
            _ => None,
        }
    }

    pub(super) fn code(self) -> &'static str {
        match self {
            Self::AddCredits => "add_credits",
            Self::Suspended => "wallet_suspended",
            Self::Review => "payment_review",
            Self::Setup => "billing_setup",
            Self::Retry => "provider_retry",
        }
    }

    pub(super) fn parse(code: &str) -> Option<Self> {
        [
            Self::AddCredits,
            Self::Suspended,
            Self::Review,
            Self::Setup,
            Self::Retry,
        ]
        .into_iter()
        .find(|reason| reason.code() == code)
    }

    pub(super) fn text(self) -> &'static str {
        match self {
            Self::AddCredits => {
                "Workspace work is waiting. Add credits to the organization’s wallet."
            }
            Self::Suspended => "Workspace work is waiting. The organization’s wallet is suspended.",
            Self::Review => "Workspace work is waiting. An organization payment is under review.",
            Self::Setup => "Workspace work is waiting. Organization billing is not set up.",
            Self::Retry => "Billing is temporarily unavailable. Work will retry automatically.",
        }
    }
}

pub(super) const PUBLIC_WAIT: &str = "The organization’s credit or billing setup needs attention.";
pub(super) fn delay(attempt: Option<i64>) -> std::time::Duration {
    let seconds = (5_i64 << attempt.unwrap_or(1).clamp(1, 5).saturating_sub(1)).min(60);
    std::time::Duration::from_secs(seconds as u64)
}
pub(super) const RETRY: std::time::Duration = std::time::Duration::from_secs(300);

pub(super) fn index() -> IndexModel {
    IndexModel::builder()
        .keys(doc! {"credit_wait":1,"user_id":1,"phase":1})
        .options(
            IndexOptions::builder()
                .partial_filter_expression(doc! {"credit_wait":true})
                .build(),
        )
        .build()
}

#[derive(Serialize, Deserialize)]
struct Component {
    metric: BillingMetric,
    code: String,
    quantity: i64,
    platform: bool,
    micros: i64,
    pico: Option<i64>,
}
#[derive(Serialize, Deserialize)]
pub(crate) struct Need {
    service: Option<String>,
    slug: Option<String>,
    tariff: bool,
    #[serde(default)]
    connection: Option<String>,
    #[serde(default)]
    unquoted: bool,
    layers: Vec<Component>,
}
impl Need {
    pub(crate) fn new(ctx: &BillingRouteContext, layers: &[LayerReservation]) -> Self {
        Self {
            service: ctx.catalog_service_id.clone(),
            slug: ctx.service_slug.clone(),
            tariff: ctx.model_tariff.is_some(),
            connection: ctx.user_service_id.clone(),
            unquoted: layers.is_empty(),
            layers: if layers.is_empty() {
                let platform = ctx
                    .platform_specs()
                    .filter(|_| ctx.service_platform_billable || ctx.platform_billable)
                    .map(|(metric, code)| (true, metric, code));
                let resale = ctx
                    .resale
                    .iter()
                    .map(|l| (false, l.metric, l.lago_metric_code.as_str()));
                platform
                    .chain(resale)
                    .filter_map(|(platform, metric, code)| {
                        let component = ctx.model_tariff.as_ref().and_then(|t| {
                            t.tariff()
                                .components
                                .iter()
                                .find(|c| c.lago_metric_code == code)
                        });
                        if component.is_some_and(|c| c.explicit_free) {
                            return None;
                        }
                        let quantity = component.map_or_else(
                            || {
                                if !ctx.has_native_text_bound()
                                    && !ctx.has_llm_token_bound(metric)
                                    && (!platform
                                        || (ctx.platform_components.is_empty()
                                            && metric.is_legacy()))
                                {
                                    1
                                } else {
                                    ctx.estimated_quantity(metric)
                                }
                            },
                            |c| ctx.model_component_ceiling(c),
                        );
                        Some(Component {
                            metric,
                            code: code.to_owned(),
                            quantity,
                            platform,
                            micros: 0,
                            pico: None,
                        })
                    })
                    .collect()
            } else {
                layers
                    .iter()
                    .map(|l| Component {
                        metric: l.metric,
                        code: l.lago_metric_code.clone(),
                        quantity: l.estimated_quantity,
                        platform: l.layer == BillingLayer::Platform,
                        micros: l.credits_per_unit_micros,
                        pico: l.credits_per_unit_pico,
                    })
                    .collect()
            },
        }
    }
    // Estimate the same layered request. Never reserve, create
    // allowance periods or help settlements here. Only admission can spend.
    #[cfg(test)]
    async fn available(&self, db: &Database, owner: &str) -> AppResult<bool> {
        Ok(self.blocked(db, owner, None).await?.is_none())
    }

    async fn blocked(
        &self,
        db: &Database,
        owner: &str,
        billing: Option<&billing::BillingService>,
    ) -> AppResult<Option<Reason>> {
        let Some(wallet) = billing::provisioning::get_wallet(db, owner).await? else {
            return Ok(Some(Reason::Setup));
        };
        if wallet
            .lago_subscription_id
            .as_deref()
            .is_none_or(str::is_empty)
        {
            return Ok(Some(Reason::Setup));
        }
        if wallet.is_suspended() {
            return Ok(Some(Reason::Suspended));
        }
        if wallet
            .stripe_enrollment
            .as_ref()
            .is_some_and(|e| !e.reversal_holds.is_empty())
        {
            return Ok(Some(Reason::Review));
        }
        // Only a fresh quote can authorize waking an unpriced waiter.
        if self.unquoted {
            return Ok(Some(Reason::Setup));
        }
        if self.layers.is_empty() {
            return Ok(None);
        }
        let now = Utc::now();
        let (id, slug) = (self.service.as_deref(), self.slug.as_deref());
        let mut grants = Credits::ZERO;
        for g in billing::grants::list_active_for_user(db, owner, None).await? {
            if billing::grants::service_scope_applies(&g.scope, id, slug) {
                grants = grants.checked_add(billing::service_limits::available_for_service(
                    &g, id, slug,
                )?)?;
            }
        }
        let mut periods = std::collections::HashMap::new();
        let mut required = Credits::ZERO;
        let mut profile = None;
        for layer in &self.layers {
            let rate = billing::amounts::rate_pico(layer.pico, layer.micros);
            let mut qty = layer.quantity.max(0);
            if layer.platform && !(self.tariff && rate == 0) {
                for a in
                    billing::allowances::applicable_allowances(db, owner, id, slug, layer.metric)
                        .await?
                {
                    if qty == 0 {
                        break;
                    }
                    let window =
                        billing::allowances::allowance_window(a.recurrence, a.created_at, now);
                    let key = billing::allowances::period_id(&a.id, owner, window.start);
                    let left = match periods.entry(key) {
                        std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                        std::collections::hash_map::Entry::Vacant(e) => {
                            let row = db
                                .collection::<UsageAllowancePeriod>(
                                    usage_allowance_period::COLLECTION_NAME,
                                )
                                .find_one(doc! {"_id":e.key()})
                                .await?;
                            e.insert(row.map_or(a.quantity, |p| {
                                billing::allowances::available_period_quantity(&p)
                            }))
                        }
                    };
                    let used = qty.min(*left);
                    *left -= used;
                    qty -= used;
                }
            }
            let base = billing::amounts::cost(rate, qty)?;
            let applied = grants.min(base);
            grants = grants.checked_sub(applied)?;
            let net = base.checked_sub(applied)?;
            if net > Credits::ZERO {
                if profile.is_none() {
                    profile = match billing {
                        Some(service) => {
                            Some(Box::pin(service.workspace_tax_profile(&wallet)).await?)
                        }
                        None => {
                            db.collection::<BillingTaxProfile>(billing_tax_profile::COLLECTION_NAME)
                                .find_one(doc! {"owner_id":owner})
                                .await?
                        }
                    };
                }
                let tax = profile
                    .as_ref()
                    .filter(|p| Some(&p.subscription_id) == wallet.lago_subscription_id.as_ref())
                    .ok_or(AppError::AssistantTurnRequired)?;
                let gross = billing::taxes::gross_ceiling(
                    net,
                    billing::taxes::snapshot(tax, &layer.code)?.rate_percent,
                )?;
                required = required.checked_add(gross)?;
            }
        }
        let available = if !self.tariff
            && wallet.plan_kind != PlanKind::Prepaid
            && wallet.has_payment_instrument
        {
            wallet.available_with_overdraft_credits()?
        } else {
            wallet.available_credits()?
        };
        Ok((required != Credits::ZERO && available < required).then_some(Reason::AddCredits))
    }
}

pub(crate) async fn refusal(
    db: &Database,
    ctx: &BillingRouteContext,
    error: &AppError,
    need: Option<&Need>,
) -> AppResult<()> {
    let Some(payer) = &ctx.workspace else {
        return Ok(());
    };
    let Some(reason) = Reason::from_error(error) else {
        return Ok(());
    };
    if billing::meter::complete_meter_funding(db, ctx)
        .await?
        .is_some()
    {
        return Ok(());
    }
    let empty;
    let need = match need {
        Some(need) => need,
        None => {
            empty = Need::new(ctx, &[]);
            &empty
        }
    };
    record(db, payer, need, reason).await
}

// Here a missing wallet or subscription is known to be the cause. A
// concurrent provisioning commit can remove that condition immediately.
pub(crate) async fn wallet_refusal(
    db: &Database,
    ctx: &BillingRouteContext,
    error: &AppError,
) -> AppResult<()> {
    if matches!(error, AppError::BillingNotConfigured(_))
        && let Some(payer) = &ctx.workspace
        && billing::meter::complete_meter_funding(db, ctx)
            .await?
            .is_none()
    {
        return record_failure(db, payer, &Need::new(ctx, &[]), Reason::Setup, true).await;
    }
    refusal(db, ctx, error, None).await
}

#[cfg(test)]
tokio::task_local!(pub(in crate::services::guild) static DEPOSIT_BEFORE_WAIT: ());

pub(crate) async fn record(
    db: &Database,
    payer: &Payer,
    need: &Need,
    reason: Reason,
) -> AppResult<()> {
    record_failure(db, payer, need, reason, false).await
}

async fn record_failure(
    db: &Database,
    payer: &Payer,
    need: &Need,
    reason: Reason,
    provisioning: bool,
) -> AppResult<()> {
    #[cfg(test)]
    if DEPOSIT_BEFORE_WAIT.try_with(|_| ()).is_ok() {
        db.collection::<Document>("billing_wallet")
            .update_one(
                doc! {"owner_id":payer.owner()},
                doc! {"$set":{"balance_credits":Credits::from_whole(10_000_000)}},
            )
            .await?;
        assert!(!signal(db, Some(payer.owner())).await?);
    }
    let db = crate::services::transaction_service::durable_database(db);
    let (name, mut filter) = payer.job();
    filter.insert("credit_wait", doc! {"$ne":true});
    let mut fields = doc! {"credit_wait":true,"credit_reason":reason.code(),"credit_need":bson::to_document(need).map_err(|_|AppError::AssistantTurnRequired)?};
    let mut update = doc! {};
    if name == guild_run::COLLECTION_NAME {
        fields.insert("reason", super::worker::authorization::WAIT);
    } else {
        // A crash between the failed reservation and parking must not count
        // a model attempt or allow a second dispatch from the same epoch.
        update.insert("$addToSet", doc! {"unfunded_turns":&payer.usage().turn});
    }
    update.insert("$set", fields);
    if reason == Reason::Retry {
        update.insert("$inc", doc! {"provider_attempt":1_i64});
    }
    let jobs = db.collection::<Document>(name);
    let current = jobs
        .find_one_and_update(filter, update)
        .projection(doc! {"_id":1})
        .await?
        .ok_or(AppError::AssistantTurnRequired)?;
    if reason == Reason::Retry {
        return Ok(());
    }
    // A deposit just before this write could have observed no waiter.
    // A deposit after it also reaches the indexed change-stream handler.
    WAITING.notify_one();
    let id = current
        .get_str("_id")
        .map_err(|_| AppError::AssistantTurnRequired)?;
    let condition = if need.unquoted {
        if (provisioning || reason == Reason::AddCredits)
            && billing::provisioning::get_wallet(&db, payer.owner())
                .await?
                .is_some_and(|w| w.lago_subscription_id.is_some())
        {
            None
        } else {
            Some(reason)
        }
    } else {
        need.blocked(&db, payer.owner(), None)
            .await
            .unwrap_or(Some(reason))
    };
    if let Some(block) = condition {
        if block != reason {
            jobs.update_one(
                doc! {"_id":id,"credit_wait":true},
                doc! {"$set":{"credit_reason":block.code()}},
            )
            .await?;
        }
        notice(&db, payer.owner(), block).await;
    } else if reason == Reason::Setup && !provisioning {
        // A provisioned wallet alone cannot fix deployment or country setup.
        // Do not spin through fresh claims while configuration is unchanged.
        notice(&db, payer.owner(), reason).await;
    } else {
        jobs.update_one(
            doc! {"_id":id,"credit_wait":true},
            doc! {"$set":{"credit_signal":true}},
        )
        .await?;
    }
    Ok(())
}

pub(super) async fn ready(
    billing: &billing::BillingService,
    db: &Database,
    name: &str,
    id: &str,
    owner: &str,
) -> AppResult<bool> {
    let row = db
        .collection::<Document>(name)
        .find_one(doc! {"_id":id,"user_id":owner,"credit_wait":true,"owner_kind":"organization"})
        .projection(doc! {"credit_need":1})
        .await?
        .ok_or(AppError::AssistantTurnRequired)?;
    let mut need: Need = bson::from_document(
        row.get_document("credit_need")
            .map_err(|_| AppError::AssistantTurnRequired)?
            .clone(),
    )
    .map_err(|_| AppError::AssistantTurnRequired)?;
    WAITING.notify_one();
    if !billing.workspace_billing_ready(owner).await? {
        return Ok(false);
    }
    let Some(lago) = billing.lago_client() else {
        return Ok(false);
    };
    if let Some(subscription) = billing::provisioning::get_wallet(db, owner)
        .await?
        .and_then(|w| w.lago_subscription_id)
    {
        let entitlements = lago.entitlements(&subscription).await?;
        if !billing::reservation::route_entitled(
            [&need.slug, &need.service, &need.connection],
            &entitlements,
        ) {
            return Ok(false);
        }
        if let Some(connection) = &need.connection {
            let connections =
                db.collection::<Document>(crate::models::user_service::COLLECTION_NAME);
            let route = doc! {"_id":connection,"user_id":owner,"catalog_service_id":&need.service,
            "is_active":true,"deleted_at":null};
            if connections
                .find_one(route)
                .projection(doc! {"_id":1})
                .await?
                .is_none()
            {
                return Ok(false);
            }
        }
        for layer in &mut need.layers {
            if !need.unquoted && need.tariff && layer.pico == Some(0) {
                continue;
            }
            let rate = match billing::reservation::checked_rate(
                db,
                true,
                &layer.code,
                None,
                billing.rate_cache_ttl_secs(),
            )
            .await
            {
                Ok(rate) => rate,
                Err(
                    AppError::BillingNotConfigured(_) | AppError::BillingProviderUnavailable(_),
                ) => return Ok(false),
                Err(error) => return Err(error),
            };
            layer.pico = rate.credits_per_unit_pico;
            layer.micros = rate.credits_per_unit_micros;
        }
        need.unquoted = false;
    }
    let Some(reason) = need.blocked(db, owner, Some(billing)).await? else {
        return Ok(true);
    };
    db.collection::<Document>(name).update_one(
        doc! {"_id":id,"user_id":owner,"credit_wait":true,"credit_reason":{"$ne":reason.code()}},
        doc! {"$set":{"credit_reason":reason.code()}}).await?;
    notice(db, owner, reason).await;
    Ok(false)
}

async fn notice(db: &Database, owner: &str, reason: Reason) {
    // Notice failures cannot release a waiter. Its next check retries delivery.
    if super::capacity::funding_notice(db, owner, reason)
        .await
        .is_err()
    {
        tracing::warn!("Could not queue a workspace billing notice");
    }
}

// Match committed credits only. In particular no reserved/debit or settlement
// fields participate. Global allowances can affect any current waiter.
fn events() -> Document {
    // Filter on change metadata before asking for any post-image. A usage
    // debit or hold release has no reason to read the underlying wallet.
    doc! {"$or":[
        {"ns.coll":"billing_ledger","operationType":"insert"},
        {"ns.coll":"credit_grants","updateDescription.updatedFields.issued_ledgered_at":{"$type":"date"}},
        {"ns.coll":"credit_grants","operationType":"insert"},
        {"ns.coll":"usage_allowances","operationType":{"$in":["insert","update","replace"]}},
        {"ns.coll":"billing_wallet","$or":[
            {"operationType":{"$in":["insert","replace"]}},
            {"updateDescription.updatedFields.lago_subscription_id":{"$type":"string"}},
            {"updateDescription.updatedFields.stripe_enrollment":{"$exists":true}},
            {"updateDescription.removedFields":{"$in":["stripe_enrollment","stripe_enrollment.reversal_holds"]}},
            {"$expr":{"$isArray":{"$getField":{"field":"stripe_enrollment.reversal_holds",
                "input":{"$ifNull":["$updateDescription.updatedFields",{}]}}}}},
            {"updateDescription.updatedFields.suspended":false},
            {"updateDescription.updatedFields.collection_state":"good"}]},
        {"ns.coll":"users","updateDescription.updatedFields.is_active":true}
    ]}
}

async fn listen(
    db: &Database,
    wake: &tokio::sync::broadcast::Sender<()>,
    #[cfg(test)] ready: Option<&tokio::sync::Notify>,
) -> AppResult<()> {
    use futures::StreamExt;
    let mut stream=db.watch().full_document(mongodb::options::FullDocumentType::UpdateLookup)
        .pipeline([
            doc!{"$match":events()},
            doc!{"$match":{"$or":[
                {"ns.coll":"billing_ledger","fullDocument.movement":{"$in":[
                    "wallet_credited","wallet_adjusted","credit_transfer_wallet","credit_transfer_grant","stripe_purchase"]}},
                {"ns.coll":"credit_grants","fullDocument.issued_ledgered_at":{"$type":"date"}},
                {"ns.coll":"usage_allowances","fullDocument.is_active":true,"fullDocument.target_kind":{"$in":["all_users","selected_users"]}},
                {"ns.coll":"users"},
                {"ns.coll":"billing_wallet","fullDocument.stripe_enrollment.reversal_holds.0":{"$exists":false}}
            ]}},
            doc!{"$project":{"ns":1,"operationType":1,"documentKey":{
                "owner":{"$switch":{"branches":[
                    {"case":{"$eq":["$ns.coll","users"]},"then":"$documentKey._id"},
                    {"case":{"$eq":["$ns.coll","credit_grants"]},"then":"$fullDocument.recipient_user_id"}
                ],"default":"$fullDocument.owner_id"}},
                "targets":{"$cond":[{"$eq":["$fullDocument.target_kind","selected_users"]},"$fullDocument.target_user_ids","$$REMOVE"]}
            }}}
        ]).await?;
    #[cfg(test)]
    let catch_up = ready.is_none();
    #[cfg(not(test))]
    let catch_up = true;
    // The deposit could commit between storing the waiter and opening the
    // stream. Recheck only existing waiters when a stream starts.
    if catch_up && signal_matching(db, None).await? {
        let _ = wake.send(());
    }
    #[cfg(test)]
    if let Some(ready) = ready {
        ready.notify_one();
    }
    while let Some(event) = stream.next().await {
        let event = event?;
        let Some(key) = event.document_key else {
            continue;
        };
        let owners =
            if event.ns.as_ref().and_then(|n| n.coll.as_deref()) == Some("usage_allowances") {
                key.get_array("targets")
                    .ok()
                    .map(|ids| doc! {"$in":ids.clone()}.into())
            } else if let Ok(id) = key.get_str("owner") {
                Some(bson::Bson::String(id.to_owned()))
            } else {
                continue;
            };
        if signal_matching(db, owners).await? {
            let _ = wake.send(());
        }
    }
    Ok(())
}

// A replica without a local wait never opens a funding stream. Renew the
// check only while the stream is needed. A due waiter also signals after a
// restart, so recovery needs no recurring scan of wallets or organizations.
pub(in crate::services::guild) async fn active(db: &Database, runtime: &str) -> AppResult<bool> {
    if !super::organization::ready(db, runtime).await? {
        return Ok(false);
    }
    for collection in [guild_run::COLLECTION_NAME, guild_answer::COLLECTION_NAME] {
        let owners = db
            .collection::<Document>(collection)
            .distinct(
                "user_id",
                doc! {"runtime_id":runtime,"credit_wait":true,"owner_kind":"organization",
                "revoked":{"$ne":true},"resume_sent":{"$ne":true},"credit_reason":{"$nin":["provider_retry","publication"]}},
            )
            .await?;
        for owner in owners {
            if let Some(id) = owner.as_str()
                && super::organization::enabled(db, id, runtime).await?
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(super) fn spawn(
    state: &crate::AppState,
    db: Database,
    wake: tokio::sync::broadcast::Sender<()>,
) {
    let Some(config) = &state.guild else { return };
    let runtime = config.runtime_id.clone();
    let shutdown = state.shutdown.clone();
    state.shutdown.spawn_recurring(
        crate::services::job_health::mongo::DbJob::WorkspaceListener,
        async move {
            loop {
                tokio::select! {
                    ()=shutdown.intake_stopped()=>return,
                    ()=WAITING.notified()=>{}
                }
                'reopen: while active(&db, &runtime).await.unwrap_or(false) {
                    let listener = listen(
                        &db,
                        &wake,
                        #[cfg(test)]
                        None,
                    );
                    tokio::pin!(listener);
                    loop {
                        tokio::select! {
                            ()=shutdown.intake_stopped()=>return,
                            _=&mut listener=>{
                                tracing::warn!("Workspace funding listener restarting");
                                tokio::select! {
                                    ()=shutdown.intake_stopped()=>return,
                                    ()=tokio::time::sleep(std::time::Duration::from_secs(5))=>{}
                                }
                                break;
                            }
                            ()=tokio::time::sleep(std::time::Duration::from_secs(60))=>{
                                if !active(&db, &runtime).await.unwrap_or(false) {break 'reopen}
                            }
                        }
                    }
                }
            }
        },
    );
}

#[cfg(test)]
pub(super) async fn signal(db: &Database, owner: Option<&str>) -> AppResult<bool> {
    signal_matching(db, owner.map(Into::into)).await
}

async fn signal_matching(db: &Database, owner: Option<bson::Bson>) -> AppResult<bool> {
    let mut filter = doc! {"credit_wait":true,"credit_reason":{"$nin":["provider_retry","publication"]},"credit_signal":{"$ne":true},"owner_kind":"organization","revoked":{"$ne":true},"resume_sent":{"$ne":true}};
    if let Some(owner) = owner {
        filter.insert("user_id", owner);
    }
    let mut changed = false;
    for (name, phase) in [
        (guild_run::COLLECTION_NAME, "waiting"),
        (guild_answer::COLLECTION_NAME, "pending"),
    ] {
        let rows = db.collection::<Document>(name);
        if rows
            .find_one(filter.clone())
            .projection(doc! {"_id":1})
            .await?
            .is_none()
        {
            continue;
        }
        let result=rows.update_many(filter.clone(),vec![doc!{"$set":{"credit_signal":true,
            "due_at":{"$cond":[{"$and":[{"$eq":["$phase",phase]},{"$eq":[{"$ifNull":["$lease_until",null]},null]}]},"$$NOW","$due_at"]}
        }}]).await?;
        changed |= result.modified_count > 0;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn workspace_wakes_only_committed_credit_changes_for_waiting_organizations() {
        let db =
            crate::test_utils::connect_transaction_test_database("workspace_credit_signal").await;
        let (sender, mut wake) = tokio::sync::broadcast::channel(16);
        let ready = tokio::sync::Notify::new();
        let jobs = db.collection::<Document>(guild_run::COLLECTION_NAME);
        for org in ["one", "other"] {
            jobs.insert_one(
                doc! {"_id":org,"user_id":org,"owner_kind":"organization","credit_wait":true,
                "phase":"waiting","due_at":bson::DateTime::from_millis(i64::MAX)},
            )
            .await
            .unwrap();
        }
        let wallets = db.collection::<Document>("billing_wallet");
        wallets
            .insert_one(
                doc! {"_id":"wallet","owner_id":"one","suspended":true,"reserved_credits":1},
            )
            .await
            .unwrap();
        let ledger = db.collection::<Document>("billing_ledger");
        let exercise = async {
            ready.notified().await;
            let mut session = db.client().start_session().await.unwrap();
            session.start_transaction().await.unwrap();
            ledger
                .insert_one(doc! {"movement":"wallet_credited","owner_id":"other"})
                .session(&mut session)
                .await
                .unwrap();
            session.abort_transaction().await.unwrap();
            wallets
                .update_one(doc! {"_id":"wallet"}, doc! {"$set":{"reserved_credits":0}})
                .await
                .unwrap();
            ledger
                .insert_one(doc! {"movement":"usage_settled","owner_id":"other"})
                .await
                .unwrap();
            for kind in [
                "wallet_credited",
                "credit_transfer_wallet",
                "credit_transfer_grant",
                "stripe_purchase",
                "grant",
                "allowance",
                "reactivation",
                "provision",
                "subscription",
                "end_review",
            ] {
                match kind {
                    "grant" => {
                        let grants = db.collection::<Document>("credit_grants");
                        grants
                            .insert_one(doc! {"_id":"g","recipient_user_id":"one"})
                            .await
                            .unwrap();
                        grants
                            .update_one(
                                doc! {"_id":"g"},
                                doc! {"$currentDate":{"issued_ledgered_at":true}},
                            )
                            .await
                            .unwrap();
                    }
                    "allowance" => {
                        db.collection::<Document>("usage_allowances").insert_one(doc!{"target_kind":"selected_users","target_user_ids":["one"],"is_active":true}).await.unwrap();
                    }
                    "provision" => {
                        wallets
                            .insert_one(doc! {"_id":"provisioned","owner_id":"one"})
                            .await
                            .unwrap();
                    }
                    "subscription" => {
                        wallets
                            .update_one(
                                doc! {"_id":"provisioned"},
                                doc! {"$set":{"lago_subscription_id":"sub"}},
                            )
                            .await
                            .unwrap();
                    }
                    "end_review" => {
                        wallets
                            .update_one(
                                doc! {"_id":"provisioned"},
                                doc! {"$set":{"stripe_enrollment.reversal_holds":["purchase"]}},
                            )
                            .await
                            .unwrap();
                        wallets
                            .update_one(
                                doc! {"_id":"provisioned"},
                                doc! {"$pull":{"stripe_enrollment.reversal_holds":"purchase"}},
                            )
                            .await
                            .unwrap();
                    }
                    "reactivation" => {
                        wallets
                            .update_one(doc! {"_id":"wallet"}, doc! {"$set":{"suspended":false}})
                            .await
                            .unwrap();
                    }
                    movement => {
                        ledger
                            .insert_one(doc! {"movement":movement,"owner_id":"one"})
                            .await
                            .unwrap();
                    }
                }
                tokio::time::timeout(std::time::Duration::from_secs(10), wake.recv())
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(
                    jobs.count_documents(doc! {"credit_signal":true})
                        .await
                        .unwrap(),
                    1
                );
                assert_eq!(jobs.update_one(doc!{"_id":"one","credit_signal":true,"due_at":{"$lte":bson::DateTime::now()}},doc!{"$set":{"credit_signal":false}}).await.unwrap().matched_count,1);
            }
        };
        tokio::select! {
            result=listen(&db,&sender,Some(&ready))=>panic!("listener exited: {result:?}"),
            ()=exercise=>{}
        }
        db.drop().await.unwrap();
    }

    #[tokio::test]
    async fn workspace_credit_estimate_uses_scoped_grants_and_shared_allowance_once() {
        let db =
            crate::test_utils::connect_transaction_test_database("workspace_credit_benefits").await;
        let now = bson::DateTime::now();
        db.collection::<Document>("billing_wallet").insert_one(doc!{
            "_id":"w","owner_id":"org","lago_customer_id":"customer","lago_subscription_id":"subscription",
            "plan_kind":"prepaid","balance_credits":Credits::ZERO,"reserved_credits":Credits::ZERO,
            "collection_state":"good","balance_synced_at":now,"created_at":now,"updated_at":now
        }).await.unwrap();
        billing::taxes::seed_test_profiles(&db).await;
        db.collection::<Document>("users")
            .insert_one(doc! {"_id":"org","user_type":"org","is_active":true})
            .await
            .unwrap();
        let grants = db.collection::<Document>("credit_grants");
        let amount = Credits::from_pico(6).unwrap();
        grants.insert_one(doc!{
            "_id":"g","batch_id":"batch","recipient_user_id":"org","target_kind":"selected_users","amount_credits":0_i64,
            "amount":amount,"remaining":amount,"reserved":Credits::ZERO,"status":"active",
            "issued_ledgered_at":now,"granted_by":"admin","terminal_amount":Credits::ZERO,
            "scope":{"all_services":false,"service_ids":["s"],"service_slugs":[]},"created_at":now,"updated_at":now
        }).await.unwrap();
        db.collection::<Document>("usage_allowances").insert_one(doc!{
            "_id":"a","service_id":"s","service_slug":"model","metric":"tokens","quantity":3_i64,
            "recurrence":"one_time","target_kind":"selected_users","target_user_ids":["org"],
            "is_active":true,"created_by":"admin","created_at":now,"updated_at":now
        }).await.unwrap();
        let component = || Component {
            metric: BillingMetric::Tokens,
            code: "platform_tokens".into(),
            quantity: 3,
            platform: true,
            micros: 0,
            pico: Some(2),
        };
        let mut need = Need {
            service: Some("s".into()),
            slug: Some("model".into()),
            tariff: true,
            unquoted: false,
            connection: None,
            layers: vec![component(), component()],
        };
        assert!(need.available(&db, "org").await.unwrap());
        assert!(!need.available(&db, "other").await.unwrap());
        grants
            .update_one(
                doc! {"_id":"g"},
                doc! {"$set":{"reserved":Credits::from_pico(1).unwrap()}},
            )
            .await
            .unwrap();
        assert!(!need.available(&db, "org").await.unwrap());
        need.layers.pop();
        assert!(need.available(&db, "org").await.unwrap());
        assert_eq!(
            db.collection::<Document>("usage_allowance_periods")
                .count_documents(doc! {})
                .await
                .unwrap(),
            0
        );
        db.drop().await.unwrap();
    }
}
