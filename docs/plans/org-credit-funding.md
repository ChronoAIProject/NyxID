# Organization Credit Funding: Personal-to-Org Transfers & Linked Replenishment

- **Status:** Implementation contract for organization credit funding and the pinned atomic provider overlay. See [provider constraints](org-credit-funding-provider-contract.md).
- **Scope:** Local implementation, local pinned Lago v1.50.0 (`32efd35931cca340050c2623d811b14e75d78de9`) extension + Rails/PostgreSQL integration tests, NyxID replica-set/UI/CLI tests, and financial recovery verification. No production data/credits/access mutations, no production provider deployment, no merge, no ruleset changes.

---

## 1. Executive Summary, Resolved Feedback & Documented Product Assumptions

This plan specifies two related capabilities for funding an organization in NyxID:

1. **One-time Personal → Organization credit transfers** offered inside Organization **Add credits** (alongside existing hosted Stripe/Lago checkout) and via a dedicated **Contribute credits** entry point for non-admin organization members.
2. **Optional linked personal replenishment** tying an organization to one consenting person's personal credits via bounded, two-sided-consented, revocable, threshold-driven automatic transfers that reuse the exact same transfer, accounting, and recovery engine.

### 1.1 Provider and accounting requirements

1. **Pinned Lago v1.50.0 inspection incorporated (`org-credit-funding-provider-contract.md`, commit `32efd35931cca340050c2623d811b14e75d78de9`):** Upstream Lago v1.50.0 exposes no atomic cross-wallet transfer, no replay/idempotency key or unique `name` constraint, no public source purchase-lot selector, and no invoice-free `paid_credits` operation.
2. **Two-effect `voided_credits` + `granted_credits` saga & name-lookup recovery REMOVED and PROHIBITED:** A nonunique `name` plus a local lease cannot prevent an earlier timed-out provider request from committing after a recovery lookup, creating a double-debit/double-credit hazard; `granted_credits` also corrupts classification, consumption priority, and purchase provenance.
3. **Implementation correctness separated from production enablement:** A live invoice/tax checklist or default-off flag does not cure an unsafe provider protocol. Unpatched Lago fails closed (`13600 CreditTransferUnsupported`, HTTP `501 Not Implemented`), while the full atomic extension and NyxID integration must be implemented and integration-tested locally.
4. **Versioned atomic provider extension (`wallet-transfer-v1`) + replay-safe lot-targeted expiry + local deliverable required:** Specify and build a local pinned Lago v1.50.0 (`32efd359`) extension + real Rails/PostgreSQL integration tests covering BOTH (a) atomic cross-wallet transfer (`POST/GET /api/v1/wallet_transfers`: unique `(organization_id, operation_id)` replay key, immutable canonical request/receipt, both `Customers::LockService` prepaid-credit advisory locks in stable ID order + locked active traceable wallets, matching currency/rate + exact `decimal(30,5)` and integer-cents compatibility, explicit `TrackConsumptionService` settled purchase-lot allocation, destination settled `purchased` fragments retaining `original_settled_at` without `BillPaidCreditJob`/payment and without incrementing usage-consumption counters, post-commit refresh/webhooks) AND (b) replay-safe explicit lot-targeted purchased expiry (`POST/GET /api/v1/wallet_expirations`: unique `(organization_id, operation_id)`, `Customers::LockService` lock, specific-inbound `VoidService`/`TrackConsumptionService` depletion of named `purchased` lots so mixed wallets with provider-`granted` credits never mis-consume granted lots; **no generic-void fallback is permitted for transferred purchased expiry**), alongside NyxID's hold/fence, lock-serialized receipt recovery, balanced `AccountingV2` journal, and lot-targeted expiry integration (§5.3–§5.4). Production provider deployment remains unauthorized.
5. **Exact auth & error contracts matched to codebase:** Auth calls `crate::mw::auth::require_first_party_human(&auth_user)` (`backend/src/mw/auth.rs:5354`) plus live active `UserType::Person` verification and transactional `org_membership_authority::fence_live_member` — **never** infer first-party human authority from `mfa_enabled`. All HTTP statuses and numeric codes strictly match `nyxid-core/src/errors/mod.rs` (e.g. `BadRequest` = `1000`, `ValidationError` = `1008`, `InsufficientCredits` = `11300`/`402`, `SecurityReadinessUnavailable` = `12900`/`503`, `CreditTransferUnsupported` = `13600`/`501`).
6. **Consumed parent-grant reclaim & capped-grant ceiling rebasing fixed:** `request_reclaim_tree` fences and cascades reclaim even after a parent grant's full remainder is transferred (`status = Consumed`) on both `request_revoke_grant` and `revoke_grant_immediate`; child grants clear `schedule_origin = None`; capped grants rebase each transferred service limit to `new_limit = min(rule_available(rule), transfer_amount)` with `consumed = 0, reserved = 0` (retaining `limit = 0` for exhausted caps; rejecting `realizable == 0`).
7. **Issuer recipient-policy compatibility finalized (`allow_org_transfer: bool`, legacy default `false`):** Existing personal, org-member, and group benefits are NEVER silently widened. Authoring `allow_org_transfer: true` on one-shot grants (`POST /api/v1/admin/credits/{grants,allocations}`) or recurring schedules (`POST/PATCH /api/v1/admin/credits/{schedules,allocations/schedules}`) requires `billing:org-credit-funding-v1` serving readiness and is restricted to `BillingTargetKind::SelectedUsers` (individually selected personal `UserType::Person` recipients; `OrgMembers`, `Groups`, and `AllUsers` remain strictly non-transferable per-seat personal benefits). Schedules freeze `allow_org_transfer` per materialized period; transferred child grants always set `allow_org_transfer = false`.
8. **Exact `Credits` money bound (`10^34 - 1` picocredits) respected:** `Credits::MAX_PICO` (`nyxid-core/src/models/credits.rs:12`) is `9_999_999_999_999_999_999_999_999_999_999_999` (`10^34 - 1`, 34 Decimal128 digits), so multiplying two `Credits` values overflows `i128`/`u128`. v1 retains **full-remainder-only** transfer for capped grants (`!service_limits.is_empty()`), rebasing ceilings via checked subtraction/min with zero multiplication, plus extreme-value and zero-ceiling tests.
9. **Default-off rollout + serving-fleet old-writer drain preserved:** `experimental:org-credit-funding` defaults `false`, `LAGO_WALLET_TRANSFER_CAPABILITY=v1` (`AppConfig::lago_wallet_transfer_v1`) defaults `false`, `allow_org_transfer` defaults `false`, and `security_readiness_service::require_serving(db, "billing:org-credit-funding-v1")` blocks activation and `allow_org_transfer: true` authoring until all pre-feature writers are drained.

### 1.2 Documented Product Assumptions (Locked)

| Decision | Locked Contract | Rationale |
| --- | --- | --- |
| **Direction** | **Personal → Organization only.** | Never silently infer reverse org-to-person spending authority. |
| **Transferable classes** | **Distinct classes, never cross-converted:** (a) issuer-opted-in **`CreditGrant` (`grant`, `allow_org_transfer == true`, `SelectedUsers` personal target)**; (b) purchased **`BillingWallet` (`wallet`)** exclusively via verified atomic **`wallet-transfer-v1`** provider capability (`LAGO_WALLET_TRANSFER_CAPABILITY=v1`, default `false`). **Allowances and overdraft capacity are never transferable.** | Preserves provenance, expiry, scope/ceilings, reclaim authority, and usage tax semantics. Paid-to-grant conversion evades Lago usage tax and is prohibited. |
| **One-time manual transfer roles** | Active **Org Admin** or **Org Member** (`role.can_proxy()`) contributing their **own** personal credits from a first-party human session. **Viewers** and **non-members (including Platform Admins without org membership)** are excluded. | Allows active members to contribute personal credits while preserving strict Org Admin isolation over org balances, invoices, usage, and wallet management. |
| **Linked replenishment authority** | **Two-sided explicit consent (`PendingOrgApproval → Active`), multiple pending donor offers, at most one live link per donor/org pair and one accepted (`active | paused`) link per org:** (1) Live `Member` or `Admin` offers their own bounded funds with mandatory `total_limit` (`consent_revision = 1`); (2) Live Org `Admin` attaches matching exact `expected_consent_revision`. If donor is a live Org `Admin`, `attach_now: true` records both consents atomically in one transaction. **Only donor can edit financial/policy terms, and EVERY cap/policy edit increments `consent_revision` and invalidates prior org acceptance** (`Active`/`Paused` → `PendingOrgApproval`, clearing `org_approved_at`/`org_approved_by`, unless donor is a live Org `Admin` passing `attach_now: true`). Donor can disconnect (`Revoked`) at **any** time, even after losing org membership. | Prevents unilateral debit of another user, prevents stale-term replenishment after policy edits, and guarantees former members can always revoke retained links. |
| **Lifecycle revocation** | Donor removal (`revoke_membership`), demotion to non-proxy (`Viewer`) or demotion of a self-approved `Admin` donor (`update_membership`), donor account disable or deletion (`fence_person_authority_loss`), or org deletion immediately revokes active/paused/pending links transactionally. | Fails closed on authority loss while preserving recovery for any already-accepted in-flight transfer. |
| **Re-transferability & irreversibility** | **One-hop only** (`Person → Org`, `allow_org_transfer = false` on children). Completed transfers belong permanently to the organization; leaving the org or revoking a link never refunds completed transfers. | Guarantees O(1) reclaim lineage depth and clean financial ownership. |
| **Execution payer isolation** | **`BillingOwnerResolver` and `ExecutionLane::OrgChannelGuest` are completely unchanged.** | Linked funding moves credits *into* the org via recorded transfers; request admission/settlement never reads donor balances or substitutes the donor as payer. |

---

## 2. Verified Current-State Baseline

- **Wallet model & availability:** `nyxid-core/src/models/billing_wallet.rs` (`available_credits` = `balance_credits - reserved_credits - pending_lago_debits - pending_topup_expiry_credits`; `active_topup_expiry`).
- **Provider balance sync:** `backend/src/services/billing/webhook.rs` (`provider_effective_balance` = Lago `wallet_balance_exact` − Lago `current_usage`; `apply_provider_snapshot` defers via `billing_wallet_refresh_requests` 1-second worker when `active_settlement` or `active_topup_expiry` is present, journaling drift against `external:lago`).
- **Lago client & pinned v1.50.0 reality:** `backend/src/services/billing/lago_client.rs` (`ensure_wallet` provisions `rate_amount: "1"` → 1 credit = 1 USD = 100 cents; `create_wallet_topup` sets `paid_credits` + `invoice_requires_successful_payment: true`). Per pinned Lago API v1.50.0 inspection (`docs/plans/org-credit-funding-provider-contract.md`, commit `32efd35931cca340050c2623d811b14e75d78de9`): `wallet_transactions` has no cross-wallet transfer, no replay/idempotency key or unique `name`, and no source purchase-lot selector; `paid_credits` enqueues `BillPaidCreditJob`; `granted_credits` retains granted classification and takes consumption priority ahead of purchased funds; credit columns use `decimal(30,5)` while remaining monetary amounts use integer cents.
- **Purchased-credit expiry:** `backend/src/services/billing/topup_expiry.rs` (`PURCHASED_CREDIT_LIFETIME_DAYS = 365`, FIFO over `is_settled_purchase`, protects `pending_lago_debits + reserved_credits`).
- **Grants, ceilings & schedules:** `nyxid-core/src/models/{credit_grant,credit_service_limit,credit_schedule,credit_schedule_period}.rs`, `backend/src/services/billing/{grants,service_limits,schedules,summaries}.rs`.
- **Ledger & account checkpoints:** `nyxid-core/src/models/billing_ledger.rs`, `backend/src/services/billing/{ledger,account_reconciliation}.rs`, `backend/src/services/admin_usage_service/free_grants.rs` (`AccountingV2` balanced debit/credit postings; `Debit` increases `wallet:*`/`grant:*` asset balances, `Credit` decreases them; `free_grants` counts only `grant_issued` and `grant_consumed`).
- **Auth, errors & transactional authority fencing:** `backend/src/mw/auth.rs` (`require_first_party_human` at line 5354, `delegated_read_denied_path` blocks `/api/v1/billing/*`); `nyxid-core/src/errors/mod.rs` (highest reserved block `13300–13302`); `backend/src/services/org_membership_authority.rs` (`fence_org`, `fence_live_member`, `fence_person_authority_loss`, `ensure_other_admin`, `finish`); `backend/src/services/{org_service,admin_user_service,personal_erasure_service}.rs`.
- **UI & CLI:** `frontend/src/pages/{billing,org-detail}.tsx`, `frontend/src/components/billing/{billing-wallet-card,available-benefits,billing-topup-history}.tsx`, `frontend/src/components/assistant/assistant-account-panel.tsx`, `cli/src/cli.rs`, `cli/src/cli/billing.rs`, `cli/src/commands/billing.rs`.

---

## 3. Data Models, Collections & Indexes

All new MongoDB models obey root `AGENTS.md` §1: never use `#[serde(skip_serializing)]` on persisted fields; use `bson::serde_helpers::chrono_datetime_as_bson_datetime` / `crate::models::bson_datetime::optional` for `DateTime<Utc>`; use `crate::models::credits::whole` and `crate::models::credits::whole::optional` (unit-free Decimal128 credits; `Credits::MAX_PICO = 10^34 - 1`); UUID strings in `_id`.

### 3.1 New Collection: `billing_credit_transfers`

File: `nyxid-core/src/models/billing_credit_transfer.rs`, `COLLECTION_NAME = "billing_credit_transfers"`.

```rust
pub enum CreditTransferTriggerKind { Manual, LinkedAuto } // snake_case
pub enum CreditTransferSourceKind { Grant, Wallet }       // snake_case
pub enum CreditTransferStatus {
    Pending,              // Durable intent created; no hold or provider effect yet
    SourceHeld,           // Wallet only: source hold + dual wallet locks + explicit source lot selection committed
    ProviderCommitted,    // Wallet only: immutable wallet-transfer-v1 receipt confirmed
    Completed,            // Terminal: balanced AccountingV2 ledger + checkpoints + local state committed
    Failed,               // Terminal: definitively failed prior to any committed provider effect (locks released)
    ManualReviewRequired, // Non-retriable provider anomaly after ambiguous send; locks retained & surfaced in Integrity
}
```

Fields on `BillingCreditTransfer`:
- `id: String` (`_id`):
  - Manual: deterministic UUID v5 (`Uuid::NAMESPACE_OID`, `"billing-credit-transfer:{actor}:{idempotency_key}"`).
  - Linked auto: UUID v4 (serialized by `billing_funding_links.active_replenishment_transfer_id`).
- `idempotency_key: String` (`8..=128` ASCII `[A-Za-z0-9-_:.]`; for auto transfers `"auto:{link_id}:{revision}:{transfer_id}"`)
- `request_fingerprint: String` (hex SHA-256 of canonical JSON `[actor, destination_org_id, source_kind, source_grant_id, amount.to_string(), note]`)
- `trigger_kind: CreditTransferTriggerKind`
- `funding_link_id: Option<String>`, `funding_link_revision: Option<i64>`
- `funding_link_period_start: Option<DateTime<Utc>>` (freezes the UTC period window claimed on the link so completions crossing midnight/month-end never corrupt the next period's counters)
- `actor_user_id: String`, `source_owner_id: String` (`Person`), `destination_owner_id: String` (`Org`)
- `source_kind: CreditTransferSourceKind`
- `source_grant_id: Option<String>`, `destination_grant_id: Option<String>` (deterministic UUID v5 `"credit-transfer-grant:{transfer_id}"`)
- `amount: Credits`, `status: CreditTransferStatus`
- Wallet-transfer recovery & provider-receipt fields (serde-defaulted so grant rows stay compact):
  - `processing_token: Option<String>`, `lease_until: Option<DateTime<Utc>>`, `recovery_attempts: i32`
  - `source_lago_wallet_id: Option<String>`, `destination_lago_wallet_id: Option<String>`
  - `provider_operation_id: Option<String>` (UUID = `id`)
  - `provider_transfer_id: Option<String>`, `provider_source_txn_id: Option<String>`, `provider_dest_txn_ids: Vec<String>`
  - `provider_currency: Option<String>`, `provider_rate_amount: Option<String>`
  - `provider_source_balance_after: Option<Credits>`, `provider_dest_balance_after: Option<Credits>`
  - `selected_source_lots: Vec<SelectedSourceLot>` (`source_lago_purchase_txn_id`, `source_topup_session_id`, `original_settled_at`, `amount`)
  - `transferred_lots: Vec<TransferredPurchaseLotSlice>` (`dest_lago_txn_id`, `source_lago_purchase_txn_id`, `source_topup_session_id`, `original_settled_at`, `expires_at`, `amount`)
- Grant metadata snapshot: `grant_expires_at: Option<DateTime<Utc>>`, `grant_scope: Option<BillingServiceScope>`, `grant_has_service_limits: bool`
- `note: Option<String>` (trimmed, max 280 chars)
- `failure_code: Option<String>`, `failure_message: Option<String>`
- `created_at: DateTime<Utc>`, `updated_at: DateTime<Utc>`, `completed_at: Option<DateTime<Utc>>`

Indexes in `backend/src/db.rs`:
1. Unique `{ "actor_user_id": 1, "idempotency_key": 1 }` (`billing_credit_transfers_actor_idem_unique`)
2. `{ "source_owner_id": 1, "created_at": -1, "_id": -1 }` (`billing_credit_transfers_source_history`)
3. `{ "destination_owner_id": 1, "created_at": -1, "_id": -1 }` (`billing_credit_transfers_dest_history`)
4. `{ "status": 1, "lease_until": 1 }` (`billing_credit_transfers_recovery`)
5. Sparse `{ "funding_link_id": 1, "created_at": -1 }` (`billing_credit_transfers_link_history`)

### 3.2 New Collection: `billing_transferred_purchase_lots`

File: `nyxid-core/src/models/billing_transferred_purchase_lot.rs`, `COLLECTION_NAME = "billing_transferred_purchase_lots"`.

Tracks confirmed `wallet-transfer-v1` destination settled purchased fragments and their original 365-day expiry:
- `id: String` (`_id`, deterministic UUID v5 `"transferred-purchase-lot:{transfer_id}:{dest_lago_txn_id}"`)
- `transfer_id: String`, `owner_id: String` (dest org), `lago_wallet_id: String`, `dest_lago_txn_id: String`
- `source_owner_id: String`, `source_lago_purchase_txn_id: String`, `source_topup_session_id: Option<String>`
- `original_settled_at: DateTime<Utc>`, `expires_at: DateTime<Utc>` (`original_settled_at + 365 days`)
- `amount: Credits`, `expired_credits: Credits` (default `0`), `credits_expired_at: Option<DateTime<Utc>>`, `expiry_void_transaction_id: Option<String>`
- `created_at: DateTime<Utc>`, `updated_at: DateTime<Utc>`

Indexes in `backend/src/db.rs`:
1. `{ "owner_id": 1, "expires_at": 1, "_id": 1 }` (`billing_transferred_lots_owner_expiry`)
2. Unique `{ "dest_lago_txn_id": 1 }` (`billing_transferred_lots_dest_txn_unique`)
3. `{ "transfer_id": 1 }` (`billing_transferred_lots_transfer`)

### 3.3 New Collection: `billing_funding_links`

File: `nyxid-core/src/models/billing_funding_link.rs`, `COLLECTION_NAME = "billing_funding_links"`.

```rust
pub enum FundingLinkStatus {
    PendingOrgApproval, // Donor consented; awaiting live Org Admin attachment
    Active,             // Donor consented + Org Admin attached; eligible for auto-replenishment
    Paused,             // Temporarily paused without destroying history
    Revoked,            // Terminal disconnected state
}
pub enum FundingLinkPeriodKind { Daily, Weekly, Monthly }
```

Fields on `BillingFundingLink`:
- `id: String` (`_id`, UUID v4), `org_id: String`, `donor_user_id: String`
- `revision: i64` (monotonic CAS counter incremented on every mutation/status transition)
- `consent_revision: i64` (monotonic counter incremented whenever donor creates or edits financial terms; Org Admin attachment fences against `expected_consent_revision`)
- `status: FundingLinkStatus`
- `allowed_source_kinds: Vec<CreditTransferSourceKind>` (1–2 distinct values in priority order; `Wallet` rejected with `13600 CreditTransferUnsupported` unless provider supports `wallet-transfer-v1`)
- `threshold: Credits` (`0..=10_000_000`), `replenish_amount: Credits` (`> 0`, `<= 1_000_000`)
- `period_kind: Option<FundingLinkPeriodKind>`, `period_limit: Option<Credits>` (required iff `period_kind.is_some()`, `replenish_amount <= period_limit <= total_limit`)
- `total_limit: Credits` (**mandatory hard lifetime cap**, `replenish_amount <= total_limit <= 10_000_000`)
- `expires_at: Option<DateTime<Utc>>`, `cooldown_secs: i64` (`60..=86_400`, default `300`)
- `total_reserved: Credits`, `total_transferred: Credits`
- `current_period_start: Option<DateTime<Utc>>`, `current_period_reserved: Credits`, `current_period_transferred: Credits`
- `active_replenishment_transfer_id: Option<String>` (single-in-flight fence per link)
- `last_replenished_at: Option<DateTime<Utc>>`, `last_attempt_at: Option<DateTime<Utc>>`, `last_failure_code: Option<String>` (sanitized; never leaks donor balances)
- `consented_at: DateTime<Utc>`, `consented_by: String`
- `org_approved_at: Option<DateTime<Utc>>`, `org_approved_by: Option<String>`
- `revoked_at: Option<DateTime<Utc>>`, `revoked_by: Option<String>`, `revoked_reason: Option<String>`
- `created_at: DateTime<Utc>`, `updated_at: DateTime<Utc>`

Indexes in `backend/src/db.rs`:
1. Unique partial `{ "org_id": 1 }` for active/paused links and unique partial `{ "org_id": 1, "donor_user_id": 1 }` for pending/active/paused links. Multiple donors may offer funding, and an accepted sponsor must disconnect before another offer can be accepted.
2. `{ "org_id": 1, "created_at": -1 }` (`billing_funding_links_org_history`)
3. `{ "donor_user_id": 1, "status": 1, "updated_at": -1 }` (`billing_funding_links_donor_status`)
4. `{ "status": 1, "active_replenishment_transfer_id": 1, "last_attempt_at": 1 }` (`billing_funding_links_sweep`)

### 3.4 Additive Fields on Existing Models (Serde-Defaulted)

1. **`BillingWallet` (`nyxid-core/src/models/billing_wallet.rs`):**
   - `#[serde(default, with = "crate::models::credits::whole")] pub pending_transfer_out_credits: Credits`
     - **MUST** be subtracted in `available_credits()`, `available_with_overdraft_credits()`, `reservation.rs::try_reserve_prepaid` `$expr`, and added to `protected` in `topup_expiry.rs`.
   - `#[serde(default, skip_serializing_if = "Option::is_none")] #[schema(ignore)] pub active_wallet_transfer: Option<WalletTransferLock>` (`transfer_id`, `role: Source | Destination`, `amount`, `created_at`).
   - `PurchasedCreditExpiryItem`: add `#[serde(default, skip_serializing_if = "Option::is_none")] pub transferred_lot_id: Option<String>`.
2. **`BillingTopUpSession` (`nyxid-core/src/models/billing_topup_session.rs`):**
   - `#[serde(default, with = "crate::models::credits::whole")] pub transferred_out_credits: Credits`.
3. **`CreditGrant` (`nyxid-core/src/models/credit_grant.rs`):**
   - `#[serde(default)] pub allow_org_transfer: bool` (legacy default `false`; always `false` on org recipients and transferred child grants).
   - `#[serde(default, skip_serializing_if = "Option::is_none")] pub transfer_origin: Option<CreditGrantTransferOrigin>` (`transfer_id`, `source_grant_id`, `donor_user_id`, `transferred_at`).
   - `#[serde(default, with = "crate::models::credits::whole")] pub transferred_out: Credits`.
   - Sparse index `{ "transfer_origin.source_grant_id": 1 }` (`credit_grants_transfer_source`) in `db.rs`.
4. **`CreditSchedule` (`nyxid-core/src/models/credit_schedule.rs`) & `CreditSchedulePeriod` (`nyxid-core/src/models/credit_schedule_period.rs`):**
   - `#[serde(default)] pub allow_org_transfer: bool` (legacy default `false`; restricted to `BillingTargetKind::SelectedUsers` personal recipients on both create and update; frozen per materialized period; propagated to person grants in `schedules.rs::grants_for_recipients`; authoring `true` requires `billing:org-credit-funding-v1` readiness).

---

## 4. Authority, Privacy, Security & Error Contracts

### 4.1 First-Party Human Authentication (Exact Codebase Contract)
Every transfer and funding-link handler MUST call `crate::mw::auth::require_first_party_human(&auth_user)?` (`backend/src/mw/auth.rs:5354`, which verifies `matches!(auth_method, AuthMethod::Session | AuthMethod::AccessToken)` and `oauth_client_id.is_none() && api_key_id.is_none() && acting_client_id.is_none()`) AND load the live `User` row confirming `user_type == UserType::Person`, `is_active == true`, `!platform_personal_deleting`, and `!platform_personal_retirement_pending`. **Do NOT check or infer first-party human authority from `auth_user.mfa_enabled` (remove any `auth.mfa_enabled.is_none()` handler guard).**
- Server derives `actor_user_id` / `source_owner_id` / `donor_user_id` strictly from `auth_user.user_id` — request payloads never choose a donor.
- All endpoints stay under `/api/v1/billing/*`, which is already blocked by `mw::auth::delegated_read_denied_path`.

### 4.2 Transactional Authority Fencing (`org_membership_authority`)
HTTP preflight is advisory only. Every authority-dependent transaction — grant transfer commit, wallet transfer Phase 1 hold (`Pending → SourceHeld`), funding link create/edit/attach/pause/resume, and auto-replenishment execution/reservation — MUST run inside a majority MongoDB transaction calling:
1. `org_membership_authority::fence_live_member(db, donor_user_id, &mut session).await?` (verifies active non-org `Person`, not deleting/retiring, increments `membership_authority_revision`).
2. `org_membership_authority::fence_org(db, org_id, &mut session).await?` + verify org `User` has `user_type == Org && is_active == true`.
3. Live `org_memberships` read in session verifying `revoked_at: null` and required role (`role.can_proxy()` for manual transfers / member link creation / replenishment; `role.can_admin()` for Org Admin attach / self-attach / admin link listing).
4. Destination org `BillingWallet` read + authority fence (`funding_authority_revision` increment) confirming `!is_suspended() && lago_wallet_id.is_some() && lago_subscription_id.is_some()`. **Never auto-provision an org wallet during a transfer or link action.**

### 4.3 Rollout Gates (Default-Off & Old-Writer Drain)
All transfer and funding-link endpoints require:
- `security_readiness_service::require_serving(db, "billing:org-credit-funding-v1")` (automatic observed replica convergence and durable capability activation; all old writers must also be upgraded and drained)
- `exact_migration::require_ready(db)`
- Feature flag `experimental:org-credit-funding` (`default_enabled: false`) enabled for actor AND org
- Billing rollout enabled (`billing_rollout_enabled`) for both donor and destination org
- Wallet transfers additionally require `AppConfig::lago_wallet_transfer_v1` (`LAGO_WALLET_TRANSFER_CAPABILITY=v1`, **default `false`**).
- Authoring `allow_org_transfer: true` on `POST /api/v1/admin/credits/{grants,allocations}` or `POST/PATCH /api/v1/admin/credits/{schedules,allocations/schedules}` requires `security_readiness_service::require_serving(db, "billing:org-credit-funding-v1")` AND `target_kind == BillingTargetKind::SelectedUsers`.

### 4.4 Privacy Boundaries
- **Non-admin Org Members** NEVER access org `/billing/{wallet,usage,benefits,topups,invoices,bill}` or org-wide transfer history or org links. `GET /billing/transfers/sources` returns only `destination_ready: bool` and generic unready text; `GET /billing/transfers` with `destination_org_id` enforces `mine_only=true` for non-admin Members.
- **Non-donor Org Admins** viewing a link never see donor personal wallet balances, personal grants, or unrelated personal transfers. Link failure codes are strictly sanitized (`funding_source_insufficient_or_unavailable`, `donor_wallet_suspended`, `limit_reached`, `provider_unavailable`, `provider_wallet_transfer_unsupported`, `destination_unavailable`).

### 4.5 Transactional Lifecycle Revocation Hooks
- `org_service::revoke_membership`: inside its existing `fence_org` majority transaction, call `funding_links::revoke_in_session` for `{ org_id, donor_user_id: member_user_id }` (`revoked_reason = "donor_membership_revoked"`).
- `org_service::update_membership`: inside its existing `fence_org` majority transaction:
  - If new role `!role.can_proxy()` (demoted to `Viewer`): revoke any live link for `{ org_id, donor_user_id }` (`revoked_reason = "donor_role_changed"`).
  - If old role was `Admin` and new role is `Member`: revoke any live link where `org_approved_by == Some(donor_user_id)` (self-approved Admin link cannot persist silently after losing Admin authority; `revoked_reason = "donor_admin_role_revoked"`).
- `org_membership_authority::fence_person_authority_loss`:
  - On BOTH reversible admin disable (`permanent = false`, `revoked_reason = "donor_account_disabled"`) and permanent departure (`permanent = true`, `revoked_reason = "donor_account_deleted"`), transactionally revoke all non-revoked `billing_funding_links` where `donor_user_id == person` (re-enabling a suspended user never silently resumes automated debits without fresh consent).
  - On `permanent = true`, return `AppError::Conflict` if any non-terminal `billing_credit_transfers` (`status` in `["pending", "source_held", "provider_committed", "manual_review_required"]`) exist for `source_owner_id == person`.
- `org_service::delete_org_user`: add BOTH non-terminal `billing_credit_transfers` (`destination_owner_id == org_id`) AND non-revoked `billing_funding_links` (`org_id`) to `blocker_specs`, AND wrap the final org `users.delete_one` in a `fence_org` transaction that re-verifies zero non-terminal transfers and zero non-revoked links (closing TOCTOU windows).
- `personal_erasure_service/local.rs::source`: inside the final `users.delete_one` transaction, re-verify zero non-terminal `billing_credit_transfers` (`source_owner_id == user_id`) and zero non-revoked `billing_funding_links` (`donor_user_id == user_id`), and scrub any optional free-text `note` on retained `billing_credit_transfers` (`source_owner_id == user_id`) to `null`. Terminal transfer receipts, revoked links, and ledger entries remain intact as financial/lifecycle receipts.

### 4.6 Public Error Mapping (`nyxid-core/src/errors/mod.rs` & `AGENTS.md` §3)
Every public status and numeric code strictly matches `nyxid-core/src/errors/mod.rs`:
- **Existing variants:**
  - `BadRequest(_)` → `400 Bad Request` (`1000`, `"bad_request"`)
  - `ValidationError(_)` → `400 Bad Request` (`1008`, `"validation_error"`)
  - `InsufficientCredits` → `402 Payment Required` (`11300`, `"insufficient_credits"`)
  - `BillingNotConfigured(_)` → `402 Payment Required` (`11301`, `"billing_not_configured"`)
  - `BillingProviderUnavailable(_)` → `402 Payment Required` (`11302`, `"billing_provider_unavailable"`)
  - `WalletSuspended` → `402 Payment Required` (`11307`, `"wallet_suspended"`)
  - `Forbidden(_)` / `ForbiddenWithGuidance` → `403 Forbidden` (`1002`, `"forbidden"`)
  - `OrgMembershipRequired` → `403 Forbidden` (`8102`, `"org_membership_required"`)
  - `OrgRoleInsufficient(_)` → `403 Forbidden` (`8103`, `"org_role_insufficient"`)
  - `NotFound(_)` → `404 Not Found` (`1003`, `"not_found"`)
  - `OrgNotFound(_)` → `404 Not Found` (`8101`, `"org_not_found"`)
  - `Conflict(_)` → `409 Conflict` (`1004`, `"conflict"`)
  - `SecurityReadinessUnavailable` → `503 Service Unavailable` (`12900`, `"security_readiness_unavailable"`)
- **New reserved code (`13600`, separate from crash reporting at `13400–13401` and Lark transfer unavailability at `13500`; update `AGENTS.md` in lockstep):**
  - `13600` `CreditTransferUnsupported(String)` → `501 Not Implemented` (`"credit_transfer_unsupported"`): returned whenever a purchased-wallet transfer or wallet-sourced funding link is requested while `LAGO_WALLET_TRANSFER_CAPABILITY=disabled` or the provider lacks `wallet-transfer-v1`.

---

## 5. Accounting, Tax, Expiry & Provider Contracts

### 5.1 Ledger Movements & Reconciliation (Zero Schema Breakage)

Reuse `BillingLedgerEventType::AccountingV2`, `nyxid:billing-ledger:v2\0` canonical HMAC-SHA256 hashing, `validate_postings`, `append_in_session`, and HMAC-signed `billing_account_balances` checkpoints (`Debit` increases asset accounts `wallet:*`/`grant:*`; `Credit` decreases them):

| Movement | Trigger | Postings (Debit / Credit) | Dedupe Key | Account Checkpoints |
| --- | --- | --- | --- | --- |
| `credit_transfer_grant` | Grant transfer commit | `Debit grant:{dest_grant_id} amount` / `Credit grant:{source_grant_id} amount` | `credit-transfer:{transfer_id}:grant` | Both `grant:*` accounts atomically |
| `credit_transfer_wallet` | Wallet transfer Phase 3 commit | `Debit wallet:{dest_owner_id} amount` / `Credit wallet:{source_owner_id} amount` | `credit-transfer:{transfer_id}:wallet` | Both `wallet:*` accounts atomically |

Invariants:
- **`platform:promotions` is NEVER debited or credited** by a transfer. `admin_usage_service::free_grants::report` counts only `grant_issued` and `grant_consumed` so transfers never inflate promotional issuance reporting.
- Transferred child grants are inserted with `issued_ledgered_at = Some(now)` atomically with `credit_transfer_grant`; `grants::recover_unledgered_events` MUST filter `transfer_origin: null` so it never emits `grant_issued` for transferred children.

### 5.2 Grant Transfers (`source_kind: "grant"`) — Atomic Single-Transaction Contract

#### Issuer Recipient-Policy & Eligibility Rules
A personal grant is eligible for transfer to `destination_org_id` iff ALL hold:
1. `grant.recipient_user_id == source_owner_id` (`Person`)
2. `grant.allow_org_transfer == true` (explicit issuer opt-in; legacy grants and schedules default `false`)
3. **Target-policy guard (`SelectedUsers` personal recipients only):** Both grant issuance (`grants::issue_grants`, `backend/src/services/billing/grants.rs:83`) and schedule authoring (`schedules::create_schedule` / `update_schedule`) reject `allow_org_transfer == true` unless `target_kind == BillingTargetKind::SelectedUsers` with personal (`UserType::Person`) recipients, and `grant_eligible` also requires `grant.target_kind == BillingTargetKind::SelectedUsers` as defense-in-depth. Existing and future `OrgMembers`, `Groups`, and `AllUsers` benefits remain strictly per-person funding and can never be pooled into an organization.
4. `grant.transfer_origin.is_none()` (strictly 1-hop)
5. `grant.status == Active`, `grant.issued_ledgered_at.is_some()`, `grant.revoke_requested_at.is_none()`, `grant.active_settlement.is_none()` (if `Some`, help `funding::complete_grant_lock` outside the tx once and retry), `grant.expires_at.is_none_or(|e| e > now)`.

#### Capped-Grant Ceiling Rebasing & Exact `Credits` Range (`MAX_PICO = 10^34 - 1`)
- **`Credits` representation (`nyxid-core/src/models/credits.rs:12`):** `Credits(i128)` accepts up to `MAX_PICO = 9_999_999_999_999_999_999_999_999_999_999_999` (`10^34 - 1` picocredits, 34 Decimal128 significant digits). Multiplying two `Credits` values in `i128`/`u128` overflows (`10^68 >> 2^128`), so naive proportional ceiling multiplication is prohibited.
- **Uncapped grant (`source.service_limits.is_empty()`):**
  - Partial or full transfer allowed: `amount > 0 && amount <= available_grant(&source)?`.
  - Destination `service_limits = vec![]`.
- **Capped grant (`!source.service_limits.is_empty()`, full-remainder-only in v1):**
  - Requires `config.billing_allocations_enabled == true`, zero holds (`source.reserved == Credits::ZERO && source.active_settlement.is_none() && source.service_limits.iter().all(|r| r.reserved == Credits::ZERO)`), full remainder (`amount == source.remaining`), and positive realizable value (`service_limits::realizable(&source)? > Credits::ZERO`), else `400 ValidationError`.
  - **Rebase each ceiling rule on `destination.service_limits` using overflow-free checked subtraction/min:**
    ```rust
    for rule in &mut destination.service_limits {
        rule.limit = service_limits::rule_available(rule)?.min(amount);
        rule.consumed = Credits::ZERO;
        rule.reserved = Credits::ZERO;
    }
    ```
    - **NEVER drop rules with `limit == 0`!** Retaining `limit = 0, consumed = 0, reserved = 0` keeps already-exhausted capped services strictly blocked on the org (`available_for_service` yields `0`, zero division by `limit` anywhere in backend/UI).
    - Guarantees `0 <= rule.limit <= destination.amount`, exact headroom conservation (`min(max(0, original_limit - donor_consumed), transfer_amount)`), and `consumed == 0` so donor's prior personal service spend is never leaked or attributed to the org.
  - Source `service_limits` remain historical donor spend record; source `remaining` becomes `0`, `status` becomes `Consumed`, `consumed_at = Some(now)`, `transferred_out += amount`.

#### Atomic Single-Transaction Commit
Inside ONE majority+journaled MongoDB transaction:
1. Check `(actor_user_id, idempotency_key)` / `_id` in `billing_credit_transfers` (matching fingerprint → return `(existing, true)`; mismatch → `409 Conflict`).
2. Call `transfers::fence_authority` (`fence_live_member` + `fence_org` + live `Admin | Member` membership) and `require_destination_wallet` (fencing destination org wallet).
3. Load `source_grant`, verify all eligibility + target-policy + ceiling rules above.
4. CAS-update `source_grant` (`_id`, `status: "active"`, `allow_org_transfer: true`, `revoke_requested_at: null`, `active_settlement: null`, `remaining: source.remaining`, `reserved: source.reserved`): decrement `remaining`, increment `transferred_out`; if `new_remaining == 0` (which implies `reserved == 0`), set `status = Consumed`, `consumed_at = Some(now)`.
5. Insert `dest_grant` (`id = deterministic UUID v5`, `recipient_user_id = destination_owner_id`, `allow_org_transfer = false`, `target_kind = SelectedUsers`, `target_org_ids = []`, `target_group_ids = []`, `amount = amount`, `amount_credits = amount.display_whole()`, `remaining = amount`, `reserved = 0`, `transferred_out = 0`, `scope = source.scope`, rebased `service_limits`, `expires_at = source.expires_at`, `granted_by = source.granted_by`, `reason = source.reason`, `batch_id = source.batch_id`, **`schedule_origin = None`** — NEVER copy `source.schedule_origin`, because `schedules/progress.rs::count_period_grants` and `grants::list_grants` count/filter schedule disbursements by `schedule_origin`! — `status = Active`, `issued_ledgered_at = Some(now)`, `transfer_origin = Some(...)`).
6. Append balanced `credit_transfer_grant` ledger entry via `ledger::append_in_session` (updating both `grant:{source}` and `grant:{dest}` checkpoints).
7. Insert completed `billing_credit_transfers` row (and if `LinkedAuto`, update link counters in the same transaction!).

#### Parent-Grant Reclaim Cascade Including Consumed Parents (`grants.rs`)
- `request_reclaim_tree(db, grant_id, actor, immediate)` runs inside ONE majority MongoDB transaction:
  - Loads `root` by `_id` (WITHOUT requiring `root.status == Active`!).
  - **Critical write fence on `Consumed` root:** When `root.status == CreditGrantStatus::Consumed`, explicitly writes `revoke_requested_at`, `revoke_requested_by`, `updated_at` on `root` in session so any concurrent transfer still modifying `root` hits a write conflict and aborts.
  - Finds all active grants in `{ "$or": [{ "_id": grant_id }, { "transfer_origin.source_grant_id": grant_id }], "status": "active" }`.
  - For `immediate == true` (`revoke_grant_immediate`): requires `!affected.is_empty()` and zero `reserved` / `active_settlement` across the entire active tree; sets every active member `status = Revoked`, `terminal_amount = remaining`, `remaining = 0` (leaving a `Consumed` root `Consumed` with `remaining = 0` so its `0` ledger account is never double-debited), then journals `grant-revoked:{id}` for each affected grant.
  - For `immediate == false` (`request_revoke_grant`): marks `revoke_requested_at = now` on every active member lacking it (plus consumed root), then calls `finalize_reclaim` on each affected grant (in-flight holds drain via `finalize_pending_reclaims`).
  - Reclaiming a transferred child grant directly by its own `grant_id` affects only that child.

### 5.3 Purchased Wallet Transfers (`source_kind: "wallet"`) — Local Pinned Lago Extension & NyxID Contract (`wallet-transfer-v1`)

#### Stripe payment-review holds

A source wallet with a non-empty `stripe_enrollment.reversal_holds` cannot send
purchased credits. Manual and linked wallet-transfer admission returns 11308
`WalletPaymentReview` before settlement assistance or any Lago request. The source
prepare filter also requires `stripe_enrollment.reversal_holds.0` to be absent,
so a hold applied after admission aborts the transaction without a transfer,
wallet lock, pending debit, ledger entry or reserved link budget. Absent enrollment
and an empty hold list both permit admission.

Automatic linked funding treats a held donor wallet as having zero transferable
purchased credits, without querying Lago, and can continue to a consented grant
source. Grant transfers and grant reclaim do not move the held purchased value.
The destination can receive credits while held: incoming funds do not release
its hold or authorize spending. This preserves receipt of already-paid purchases
and recovery of already-admitted transfers. Clearing the source hold permits a
fresh attempt with the same request key; no transfer intent exists for a refused
attempt. Already-admitted provider operations retain their idempotent recovery
protocol. See [Stripe refund and dispute operations](../BILLING_OPERATIONS.md#resolve-a-stripe-refund-or-dispute).

#### Why Upstream Lago v1.50.0 Public APIs Are Explicitly Prohibited
Per pinned Lago API v1.50.0 source inspection (`docs/plans/org-credit-funding-provider-contract.md`, commit `32efd35931cca340050c2623d811b14e75d78de9`), NyxID **MUST NOT** implement purchased-wallet transfers via `POST /api/v1/wallet_transactions` (`voided_credits` + `granted_credits`):
1. **Non-idempotent / double-debit & double-credit hazard:** `WalletTransaction` has no replay key and no unique `name` constraint. A local lease plus lookup-by-name cannot prevent an earlier timed-out HTTP request from committing after a recovery worker checks and retries.
2. **Corrupted financial/tax classification & consumption priority:** `paid_credits > 0` always creates a pending invoice and enqueues `BillPaidCreditJob`; `granted_credits` retains granted classification (contra-revenue) and consumes ahead of purchased funds.
3. **No source purchase-lot selector:** Public `voided_credits` cannot target specific inbound settled purchase lots.
4. **Provider precision vs cent rounding:** Lago credit columns use `decimal(30,5)`, while remaining monetary amounts use integer cents (`cents = credits * rate_amount * 100`). Sub-cent credit amounts fail exact credits-to-cents round trip.

Therefore, **default behavior (`LAGO_WALLET_TRANSFER_CAPABILITY=disabled`, `AppConfig::lago_wallet_transfer_v1`) MUST fail closed with `13600 CreditTransferUnsupported` (`501 Not Implemented`)**, and `wallet_transfer_supported: false` MUST be surfaced honestly across API, UI, and CLI. Default-off is an operational gate because production Lago deployment is unauthorized — **never** a waiver of implementing and integration-testing the full atomic extension locally.

#### Local Pinned Lago v1.50.0 (`32efd359`) Extension Deliverable (`wallet-transfer-v1`)
Implement as a concrete local deliverable against pinned Lago API v1.50.0 (`32efd35931cca340050c2623d811b14e75d78de9`) with real Rails + PostgreSQL integration tests (zero production provider deployment):

1. **`POST /api/v1/wallet_transfers`** (idempotent atomic cross-wallet transfer):
   ```json
   {
     "wallet_transfer": {
       "operation_id": "uuid",
       "source_wallet_id": "lago-wallet-uuid",
       "destination_wallet_id": "lago-wallet-uuid",
       "amount_credits": "25.50",
       "currency": "USD",
       "rate_amount": "1",
       "source_lot_allocations": [
         { "source_transaction_id": "lago-wt-uuid", "amount_credits": "25.50" }
       ]
     }
   }
   ```
   Provider PostgreSQL invariants (single DB transaction):
   - Unique `(organization_id, operation_id)` constraint (`wallet_transfers` table) storing immutable canonical request hash and immutable receipt JSON: exact replay returns `200 OK` with identical receipt; modified request for same `operation_id` returns `409 Conflict`.
   - Acquires both customers' prepaid-credit advisory locks via `Customers::LockService` in deterministic sorted `customer.id` order (coordinating with all existing Lago usage/invoice/void writers), then `SELECT ... FOR UPDATE` reloads both active traceable `Wallet` rows in sorted `wallet.id` order (`source_wallet_id != destination_wallet_id`, same `organization_id`).
   - Enforces matching `currency` and `rate_amount`, exact `decimal(30,5)` credit scale (`<= 5` decimal places), AND exact integer-cent round trip (`amount_credits * rate_amount * 100` exact integer cents on the total AND on every `source_lot_allocations` slice — e.g. `0.01`-credit multiples when `rate_amount == "1"`, or `5dp` when exact in cents). Rejects any fractional-cent residue with `422 Unprocessable Entity`.
   - Allocates explicitly selected settled `purchased` inbound lots via `WalletTransactions::TrackConsumptionService` specific-inbound path (rejecting unallocated/granted/expired/insufficient lots with `422` and zero side effects).
   - Creates one settled outbound transfer transaction on source and settled `purchased` inbound fragment(s) on destination preserving each lot's `original_settled_at` / purchase provenance, **without** `BillPaidCreditJob` or new payment/invoice, and updates wallet balances using transfer-specific counters (**never** incrementing `consumed_credits` / usage-consumption counters; generic consumption-decrease service MUST NOT be used).
   - Emits wallet refresh/webhook side effects only `after_commit`.
   - Receipt response (`200`/`201`):
     ```json
     {
       "wallet_transfer": {
         "lago_id": "provider-transfer-uuid",
         "operation_id": "uuid",
         "status": "committed",
         "currency": "USD",
         "rate_amount": "1",
         "amount_credits": "25.50",
         "source_wallet_id": "lago-wallet-uuid",
         "destination_wallet_id": "lago-wallet-uuid",
         "source_transaction_id": "lago-wt-out-uuid",
         "source_balance_credits": "74.50000",
         "destination_balance_credits": "25.50000",
         "allocated_lots": [
           {
             "source_transaction_id": "lago-wt-in-uuid",
             "destination_transaction_id": "lago-wt-dest-frag-uuid",
             "original_settled_at": "2026-05-01T00:00:00Z",
             "amount_credits": "25.50"
           }
         ],
         "committed_at": "2026-11-30T10:00:01Z"
       }
     }
     ```
2. **`GET /api/v1/wallet_transfers/{operation_id}`** (immutable receipt readback):
   - Returns `200 OK` with the identical receipt if committed, or `404 Not Found` if not yet committed.
   - **Critical recovery rule:** A lock-free `GET -> 404` does NOT prove a slow in-flight `POST` will not commit moments later. Therefore, recovery after an ambiguous timeout MUST replay `POST /api/v1/wallet_transfers` with the identical `operation_id` (which acquires the same `Customers::LockService` advisory locks and `UNIQUE(organization_id, operation_id)` fence) rather than releasing `SourceHeld` on a `404` read!
3. **`POST /api/v1/wallet_expirations` & `GET /api/v1/wallet_expirations/{operation_id}`** (replay-safe explicit lot-targeted purchased expiry — mandatory part of `wallet-transfer-v1`):
   - Upstream Lago generic `voided_credits` consumes `granted` inbound transactions ahead of `purchased` lots, so an aggregate void on a mixed wallet (holding both provider-`granted` credits and direct/transferred `purchased` fragments) debits the wrong lot and leaves the expired `purchased` fragment unconsumed.
   - Request payload: `{ "wallet_expiration": { "operation_id": "uuid", "wallet_id": "lago-wallet-uuid", "lots": [{ "source_transaction_id": "lago-wt-uuid", "amount_credits": "10.00" }] } }`.
   - Single PostgreSQL transaction invariants: `UNIQUE (organization_id, operation_id)` (`wallet_expirations` receipt table, `200 OK` on exact replay, `409 Conflict` on payload mismatch); acquires `Customers::LockService` prepaid-credit advisory lock + `FOR UPDATE` reload of the active traceable `Wallet`; verifies every `inbound_transaction_id` belongs to `wallet_id`, is `inbound` + `settled` + `purchased` (never `granted`), and has `remaining_credit_amount >= amount_credits` (`<= 5dp` and exact cent round trip under `rate_amount`); depletes ONLY those named `purchased` inbound transactions via specific-inbound `VoidService` / `TrackConsumptionService` without touching any `granted` inbounds, without `BillPaidCreditJob`/invoices, and without incrementing `consumed_credits`; emits refresh/webhooks `after_commit`.

#### Precision Contract
- **Wallet transfers (`source_kind: "wallet"`):** Must satisfy `amount.pico() % 10_000_000 == 0` (`<= 5` decimal places for `decimal(30,5)`) AND exact integer-cent round trip under the wallet's `rate_amount` (for NyxID's standard `rate_amount = "1"` USD wallet, exact multiples of **`0.01` credits = `10_000_000_000` picocredits**). Reject finer inputs with `400 ValidationError` — never silently round.
- **Grant transfers (`source_kind: "grant"`):** Exact picocredit precision (up to 12 decimal places).

#### `LagoApi` Trait Methods (`backend/src/services/billing/lago_client.rs`)
Add with fail-closed defaults wired to `AppConfig::lago_wallet_transfer_v1` (`LAGO_WALLET_TRANSFER_CAPABILITY=v1`, default `false`, via `LagoClient::with_wallet_transfers`; requires BOTH `wallet_transfers` AND `wallet_expirations` before accepting transferred purchased funds):
- `fn supports_wallet_transfers(&self) -> bool { false }`
- `async fn create_wallet_transfer(&self, input: &WalletTransferInput) -> AppResult<WalletTransferReceipt>` (default `Err(AppError::CreditTransferUnsupported(...))`)
- `async fn wallet_transfer_receipt(&self, operation_id: &str) -> AppResult<Option<WalletTransferReceipt>>` (default `Err(AppError::CreditTransferUnsupported(...))`)
- `async fn expire_wallet_lots(&self, input: &WalletExpiryInput) -> AppResult<WalletExpiryReceipt>` (default `Err(AppError::CreditTransferUnsupported(...))`)
- `async fn wallet_expiration_receipt(&self, operation_id: &str) -> AppResult<Option<WalletExpiryReceipt>>` (default `Err(AppError::CreditTransferUnsupported(...))`)
- When `lago_wallet_transfer_v1 == false`, `supports_wallet_transfers()` is `false` and all four methods fail closed locally with `CreditTransferUnsupported`. When `true`, HTTP `404`/`405`/`501` on `POST` maps to `CreditTransferUnsupported` (definitive non-commit), `400`/`422` to definitive rejection, `409` to `ManualReviewRequired`, and timeouts/`429`/`5xx` to transient `BillingProviderUnavailable`.

#### Crash-Safe Wallet Transfer State Machine (`services/billing/transfers.rs`)
Lock ordering is strictly **`source_wallet` (Person) → `dest_wallet` (Org)** (bipartite DAG, deadlock-free):

1. **Precondition Gate:** Require `lago.supports_wallet_transfers()` (else `13600 CreditTransferUnsupported`, `501`), `<= 5dp` (`amount.pico() % 10_000_000 == 0`), and exact cent round trip (`amount.pico() % 10_000_000_000 == 0` at `rate_amount = "1"`).
2. **Phase 0 (`Pending`):** Persist `BillingCreditTransfer` (`_id = deterministic_id`, `provider_operation_id = Some(id)`, `status = Pending`, `processing_token`, `lease_until = now + 120s`). Duplicate `_id` checks `request_fingerprint` (mismatch → `409 Conflict`; match → return existing `reused: true`).
3. **Phase 1 (`Pending → SourceHeld`):**
   - Outside tx: help any `active_settlement` on source and dest; fetch source `wallet_transactions(source_lago_wallet_id)` to compute unexpired FIFO settled purchased lot remainders (`original_settled_at + 365d > now`, excluding granted/voided lots, subtracting `protected = pending_lago_debits + reserved_credits + pending_transfer_out_credits`), and select cent-aligned `selected_source_lots` summing exactly to `amount`. If insufficient unexpired purchased lots, fail closed (`Failed`).
   - Inside ONE majority transaction: call `transfers::fence_authority`; re-verify source wallet (`active_settlement: null`, `active_topup_expiry: null`, `active_wallet_transfer: null`, `!is_suspended()`, `available_credits() >= amount`, `pending_topup_expiry_credits == 0`) and dest wallet (`active_settlement: null`, `active_topup_expiry: null`, `active_wallet_transfer: null`, `!is_suspended()`, `lago_wallet_id != null`, `lago_subscription_id != null`); set `source.pending_transfer_out_credits += amount`, `source.active_wallet_transfer = Some(Source)`, `dest.active_wallet_transfer = Some(Destination)`, and update transfer to `SourceHeld` with `selected_source_lots`.
   - On precondition failure prior to provider dispatch: mark transfer `Failed`, release any link budget hold, return mapped error.
4. **Phase 2 (`SourceHeld → ProviderCommitted`):**
   - Call `lago.create_wallet_transfer(&input)` with `operation_id = transfer.id`.
   - On immutable receipt (`200`/`201`): validate `operation_id`, `source_wallet_id`, `destination_wallet_id`, `amount_credits == transfer.amount`, and `sum(allocated_lots) == transfer.amount`; CAS-update (`processing_token`) to `ProviderCommitted` with receipt IDs, balance snapshots, and confirmed `transferred_lots`.
   - On definitive synchronous `POST` rejection (`400`/`422`/`501`, where `POST` itself answered with no commit): inside ONE majority transaction, decrement `source.pending_transfer_out_credits -= amount`, `$unset active_wallet_transfer` on both wallets, mark `Failed`, and release any link budget hold.
   - On timeout/transport/`429`/`5xx`: **NEVER release `SourceHeld` on a `GET -> 404`!** Stay `SourceHeld` retaining wallet holds/locks; reconciler checks `wallet_transfer_receipt(operation_id)` (`Some` → `ProviderCommitted`) and on `None` replays `create_wallet_transfer` with the identical `operation_id` and `selected_source_lots` (serializing on Lago's `Customers::LockService` advisory locks behind any slow in-flight `POST` until either a committed receipt or a lock-serialized `422` non-commit is returned).
   - On `409` payload mismatch or malformed receipt: transition to `ManualReviewRequired`, keep wallet locks, surface in `/admin/integrity`.
5. **Phase 3 — Exact-Delta Atomic Local Commit (`ProviderCommitted → Completed`):**
   - Help any `active_settlement` on source and dest wallets.
   - Inside ONE majority+journaled MongoDB transaction (retry up to 16× on ledger seq conflict):
     - Re-load both wallets confirming `active_settlement == null` and `active_wallet_transfer.transfer_id == transfer_id`.
     - Append balanced `credit_transfer_wallet` ledger entry (`Debit wallet:{dest_owner_id}`, `Credit wallet:{source_owner_id}`, `amount`) via `ledger::append_in_session` (updating both `billing_account_balances` checkpoints).
     - Update source wallet with exact transfer delta (leaving `pending_lago_debits` untouched so unjournaled usage debits are never absorbed and `account_reconciliation` remains exact!): `balance_credits -= amount`, `pending_transfer_out_credits -= amount`, `$unset active_wallet_transfer`.
     - Update dest wallet with exact transfer delta: `balance_credits += amount`, `$unset active_wallet_transfer`.
     - Upsert `billing_transferred_purchase_lots` (`$setOnInsert` by deterministic `_id`) for every slice in `transfer.transferred_lots`.
     - Increment `transferred_out_credits` on matching source `billing_topup_sessions`.
     - Mark transfer `Completed` (`completed_at = Some(now)`), and if `LinkedAuto`, commit link `reserved → transferred` (guarded by `funding_link_period_start == link.current_period_start`) and clear `active_replenishment_transfer_id`.
   - **Post-commit refresh enqueue (outside tx, best-effort):** Upsert both wallet IDs into `billing_wallet_refresh_requests` so the 1-second `webhook::service_refresh_requests` worker syncs any unrelated concurrent Lago drift (`wallet_adjusted` against `external:lago`) immediately after locks clear.

#### Reconciler, Webhook, Account Reconciliation & Integrity Coordination
- `BillingReconciler::run_once` (`reconcile.rs`) calls `transfers::recover_in_flight(&db, lago, now)` BEFORE `topup_expiry::expire_purchased_credits` and `refresh_wallet_balances`.
- `webhook.rs::apply_provider_snapshot`: if `wallet.active_wallet_transfer.is_some()`, return `Ok(None)` (defers to 1-second `billing_wallet_refresh_requests`).
- `account_reconciliation.rs::verify_snapshot`: if `row.get_document("active_wallet_transfer").is_ok()`, increment `deferred += 1` and skip until transfer finishes.
- `BillingService::startup_diagnostics` (`services/billing/mod.rs`): surface `billing_credit_transfer_recovery` Integrity diagnostic for any `ManualReviewRequired` transfer or non-terminal transfer with `recovery_attempts >= 5` or age `> 30 minutes`.

### 5.4 Transferred Purchase-Lot Expiry (`topup_expiry.rs`) — Replay-Safe Lot-Targeted Only

1. Claim filter on `billing_wallet` adds `active_wallet_transfer: null` and `pending_transfer_out_credits: { "$in": [0, null] }`.
2. `protected` includes `wallet.pending_transfer_out_credits` (`reserved_credits + pending_lago_debits + pending_transfer_out_credits`).
3. Load active `billing_transferred_purchase_lots` (`owner_id == wallet.owner_id`, `amount > expired_credits`).
4. **Prohibition of generic-void fallback when transferred lots exist:**
   - If a wallet has any active `billing_transferred_purchase_lots` (or uses `wallet-transfer-v1`), `topup_expiry.rs` MUST execute due purchased-lot expiry exclusively via `lago.expire_wallet_lots` (`operation_id = operation.operation_id`, passing each due lot's exact `lago_purchase_transaction_id` / `dest_lago_txn_id` and cent-aligned due amount). **Generic `void_wallet_credits` MUST NEVER be called when transferred purchased lots exist** (if `!lago.supports_wallet_transfers()`, fail closed by deferring expiry and emitting a `startup_diagnostics` Integrity entry rather than mis-consuming provider-`granted` lots!).
   - On timeout/transport/`5xx` during `expire_wallet_lots`, `complete_expiry_operation` retains `active_topup_expiry` + `pending_topup_expiry_credits`, checks `wallet_expiration_receipt(operation_id)` (`Some` → advance), and on `None` replays `expire_wallet_lots` with the identical `operation_id` (never releasing `active_topup_expiry` on a `GET -> 404`!).
5. **Unified deduplicated FIFO pool over traceable `purchased` lots:**
   - Index transferred lots by `dest_lago_txn_id`. Because `wallet-transfer-v1` creates settled `purchased` destination fragments on the org's Lago wallet, `lago.wallet_transactions(dest_wallet_id)` returns those fragments with per-lot `remaining_credit_amount` alongside direct top-ups (excluding provider `granted` lots).
   - Any Lago inbound transaction whose `id` matches `billing_transferred_purchase_lots.dest_lago_txn_id` uses `lot.original_settled_at` (never its transfer timestamp!) and `lot.id` as `transferred_lot_id` — **never double-counted**!
   - Sort the unified purchased pool by `(effective_settled_at ASC, id ASC)`, respect traceable per-lot `remaining_credit_amount` after prior usage consumption, deduct `protected` (`reserved + pending_debits + pending_transfer_out`) FIFO, and expire due lots (`effective_settled_at <= now - 365d`) floored to cent-aligned 2dp/5dp precision.
   - `finalize_history_in_session` increments `expired_credits` on `billing_transferred_purchase_lots` when `item.transferred_lot_id.is_some()`, and on `billing_topup_sessions` otherwise.

---

## 6. Linked Replenishment Engine (`services/billing/funding_links.rs`)

- **Worker cadence:** The bounded 5-second worker and reconciliation sweep inspect active links outside usage admission and settlement. A low balance is considered on the next eligible sweep, subject to cooldown and the hard contribution limits.
- **Two-sided consent & edit rules:**
  - `create(actor, org, terms, attach_now)`: requires live `Admin | Member` (`Admin` required if `attach_now == true`), rollout/readiness, destination wallet ready, mandatory `total_limit`, and if `allowed_source_kinds` includes `Wallet`, requires `lago.supports_wallet_transfers()` (else `13600 CreditTransferUnsupported`) AND exact cent-aligned `replenish_amount`.
  - `update(actor, id, terms, expected_revision, attach_now)`: donor ONLY (`actor == link.donor_user_id`), rejected (`409 Conflict`) while `active_replenishment_transfer_id.is_some()`. **Every edit to financial/policy terms increments `revision` AND `consent_revision` and invalidates prior org acceptance:** unless the donor is a live Org `Admin` of `link.org_id` AND passes `attach_now == true` (recording fresh `org_approved_at = Some(now), org_approved_by = Some(actor)` in the same transaction), `status` transitions to `PendingOrgApproval` and clears `org_approved_at = None, org_approved_by = None`.
  - `attach(actor, id, expected_consent_revision)`: live Org `Admin` ONLY (`PendingOrgApproval → Active`), fencing both Admin and donor (`fence_authority`).
  - `pause` / `resume`: donor or live Org `Admin` (`expected_revision` CAS); `resume` requires live donor + org authority, prior valid attachment (`org_approved_at.is_some()`), and matching actor authority when paused by Admin vs donor (never bypassing `PendingOrgApproval`).
  - `disconnect`: donor (even after leaving org, fenced by `fence_live_member` without requiring org membership) or live Org `Admin` (`expected_revision` CAS → `Revoked`).
- **Replenishment execution (per active link):**
  1. Check `status == Active`, `active_replenishment_transfer_id.is_none()`, cooldown elapsed.
  2. If `expires_at <= now`, atomically revoke (`revoked_reason = "expired"`).
  3. Re-verify live authority (`fence_authority`: donor active `Admin | Member`, org active, wallet ready, rollout/readiness). On donor authority loss, revoke (`revoked_reason = "authority_lost"`). On suspended/unready destination, record sanitized `last_failure_code = "destination_unavailable"`.
  4. Before evaluating donor sources or calling Lago, require a ready, non-suspended destination wallet and compute `org_spendable = org_wallet.available_credits().max(0) + sum(available_grant for active, ledgered, non-expired, non-reclaim-requested org grants with scope.all_services && service_limits.is_empty())`. An unavailable destination records `destination_unavailable` and the attempt time. If `org_spendable >= link.threshold`, clear the failure nudge, record the attempt time, and stop without provider calls. The wallet reservation transaction repeats the threshold check; a concurrent deposit that meets the threshold clears the nudge and completes the cycle without creating a transfer or reserving budget.
  5. Pick first available source in `link.allowed_source_kinds`:
     - **`Grant`:** Soonest-expiring personal grant satisfying `grant_eligible(g, now)` (`allow_org_transfer == true`, `target_kind == SelectedUsers`, `transfer_origin.is_none()`) with `scope.all_services && service_limits.is_empty() && available_grant(g) > 0`. (Service-scoped or capped grants are manual-transfer only.)
     - **`Wallet`:** Only when `lago.supports_wallet_transfers()`. Donor wallet non-suspended, unlocked, unexpired settled purchased remainder `>= 0.01` credits; size floored to cent-aligned `0.01`-credit (`10_000_000_000` pico at `rate_amount = "1"`) multiples (never exceeding `replenish_amount`, `period_limit`, or `total_limit`).
  6. Atomically reserve link budget (`total_reserved`, `current_period_reserved` after rolling UTC period window if `current_period_reserved == 0`), set `active_replenishment_transfer_id`, and run the transfer engine (`Grant` commits inline in the same transaction; `Wallet` runs the Phase 1–3 state machine, freezing `funding_link_period_start` so completions crossing UTC boundaries never corrupt the next period's counters!).

---

## 7. Exact HTTP API Contracts

All routes mounted under `/api/v1/billing` (`backend/src/routes.rs`, OpenAPI in `backend/src/api_docs.rs`):

1. **`GET /api/v1/billing/transfers/sources?destination_org_id=<UUID>`** (`Admin | Member`, first-party human):
   - Returns `source_owner_id`, `destination_org_id`, `destination_org_name`, `destination_ready`, `destination_unready_reason`, `wallet_transfer_supported: bool`, `wallet_transfer_unavailable_reason: Option<String>` (`"provider_wallet_transfer_unsupported"` when `LAGO_WALLET_TRANSFER_CAPABILITY=disabled`), `wallet_transfer_step_credits: "0.01"`, `wallet` (`available`, `transferable`, `suspended`, `busy`, `earliest_expiry_at`), `grants` (filtered by `allow_org_transfer == true`, `target_kind == SelectedUsers`, and `transfer_origin == None`, including `full_transfer_only`, `full_transfer_blocked_by_holds`, `eligible_for_auto_link`, `scope`, `service_limits`, `expires_at`), and `total_transferable_grants`.
2. **`POST /api/v1/billing/transfers`** (`Admin | Member`, first-party human):
   - Body: `{ destination_org_id, source_kind, source_grant_id?, amount, idempotency_key, note? }`.
   - Returns `CreditTransferResponse` (`id`, `idempotency_key`, `trigger_kind`, `funding_link_id`, `actor_user_id`, `source_owner_id`, `source_label`, `destination_owner_id`, `destination_org_name`, `source_kind`, `source_grant_id`, `destination_grant_id`, `amount`, `status`, `note`, `grant_expires_at`, `grant_scope`, `earliest_lot_expiry_at`, `failure_code`, `failure_message`, `created_at`, `updated_at`, `completed_at`, `reused`).
3. **`GET /api/v1/billing/transfers` & `GET /api/v1/billing/transfers/{transfer_id}`**:
   - List scoping: omitted `owner_id`/`destination_org_id` → personal outgoing; `owner_id=<org>` → Org Admin all incoming; `destination_org_id=<org>&mine_only=true` → `Admin | Member` own contributions.
   - Detail: visible to `source_owner_id` or live Org Admin of `destination_owner_id`; foreign returns `404`.
4. **`GET /api/v1/billing/funding-links`** (`owner_id?`, `include_revoked?`):
   - `owner_id=<org>` → Org Admin only (never exposes donor balances); omitted → personal links as donor (accessible even after donor leaves the org). Includes `wallet_transfer_supported: bool` and `wallet_transfer_unavailable_reason: Option<String>`.
5. **`POST /api/v1/billing/funding-links`** (create donor-consented link; optional `attach_now: bool` for Org Admin self-attach), **`PUT /api/v1/billing/funding-links/{link_id}`** (donor-only edit, `expected_revision` CAS + optional `attach_now: bool` for live Org Admin self-reapproval; otherwise invalidates acceptance back to `pending_org_approval`), **`POST /api/v1/billing/funding-links/{link_id}/attach`** (Org Admin attach, `expected_consent_revision` CAS), **`POST /api/v1/billing/funding-links/{link_id}/pause`**, **`POST /api/v1/billing/funding-links/{link_id}/resume`**, **`POST /api/v1/billing/funding-links/{link_id}/disconnect`** (donor — even after membership loss — or live Org Admin, `expected_revision` CAS).
6. **Admin Grant & Schedule Authoring Extensions (`handlers/billing_credits.rs`, `handlers/billing_credit_schedules.rs`):**
   - Optional `allow_org_transfer: bool` (`#[serde(default)]`, default `false`; setting `true` on `POST /api/v1/admin/credits/{grants,allocations}` or `POST/PATCH /api/v1/admin/credits/{schedules,allocations/schedules}` requires `target_kind == BillingTargetKind::SelectedUsers` with personal recipients AND `billing:org-credit-funding-v1` serving readiness).
   - Additive fields on `CreditGrantResponse` & `CreditScheduleResponse`: `allow_org_transfer: bool`, plus on `CreditGrantResponse`: `transferred_out: String`, `transfer_source_grant_id` / `transfer_origin: Option<CreditGrantTransferOriginResponse>`, `active_transferred_children_count: u64` (so Admin UI enables Reclaim on `Consumed` parent grants with active transferred children!).
   - Additive fields on `BillingWalletResponse` / `WalletViewResponse`: `pending_transfers: Credits`, `pending_transfer_out_credits: i64`.
   - Additive capability flag `org_credit_funding_available: bool` on user/billing capabilities response.

---

## 8. Frontend UI & CLI Parity Contracts

### 8.1 Frontend UI (`DESIGN.md` + `useAppForm` + BigInt `credits.ts` + Both Shells)
All new forms use `useAppForm` (never raw `useForm`), semantic `type-*` roles and color tokens (`bg-card`, `bg-muted`, `bg-overlay`, `border-border`, `border-border/50`, `text-foreground`, `text-muted-foreground`, `text-text-tertiary`, `Button variant="primary"`), `translateUi(...)`, and BigInt picocredit arithmetic (`frontend/src/lib/credits.ts`). Works identically in Studio (`/billing`) and Assistant account panel (`?panel=billing`):

1. **Org Admin `Add credits` (`billing-wallet-card.tsx` + `org-add-credits-dialog.tsx`):**
   - Personal context: unchanged Buy credits dialog.
   - Org context (when `org_credit_funding_available`): mode choice offering **Buy credits** (existing Stripe/Lago checkout), **Transfer my credits** (source picker showing eligible `allow_org_transfer` grants with expiry/scope/"Full transfer only" badge, plus purchased wallet honestly showing unavailable reason when `!wallet_transfer_supported`; exact decimal input; mandatory **Review & Confirm** step displaying source, destination org, exact amount, post-transfer source balance, preserved restrictions/expiry, and permanence notice; single UUID `idempotency_key` per reviewed submit; keyed by `ownerId` so org switching resets form state; invalidates both personal & org caches), and **Link funding** shortcut.
2. **Linked Funding Card & Dialogs (`billing-funding-link-card.tsx`, `funding-link-dialog.tsx`):**
   - Billing & Usage with an organization selected as Billing owner (Admin view): empty CTA (`Link my credits`), pending-approval banner with `Approve & attach` / `Decline` for member-proposed links, or active/paused policy card with period/total usage bars, sanitized failure banner, and role-scoped actions (donor edits/pauses/disconnects; non-donor Org Admin only pauses/disconnects — never sees donor balances!).
   - Setup/Edit dialog uses `useAppForm`, requires explicit consent checkbox, warns that editing terms requires fresh Org Admin attachment (unless viewer is an Org Admin checking `Attach immediately`), disables `Wallet` option with honest explanation when `!wallet_transfer_supported`, and warns when org balance is already below threshold.
3. **Transfer History & Personal Linked Orgs (`billing-transfer-history.tsx`, `personal-funding-links-card.tsx`):**
   - Billing & Usage for an organization: incoming transfers table (desktop table / mobile cards).
   - Personal Billing: outgoing contributions + `Linked organizations` card with `Edit`, `Pause`/`Resume`, and `Disconnect` (works even after leaving the org).
4. **Non-Admin Org Member Contribution (`org-detail.tsx`):**
   - Active `Admin` and `Member` (never `Viewer`) see `Contribute credits` (and optional `Propose linked funding` if enabled) on `/orgs/{orgId}` + own contribution history (`mine_only=true`) without issuing any org-admin billing requests.
5. **Admin Credits & Schedules (`credit-grants-table.tsx`, `credits-dialogs.tsx`, schedules UI):**
   - Add `Allow organization transfer` toggle (default `false`, enabled only when `target_kind === "selected_users"`) in grant & schedule forms.
   - Display `Transferred from <donor>` provenance badge, `Transferred out` amount, and enable **Reclaim** on `Consumed` parent grants that still have `active_transferred_children_count > 0` with explicit cascade warning.

The contribution review retains its idempotency key and disables Back after a network error, HTTP 408/429, or a 5xx response other than 501. A definite response, including 501 `credit_transfer_unsupported`, clears the unresolved state and saved review and enables Back, including after an earlier ambiguous attempt. Receipt polling stops on definite 4xx responses; 408 and 429 retain retry polling.

### 8.2 CLI Parity (`cli/src/cli.rs`, `cli/src/cli/billing.rs`, `cli/src/commands/billing*.rs`)
All commands require first-party human login (`billing_support::require_human`) and support `--output table|json`:
- `nyxid billing transfer-sources --org <ORG_ID_OR_SLUG>`
- `nyxid billing transfer --to-org <ORG_ID_OR_SLUG> --source <grant|wallet> [--grant-id <UUID>] --amount <EXACT> [--idempotency-key <KEY>] [--note <TEXT>] [--yes]`
- `nyxid billing transfers [--owner-id <ORG_ID_OR_SLUG>] [--mine-only] [--period 24h|7d|30d|90d|all] [--page N] [--per-page N]`
- `nyxid billing funding-link list [--org <ORG_ID_OR_SLUG>] [--include-revoked]`
- `nyxid billing funding-link create --org <ORG_ID_OR_SLUG> --sources <grant[,wallet]> --threshold <EXACT> --amount <EXACT> --total-limit <EXACT> [--period daily|weekly|monthly --period-limit <EXACT>] [--expires-at <RFC3339>] [--cooldown-secs N] [--attach-now] [--yes]`
- `nyxid billing funding-link update --org <ORG_ID_OR_SLUG> --id <LINK_ID> --expected-revision <N> [--attach-now] ... [--yes]`
- `nyxid billing funding-link attach <LINK_ID> --expected-consent-revision <N> [--yes]`
- `nyxid billing funding-link pause|resume|disconnect <LINK_ID> --expected-revision <N> [--yes]`

---

## 9. Rollout, Local Provider Deliverable & Rollback Plan

1. **Deploy all NyxID replicas first (default-off + old-writer drain):** Roll out the new backend binary across all API replicas and workers with `experimental:org-credit-funding` disabled (`default_enabled: false`) and `LAGO_WALLET_TRANSFER_CAPABILITY=disabled` (default) until `billing:org-credit-funding-v1` serving readiness activates (automatic observed replica convergence and durable capability activation).
2. **Grant transfers & linked grant funding are immediately live-capable:** Once `billing:org-credit-funding-v1` is serving-ready, `experimental:org-credit-funding` is enabled for the pilot cohort, and issuers opt `SelectedUsers` personal grants/schedules into `allow_org_transfer: true`, manual grant transfers and grant-backed linked replenishment operate with zero external provider blockers.
3. **Local pinned Lago v1.50.0 (`32efd359`) deliverable vs production provider gate:**
   - The implementation includes a local pinned Lago v1.50.0 (`32efd35931cca340050c2623d811b14e75d78de9`) patch/extension (`wallet-transfer-v1`) + real Rails/PostgreSQL integration test suite locally (any local Ruby/PostgreSQL toolchain blocker must be surfaced transparently, never masked as verified). Carbon PM directly code-reviews both the Lago patch/tests and NyxID diff/tests.
   - Production Lago deployment is **not authorized**. Unpatched Lago instances keep `LAGO_WALLET_TRANSFER_CAPABILITY=disabled` and fail closed with `13600 CreditTransferUnsupported` (`501`) and `wallet_transfer_supported: false`.
4. **Rollback:** Disable `experimental:org-credit-funding` and `LAGO_WALLET_TRANSFER_CAPABILITY=disabled`, drain all non-terminal `billing_credit_transfers` and zero `active_wallet_transfer` locks before any binary rollback.

---

## 10. Implementation Sequence & Direct PM Review Order

1. **Stage 1 — Grant Transfer & Issuer Policy Backend (the implementation team):**
   - Finalize `CreditGrant` (`schedule_origin = None` on child grants, `SelectedUsers`-only `allow_org_transfer`, capped-grant ceiling rebasing, `BillingAllocationsEnabled` check), `CreditSchedule` & `CreditSchedulePeriod` (`allow_org_transfer` authoring + readiness + period freeze), `grants.rs` (`request_reclaim_tree` on `Consumed` roots for both `request_revoke_grant` and `revoke_grant_immediate`, `recover_unledgered_events` filter), and remove any `auth.mfa_enabled.is_none()` check in `handlers/billing_transfers.rs` (keeping `require_first_party_human` + live `UserType::Person` check).
2. **Stage 2 — Linked Funding Backend (the implementation team):**
   - Complete `billing_funding_link` indexes + `services/billing/funding_links.rs` (`create`, `update` with mandatory `consent_revision` bump + acceptance invalidation unless live Admin `attach_now`, `attach`, `pause`/`resume`, `disconnect` after membership loss, transactional `revoke_in_session` hooks in `org_service.rs`, `org_membership_authority.rs`, `personal_erasure_service/local.rs`, replenishment worker + reconciler sweep, UTC period rollover, grant + `wallet-transfer-v1` execution) + `handlers/billing_funding_links.rs`, `routes.rs`, `api_docs.rs`.
3. **Stage 3 — Local Pinned Lago Extension + NyxID Wallet Transfer & Lot-Expiry Engine (the implementation team / the implementation team):**
   - Build local pinned Lago v1.50.0 (`32efd359`) `wallet-transfer-v1` patch (`POST/GET /api/v1/wallet_transfers` + `POST/GET /api/v1/wallet_expirations`, PostgreSQL `wallet_transfers` & `wallet_expirations` receipt tables, `Customers::LockService` + traceable wallet locks, exact `decimal(30,5)` + integer-cent validation, specific-inbound `TrackConsumptionService`/`VoidService` lot consumption/expiry so provider-`granted` lots are never mis-consumed, settled `purchased` destination fragments without `BillPaidCreditJob` or `consumed_credits` inflation, `after_commit` hooks) + real Rails/PostgreSQL RSpec integration tests.
   - Complete NyxID `errors/mod.rs` (`13600 CreditTransferUnsupported`, `501`), `lago_client.rs` (`LAGO_WALLET_TRANSFER_CAPABILITY=v1`, `create_wallet_transfer`/`wallet_transfer_receipt` + `expire_wallet_lots`/`wallet_expiration_receipt`), `transfers.rs` (`Pending → SourceHeld → ProviderCommitted → Completed`, lock-serialized `POST` replay on timeout, `startup_diagnostics`), `webhook.rs`, `account_reconciliation.rs`, `topup_expiry.rs` (replay-safe lot-targeted expiry with zero generic-void fallback for transferred lots), `reservation.rs`, `reconcile.rs`.
4. **Stage 4 — UI, CLI, Docs & Direct Carbon PM Code Review (the implementation team / the implementation team):**
   - Frontend (`DESIGN.md` + `useAppForm`, Studio + Assistant parity), CLI (`nyxid billing` subcommands + wiremock tests), docs (`BILLING_EXACT_ACCOUNTING.md`, `BILLING_OPERATIONS.md`, `BILLING_UI_GLOSSARY.md`, `ENV.md`, `API.md`, `AGENTS.md`), full verification run, and direct Carbon PM review of both the Lago patch/tests and NyxID diff/tests until all findings/nits are resolved.

---

## 11. Mandatory Verification & Test Matrix

### 11.1 Local Pinned Lago v1.50.0 (`32efd359`) Rails + PostgreSQL Integration Tests
- Atomic `POST /api/v1/wallet_transfers` across multiple settled `purchased` source lots creates one source outbound transfer and settled `purchased` destination fragments preserving `original_settled_at` / provenance, creates **zero** invoices / `BillPaidCreditJob`s, leaves `consumed_credits` unchanged, and returns immutable receipt.
- **Mixed-wallet explicit lot-targeted expiry (`POST /api/v1/wallet_expirations`):** On a wallet holding BOTH provider-`granted` inbound credits AND direct/transferred `purchased` inbound fragments (including partial prior usage), expiring a due `purchased` fragment depletes ONLY that named `purchased` fragment's `remaining_credit_amount` while leaving `granted` inbound lots untouched; repeated/ambiguous replay returns the identical receipt (`200 OK`) without double-expiring; concurrent usage/void/transfer writers serialize cleanly via `Customers::LockService`.
- Replay idempotency & concurrency: concurrent/retried `POST` with identical `(organization_id, operation_id)` + payload returns the exact same receipt (`200 OK`) and debits/credits once; mismatched payload returns `409 Conflict`; `GET` receipt endpoints return `404` before commit and identical receipt after commit.
- Validation: mismatched currency/rate, non-active/non-traceable wallets, granted/unsettled/insufficient source or expiry lots, >5dp credits, or sub-cent monetary residue under `rate_amount` fail with `422` and zero DB mutation.

### 11.2 NyxID Backend Financial, Concurrency, Authority & Recovery Tests (Real MongoDB Replica Set `27019`)
- **Grant policy, extreme `Credits` bounds, conservation & restrictions:**
  - Legacy grant (`allow_org_transfer: false`) rejected; authoring `allow_org_transfer: true` on grants or schedules requires `billing:org-credit-funding-v1` serving readiness (`503` when unready) AND `SelectedUsers` personal recipients (`400` on `OrgMembers`, `Groups`, `AllUsers`, or org recipients); schedule freezes `allow_org_transfer` per period; child grant sets `allow_org_transfer = false` (2nd hop rejected) and **`schedule_origin = None`** (two partial transfers from one scheduled grant to the same org both succeed and leave `count_period_grants` / `list_grants(schedule_id)` unpolluted!).
  - Uncapped partial transfer preserves `scope`, `expires_at`, `granted_by`; posts balanced `credit_transfer_grant` without touching `platform:promotions`; `free_grants::report` unchanged; `account_reconciliation::run_once` passes (`Ok`).
  - Capped grant (`service_limits` non-empty): partial transfer rejected (`400`); transfer while `reserved > 0` rejected (`400`); transfer when `realizable == 0` or `BILLING_ALLOCATIONS_ENABLED=false` rejected; full-remainder transfer rebases `dest.service_limits` to `limit = min(rule_available, amount)`, `consumed = 0`, `reserved = 0` (retaining `limit = 0` for exhausted caps so exhausted services stay blocked!), tested at both zero-ceiling and extreme `Credits` bounds (near `MAX_GRANT_CREDITS` and `Credits::MAX_PICO` arithmetic helper unit tests verifying zero `i128` overflow).
  - Concurrent usage reservation + grant transfer serialize cleanly; concurrent `request_revoke_grant` + grant transfer serialize cleanly; reclaiming a **fully-transferred `Consumed` parent grant** (both `request_revoke_grant` and `revoke_grant_immediate`) fences the root and reclaims active transferred org children without double-debiting the zeroed root.
- **Purchased wallet transfer — BOTH default-off (`LAGO_WALLET_TRANSFER_CAPABILITY=disabled`) AND `wallet-transfer-v1` modes:**
  - Default-off mode (`LAGO_WALLET_TRANSFER_CAPABILITY=disabled`): `GET /transfers/sources` reports `wallet_transfer_supported: false`; `POST /transfers` (`source_kind: "wallet"`) and wallet-sourced funding link return `501` (`13600 credit_transfer_unsupported`) and NEVER invoke `void_wallet_credits` or `granted_credits`.
  - Strict `wallet-transfer-v1` contract-fake / `wiremock` mode:
    - Sub-cent / >5dp precision (`"1.001"`, `"1.00001"`, `"1.000001"`) rejected with `400` (no silent rounding); `overdraft_cap_credits` excluded.
    - Exact conservation alongside concurrent usage reservation/settlement; `pending_transfer_out_credits` prevents overspend; `webhook::apply_balance` and `account_reconciliation` defer while `active_wallet_transfer` is held and pass (`Ok`) after commit + deferred refresh.
    - Crash/timeout injection:
      1. Timeout on `POST /wallet_transfers` where provider DID commit → reconciler checks `GET /wallet_transfers/{operation_id}`, finds immutable receipt, advances `ProviderCommitted → Completed` with zero double-debit/double-credit.
      2. Timeout on `POST /wallet_transfers` where `GET` initially sees `404` (including delayed in-flight commit simulation) → reconciler NEVER releases `SourceHeld` on `404`; replays `POST` with identical `operation_id`, completing exactly once.
      3. Definitive synchronous `POST` `422` rejection → releases `pending_transfer_out_credits`, both `active_wallet_transfer` locks, and link budget; marks `Failed`.
      4. `409` payload mismatch → transitions `ManualReviewRequired`, keeps fences, surfaces in `startup_diagnostics`.
      5. Crash between `ProviderCommitted` and `Completed` → reconciler finishes exact-delta commit, `credit_transfer_wallet` ledger entry, checkpoints, and `billing_transferred_purchase_lots` idempotently.
    - **Lot-targeted expiry, mixed-wallet safety & recovery:** On an org wallet holding provider-`granted` credits + direct purchases + a transferred lot settled 364 days ago (with partial prior usage and active holds), `topup_expiry` calls `expire_wallet_lots` (NEVER generic `void_wallet_credits`), leaves `granted` lots untouched, respects protected holds, recovers cleanly from timeout/repeated expiry via `wallet_expiration_receipt` + idempotent replay, fails closed with Integrity diagnostic if capability is disabled after transfer, and keeps `account_reconciliation` and `ledger::verify_chain` passing (`Ok`).
- **Linked replenishment, two-sided consent & lifecycle fencing:**
  - Member creates `PendingOrgApproval` link → Admin attaches with matching `expected_consent_revision` → `Active`; stale `consent_revision` rejected (`409`); Admin `attach_now: true` activates in one tx.
  - **Policy edit invalidation:** Donor editing caps/thresholds/sources/expiry/cooldown on an `Active` link bumps `consent_revision` and resets `status -> PendingOrgApproval` (even for tightening edits, unless donor is a live Org Admin passing `attach_now: true`); edit while `active_replenishment_transfer_id.is_some()` rejected (`409`).
  - **Post-membership disconnect:** Donor removed from org has link auto-revoked; if any non-revoked link exists or donor queries own links, donor can still list own links and call `disconnect` without org membership.
  - Org uses own funds first; auto-replenishment triggers only below threshold; concurrent workers never exceed `period_limit`, `total_limit`, or `active_replenishment_transfer_id`; UTC period rollover handles in-flight transfers without corrupting counters.
  - Concurrent `org_service::revoke_membership`, Admin demotion (`update_membership`), admin disable / deletion (`fence_person_authority_loss`), and `delete_org_user` serialize via `org_membership_authority` fences, revoke links transactionally, scrub `note` on personal erasure, and block org/user deletion while transfers are non-terminal.
  - `BillingOwnerResolver` and `ExecutionLane::OrgChannelGuest` tests prove payer isolation is untouched.
- **Auth & privacy:**
  - `require_first_party_human` rejects API keys, delegated OAuth tokens (`account:read`), third-party OAuth client tokens, service accounts, relay tokens (`403`); first-party human session WITHOUT MFA (`mfa_enabled == None` in unit fixtures and `Some(false)` in integration) works cleanly (proving `mfa_enabled` is never misused as a human-session check!).
  - Viewer, non-member, and Platform Admin without org membership rejected (`403`). Non-admin Member can contribute and read own contributions (`mine_only=true`) but is `403` on org billing endpoints and org-wide history. Non-donor Org Admin never receives donor personal balance fields.

### 11.3 UI & CLI Tests
- **Frontend (Vitest + RTL + `npm run lint` + `npm run build`):**
  - Personal vs Org Admin Add credits; Review & Confirm step; unavailable wallet reason when `!wallet_transfer_supported`; capped full-transfer-only grants; destination org switching isolation (`key={ownerId}`); Studio (`presentation="page"`) & Assistant (`presentation="panel"`) parity; Member `Contribute credits` on `org-detail.tsx` without org-admin calls; two-sided link pending-approval / attach / policy-edit re-approval warning / donor privacy; Admin grant & schedule `allow_org_transfer` (`SelectedUsers` only) toggle & consumed-parent reclaim button; `useAppForm` and `DESIGN.md` lint rules pass.
- **CLI:** Argument parsing, `require_human` gate, exact decimal validation, `--yes` / confirmation prompt, table & JSON output, and `501 credit_transfer_unsupported` surfacing for all transfer and funding-link commands.

Each party may pause a funding relationship independently. A donor or organization administrator can clear only their authorized pause; a self-sponsoring administrator represents both parties. Resume checks live rollout, readiness, and membership gates. Personal contributions retain their own receipts and donor-private grant identifiers. The bounded periodic sweep runs every five seconds in addition to the billing reconciler.
