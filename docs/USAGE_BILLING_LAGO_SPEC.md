# Implementation Spec: Usage Metering & Billing via Lago

> **Status:** v3 — implementation-ready. Implements [ADR-014 Rev 2](./ADR-014-usage-billing-lago.md).
> **Date:** 2026-06-23
> **Read first:** ADR-014 (decisions + the 12 Hard Requirements that gate "billable"). This spec turns
> those decisions into concrete modules, collections, signatures, insertion points, and a test plan.
> All file:line references are against the current tree and may drift — re-grep before editing.

> **Revision history.** v1 = first draft. v2 = pressure-tested by Claude + Codex GPT-5.5 + OpenCode
> GLM-5.2 (unanimous: architecture sound, not start-P1-ready). **v3 = those review resolutions
> (R1–R12) promoted inline** — the spec now reads as one coherent doc. Material corrections from the
> review: a metadata-only resolution phase precedes the gate (the old "gate in `execute_proxy_inner`"
> was not implementable); resale keys on a `CredentialClass` enum (not `has_server_credential`); settle
> debits locally and is idempotent (the repo has no Mongo transactions); `Forwarded` rows are never
> auto-freed; connection-shaped metering uses per-flush `transaction_id`s; Lago 422 is branched by
> sub-code; there is no `billable` field (it is `resale_billable` + plan-level platform).

## 0. Guiding constraints (from the ADR + reviews)

- **Build the meter before billing.** The unified meter ships and is verified _before_ any service can
  charge (Hard req. 1, 12).
- **Money correctness over convenience.** Durable-before-forward, stable per-request/per-layer
  `transaction_id`, reserve-then-true-up funding with an immediate local debit, bidirectional Lago
  reconciliation, idempotent settle (no DB transactions exist in this repo).
- **Thin Lago client, NyxID-owned gate/ledger.** No rating/invoicing/dunning in NyxID. NyxID may cache
  Lago's rate card _read-only_ (approximate) only to size reservations and bound the cap.
- **Cross-instance, no per-process state.** All billing state in MongoDB (Oracle-queue precedent,
  CLAUDE.md §11). Atomic ops via `find_one_and_update`.
- **Two layers.** _Resale_ (catalog-level, only when NyxID supplies the credential) vs _platform_
  (plan-level, any proxied request). Independent line items, independent `transaction_id`s.
- **Metadata before secrets.** Entitlement and owner resolution run on a metadata-only route context
  that does **not** decrypt credentials; credential decryption + reservation happen just before the
  send, per path.

## 1. Phasing

Each phase is independently shippable and leaves the system correct. Nothing charges until P3.

| Phase                        | Deliverable                                                                                                                                                                                                                                                                                                                                                                | Hard reqs          | Self-contained?                                                 |
| ---------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------ | --------------------------------------------------------------- |
| **P1 — Unified meter**       | Metadata route context (§4.0) + one meter per path writing a durable `usage_meter` ledger (capture only, **no wallet, no gate, no Lago**). `billing_owner_id`, `billing_request_id`, per-layer/per-flush `transaction_id`, request/byte counters, `CredentialClass` resale signal. `ServiceBilling` catalog field + write surfaces + anonymous-incompatibility validation. | 1,2,3,5,6,7,8,9,12 | Yes — `wallet_id`/`reserved_credits` are `Option`, unused in P1 |
| **P2 — Lago sink + display** | `LagoClient` + idempotent (GET-or-create) provisioning + event push + bidirectional reconcile + dead-letter. A Lago-compatibility spike (§11) precedes freezing the client signatures. Read-only `billing` block in API/UI.                                                                                                                                                | 11                 | Yes — builds on the P1 ledger                                   |
| **P3 — The gate**            | `billing_wallet` + entitlement (fail-closed, on route context) + reserve-then-true-up funding (local debit, idempotent settle) + cached rate card + overdraft cap + conditional fail-open. `BILLING_ENABLED` flips charging on.                                                                                                                                            | 4 + D4             | Needs P2                                                        |
| **P4 — Surfaces + backfill** | Billing UI (credits, invoices, per-service cost), CLI, top-up, one-time Lago backfill of existing owners.                                                                                                                                                                                                                                                                  | —                  | Needs P3                                                        |

## 2. Module map

```
backend/src/
  models/
    service_billing.rs        # ServiceBilling sub-struct (on DownstreamService) + BillingMetric
    usage_meter.rs            # UsageMeterRow + BillingLayer, UsageStatus, CredentialClass
    billing_wallet.rs         # BillingWallet (P3)
    billing_rate_cache.rs     # BillingRateCache (P2/P3)
  services/
    billing/
      mod.rs                  # BillingService facade
      route_context.rs        # metadata-only resolution → BillingRouteContext (§4.0)
      meter.rs                # MeteredProxyContext + open/settle/fail (§4.3)
      reservation.rs          # atomic reserve / idempotent settle against BillingWallet (§5.1) (P3)
      owner_resolver.rs       # BillingOwnerResolver (§6)
      lago_client.rs          # LagoClient — stateless I/O (P2)
      reconcile.rs            # bidirectional sweep + dead-letter (§7) (P2)
  handlers/billing.rs         # GET usage/wallet, POST top-up (P2/P4)
  errors/mod.rs               # 11300–11399 block (§8)
  db.rs                       # indexes (§3)
  config.rs                   # env (§9)
```

`AppState` gains `pub billing: Arc<BillingService>` (constructed before the `AppState` literal in
`main.rs`, mirroring `node_ws_manager`/`encryption_keys`).

## 3. Data model

### 3.0 Shared types

```rust
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, ToSchema, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum BillingMetric { #[default] Tokens, Requests, Bytes, InputTokens, OutputTokens, CacheReadTokens, CacheWriteTokens, Images }

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum BillingLayer { Platform, Resale }

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum UsageStatus { Reserved, Forwarded, Finalized, Failed, Abandoned, DeadLetter }

/// The FINAL resolved credential class (computed AFTER agent override + node/direct resolution).
/// Resale charges apply ONLY to `NyxidManagedMaster`. (R2 — replaces `has_server_credential`.)
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum CredentialClass {
    NyxidManagedMaster,        // catalog master credential NyxID owns/pays for → resale-eligible
    NyxidPlatformOauthApp,     // shared OAuth app, user-authorized token  → platform only
    UserOwned,                 // user-stored BYO key (UserApiKey)        → platform only
    AgentOverrideUserOwned,    // per-agent binding swapped in a user key  → platform only
    NodeManaged,               // credential lives on the node            → platform only
    NoAuth,                    // no credential                           → platform only
}

pub struct PlatformUsage { pub requests: i64, pub bytes: i64 }
pub struct ResaleUsage   { pub metric: BillingMetric, pub quantity: i64 }
pub struct ResaleSpec    { pub metric: BillingMetric, pub lago_metric_code: String }
```

### 3.1 `ServiceBilling` (catalog pricing and resale)

The stored optional `DownstreamService.billing` retains all legacy fields:
`platform_billable`, `platform_metric`, `platform_pricing`,
`platform_pricing_cleanup_metric_code`, `resale_billable`, `resale_metric`, and
`lago_resale_metric_code`. Absent billing remains free. NyxID-authored legacy
platform prices use `platform_svc_{slug}`; legacy plan-authored rates remain valid.

`ServiceBilling.byok_pricing` and `platform_key_pricing` are optional `LanePricing`
blocks. Existing `metric`, decimal `credits_per_unit`, `lago_metric_code`, `sync_status`
and `sync_error` fields remain the primary component. Optional/defaulted `components`
adds objects with those same five fields. Metrics must be unique across the primary
and additional components of each lane. Supported units are `tokens` (provider total),
`requests`, `bytes`, `input_tokens`, `output_tokens`, `cache_read_tokens`,
`cache_write_tokens`, and `images`. Legacy `platform_metric` and `resale_metric` still
accept only tokens/requests/bytes. Backend `BillingMetric` metadata and frontend
`schemas/billing-metrics.ts` / CLI `commands/billing_units.rs` centralize unit names and labels.

| Final credential class                                                | Lane              |
| --------------------------------------------------------------------- | ----------------- |
| UserOwned, NyxidPlatformOauthApp, AgentOverrideUserOwned, NodeManaged | BYOK              |
| NyxidManagedMaster                                                    | Platform key      |
| NoAuth                                                                | None (meter only) |

At least one configured lane selects lane mode. A missing matching lane is free,
even if legacy platform billing is enabled. While the selected lane's primary is
pending or failed, the whole lane uses the legacy configuration (or is free);
all additional components are ignored, even if synced. Once the primary is synced,
it and every synced additional component create separate platform usage rows using
their own metric/code. Unsynced additional components are free until they sync and
never add a legacy charge. For example, a synced input primary and pending output
component charges only input; after output syncs, both charge. Total `tokens` is
charged only when explicitly configured.
With no lanes, legacy behavior is unchanged. Resale remains independent. The
`platform_charge_nyxid_credentials_only` restriction still applies after lane selection.

Stable primary Lago codes remain `platform_svc_{slug}_byok` / `platform_svc_{slug}_pk`;
additional components use `platform_svc_{slug}_{byok|pk}_{metric}`. Each price has its
own rate-cache row and synchronization state. Removed components are recorded in
server-owned `component_cleanup_metric_codes`, including when their entire lane is
removed. The same pricing synchronizer, full Lago plan charge array with IDs, and
reconcile interval handle all charges. Price/metric/code fences prevent stale admin
sync completions from activating obsolete prices; stale writes after removal restore
cleanup intent. Clients cannot control metric codes, sync state, or cleanup markers.

Older admin payloads omitting lanes or nested `components` preserve them. A null lane
clears the entire lane; `components: null` or `[]` clears only additional components.
Lane-only edits preserve omitted legacy fallback and resale fields. Legacy-only edits
retain their historical full-block behavior while preserving omitted lanes.

Capture checks token-family and image metrics on **both** configured lanes, including
pending components and non-`llm-` slugs. JSON, accumulated SSE, realtime WS, node and
MCP paths feed normalized `PlatformUsage` classes. OpenAI cached prompt/input tokens
and Gemini `cachedContentTokenCount` are subsets of input and are subtracted from
priced `input_tokens`, clamped at zero. Anthropic cache-read/cache-creation counts
are outside input and are kept separate without subtraction. Output tokens are their
own class. `TokenBreakdown` preserves provider accounting for display; normalized
classes are priced. Successful OpenAI `/images/generations`, `/images/edits`, and
`/images/variations` responses count `data[]` entries, including paths with proxy or
version prefixes; image usage can also populate all token classes. Completed image
SSE events count once per image index; partial previews do not count. Capture uses
existing bounded bodies/buffers and never reads an additional response body. MCP
estimates tokens only for token-family services when reported usage is absent.
Without provider-reported usage, input/output/cache token classes are zero while
legacy `tokens` still uses the byte estimate, so per-class pricing requires
providers that report usage.

Multi-component admission reads paid rates together and requests generic
fallbacks only for missing model prices. It evaluates current recipient
membership once for all eligible allowance metrics per funding attempt.
Each layer keeps its original order and price checks. The funding transaction
still checks availability before reserving benefits.

Each platform component has independent allowance -> grant -> wallet funding,
settlement, ledger reference and Lago event. The primary transaction identity remains
unchanged; additional rows append `:component:{metric_code}`. A durable primary-row
`pending_platform_usage` snapshot lets reconciliation finish partially materialized
component settlements. The `pending_platform_usage_recovery` partial index on
`usage_meter.pending_platform_usage` matches the recovery query's BSON object
predicate. Missing and null snapshots have no entry. Materialization unsets the
snapshot, removing its entry. Repeated opens/settlements reuse the same identities.
Estimates use an opt-in bound on ordinary POST text-generation gateway, token-capturing or
token-resale proxy (including pool gateway ingress), and NyxAgent egress routes:
chat completions, completions, Responses (including compact), Messages and Gemini
generate/streamGenerateContent. Input is request bytes / 4 rounded up (minimum one
for a nonempty body), excluding JSON strings of at least 1 KiB that are pure base64
or base64 data URIs and adding 1,600 input tokens per excluded payload, capped at
the configured LLM body limit / 4. Base64 uses only `[A-Za-z0-9+/=_-]`; a data URI
requires `data:`, a header of at most 128 bytes ending in `;base64` with no ASCII
whitespace, a comma and a nonempty base64 payload. Ordinary `data:` text and pasted
SSE remain text. Streamed bodies use Content-Length when available, otherwise zero
input. Output accepts only positive integer caps for the matched protocol:
Responses uses `max_output_tokens`; chat completions/completions uses the maximum
of `max_completion_tokens` and `max_tokens`; Messages uses `max_tokens`; Gemini uses
`generationConfig.maxOutputTokens`. Duplicate numeric fields retain the maximum
positive value; absent, non-positive or malformed caps default to 4,096. Caps are
clamped to 1..131,072. Only chat completions/completions uses `n` and only Gemini
uses `generationConfig.candidateCount`, clamped to 1..16; other protocols use one
candidate. Only Gemini adds positive `thinkingConfig.thinkingBudget` (within
`generationConfig`), up to 131,072 tokens per candidate before multiplication.
`tokens` reserves input + output, `input_tokens` reserves input and `output_tokens`
reserves output, including standalone legacy and resale token layers even when
the platform metric is requests or bytes. Cache-read/write reserves one because
input already covers cache quantities. Images use positive `n` (default one);
requests and bytes reserve one. Text bounds and image counts share one parse;
other routes parse `n` only when an active platform price uses images. Other
non-text routes retain their existing estimates and standalone legacy/resale
one-unit gate. Larger token holds can exhaust allowance/grant headroom and spill
to the wallet or refuse with 402 even when actual usage would fit; explicit
output caps limit that hold.
Settlement returns unused holds. Zero final units release every hold
and emit no Lago event. Platform-key execution still bills the acting person.

An allowance may select any configured primary/component unit on either lane, plus
the legacy fallback while any lane primary is unsynced (or when no lanes exist).
An unsynced additional component never re-enables the fallback metric. Admin service
responses expose this computed, non-stored list as `allowance_metrics`; the allowance
dialog consumes it directly. Allowances fund only identical-metric usage rows.
Omitted allowance metric defaults to BYOK primary, then platform-key primary,
then legacy; `effective_platform_metric` remains this display default.
Existing allowances preserve their stored unit on unrelated edits. Periods, recurrence,
grant expiry and operation dedupe identities are unchanged. Exact accounting adds versioned ledger postings.

Unit prices support `PRICE_FRACTIONAL_DIGITS = 12` and at most 1,000,000 credits/unit.
The normalized exact decimal goes to Lago. Optional `credits_per_unit_pico` (10^-12
credits) is preferred in cache/funding/reservations; legacy `credits_per_unit_micros`
is still populated by truncation for rolling compatibility. Missing precise fields
use the old micro rate exactly. Money uses checked i128 picocredit `Credits`,
Decimal128 credits in MongoDB, and decimal strings in JSON. Funding calculates
cost once and subtracts allowance and grants to obtain the exact wallet debit.
Lago quantities floor cumulatively with durable owner/metric/rate carry; they do
not round up per row. Balanced v2 ledger postings cover every balance movement;
v1 canonical bytes remain unchanged. See [exact accounting](BILLING_EXACT_ACCOUNTING.md).

**Rollout:** upgrade ALL replicas before authoring component prices, allowances
using new metrics, or prices beyond six fractional digits. Old binaries cannot deserialize the new enum variants or charge
additional components. The 0.31 exact-accounting cutover requires draining old billing writers before
starting the migration with `BILLING_EXACT_CUTOVER_DRAINED=true`; subsequent
new-version replicas resume the recorded background migration. Pending cutover
returns 503 for billed admission and pauses money sweeps; the server, nonbilling
traffic and legacy-tolerant UI reads remain available. Malformed documents are
isolated and reported through Integrity while other rows continue migrating.
Old binaries fail to read migrated amounts and must not be restarted. See the
exact-accounting deployment contract.

**"Billing-active" rollup (R7).** A request is _billing-active_ iff `ServiceBilling.resale_billable`
(and the resolved credential is `NyxidManagedMaster`) **OR** the resolved billing owner is on a
platform-metered Lago plan. The `BILLING_ENABLED` startup invariant (§9) refuses to serve a
billing-active request unless the meter+ledger (P1) and, for charging, the gate (P3) are wired —
fail-closed at catalog read.

**Write surfaces (R10) — not just the model field.** `handlers/services.rs` enumerates fields
manually, so P1 must also add `billing` to `CreateServiceRequest` (`services.rs:37`),
`UpdateServiceRequest` (`:233`), `ServiceResponse` (`:135`); set it in the field-by-field create
(`:977`), the manual `set_doc` update (`:1333`), and `service_to_response_with_viewer`
(`services_helpers.rs:240+`); and surface it in the catalog + CLI.

**Anonymous incompatibility (Hard req 9) is bidirectional (R10).** Reject `resale_billable=true` when
the service has enabled anonymous endpoints (in `services.rs`), AND reject enabling an anonymous
endpoint when `resale_billable` (in `admin_anonymous_endpoints.rs`) — extend
`validate_*_anonymous_compatibility` (`anonymous_endpoint_service.rs:104/113`). Returns 11304 (HTTP 400) at write time. Public/anonymous proxy (`public_proxy.rs`, no `AuthUser`) can therefore never be
billing-active.

For shared OAuth apps (including X), admins can opt into
`ServiceBilling.platform_charge_nyxid_credentials_only` alongside `platform_billable`
and a per-request `platform_pricing`. The flag defaults to false, preserving existing
platform billing. When true, only `NyxidManagedMaster` and `NyxidPlatformOauthApp`
(`UserApiKey.credential_source = "platform"`) qualify for platform charges; BYO and
legacy untagged keys, agent overrides, node-managed credentials and no-auth requests
remain metered without platform charges. Apply the restriction after lane selection,
so a configured BYOK lane cannot bypass it. Shared-app OAuth retains its prior
user-token price lane for compatibility. Resale still requires `NyxidManagedMaster`.

### 3.2 `usage_meter` — durable ledger + reservation lifecycle

One row per `(billing_request_id, layer, component)` for request-shaped paths;
legacy/primary transaction IDs remain unchanged. Additional platform components append
`:component:{metric_code}`. Connection identifiers retain their flush identity; per
`(billing_request_id, layer, flush_seq)` for connection-shaped paths (R4 — otherwise Lago dedups all
flushes after the first). Written **before** the downstream send (record-before-forward).

```rust
// models/usage_meter.rs  — COLLECTION_NAME = "usage_meter"
pub struct UsageMeterRow {
    #[serde(rename = "_id")] pub id: String,            // uuid
    pub transaction_id: String,                          // "{billing_request_id}:{layer}[:{flush_seq}]"
    pub billing_request_id: String,                      // stable; NOT the node wire request_id (R8)
    pub layer: BillingLayer,
    #[serde(skip_serializing_if = "Option::is_none")] pub flush_seq: Option<i64>, // connection-shaped only
    pub billing_owner_id: String,                        // wallet owner (NOT actor)
    #[serde(skip_serializing_if = "Option::is_none")] pub wallet_id: Option<String>,   // None in P1
    pub actor_user_id: String,                           // attribution only
    #[serde(skip_serializing_if = "Option::is_none")] pub api_key_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub service_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub service_slug: Option<String>,
    pub metric: BillingMetric,
    pub lago_metric_code: String,
    pub credential_class: CredentialClass,               // resale only when NyxidManagedMaster
    #[serde(skip_serializing_if = "Option::is_none")] pub model: Option<String>,
    #[serde(default)] pub reserved_credits: Credits,         // 0/unused in P1 (no wallet); set in P3
    #[serde(skip_serializing_if = "Option::is_none")] pub quantity: Option<i64>, // actual metered (settle)
    #[serde(default, skip_serializing_if = "Option::is_none")] pub pending_resale_quantity: Option<i64>, // multi-layer settle outbox marker
    pub status: UsageStatus,
    pub forwarded: bool,                                  // true once the downstream send fired (R3.3)
    pub released: bool,                                   // hold released? (idempotent settle guard, R3.2)
    pub lago_acked: bool,
    pub attempt: i32,
    pub settlement_attempts: i32,
    pub settlement_next_retry_at: Option<DateTime<Utc>>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")] pub created_at: DateTime<Utc>,
    #[serde(with = "bson::serde_helpers::chrono_datetime_as_bson_datetime")] pub updated_at: DateTime<Utc>,
    #[serde(default, with = "bson_datetime::optional")] pub finalized_at: Option<DateTime<Utc>>,
    #[serde(default, with = "bson_datetime::optional")] pub expires_at: Option<DateTime<Utc>>, // TTL, set by sweep on terminal+acked
    #[serde(skip_serializing_if = "Option::is_none")] pub last_error: Option<String>,
}
```

**Lifecycle.** `Reserved` (hold placed, before send) → set `forwarded=true` immediately before the
downstream send → `Forwarded` → on response, meter actual `quantity`, idempotent settle → `Finalized`
→ push to Lago → `lago_acked=true`. Error: downstream failure with `forwarded=false` → `Failed`
(release hold). **Crash recovery (R3.3):** the sweep may release/abandon `Reserved` rows
(`forwarded=false`, never sent — safe). Forwarded rows use the
[ordinary task-exit/generation-death ending rule](BILLING_EXACT_ACCOUNTING.md#d2-funding-conservation-and-recovery):
recorded final evidence settles first; eligible genuinely unknown consumption is
waived through a fenced, audited terminal decision. Dedicated protocols retain
their own recovery rules.

**Indexes** (`db.rs`, mirroring oracle patterns at `db.rs:1715-1743`):

- unique `{ transaction_id: 1 }` — idempotency / no double-row.
- `{ status: 1, lago_acked: 1, updated_at: 1 }` — reconcile/dead-letter sweeps.
- The partial `usage_meter_push_due` index orders finalized, released, unacknowledged
  rows by `updated_at` when wallet and quantity are present and non-null. The
  push still checks both values, the grace period and Sandbox eligibility.
  [Background setup](DEPLOYMENT.md#automatic-setup) leaves the existing indexes
  available during rollout.
- sparse `{ pending_resale_quantity: 1 }` — incomplete multi-layer intent materialization.
- `{ billing_owner_id: 1, created_at: -1 }` — per-owner usage queries / display.
- TTL `{ expires_at: 1 }` expire-after 0 (the reconcile sweep sets `expires_at` on terminal+acked rows).

### 3.3 `billing_wallet` — cached balance + cap + Lago customer mapping (P3)

```rust
// models/billing_wallet.rs — COLLECTION_NAME = "billing_wallet"
pub struct BillingWallet {
    #[serde(rename = "_id")] pub id: String,             // uuid
    pub owner_id: String,                                 // NyxID person/org user_id (unique)
    pub lago_customer_id: String,                         // == external_customer_id (unique)
    #[serde(skip_serializing_if = "Option::is_none")] pub lago_subscription_id: Option<String>,
    pub plan_kind: PlanKind,                              // Prepaid | Subscription | Hybrid
    pub balance_credits: Credits,                             // last value SYNCED from Lago
    pub reserved_credits: Credits,                            // open holds (NyxID-owned)
    pub pending_lago_debits: Credits,                         // finalized-but-not-yet-synced burns (R3.1)
    pub has_payment_instrument: bool,                     // gates conditional fail-open
    pub overdraft_cap_credits: Credits,                       // money-denominated, via rate cache
    pub suspended: bool,
    pub collection_state: CollectionState,               // Good | PastDue | Suspended
    #[serde(with = "...chrono_datetime_as_bson_datetime")] pub balance_synced_at: DateTime<Utc>,
    #[serde(with = "...chrono_datetime_as_bson_datetime")] pub created_at: DateTime<Utc>,
    #[serde(with = "...chrono_datetime_as_bson_datetime")] pub updated_at: DateTime<Utc>,
}
```

**Availability (R3.1):** `available = balance_credits − reserved_credits − pending_lago_debits`.
`balance_credits` is authoritative-from-Lago (synced by sweep); `reserved_credits` are open holds;
`pending_lago_debits` is the sum of finalized-but-unsynced burns so availability drops _immediately_ at
settle (not only at the next sync — without this, the next request reserves the same money). The
periodic sync sets `balance_credits` from Lago and zeroes the `pending_lago_debits` it has accounted
for. **Indexes:** unique `{ owner_id: 1 }`, unique `{ lago_customer_id: 1 }`.

### 3.4 `billing_rate_cache` — exact Lago rate mirror

`BillingRateCache` keeps its `_id = {lago_metric_code}:{model|*}`, metric code, optional
model and BSON `synced_at`. It adds optional `credits_per_unit_pico: i64` alongside
legacy `credits_per_unit_micros: i64`. `UsageFunding` and `LayerReservation` carry both.
New code prefers pico (10^-12 credits); missing pico scales the legacy micro rate.
Optional BSON `retired_at` marks a row whose NyxID-authored price was removed: price
cleanup sets it instead of deleting the row, `fresh_rate` refuses it for new
reservations, and historical usage pricing (`/billing/usage`, admin usage, settlement
fallbacks) keeps reading it. A later full-row sync of the same code clears it.
Finish upgrading all backend replicas before removing prices: old replicas ignore
`retired_at` and could still reserve against a removed price until the rate TTL
(`BILLING_RATE_CACHE_TTL_SECS`, default 900s) expires, whereas deletion refused immediately.
NyxID's `PRICE_FRACTIONAL_DIGITS = 12`, maximum 1,000,000 credits/unit, fits i64.
Lago receives the normalized decimal string exactly, and `plan_rates` plus reconcile
preserve all 12 digits when mirroring it. External Lago rates outside the precise
field's supported numeric syntax/range fail the refresh rather than falling back.

Costs use checked Credits arithmetic with no per-event conversion. Legacy integer
response fields truncate only after exact aggregation. Grants and wallet remainders
move precisely the funded amount, including fractions below one microcredit.
See §3.1 and BILLING_EXACT_ACCOUNTING.md for storage and upgrade requirements.

## 4. Metering — route context, per-path map, emit API (P1)

### 4.0 Metadata-only route context (R1)

Entitlement and owner resolution need the service/owner/credential-class **without** decrypting
credentials, and must run at a point that exists on every path. A metadata-only resolver yields:

```rust
// services/billing/route_context.rs
pub struct BillingRouteContext {
    pub billing_request_id: String,    // stable; minted once at the outer handler (R8)
    pub billing_owner_id: String,      // resolved billing owner (NOT actor) — see §6
    pub actor_user_id: String,
    pub api_key_id: Option<String>,
    pub user_service_id: Option<String>,
    pub catalog_service_id: Option<String>,
    pub service_slug: Option<String>,
    pub node_intent: NodeIntent,       // Direct | Node | NodeWithFallback
    pub auth_method: String,
    pub credential_class: CredentialClass,  // FINAL class, computed AFTER agent override (R2)
    pub resale: Option<ResaleSpec>,    // Some iff resale_billable && credential_class==NyxidManagedMaster
    pub platform_enabled: bool,        // owner's plan meters platform usage
}
```

Today resolution decrypts before returning direct targets (`proxy_service.rs:1750`); split a
metadata pass out of it (or compute the context from the already-resolved `pre`/`ProxyTarget` fields
**after** the agent-credential override at `proxy.rs:1289-1300`, where the final credential is known —
do **not** read the pre-override `has_server_credential`).

Token capture checks both configured lanes, regardless of catalog slug or price sync
state. JSON/SSE provider usage is authoritative. MCP keeps zero tokens for non-token
services unless a response actually reports usage; token-metered responses without
reported usage retain the existing estimate.

Mixed billing lanes may use different units. Allowances match the actual request's
selected platform metric at reservation and settlement. Admin allowance create/update
accepts optional `metric`, validated against configured lane units (plus a legacy
fallback unit while a lane primary is pending/failed). Omitted `metric` defaults to BYOK's unit,
otherwise platform key's unit, otherwise the legacy service default. Existing allowance
rows retain their original unit; the UI offers a unit selector for mixed lanes.

### 4.1 `MeteredProxyContext`

The emit-side handle, derived from `BillingRouteContext` + measured usage. `billing_request_id` is
minted ONCE in the outer wrappers (`proxy.rs:422/630` region) and threaded into `*_inner`,
`execute_proxy_inner`, and every spawned stream/bridge closure (`proxy.rs:2308` SSE, `1956` node
stream, `3326/3594` WS). It is **separate** from the node wire-protocol `request_id` (`proxy.rs:1816`),
which is deliberately regenerated per failover attempt (opposite lifecycle, R8).

### 4.2 Per-path resolve → gate → reserve → dispatch → settle (R1, R6)

There is **no single shared seam.** Each entry path owns its sequence; all call the same
`meter::{open, settle, fail}` (§4.3) and, in P3, the same `gate` (§5).

| Entry path                                                                                   | Resolve + gate/reserve site                                                                                                           | Dispatch / send                                                       | Settle (meter)                                                            | Shape                           |
| -------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------- | ------------------------------------------------------------------------- | ------------------------------- |
| `/proxy` (`execute_proxy_inner:1132`)                                                        | single fan-in ~`proxy.rs:1352` (after owner+credential-class+target resolved, **before** the WS/node/direct arms at `1662/1720/2236`) | `forward_request:2236` / node `send_proxy_request:1849` / WS bridges  | buffered `2455`; SSE task `2308`; node Complete `1869`, Streaming `1893`  | request (HTTP), connection (WS) |
| Codex/ChatGPT direct branch                                                                  | same fan-in                                                                                                                           | `send_to_chatgpt` (`proxy.rs:2150/2187`) — bypasses `forward_request` | in the ChatGPT translator finalize                                        | request                         |
| `/llm` gateway (`llm_gateway.rs:64/330`)                                                     | in `llm_proxy_request` ~`:265` (after resolution `:125`, before send)                                                                 | `forward_request:273/644` AND Codex branch `:224/634`                 | its existing extraction `:827-933` → meter                                | request                         |
| MCP (`mcp_service::execute_tool`)                                                            | **inside** `execute_tool` after target resolution, before node/direct dispatch (`mcp_service.rs:2372+`)                               | execute_tool's own node/direct forwarding                             | post-dispatch within execute_tool                                         | request (per tool call)         |
| SSH exec (`ssh_exec.rs:91`)                                                                  | before the exec call                                                                                                                  | `ssh_service` exec                                                    | on response (`metric=requests` or raw stdout/stderr bytes pre-truncation) | request                         |
| WS direct (`proxy.rs:3250`) / node (`3365`); SSH tunnel (`ssh_tunnel.rs:173`) / web terminal | at upgrade (reserve per-connection cap, R6)                                                                                           | bridge loop                                                           | periodic flush + settle on disconnect                                     | connection-session              |

**Metric capture.** Tokens reuse `llm_usage_service` (buffered + SSE accumulator). Requests = 1/call;
bytes = request/response length (HTTP) or `ConnectionUsageStats { frames_in/out, bytes_in/out,
duration }` (WS). **WS bridges today return only duration** (`proxy.rs:3036/3343/3617/3656`) → change
them to return/flush `ConnectionUsageStats`. **SSH tunnel + web terminal already keep byte counters**
(`ssh_tunnel.rs:375/529`, `ssh_web_terminal.rs:434/508`) — reuse them.

Drive metering on `ServiceBilling`/owner plan, never `slug.starts_with("llm-")` (Hard req. 6).

### 4.3 Emit API

```rust
// services/billing/meter.rs — writes are DURABLE (awaited), not fire-and-forget
pub async fn open(db, ctx: &BillingRouteContext) -> AppResult<()>;            // writes Reserved row(s); P3 also reserves §5.1
pub async fn mark_forwarded(db, billing_request_id) -> AppResult<()>;          // set forwarded=true, status=Forwarded, before send
pub async fn settle(db, ctx, platform: PlatformUsage, resale: Option<ResaleUsage>) -> AppResult<()>; // idempotent §5.1
pub async fn fail(db, billing_request_id, reason) -> AppResult<()>;            // only frees never-forwarded rows
```

`open()` and `mark_forwarded()` are awaited before the downstream send. `settle()` on a stream runs
inside the (already detached) stream task; durability for streams is **open-before-send + reconcile on
crash**, not a synchronously-durable settle (the `Forwarded`-not-auto-freed rule, R3.3, covers the
crash window). Keep a metadata-only audit event in parallel for the existing dashboards.

## 5. The gate (P3)

For a billing-active request, the gate runs on the `BillingRouteContext` at each path's resolve site
(§4.2). Two separate decisions:

```
gate(ctx):
  if not (ctx.platform_enabled or ctx.resale.is_some()): return Allow      # free request
  wallet = owner_resolver.resolve(actor, owner)                            # §6
  if wallet.suspended: return Deny(11307 WalletSuspended)
  # 1. ENTITLEMENT — always fail-closed (runs on metadata; no credential decryption needed)
  ent = entitlements.is_entitled(wallet, ctx.service)        # Lago entitlements API, always provider-validated
  if ent == Unknown (cold cache / Lago down) or NotEntitled: return Deny(11303 PlanEntitlementRequired)
  # 2. FUNDING — reserve-then-true-up
  est = rate_cache.estimate(ctx)                            # pessimistic; per-model max for tokens
  if reservation.try_reserve(wallet, est): return Allow     # §5.1 atomic
  if wallet.plan_kind == Prepaid: return Deny(11300 InsufficientCredits)
  if wallet.has_payment_instrument and reservation.try_reserve_overdraft(wallet, est): return Allow
  return Deny(11300)
```

The reservation gate batches waiting entitlement reads per Lago client,
owner and subscription before sending a GET. Later arrivals wait for a new GET.
Each caller has a single Lago HTTP timeout covering the queue and the provider
response. A timeout fails that caller without blocking later callers or publishing
an incomplete response. Up to 256 entries can retain a response of at most
16 KiB with an ETag for conditional validation for 30 seconds. A 304 with exactly one valid matching ETag or a new successful response is required for each later read. Errors,
empty results and no-store responses provide no reusable entry. Eligibility
observations and sandbox authorization continue to use independent live GETs.

Lago **unreachable**: entitlement fails closed; prepaid funding fails closed; card-backed funding
fails open up to the cap (D4). `BillingProviderUnavailable` (11302) only when an operator forces
fail-closed.

**Connection-shaped gate (R6):** for WS/SSH sessions, reserve a per-connection byte-cap up front
(== the owner's overdraft-cap slice), flush + true-up periodically, and kill the stream when
cumulative flushed bytes exceed `available`.

### 5.1 Atomic reserve + idempotent settle (current transaction contract)

Ordinary and durable public/pool/managed admission reserve allowance units,
allocation credits and wallet credits in the same MongoDB transaction as their
complete usage-meter rows. Machine admission joins the caller-owned lifecycle
transaction. No request forwards before this durable handoff commits. A failed
transaction rolls back every hold; there is no independent compensation that
could release another request's reservation. Concurrent duplicate admission
reuses only matching, complete durable meters, preserving the route's live
authority and provider-dispatch gates.

Wallet capacity subtracts request reservations, locally settled pending provider
debits and pending purchased-credit expiry. Overdraft requires a payment instrument
and the configured cap. Grant-funded work may proceed with a negative wallet
balance, but account suspension remains a gate before benefit funding. All money
uses checked exact Credits and Decimal128; legacy integer projections never drive
funding calculations.

Settlement owns a claim-fenced usage record. Grant and allowance resource locks
carry durable operation IDs; applying a resource change and recording its usage
history are recoverable steps. Acquiring a new operation conditionally writes the
usage row so claim takeover conflicts with stale work. A successor drains that
usage's existing resource locks before recomputing coverage from durable history.
Wallet funding is the exact remainder after allowances and grants; the final
split and cumulative Lago emission residue commit together. Resource locks and
terminal lifecycle markers remain until the corresponding journal entry is
durable. Recovery never repeats an already-recorded consume/release operation.

See [exact funding conservation and recovery](BILLING_EXACT_ACCOUNTING.md#d2-funding-conservation-and-recovery)
for the authoritative rate, carry, journal and migration contract. Historical
orphan holds without durable intent cannot be safely inferred from a concurrent
sum of active usage rows and are not automatically freed.

### 5.2 Credit allocation policies (current exact implementation)

The current transaction and claim-fencing contract is specified in [BILLING_EXACT_ACCOUNTING.md](BILLING_EXACT_ACCOUNTING.md#allocation-local-service-ceilings-and-reclaim); earlier no-transaction rollout notes in this spec describe the original design, not current admission. All financial holds and meter creation now commit together, with caller-owned transactions retained for Machine lifecycle admission. Allocation ceilings use exact decimal credits, share one grant total, and never create earmarked pots or account-wide spending policies.

Admin allocation API adds `GET /api/v1/admin/credits/allocations/summary`, `POST /api/v1/admin/credits/allocations`, `DELETE /api/v1/admin/credits/allocations/{grant_id}`, and `POST`/`PATCH /api/v1/admin/credits/allocations/schedules[/{schedule_id}]`. Existing grants/schedules/allowances endpoints and response identities remain supported. Authoring requests add optional canonical decimal `amount`, disjoint `service_limits` (`service_refs`, decimal `amount`, optional `label`) and stable UUID `request_id`. Read responses add rules and exact `held`, `reclaimed`, `terminal_amount` and `revoke_requested_at`; raw reservation and numeric legacy projections retain their contracts. Summary strings are exact and exclude future schedules and usage-unit allowances. Admin/Operator reads and one-time Credits Manager writes retain their existing ACLs; recurring and allowance writes are admin-only.

New policy mutations require the explicit backend capability. See [ENV.md](ENV.md#billing) for the all-writer upgrade requirement. User billing routes, top-up and navigation are unchanged by this admin feature.

## 6. `BillingOwnerResolver` (consumes `OwnerAccess`) (§6)

`org_service::resolve_owner_access` (`org_service.rs:1242`) is ACL-only — it returns
`OwnerAccess::{Direct, AsOrgAdmin, AsOrgMember, Forbidden}` and carries no wallet/policy. The resolver
maps that to a wallet:

```rust
pub struct ResolvedBillingOwner { pub owner_id: String, pub wallet: Option<BillingWallet>, pub pays: PaysFrom }
pub enum PaysFrom { Personal, OrgWallet { org_id: String } }  // MemberWallet DEFERRED (R9)
```

- `Direct` → personal wallet.
- `AsOrg*` → **org wallet** for org-owned credentials (`UserOwned`, `AgentOverrideUserOwned`,
  `NodeManaged`, and `NyxidPlatformOauthApp`).
- **Platform-key exception:** execution uses `BillingOwnerResolver::resolve_for_execution` with
  the final credential class, after agent overrides. `NyxidManagedMaster` always selects the
  requesting person's personal wallet and billing rollout, even when an org grant supplies
  access through an org-owned service. Other classes delegate to the resource-owner resolver
  and retain its org ACL. Approval ownership and rate limiting are independent and unchanged.
- **Legacy `DownstreamService` path (R9):** `effective_owner_for_approval` is `None` there (set only in
  the `pre_resolved` arm, `proxy.rs:1187`). Fall back to the **actor's personal wallet**, and treat
  legacy-path requests as platform-metered only (never resale). Document this; the legacy path is still
  active during migration (CLAUDE.md §8).

`billing_owner_id` is the wallet owner chosen here, **distinct from the actor** (today usage logs the
actor at `proxy.rs:2269`). Cache the resolution short-TTL; **membership revocation must invalidate it**
— `revoke_membership` (`org_service.rs:975`) needs an invalidation hook (else a revoked member keeps
drawing the org wallet for the TTL). Required for P3.

## 7. `LagoClient` (stateless I/O) + provisioning + reconcile (P2)

```rust
// services/billing/lago_client.rs — base_url + api key + http client; NO state
pub trait LagoApi {
    async fn ensure_customer(&self, owner: &OwnerProvisionInput) -> AppResult<String>;  // GET-or-create (R11)
    async fn ensure_subscription(&self, customer_id, plan_code) -> AppResult<String>;     // GET-or-create
    async fn record_event(&self, ev: &LagoEvent) -> AppResult<LagoAck>;                    // POST /events
    async fn record_events_batch(&self, evs: &[LagoEvent]) -> AppResult<Vec<LagoAck>>;     // fall back to loop if unsupported
    async fn current_usage(&self, customer_id, sub_id) -> AppResult<LagoUsage>;
    async fn wallet_balance_exact(&self, customer_id) -> AppResult<Credits>;
    async fn entitlements(&self, sub_external_id) -> AppResult<Vec<Entitlement>>;          // endpoint path version-dependent (R11)
}
```

**Idempotent provisioning (R11):** Lago `POST /customers`/`/subscriptions` conflict on an existing
`external_id` (not upsert), so `ensure_*` is GET-or-create (treat conflict as "exists"). Verify
`record_events_batch`, `wallet_balance`, and the entitlements endpoint path against the **installed**
Lago via the §11 spike before freezing these signatures.

**Automatic personal wallet lifecycle:** active Person signup commits an owner-unique
`billing_wallet_setups` obligation in the same majority transaction as the user,
including invited email/social signup. Provider calls stay outside that transaction;
a Lago outage does not undo signup. Human login attempts a bounded durable enqueue.
A server-only worker runs every five seconds under a renewable cluster lease, scans
100 active-person IDs per durable keyset page (wrapping at the end), and scans up
to 100 due candidates, admitting at most five real provisioning attempts per pass.
Disabled/ineligible rows do not consume that attempt budget. The durable account
row is the recovery responsibility
for old users, missed hooks, interrupted login and billing enablement. Reads never
create obligations. Discovery continues without an open client and is independent
of `BILLING_RECONCILE_INTERVAL_SECS`.

Before an automatic attempt, the worker checks the live active Person, personal
erasure fence, `BILLING_ENABLED`, provider configuration, personal billing rollout
and exact-accounting cutover. Organizations and service accounts are not automatic
targets. Disabled-rollout rows leave the active due queue; provider coordination
checkpoints remain intact. Discovery/login re-enrolls later enablement, and
disabled logins skip enqueue transactions. Discovery reads existing wallet and
setup owner keys by page and checks personal rollout and erasure candidates
only for owners missing both. Each selected person is checked again before
enqueue. The checkpoint follows the source page, including skipped owners.
If candidate selection fails, the worker checks every owner individually,
records individual failures and advances normally. Due setups still run.
Eligible failures retain safe categories and retry with exponential delay from 5 to 300 seconds. No arbitrary retry cutoff
can discard an uncertain provider effect. Lease loss/drain stops at owner boundaries;
the current ensure protocol keeps its financial lease and checkpoint safeguards.
Setup metadata uses personal erasure admission and local cleanup and is excluded
from exports as transient coordination. An existing committed wallet wins over
stale setup metadata. Setup neither enrolls a payment method, starts a top-up,
issues credits nor changes spending/price policy; ordinary provisioner defaults
are unchanged.

`BillingService::ensure_wallet` is the sole creation protocol. Its owner-scoped
renewable lease, stable customer/subscription identities, durable wallet dispatch
checkpoint, readback after uncertainty, quiet period and atomic wallet/accounting
commit also govern lifecycle retries. Setup metadata never replaces or deletes
those provider checkpoints. A crash after remote creation recovers by readback;
a crash after local commit is ready even if setup cleanup is still pending.

**Event schema (privacy allowlist):** send only
`{ transaction_id, external_customer_id, code, timestamp, properties: { quantity, model?, service_code? } }`.
**Never** `path`, raw `api_key_id`, bodies, or downstream URLs.

**Ingestion failure policy — branch on the Lago error `code`, not the HTTP status (R5):**

- `transaction_id_taken` (422) → **SUCCESS** (`lago_acked=true`; the event was already applied — do
  NOT dead-letter).
- `billable_metric_not_found` / subscription / closed-period (422) → `DeadLetter` + alert.
- `429` → backoff + retry. `5xx`/timeout → retry; row stays `lago_acked=false`.

[Raw Sandbox delivery recovery](CMA_BILLING.md#ledger-and-provider-recovery)
treats HTTP 4xx responses other than 408 and duplicates as definite refusals,
independently of ordinary retry classification. A 408 leaves the attempt open.
Every raw duplicate requires transaction-specific evidence, including on
the first send. Closed periods await review. Other refused rows leave both
normal queues and become eligible for a separate ten-row batch every minute
after five minutes.

**Reconcile sweep** (`reconcile.rs`, spawned like the OAuth sweep `main.rs:732`):

1. Re-push `lago_acked=false AND updated_at < now-grace` rows.
2. `Reserved && forwarded=false && updated_at < now-abandon_grace` → `Abandoned` (release holds).
   `Forwarded` rows follow the [D2 ending rule](BILLING_EXACT_ACCOUNTING.md#d2-funding-conservation-and-recovery)
   (R3.3), preserving final evidence and dedicated protocol exclusions.
3. Materialize any pending resale layer from its platform-row outbox marker, then re-apply the wallet
   move for `Finalized && released=false` past the settle grace or a due retryable `Failed` row
   through the same idempotent settlement path. Settlement retries use bounded exponential backoff
   and end in `DeadLetter`.
4. **Bidirectional** per Lago **customer/subscription**: compare `sum(usage_meter finalized)` vs Lago
   `current_usage`; alert on drift.
5. Sync `balance_credits` from Lago, clear accounted `pending_lago_debits`, refresh `billing_rate_cache`.

## 8. Error codes (11300–11399 → HTTP 402, except 11304 → 400)

Add to `AppError` (`errors/mod.rs`), map status in `status_code()`, assign in `error_code()`, add keys
in `error_key()` (oracle 11000-block is the template).

| Code  | Variant                        | Key                              | HTTP    | Notes                                             |
| ----- | ------------------------------ | -------------------------------- | ------- | ------------------------------------------------- |
| 11300 | `InsufficientCredits`          | `insufficient_credits`           | 402     | prepaid below next reservation                    |
| 11301 | `BillingNotConfigured`         | `billing_not_configured`         | 402     | billing-active, no wallet/plan                    |
| 11302 | `BillingProviderUnavailable`   | `billing_provider_unavailable`   | 402     | explicit fail-closed override only                |
| 11303 | `PlanEntitlementRequired`      | `plan_entitlement_required`      | 402     | plan excludes service (incl. fail-closed unknown) |
| 11304 | `AnonymousIncompatibleBilling` | `anonymous_incompatible_billing` | **400** | `resale_billable` + anon endpoint (write time)    |
| 11307 | `WalletSuspended`              | `wallet_suspended`               | 402     | cap breached / collection suspended               |

## 9. Config / env (`config.rs` + `docs/ENV.md`)

```bash
BILLING_ENABLED=false                 # refuse to SERVE a billing-active request unless meter+ledger(+gate for charging) are wired
LAGO_API_URL=                         # e.g. http://lago-api:3000
LAGO_API_KEY=                         # bearer for NyxID->Lago; network-isolate Lago
LAGO_PLAN_CODE=starter                # default owner subscription plan created during provisioning
LAGO_WEBHOOK_SECRET=                  # verify subscription.updated / wallet webhooks
BILLING_RECONCILE_INTERVAL_SECS=300   # reconcile + balance sync sweep (0 disables); bounds fail-open drift window
BILLING_RATE_CACHE_TTL_SECS=900
BILLING_RESERVATION_ABANDON_SECS=600  # grace before Reserved(forwarded=false) -> Abandoned
BILLING_DEFAULT_OVERDRAFT_CAP_CREDITS=0
BILLING_FAIL_CLOSED=false             # operator override: force fail-closed everywhere (-> 11302)
BILLING_RESALE_ENABLED=false          # explicit opt-in; platform-only by default
# Stripe lives UNDER Lago (Lago's payment-provider config), not in NyxID env.
```

Parse with the existing `env::var().ok().and_then(parse).unwrap_or(default)` / `parse_bool_env`
(`config.rs:530`) pattern. The `BILLING_ENABLED` invariant asserts at catalog read: a resolved
billing-active request (`resale_billable` + `NyxidManagedMaster`, or platform-metered owner) is refused
unless the required modules are wired — fail-closed, not honor-system (Hard req 12).

## 10. Surfaces


- **Admin (P1):** `ServiceBilling` in the service edit "Service Metadata" section; full write-path
  plumbing per §3.1 (R10); `nyxid catalog show <slug>` displays it.
- **Personal readiness:** `GET /api/v1/billing/wallet/readiness` is an additive,
  read-only first-party Person surface. Its exact schema, states and client retry
  behavior are specified in [the wallet card contract](BILLING_UI_GLOSSARY.md#3-wallet-card).
  Legacy `/wallet` and minimal `/wallet/view` retain their supported contracts.
- **User API (P2/P4):** `GET /api/v1/billing/wallet`; `GET /api/v1/usage?period=` (per-service usage +
  cost from Lago `current_usage`, conditional on `BILLING_ENABLED` + live Lago + configured price, D5);
  `POST /api/v1/billing/topup` (P4, → Stripe via Lago).
- **Frontend (P4):** a **new** billing surface (credits, invoices, per-service cost). The existing
  `api-key-usage-dashboard.tsx` is an "Agent Activity" request-count view, not a billing UI — treat
  billing UI as new work.
- **CLI:** `nyxid billing wallet|usage|topup`, `nyxid billing executions list|show`,
  `nyxid admin billing config|overview|rates|service|ledger`, `nyxid admin usage`,
  and `nyxid admin credits grant issue|list|revoke`. See the
  [native command reference](../skills/nyxid/references/billing.md) for exact
  prices, funding, readiness and execution correlation.

### Account credit status

`GET /api/v1/billing/credit-status?owner_id=<optional UUID>` observes account
funding without provisioning, reconciliation, reservations, charges or provider
requests. First-party people may read their own account or an organization they
can manage through the existing wallet owner resolver. Delegated service tokens
require the exact `billing:credits:read` scope, explicitly configured on the
downstream/user service delegation policy. `account:read`, ordinary OAuth client
tokens, Agent Keys, relay tokens and service-account credentials do not grant
this access. Organization members without wallet management authority cannot
read organization balances. The selected owner is checked against the verified
delegated subject's live owner/admin access, never supplied by the acting service.

The version-1 response includes `owner_id`, `wallet_status` (`available`,
`exhausted`, `unconfigured`, or `suspended`), `freshness` (`current` or `stale`),
`observed_at`, nullable `balance_synced_at`, `maximum_age_seconds: 300`, nullable
`available`, `unit: credits`, `fractional_digits: 12`, and `allowances`.
`available` is an exact decimal string, clamped at zero after the existing
reservation, pending debit, expiry and transfer deductions; it excludes overdraft
and service-scoped grants. Wallet exhaustion does not mean every operation is
unfunded: grants and unit allowances are evaluated at request admission.
Each allowance contains `id`, `service_id`, `metric`, `available_quantity`,
`period_start` and nullable `resets_at`. Unit allowances remain separate from
wallet credits and are never summed across metrics or services.

Financial rows share one read-only MongoDB snapshot on the primary. Allowance
audiences are resolved immediately before that snapshot. Current allowance periods
are fetched together in one bounded batch. Missing periods are projected from the
definition without creating rows. The response contains
at most 128 applicable allowances; overflow returns unavailable rather than a
partial observation. A wallet whose provider synchronization is older than 300
seconds, or dated in the future, is stale. This is an observation of locally
committed accounting, not a guarantee of external-provider convergence. A fresh
read observes committed local top-up/spend changes and calculates the current UTC
allowance window. Clients refresh after top-up/spend/reset and before displaying
a new decision; every response has `Cache-Control: private, no-store`.

The complete owner lookup and financial observation have a five-second budget.
Dependency failures return HTTP 503 with `freshness: unavailable`,
`reason: account_status_unavailable`, `observed_at` and `available: null`; they
never imply exhaustion or a missing wallet. Authorization failures disclose no
balance. Per-request model eligibility and actual funding reservations remain
separate contracts.

## 11. Migration / backfill + Lago spike

- **P2 Lago-compatibility spike (R11):** before freezing `LagoClient`, verify against the installed
  Lago's OpenAPI: customer/subscription create conflict semantics, `events` batch support, wallet
  balance read, entitlements endpoint path, and the 422 error `code` sub-values.
- Idempotent `ensure_customer`/`ensure_subscription` keyed by NyxID owner id (`external_customer_id`).
- Automatic existing-person recovery uses the bounded, gated lifecycle worker in §7.
  Organizations retain explicit management; startup performs no synchronous wallet backfill.
- Provisioning race (Lago reachable, customer not provisioned yet): gate **fails closed** except
  card-backed within cap.

## 12. Test plan (TDD; real Mongo for integration)

**Unit:** `ServiceBilling`/enum serde round-trip; `available = balance − reserved − pending` math;
rate-cache reservation sizing; entitlement decision table (incl. Unknown → fail-closed);
`CredentialClass` derivation (BYO/override/master/no-auth/node).

**Integration (money-correctness):**

- **Concurrency drain:** N parallel reserves against balance B → total ≤ B; prepaid never over-commits.
- **Post-settle double-spend:** finalize a request, immediately fire another → second sees reduced
  `available` (pending_lago_debits applied), cannot reserve the freed amount before sync.
- **Crash-after-forward:** kill between `mark_forwarded` and settle → sweep leaves the `Forwarded` row
  charged/held (NOT auto-freed); kill between `Reserved`(not forwarded) and send → hold released.
- **Idempotent settle:** re-run settle → no double wallet move (`released` guard); crash between step 1
  and step 2 → recovery sweep completes it.
- **Idempotent replay + dedup:** re-push same `transaction_id` → Lago dedups; `transaction_id_taken`
  422 → `lago_acked=true`, not dead-letter; per-layer + per-flush ids never collide.
- **Connection-flush:** a WS session with K flushes emits K distinct `transaction_id`s → all K billed.
- **Owner attribution:** org-member BYOK requests bill the org wallet (`billing_owner_id`).
  Platform-master-key requests bill the requesting person, including org-routed requests,
  and use that person's rollout flag. An agent override retains org billing when its final
  credential class is `AgentOverrideUserOwned`. Legacy-path requests use the personal wallet.
- **Resale classification:** BYO key (and agent-override BYO) on a resale-billable catalog service →
  `CredentialClass != NyxidManagedMaster` → platform-only, no resale charge.
- **Path coverage:** a billing-active service over each path (`/proxy` direct/node/WS, `/llm`,
  Codex/ChatGPT, MCP, SSH) is metered AND gated; anonymous/public path with `resale_billable` rejected
  at write (11304).
- **Fail modes:** Lago down → entitlement denies, prepaid denies, card-backed allowed within cap; cap
  breach → `WalletSuspended`.
- **Failover stability:** a node failover (new wire `request_id` per attempt) keeps ONE stable
  `billing_request_id` → exactly one platform line.

**E2E:** top-up → proxy burns credits → balance drops → exhaustion 402 → top-up restores.

## 13. Acceptance gate (maps to ADR Hard Requirements)

`BILLING_ENABLED` charging stays off until P1+P2+P3 land and §12 passes. Per requirement:

1. Unified meter + gate across ALL paths (`/proxy`, `/llm`, Codex, MCP, SSH, WS) → path-coverage test.
2. Stable per-request/per-layer (and per-flush) `transaction_id`, stable across node failover →
   idempotent-replay + connection-flush + failover-stability tests.
3. Durable cross-instance state → crash-after-forward + concurrency + idempotent-settle tests.
4. Money-denominated overdraft cap + auto-suspend (cached rate card) → fail-modes test.
5. Bill the billing owner, not the actor → owner-attribution test.
   6/8. Right number / final credential class → resale-classification test (BYO + override → platform).
6. Integer counts to Lago (the `LagoEvent.properties.quantity` is i64, sourced only from integer
   counts; `reported_cost` is never an input) → schema test.
7. Anonymous incompatible (bidirectional, 11304) → write-time test on both `services.rs` and
   `admin_anonymous_endpoints.rs`.
8. `BillingOwnerResolver` separate from ACL, with legacy + org defaults → unit + owner-attribution.
9. Bidirectional reconcile + dead-letter + 422 sub-code branch → reconcile/dead-letter tests.
10. Refuse to serve billing-active until wired → `BILLING_ENABLED` startup-invariant test.

## 14. Deferred / open (tracked in ADR §Open questions)

Overdraft cap value & suspension duration; org-vs-member payment precedence + per-member caps +
`MemberWallet`; SSH/MCP metric definitions (no SSH/MCP service can be billing-active until defined);
reservation pessimism tuning; membership-revocation cache-invalidation hook (required for P3);
in-flight mid-stream kill-switch tuning; native Phase-0 display (dropped).
