//! Durable two-wallet holds around the provider's atomic, idempotent operation.
use super::*;
use crate::models::billing_transferred_purchase_lot::{
    BillingTransferredPurchaseLot, COLLECTION_NAME as PURCHASE_LOTS,
};
use crate::models::billing_wallet::WalletTransferLock;
use crate::services::billing::lago_client::{
    LagoApi, WalletTransferInput, WalletTransferLotInput, WalletTransferReceipt,
};
use chrono::Duration;
use futures::TryStreamExt;
use mongodb::options::ReturnDocument;

const STEP: i128 = 10_000_000_000;
const LEASE_SECONDS: i64 = 120;
const RETRY_SECONDS: i64 = 5;

pub fn supported(lago: Option<&dyn LagoApi>) -> bool {
    lago.is_some_and(|lago| lago.supports_wallet_transfers())
}

pub async fn select_lots(
    lago: &dyn LagoApi,
    wallet: &BillingWallet,
    now: DateTime<Utc>,
    amount: Credits,
) -> AppResult<Vec<WalletTransferLotInput>> {
    let wallet_id = wallet
        .lago_wallet_id
        .as_deref()
        .ok_or_else(|| AppError::Conflict("Personal wallet is unavailable".into()))?;
    if !lago.wallet_transfer_eligible(wallet_id).await? {
        return Err(AppError::CreditTransferUnsupported(
            "Wallet is not eligible for atomic purchased transfers".into(),
        ));
    }
    let transactions = lago.wallet_transactions(wallet_id).await?;
    let effective = super::super::webhook::provider_effective_balance(lago, wallet).await?;
    select_confirmed_lots(transactions, wallet, effective, now, Some(amount))
}

fn select_confirmed_lots(
    mut transactions: Vec<super::super::lago_client::LagoWalletTransaction>,
    wallet: &BillingWallet,
    effective: Credits,
    now: DateTime<Utc>,
    amount: Option<Credits>,
) -> AppResult<Vec<WalletTransferLotInput>> {
    transactions.retain(|row| {
        row.status == "settled"
            && row.transaction_status == "purchased"
            && row.transaction_type == "inbound"
            && row.credit_amount > Credits::ZERO
    });
    transactions.sort_by_key(|row| (row.settled_at.unwrap_or(row.created_at), row.id.clone()));
    // Require provider traceability; a local inferred purchase remainder
    // cannot authorize a debit of an explicit provider lot.
    let traceable = transactions
        .iter()
        .map(|row| {
            row.remaining_credit.ok_or_else(|| {
                AppError::CreditTransferUnsupported(
                    "Provider purchase lots are not traceable".into(),
                )
            })
        })
        .collect::<AppResult<Vec<_>>>()?;
    let purchased =
        Credits::checked_sum(traceable.into_iter().map(|value| value.max(Credits::ZERO)))?;
    // Settled provider lots have not yet absorbed currently accrued usage.
    // Remove that consumed value first, in original purchase order. Pending
    // debits and reservations are independently protected local commitments.
    let accrued_from_purchases = purchased
        .checked_sub(effective.max(Credits::ZERO))?
        .max(Credits::ZERO);
    let protected = wallet
        .reserved_credits
        .checked_add(wallet.pending_lago_debits)?
        .checked_add(wallet.pending_transfer_out_credits)?
        .max(Credits::ZERO)
        .checked_add(accrued_from_purchases)?;
    let purchases =
        super::super::topup_expiry::purchased_remaining(transactions, Credits::ZERO, protected)?;
    let mut needed = amount.unwrap_or(Credits::from_whole(1_000_000));
    let mut lots = Vec::new();
    for row in purchases {
        if row.settled_at + Duration::days(365) <= now {
            continue;
        }
        let aligned = Credits::from_pico(row.remaining.pico() / STEP * STEP)?;
        let allocated = aligned.min(needed);
        if allocated > Credits::ZERO {
            lots.push(WalletTransferLotInput {
                source_transaction_id: row.transaction_id,
                amount_credits: allocated,
            });
            needed = needed.checked_sub(allocated)?;
        }
        if needed == Credits::ZERO {
            break;
        }
    }
    if amount.is_some() && needed != Credits::ZERO {
        return Err(AppError::InsufficientCredits);
    }
    Ok(lots)
}

pub async fn transferable_balance(
    lago: &dyn LagoApi,
    wallet: &BillingWallet,
    now: DateTime<Utc>,
) -> AppResult<Credits> {
    if !supported(Some(lago))
        || !unencumbered(wallet)
        || !wallet_ready(wallet)
        || require_no_payment_review(wallet).is_err()
    {
        return Ok(Credits::ZERO);
    }
    let wallet_id = wallet
        .lago_wallet_id
        .as_deref()
        .ok_or_else(|| AppError::Conflict("Personal wallet is unavailable".into()))?;
    if !lago.wallet_transfer_eligible(wallet_id).await? {
        return Ok(Credits::ZERO);
    }
    let transactions = lago.wallet_transactions(wallet_id).await?;
    let effective = super::super::webhook::provider_effective_balance(lago, wallet).await?;
    let lots = select_confirmed_lots(transactions, wallet, effective, now, None)?;
    let raw = Credits::checked_sum(lots.iter().map(|lot| lot.amount_credits))?
        .min(wallet.available_credits()?.max(Credits::ZERO));
    Credits::from_pico(raw.pico() / STEP * STEP).map_err(Into::into)
}

async fn load_wallet(db: &Database, owner: &str) -> AppResult<BillingWallet> {
    db.collection::<BillingWallet>(WALLETS)
        .find_one(doc! {"owner_id":owner})
        .await?
        .filter(super::wallet_ready)
        .ok_or_else(|| AppError::Conflict("Wallet is unavailable".into()))
}

pub(crate) fn unencumbered(wallet: &BillingWallet) -> bool {
    wallet.active_topup_expiry.is_none()
        && wallet.active_wallet_transfer.is_none()
        && wallet.pending_topup_expiry_credits == Credits::ZERO
        && wallet.pending_transfer_out_credits == Credits::ZERO
}

fn require_no_payment_review(wallet: &BillingWallet) -> AppResult<()> {
    if wallet
        .stripe_enrollment
        .as_ref()
        .is_some_and(|enrollment| !enrollment.reversal_holds.is_empty())
    {
        return Err(AppError::WalletPaymentReview);
    }
    Ok(())
}

pub async fn submit(
    db: &Database,
    lago: &dyn LagoApi,
    actor: &str,
    input: TransferInput,
) -> AppResult<(BillingCreditTransfer, bool)> {
    submit_internal(db, lago, actor, input, None)
        .await?
        .ok_or_else(|| AppError::Internal("Manual transfer was not admitted".into()))
}

pub(in crate::services::billing) async fn submit_linked(
    db: &Database,
    lago: &dyn LagoApi,
    link: &crate::models::billing_funding_link::BillingFundingLink,
    amount: Credits,
) -> AppResult<Option<CreditTransferStatus>> {
    let input = TransferInput {
        destination_org_id: link.org_id.clone(),
        source_kind: CreditTransferSourceKind::Wallet,
        source_grant_id: None,
        amount,
        idempotency_key: Uuid::new_v4().to_string(),
        note: None,
    };
    Ok(
        submit_internal(db, lago, &link.donor_user_id, input, Some(link))
            .await?
            .map(|(row, _)| row.status),
    )
}

async fn submit_internal(
    db: &Database,
    lago: &dyn LagoApi,
    actor: &str,
    mut input: TransferInput,
    link: Option<&crate::models::billing_funding_link::BillingFundingLink>,
) -> AppResult<Option<(BillingCreditTransfer, bool)>> {
    super::super::exact_migration::require_ready(db).await?;
    let durable = transaction_service::durable_database(db);
    let db = &durable;
    if !supported(Some(lago)) {
        return Err(AppError::CreditTransferUnsupported(
            "A compatible atomic provider is required".into(),
        ));
    }
    validate_input(&mut input)?;
    if input.source_kind != CreditTransferSourceKind::Wallet || input.amount.pico() % STEP != 0 {
        return Err(AppError::ValidationError(
            "Wallet transfers require cent-aligned credits".into(),
        ));
    }
    let candidate = new_transfer(actor, &input, Utc::now());
    let transfers = db.collection::<BillingCreditTransfer>(TRANSFERS);
    if let Some(existing) = transfers.find_one(doc! {"_id":&candidate.id}).await? {
        if existing.request_fingerprint != candidate.request_fingerprint {
            return Err(AppError::Conflict(
                "Idempotency key was used for different transfer settings".into(),
            ));
        }
        return Ok(Some((existing, true)));
    }
    let source = load_wallet(db, actor).await?;
    require_no_payment_review(&source)?;
    let destination = load_wallet(db, &candidate.destination_owner_id).await?;
    for wallet in [&source, &destination] {
        super::super::reservation::finish_wallet_settlement(db, &wallet.id, &wallet.owner_id)
            .await?;
    }
    let source = load_wallet(db, actor).await?;
    require_no_payment_review(&source)?;
    let destination = load_wallet(db, &candidate.destination_owner_id).await?;
    if !unencumbered(&source)
        || !unencumbered(&destination)
        || source.available_credits()? < candidate.amount
    {
        return Err(AppError::Conflict(
            "A wallet is busy or has insufficient available credits".into(),
        ));
    }
    let now = Utc::now();
    if !lago
        .wallet_transfer_eligible(destination.lago_wallet_id.as_deref().unwrap())
        .await?
    {
        return Err(AppError::CreditTransferUnsupported(
            "Organization wallet cannot receive purchased transfers".into(),
        ));
    }
    let lots = select_lots(lago, &source, now, candidate.amount).await?;
    let provider_input = WalletTransferInput {
        operation_id: candidate.id.clone(),
        source_wallet_id: source.lago_wallet_id.clone().unwrap(),
        destination_wallet_id: destination.lago_wallet_id.clone().unwrap(),
        amount_credits: candidate.amount,
        currency: "USD".into(),
        rate_amount: "1".into(),
        source_lot_allocations: lots,
    };
    let mut candidate = candidate;
    if let Some(link) = link {
        candidate.trigger_kind = CreditTransferTriggerKind::LinkedAuto;
        candidate.funding_link_id = Some(link.id.clone());
        candidate.funding_link_revision = Some(link.revision);
    }
    candidate.provider_input = Some(
        serde_json::to_string(&provider_input)
            .map_err(|_| AppError::Internal("Could not freeze provider input".into()))?,
    );
    candidate.processing_token = Some(Uuid::new_v4().to_string());
    candidate.lease_until = Some(now + Duration::seconds(LEASE_SECONDS));
    candidate.status = CreditTransferStatus::SourceHeld;
    let context = (candidate, source, destination);
    let admitted = transaction_service::run_db_only(db,&context, |session,context| {
        let db=db.clone();
        Box::pin(async move {
            let (candidate,source,destination)=context;
            let transfers=db.collection::<BillingCreditTransfer>(TRANSFERS);
            if let Some(existing)=transfers.find_one(doc! {"_id":&candidate.id}).session(&mut *session).await? {
                if existing.request_fingerprint != candidate.request_fingerprint {
                    return Err(AppError::Conflict("Idempotency key was used for different transfer settings".into()));
                }
                return Ok(Some((existing,true)));
            }
            fence_authority(&db,session,&candidate.source_owner_id,&candidate.destination_owner_id,false).await?;
            let mut candidate = candidate.clone();
            if candidate.funding_link_id.is_some()
                && !super::super::funding_links::reserve_wallet_link_in_session(&db,session,&mut candidate).await? {
                return Ok(None);
            }
            for (wallet,outgoing) in [(source,true),(destination,false)] {
                let mut filter=doc! {"_id":&wallet.id,"owner_id":&wallet.owner_id,
                    "active_topup_expiry":null,"active_wallet_transfer":null,"active_settlement":null,
                    "lago_wallet_id":&wallet.lago_wallet_id,"lago_subscription_id":&wallet.lago_subscription_id,
                    "suspended":{"$ne":true},"collection_state":{"$ne":"suspended"},
                    "pending_transfer_out_credits":{"$in":[null,Credits::ZERO]},
                    "pending_topup_expiry_credits":{"$in":[null,Credits::ZERO]}};
                if outgoing {
                    filter.extend(doc! {"stripe_enrollment.reversal_holds.0":{"$exists":false},
                        "balance_credits":wallet.balance_credits,"reserved_credits":wallet.reserved_credits,
                        "balance_synced_at":bson::DateTime::from_chrono(wallet.balance_synced_at),
                        "pending_lago_debits":wallet.pending_lago_debits,
                        "$expr":{"$eq":[{"$ifNull":["$snapshot_generation",0_i64]},wallet.snapshot_generation]}});
                }
                let lock=WalletTransferLock {
                    transfer_id:candidate.id.clone(),amount:candidate.amount,created_at:candidate.created_at,
                };
                let mut set=doc! {"active_wallet_transfer":bson::to_bson(&lock).map_err(|_|AppError::Internal("Wallet lock encoding failed".into()))?};
                if outgoing { set.insert("pending_transfer_out_credits",candidate.amount); }
                let result=db.collection::<Document>(WALLETS).update_one(filter, doc! {"$set":set})
                    .session(&mut *session).await?;
                if result.matched_count != 1 {return Err(AppError::Conflict("Wallet changed during transfer preparation; retry".into()));}
            }
            transfers.insert_one(&candidate).session(&mut *session).await?;
            Ok(Some((candidate,false)))
        })
    }).await?;
    let Some((row, reused)) = admitted else {
        return Ok(None);
    };
    if reused {
        return Ok(Some((row, true)));
    }
    drive(db, lago, row).await.map(|row| Some((row, false)))
}

fn validate_receipt(input: &WalletTransferInput, receipt: &WalletTransferReceipt) -> AppResult<()> {
    let invalid = || {
        AppError::Conflict("Provider transfer receipt does not match the immutable request".into())
    };
    if !receipt
        .operation_id
        .eq_ignore_ascii_case(&input.operation_id)
        || receipt.status != "committed"
        || !receipt
            .source_wallet_id
            .eq_ignore_ascii_case(&input.source_wallet_id)
        || !receipt
            .destination_wallet_id
            .eq_ignore_ascii_case(&input.destination_wallet_id)
        || receipt.currency != input.currency
        || receipt.rate_amount != input.rate_amount
        || receipt.amount_credits != input.amount_credits
        || receipt.lago_id.is_empty()
        || receipt.source_transaction_id.is_empty()
        || receipt.allocated_lots.len() != input.source_lot_allocations.len()
    {
        return Err(invalid());
    }
    let mut destinations = std::collections::HashSet::new();
    let mut sources = std::collections::HashSet::new();
    for lot in &receipt.allocated_lots {
        if !destinations.insert(lot.destination_transaction_id.to_ascii_lowercase())
            || !sources.insert(lot.source_transaction_id.to_ascii_lowercase())
            || lot.amount_credits <= Credits::ZERO
            || lot.destination_transaction_id.is_empty()
            || !input.source_lot_allocations.iter().any(|source| {
                source
                    .source_transaction_id
                    .eq_ignore_ascii_case(&lot.source_transaction_id)
                    && source.amount_credits == lot.amount_credits
            })
        {
            return Err(invalid());
        }
    }
    if Credits::checked_sum(receipt.allocated_lots.iter().map(|lot| lot.amount_credits))?
        != input.amount_credits
    {
        return Err(invalid());
    }
    Ok(())
}

async fn update_held(
    db: &Database,
    row: &BillingCreditTransfer,
    set: Document,
) -> AppResult<BillingCreditTransfer> {
    db.collection::<BillingCreditTransfer>(TRANSFERS)
        .find_one_and_update(
            doc! {"_id":&row.id,"status":"source_held","processing_token":&row.processing_token},
            doc! {"$set":set},
        )
        .return_document(ReturnDocument::After)
        .await?
        .ok_or_else(|| AppError::Conflict("Transfer recovery lease changed".into()))
}

async fn defer(db: &Database, row: &BillingCreditTransfer) -> AppResult<BillingCreditTransfer> {
    db.collection::<BillingCreditTransfer>(TRANSFERS)
        .find_one_and_update(
            doc! {"_id":&row.id,"processing_token":&row.processing_token,"status":{"$in":["source_held","provider_committed"]}},
            doc! {"$set":{"lease_until":bson::DateTime::from_chrono(Utc::now()+Duration::seconds(RETRY_SECONDS))}},
        ).return_document(ReturnDocument::After).await?
        .ok_or_else(|| AppError::Conflict("Transfer recovery lease changed".into()))
}

async fn drive(
    db: &Database,
    lago: &dyn LagoApi,
    mut row: BillingCreditTransfer,
) -> AppResult<BillingCreditTransfer> {
    if row.status == CreditTransferStatus::SourceHeld {
        let input: WalletTransferInput =
            serde_json::from_str(row.provider_input.as_deref().unwrap_or("")).map_err(|_| {
                AppError::Internal("Missing immutable provider transfer input".into())
            })?;
        let receipt = match lago.wallet_transfer_receipt(&row.id).await {
            Ok(Some(receipt)) => Ok(receipt),
            Ok(None) => lago.create_wallet_transfer(&input).await,
            Err(error) => Err(error),
        };
        let receipt=match receipt {
            Ok(receipt)=>receipt,
            Err(AppError::ValidationError(_))=> {
                return match finish(db,row.clone(),false).await {
                    Ok(failed)=>Ok(failed),
                    Err(error)=>{
                        tracing::warn!(transfer_id=%row.id,%error,"Rejected provider transfer awaits local release");
                        defer(db,&row).await
                    }
                };
            },
            Err(AppError::Conflict(_))=>return update_held(db,&row,doc! {"status":"manual_review_required","failure_code":"provider_receipt_conflict","updated_at":bson::DateTime::now()}).await,
            Err(_)=>return defer(db,&row).await,
        };
        if validate_receipt(&input, &receipt).is_err() {
            return update_held(db,&row,doc! {"status":"manual_review_required","failure_code":"provider_receipt_conflict","updated_at":bson::DateTime::now()}).await;
        }
        row=update_held(db,&row,doc! {"status":"provider_committed","updated_at":bson::DateTime::now(),
            "provider_receipt":serde_json::to_string(&receipt).map_err(|_|AppError::Internal("Provider receipt encoding failed".into()))?}).await?;
    }
    if row.status == CreditTransferStatus::ProviderCommitted {
        match finish(db, row.clone(), true).await {
            Ok(completed) => Ok(completed),
            Err(error) => {
                tracing::warn!(transfer_id=%row.id,%error,"Committed provider transfer awaits local accounting");
                defer(db, &row).await
            }
        }
    } else {
        Ok(row)
    }
}

async fn finish(
    db: &Database,
    row: BillingCreditTransfer,
    committed: bool,
) -> AppResult<BillingCreditTransfer> {
    for attempt in 0..4 {
        for owner in [&row.source_owner_id, &row.destination_owner_id] {
            if let Some(wallet) = db
                .collection::<BillingWallet>(WALLETS)
                .find_one(doc! {"owner_id":owner})
                .await?
            {
                super::super::reservation::finish_wallet_settlement(db, &wallet.id, owner).await?;
            }
        }
        let result = run_ledger_transaction(db,&row, |session,row| {
        let db=db.clone();
        Box::pin(async move {
            let transfers=db.collection::<BillingCreditTransfer>(TRANSFERS);
            let live=transfers.find_one(doc! {"_id":&row.id}).session(&mut *session).await?
                .ok_or_else(||AppError::Internal("Transfer receipt disappeared".into()))?;
            if matches!(live.status,CreditTransferStatus::Completed|CreditTransferStatus::Failed) {return Ok(live);}
            if live.processing_token!=row.processing_token || live.status!=row.status {
                return Err(AppError::Conflict("Transfer recovery lease changed".into()));
            }
            let now=Utc::now();
            for (owner,outgoing) in [(&row.source_owner_id,true),(&row.destination_owner_id,false)] {
                let wallets=db.collection::<BillingWallet>(WALLETS);
                let wallet=wallets.find_one(doc! {"owner_id":owner,"active_wallet_transfer.transfer_id":&row.id})
                    .session(&mut *session).await?.ok_or_else(||AppError::Internal("Transfer wallet lock disappeared".into()))?;
                // Other usage remains permitted only against the available
                // amount. Its existing journal lock must finish before this
                // operation can append its own account movement.
                let raw=db.collection::<Document>(WALLETS).find_one(doc! {"_id":&wallet.id,"active_settlement":null})
                    .session(&mut *session).await?;
                if raw.is_none() {return Err(AppError::Conflict("Wallet usage settlement is still completing".into()));}
                let balance=if committed {
                    if outgoing {wallet.balance_credits.checked_sub(row.amount)?} else {wallet.balance_credits.checked_add(row.amount)?}
                } else {wallet.balance_credits};
                wallets.update_one(doc! {"_id":&wallet.id,"active_wallet_transfer.transfer_id":&row.id},
                    doc! {"$set":{"balance_credits":balance,"pending_transfer_out_credits":Credits::ZERO,"balance_synced_at":bson::DateTime::from_chrono(now.max(wallet.balance_synced_at+Duration::milliseconds(1))),"updated_at":bson::DateTime::from_chrono(now)},
                        "$unset":{"active_wallet_transfer":"","cma_wallet_pair":""},"$inc":{"snapshot_generation":1_i64}}).session(&mut *session).await?;
                db.collection::<Document>("billing_wallet_refresh_requests").update_one(doc! {"_id":&wallet.id},
                    doc! {"$set":{"requested_at":bson::DateTime::from_chrono(now),"token":Uuid::new_v4().to_string()}})
                    .upsert(true).session(&mut *session).await?;
            }
            if committed {
                let receipt:WalletTransferReceipt=serde_json::from_str(row.provider_receipt.as_deref().unwrap_or(""))
                    .map_err(|_|AppError::Internal("Missing immutable provider receipt".into()))?;
                super::super::ledger::append_in_session(&db,session,super::super::ledger::exact_entry(
                    &row.destination_owner_id,&row.id,"credit_transfer_wallet",format!("credit-transfer:{}:wallet",row.id),
                    super::super::ledger::transfer(format!("wallet:{}",row.destination_owner_id),
                        format!("wallet:{}",row.source_owner_id),row.amount),None)).await?;
                for lot in receipt.allocated_lots {
                    let topups=db.collection::<Document>(crate::models::billing_topup_session::COLLECTION_NAME);
                    let mut matching=topups.find(doc! {"owner_id":&row.source_owner_id,"lago_wallet_transaction_id":&lot.source_transaction_id})
                        .session(&mut *session).await?;
                    let sessions: Vec<Document> = matching.stream(&mut *session).try_collect().await?;
                    for topup in sessions {
                        let previous = match topup.get("transferred_out_credits") {
                            None | Some(bson::Bson::Null) => Credits::ZERO,
                            Some(value) => Credits::from_bson(value.clone(),1_000_000_000_000)?,
                        };
                        let total=previous.checked_add(lot.amount_credits)?;
                        topups.update_one(doc! {"_id":topup.get_str("_id").map_err(|_|AppError::Internal("Top-up history ID is missing".into()))?},doc! {"$set":{"transferred_out_credits":total,"updated_at":bson::DateTime::from_chrono(now)}})
                            .session(&mut *session).await?;
                    }
                    let id=Uuid::new_v5(&Uuid::NAMESPACE_OID,format!("transferred-purchase-lot:{}:{}",row.id,lot.destination_transaction_id).as_bytes()).to_string();
                    db.collection::<BillingTransferredPurchaseLot>(PURCHASE_LOTS).insert_one(BillingTransferredPurchaseLot {
                        id,transfer_id:row.id.clone(),owner_id:row.destination_owner_id.clone(),
                        source_owner_id:row.source_owner_id.clone(),source_lago_purchase_txn_id:lot.source_transaction_id,
                        dest_lago_txn_id:lot.destination_transaction_id,lago_wallet_id:receipt.destination_wallet_id.clone(),
                        original_settled_at:lot.original_settled_at,expires_at:lot.original_settled_at+Duration::days(365),
                        amount:lot.amount_credits,expired_credits:Credits::ZERO,expiry_void_transaction_id:None,
                        credits_expired_at:None,expiry_blocked_reason:None,expiry_blocked_at:None,created_at:now,
                    }).session(&mut *session).await?;
                }
            }
            if live.funding_link_id.is_some() {
                super::super::funding_links::finish_wallet_link_in_session(&db,session,&live,committed).await?;
            }
            let mut completed=live;
            completed.status=if committed {CreditTransferStatus::Completed} else {CreditTransferStatus::Failed};
            completed.completed_at=Some(now);
            completed.updated_at=now;
            if !committed {completed.failure_code=Some("provider_transfer_rejected".into());}
            transfers.replace_one(doc! {"_id":&completed.id},&completed).session(&mut *session).await?;
            Ok(completed)
        })
        }).await;
        match result {
            Err(AppError::Conflict(ref message))
                if message == "Wallet usage settlement is still completing" && attempt < 3 =>
            {
                continue;
            }
            other => return other,
        }
    }
    unreachable!()
}

pub async fn recover(db: &Database, lago: &dyn LagoApi, now: DateTime<Utc>) -> AppResult<()> {
    super::super::exact_migration::require_ready(db).await?;
    let durable = transaction_service::durable_database(db);
    let db = &durable;
    let collection = db.collection::<BillingCreditTransfer>(TRANSFERS);
    let mut cursor=collection.find(doc! {"status":{"$in":["source_held","provider_committed"]},"lease_until":{"$lte":bson::DateTime::from_chrono(now)}})
        .sort(doc! {"lease_until":1}).limit(50).await?;
    while let Some(row) = cursor.try_next().await? {
        if !super::super::reconcile::continue_reconcile() {
            break;
        }
        let Some(_claim) = crate::services::shutdown::process().background() else {
            break;
        };
        let claimed=collection.find_one_and_update(doc! {"_id":&row.id,"processing_token":&row.processing_token,
            "lease_until":{"$lte":bson::DateTime::from_chrono(now)}},
            doc! {"$set":{"processing_token":Uuid::new_v4().to_string(),"lease_until":bson::DateTime::from_chrono(now+Duration::seconds(LEASE_SECONDS))},
                "$inc":{"recovery_attempts":1}}).return_document(ReturnDocument::After).await?;
        if let Some(claimed) = claimed
            && let Err(error) = drive(db, lago, claimed).await
        {
            tracing::warn!(transfer_id=%row.id,%error,"Credit transfer recovery deferred");
        }
    }
    Ok(())
}
