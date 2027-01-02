# Billing UI Glossary

What every term on `/billing` actually means, where the number comes from, and how it is grouped, and which details are expandable.

**Scope:** the logged-in Billing page (https://nyxid.ai/billing). Source of truth is the
code in this worktree — `frontend/src/pages/billing.tsx` + `backend/src/handlers/billing.rs`.
The usage descriptions include personal platform-key billing, free meters, and exact funding costs.

**Design background:** [ADR-014](./ADR-014-usage-billing-lago.md) (decisions) and
[USAGE_BILLING_LAGO_SPEC.md](./USAGE_BILLING_LAGO_SPEC.md) (implementation). Lago is the billing
engine; NyxID owns the meter, wallet cache, spend gate and per-service lane prices. Lago synchronizes those prices and owns invoicing.
Where the ADR's intent and the shipped code disagree, this doc describes **the code**.

> Written by two independent passes (Claude + GPT/Codex) over the same source, then reconciled;
> every claim below was verified against the code.

---

## 0. The three words everything else is built on

| Term                              | Meaning                                                                                                                                                                                                                                                                                                               |
| --------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Credit**                        | The unit used for service usage. Lago wallets use USD internally with `rate_amount: "1"`. Each Stripe offer sets its own purchase price per whole credit. Wallet accounting supports up to twelve decimal places.                                                                           |
| **Exact credits / credit micros** | Money uses decimal-credit strings and BigInt picocredits. Legacy integer micros remain display compatibility fields (one millionth of a credit), truncated after aggregation. Wallet debit equals its exact funded share. Normal display uses six decimals; a smaller nonzero value displays `<0.000001`, never zero. |
| **Layer**                         | Which of two independent charges produced a usage row. One request can produce several platform component rows and one resale row.                                                                                                                                                                                    |

| Layer        | What is being charged                                                                                                                                                                                                                                                                                                                                                                                                                           |
| ------------ | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Platform** | NyxID's fee for the request. In lane mode, the final credential selects either Your own key or NyxID platform key pricing. A missing lane is free. With no lanes, the legacy `platform_billable` / `platform_pricing` settings apply.                                                                                                                                                                                                           |
| **Resale**   | The downstream vendor's value, resold. Charged **only** when NyxID supplied the master credential (`CredentialClass::NyxidManagedMaster`), the catalog service sets `resale_billable` with a Lago metric code, and the operator switch `BILLING_RESALE_ENABLED` is on. Bring your own key — or have an agent binding swap yours in, or keep the credential on a node — and there is no resale line (`services/billing/route_context.rs:52-58`). |

A **lane** selects the platform-layer price; it is not an extra billing layer.
**Your own key** includes BYOK, agent credential overrides and node-managed keys.
**NyxID platform key** means NyxID supplied the catalog master credential. The
connect dialog and service detail show every component's exact credits per unit,
including input/output/cache-read/cache-write tokens and generated images. Each component
has its own sync state. A pending/failed primary substitutes legacy billing (or free)
for the whole lane, ignoring all extras. With a synced primary, it and synced extras
charge independently; unsynced extras are free and never add a legacy charge.
Resale may add its independent charge to platform-key traffic. Usage continues
grouping by service/model/agent/layer; lane charges retain these dimensions and use the existing wallet/allowance/grant funding display.

Unit prices allow 12 fractional digits (`PRICE_FRACTIONAL_DIGITS = 12`), with exact
integer picocredit rates and truncated legacy micro rates for compatibility. Gross
costs and funding retain all twelve digits; wallet debits equal the exact remaining
cost. Legacy display projections truncate only after aggregation.
An allowance covers only rows with its exact component metric, before grants and wallet.
The server's computed `allowance_metrics` list supplies the dialog's units: configured
primary/components plus legacy while a primary is unsynced or no lanes exist.
Stable primary Lago codes remain `platform_svc_{slug}_{byok|pk}`; components append
`_{metric}` and retain independent durable cleanup. Upgrade ALL replicas before
configuring component prices, new-metric allowances, or prices beyond six decimals;
old binaries cannot read those enums or charge picocredit rates.

Priced input/cache classes do not overlap: OpenAI/Gemini caches are subtracted from
input, while Anthropic's separate cache counts are not. The displayed provider token
breakdown retains the original accounting. Successful image responses count generated
images and may also carry token components. A zero component releases reservations
and generates no Lago event.
Without provider-reported usage, input/output/cache token classes are zero while
legacy `tokens` still uses the byte estimate, so per-class pricing requires
providers that report usage.
Reservations use the request-byte token estimate for `tokens`, `input_tokens`,
and `output_tokens`; cache-read/cache-write reserve one unit because input already
covers cache quantities. Images reserve request `n` (default one); requests and
bytes reserve one unit. Standalone legacy metrics and resale keep their one-unit gate.
See [the lane contract](PLATFORM_KEYS_AND_INFERENCE.md#billing-lanes-and-durable-accounting).

The admin service setting **Charge only NyxID-provided credentials**
(`platform_charge_nyxid_credentials_only`, default off) restricts enabled platform
billing to NyxID master keys and shared OAuth apps, including X. BYO and legacy
untagged OAuth connections, agent overrides, node-managed credentials and no-auth
traffic still produce observability meters but no platform wallet charge. This is
independent of resale, which continues to require a NyxID master key. The restriction
also applies when pricing lanes are configured; shared OAuth tokens retain their
previous user-token price lane.

---

## 1. Billing & Usage tabs and filters

`/billing` is the actual application page. **Billing** contains Wallet, Credit grants &
free usage, Top-up history, and personal agent Activity. **Usage** contains the filters,
Spend / Activity / Tokens summary, Usage charts, and Usage explorer. The page uses
live APIs and inherits the application's fonts and theme.

Daily agent activity reuses the AI Services request data from
`GET /api/v1/api-keys/usage?days=7|30`. It shows request and error lines, with an
independent time range and personal-agent selector. Dates are UTC. This chart
and its daily table cover agent requests across all services. Open Usage to filter
metered quantities by service and billing period. Agent activity is based on
request audit records, while billing reflects finalized metered usage, so the
counts can differ. Exact daily values remain available below the chart.

The usage overview starts with a quantity line graph across services and a horizontal
funding composition bar. Service filters in Usage and metric filters in both Billing
and Usage use one shared multiselect matching the AI Services pattern: an inline
selected count, searchable checkbox options, immediate updates, Clear/Done controls,
and a removable chip for each selected value. Removing a chip removes only that value;
Clear filters removes the complete selection. An empty service filter includes all
services; an empty metric filter plots no metrics. Compatible metrics have separate lines;
images, bytes, requests and voice seconds use separate graphs with their original units.
Token quantities may overlap and are never added into a combined total. Missing
metric/category combinations are gaps, not inferred zeroes. Changing the period
retains the chosen chart metrics, comparison dimension and explorer grouping.
The chart plots selected metrics with measurements in the current period.

The Usage explorer stores **Group by** as `usageGroup` on `/billing` and
`panelUsageGroup` in the assistant Billing panel. The supported values are
`service`, `operation`, `model`, `agent`, `layer`, and `metric`. Missing or
invalid values display Service. A grouping change replaces the current
history entry. Direct links, reloads, and Back or Forward restore the
entry's grouping. Changing billing owner clears the grouping for the new
owner. Closing the Billing panel removes its grouping and preserves the
assistant's own URL state.

The horizontal axis is categorical, not time. Up to eight categories appear per graph
page, with a consistent vertical scale across pages and exact hover values. Clearing
the selection keeps the graph frame and the comparison's available categories on the
horizontal axis. An instruction overlay opens the metric picker. The empty graph has
no data lines or numeric quantity ticks.

The grouped service, model, agent, layer and metric explorer is available in a collapsed
optional disclosure. Expanded groups show quantity graphs and funding composition,
with no Records tab or per-record card list. Exact metric and funding values and
allowance-covered units remain available in compact disclosures. The funding bar
shows grants, allowances and wallet funding. Incomplete amounts retain lower-bound or
Unavailable labels; the bar explicitly describes known funding when reporting is
incomplete. Percentages are calculated from the exact known funding amounts, never
from their rounded display labels.

Billing has no pie charts. The usage API returns period aggregates, so daily cost,
funding and token trends are unavailable. Daily request and error history uses the
separate agent-activity endpoint described above.

| UI element                                                         | Meaning                                                                                                                                                                                                                     | Source                                         |
| ------------------------------------------------------------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------- |
| **Billing / Usage**                                                | Defaults to Billing. Tab, usage period and service selection persist in the URL and browser history.                                                                                                                        | `schemas/billing.ts`, `pages/billing.tsx`      |
| **Service filter**                                                 | Defaults to All active services: services with recorded usage in the selected period. Options use catalog display names. Unused catalog services are excluded. Selected services stay in the URL across periods. A selection with no matching rows yields empty usage. | `lib/billing-usage.ts`, `pages/billing.tsx`    |
| **Time filter** (24 hours / 7 days / 30 days / 90 days / All time) | Rolling windows measured back from the server's current UTC time. Filters usage summaries and all usage details. Defaults to 30 days.                                                                                       | `pages/billing.tsx`, `handlers/billing.rs`     |
| **Top-up history period**                                          | Independent from Usage, defaults to 30 days. Changing it resets history to page 1 and returns focus to the period selector.                                                                                                                                          | `components/billing/billing-topup-history.tsx` |
| **All time**                                                       | Usage means the last 3,650 days; Top-up history drops the date filter.                                                                                                                                                      | `handlers/billing.rs`                          |

Wallet and benefits always show current balances, independently of either history filter.
Dates use the viewer's local timezone. The personal usage API has no time buckets or arbitrary
date ranges; the time filter does not imply daily or hourly charts.

**Page access and rollout:**

- Capability: `user.capabilities.billing_available` requires billing enabled + Lago configured + the user's billing feature flag.
- Flag precedence is `Default → Global → Org → User`: each explicit value replaces the less-specific value. An active org's disable overrides a global enable, and an explicit user enable overrides that org disable. Conflicting org overrides at the same scope resolve to disabled. Clearing an override restores inheritance; revoked memberships do not contribute org overrides.
- Frontend: `BillingRouteGuard` redirects to `/dashboard` if that capability is false.
- Backend: wallet, top-up, receipt, and benefit reads retain their existing `ensure_billing_rollout()` gates. **Usage has no rollout gate**: authorized readers can see metered but uncharged traffic.

**Whose money is this page about?** The page shows the signed-in person's usage and wallet.
Platform-key usage always bills the requesting person, including when an organization grant
provides access and the resolved service belongs to that organization. The person's billing
rollout flag applies. `BillingOwnerResolver::resolve_for_execution` selects this payer after
final credential selection; an agent override using an org-owned credential still bills the org.
Org BYOK traffic retains org-wallet billing and the org's rollout flag. It does not appear on
this personal page. There is no owner selector. Grants and allowances retain their separate
API support for authorized org reads.

---

## 2. Banner: "Billing is not available on this deployment."

Shown when the usage response's capability block says charging is off (`billing.tsx:66-68`,
`:135-139`). Backed by `BillingReadOnlyBlock` (`handlers/billing.rs:74-80`, `:294-299`):

| Field                         | Meaning                                                                                                                                                       |
| ----------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `charging_enabled`            | Already `BILLING_ENABLED && lago_configured` — despite the name, not just the master switch. False means nothing is charged, only metered.                    |
| `lago_configured`             | A Lago API URL **and** key are present and the client constructed. **Not** a live health check (`services/billing/mod.rs:33`, `:82`).                         |
| `source: "usage_meter"`       | Numbers come from NyxID's own durable ledger, not Lago's rating engine. Never rendered.                                                                       |
| `rates_are_approximate: true` | Compatibility flag, always true. New settled rows use persisted exact gross costs; older rows use current cached rates. The UI labels the cost **Est. cost**. |

While it shows, the Top Up input, Checkout button, and Provision Wallet button are all disabled
(`billing.tsx:70-75`, `:176`, `:382`). Because the route guard already blocks the same conditions,
this banner is mostly a defense against stale capability state rather than the normal experience.

---

## 3. Wallet card

Backed by `GET /api/v1/billing/wallet` → `BillingWalletResponse` (`handlers/billing.rs:94-114`;
model at `models/billing_wallet.rs`).

Native read-only views use `GET /api/v1/billing/wallet/view`, which returns a
dedicated `WalletViewResponse` for an existing personal wallet, or JSON `null`
when none exists. Its only fields are the exact decimal strings `balance`,
`available`, `overdraft_cap`, `reserved`, `pending_debits`, `pending_expiry`,
and `unit: "credits"`. Available credits subtract reservations, pending debits
and pending purchased-credit expiry with checked exact arithmetic. No provider
identifiers, creation metadata or internal timestamps are returned.
The handler requires a verified first-party Person access token or authenticated
session cookie before owner resolution. Relay, service-account, delegated,
API-key, OAuth-client and non-Person principals are refused regardless of the
authorization scheme. The legacy billing routes retain their existing credential
policy. The view shares their billing rollout gate and only reads the wallet;
it never provisions a local wallet, contacts Lago or queues a refresh. The legacy
`GET /billing/wallet` still auto-provisions when absent.
Older servers return 404 for `/wallet/view`; clients must show an unavailable
state and never fall back to the provisioning GET. A supported `null` response
means "No billing account yet."

New personal web/native clients observe `GET /api/v1/billing/wallet/readiness`.
The route uses the same first-party Person credential policy as `/wallet/view`,
loads the authoritative active personal owner and rejects any `owner_id` query
with 400. It never resolves organization management authority. Every supported
observation returns 200 with `Cache-Control: private, no-store` and all five keys:
`status`, nullable `reason`, `retryable`, nullable integer `retry_after_seconds`,
and nullable `wallet`. Only `ready` contains the existing `BillingWalletResponse`
with `created:false`; web retains its authorized exact balances, collection/plan
and explicit payment controls. Native consumes only readiness metadata and keeps
balances in the minimal `/wallet/view` projection; provider IDs and purchase offers
are not stored/rendered in native billing state. Neither GET calls a provider,
writes financial state, enqueues setup nor requests a refresh.

| status | reason | retryable | retry_after_seconds | wallet |
| --- | --- | --- | --- | --- |
| `ready` | null | false | null | existing wallet DTO |
| `provisioning` | `setup_pending` | true | 5 | null |
| `provisioning` | `accounting_not_ready` | true | 5 | null |
| `failed` | `provider_unavailable` or `setup_failed` | true | 5–60 | null |
| `disabled` | `billing_disabled`, `provider_not_configured` or `rollout_disabled` | false | null | null |
| `not_eligible` | `account_ineligible` | false | null | null |

Gate order is credential/authoritative owner, global billing/provider configuration,
personal rollout, exact-accounting readiness, committed wallet, then setup metadata.
Ready means a stored committed wallet, including a real zero balance, and does not
claim live provider health, payment enrollment or spending entitlement. A missing
setup row is pending only because this server's durable active-user discovery
worker owns recovery. Observation failures retain sanitized HTTP errors and never
become ready/zero. Backend-owned creation, retries, billing enablement and crash
recovery follow [the lifecycle contract](USAGE_BILLING_LAGO_SPEC.md#7-lagoclient-stateless-io--provisioning--reconcile-p2).

Clients refetch pending or retryable failures using server advice clamped to 5–60
seconds, while focused, foreground and online, for a finite 120-second automatic
window per activation. Budget exhaustion preserves useful pending/retry guidance
and manual refresh; focus/reconnect may start another bounded window. Stop on
ready, disabled, not eligible or a terminal `failed` with `retryable:false`.
Unknown states/reasons are unavailable. HTTP/transport failures use the same finite
budget. A 404/405 readiness route is an unsupported server, never evidence of
pending setup; native may retain independently returned read-only wallet data.
New personal display never falls back to provisioning GET/POST. Grants,
allowances and usage remain independently readable when wallet state is unknown
or absent. Organization administration/setup and explicit payment actions retain
their separate routes and permissions. Deploy this compatible backend before
migrating clients.

For mixed billing lanes, the allowance unit selector follows [the metering and allowance rules](USAGE_BILLING_LAGO_SPEC.md#40-metadata-only-route-context-r1).

### Administrator credit allocations

`/admin/credits` has URL-backed tabs for **Credit grants**, **Free allowances** and **Schedules**. Platform administrators also see **Offers** when credit offers are available. A compact headline reports all remaining issued credits, with optional closed **Balance details**. The visible allocation list shows allocated, used, remaining and held amounts, expiry, recipient, inline service/group limits and reclaim. Future schedule values and free usage units are excluded from monetary totals. Cached summaries are labelled stale after a refresh failure; individual records and legacy actions remain usable when the summary is unavailable.

**Allocate credits** combines recipient, exact amount, one-time or daily/weekly/monthly recurrence, expiry and optional eligible-service scope. Optional service limits are expanded initially. Each row can group multiple concrete services under one ceiling and optional label. Ceilings share the total; they do not set money aside or impose account-wide limits. Each recurring issuance has independent counters and frozen rules. Creating from Schedules defaults monthly. On supporting deployments, new recurring allocations default to **From when each recipient joins**; **Calendar periods (UTC)** remains available. Schedule edits affect future issuances, and pause stops future issuance independently from reclaiming an existing allocation.

**Reclaim remaining credits** names the allocation ID, creation date and recurring origin before confirmation. It immediately stops new use from that allocation, including extra usage, while already-held work finishes. The final unused remainder is reclaimed once; purchased credits and other allocations remain intact. Pending reclaim remains visible. Expired/revoked legacy API rows without terminal details show unknown used value instead of inferring it.

New authoring requires explicit backend capability. Older servers retain the existing grant/schedule controls and allowance bundles. An exact amount in a read response alone does not establish exact-write capability: whole legacy schedules edit via `amount_credits`; fractional or capped schedules preserve exact state and permit safe sparse notes/status edits while unsupported policy changes are disabled. Credits Manager Operators can allocate/reclaim one-time credits; schedules and free-allowance writes remain admin-only.

Amounts are canonical decimal-credit strings with up to 12 exact places. These balances are distinct from usage cost estimates. Purchased funds still expire 365 days after settlement; issued funds use each allocation's chosen expiry. The personal Billing wallet, top-up/receipt and usage surfaces below retain their existing scope and APIs.

### Credit offers

An **offer** gives each eligible person a one-time credit grant. The global `billing:claims-refills` flag defaults to off. Allocation authoring, exact accounting and `billing:claims-refills-v1` readiness are also required. Personal **Billing & Usage** and **Admin Credits** wait for `GET /api/v1/billing/offers` to return `enabled: true` on each visit before showing offers. An older server's missing route hides offers. Personal **Billing & Usage** links to each claimable offer. Organization views omit them.

A link or QR code opens `/credits/offers/$id`. The page loads the offer or its receipt directly from `GET /api/v1/billing/offers/{id}` without fetching the list. If the ID is not a UUID, the page shows **Offer not found** without an offer request.

**Sign in to claim** returns here after sign-in, social registration or a second factor. Email registration and resend carry the offer ID into the confirmation link. Verification builds a local return path from a single UUID in the fragment. On another device, sign in to continue. A used or expired link also offers sign-in and a new verification email.

Only **Claim** submits the displayed version. Opening the page, returning from sign-in and retrying a read never claim credits. An uncertain result requires a fresh read before another attempt. Busy responses delay the next attempt. A **receipt** shows the amount and expiry even after the offer ends. Pending credits are saved and become available when posting finishes. The page checks pending receipts and refreshes balances when the credits arrive.

Administrators save a draft, then start, pause or end it. Ending is final and preserves issued credits. **Maximum cost** multiplies the exact credits per claim by the claim limit. The limit cannot fall below the number of claims. The first claim fixes the amount and expiry. Credits expire on a fixed date or after a whole number of 24-hour days from each claim. The account creation cutoff defaults to the start time. The later group includes accounts created exactly at the cutoff. Service limits follow the same shared ceilings as allocations.

### Credit schedule refills

Platform administrators see **Refill** in the actions menu of each active schedule under **Admin Credits** → **Schedules**. Each visit waits for `GET /api/v1/billing/offers` to return both `enabled: true` and `refills: true` before showing controls or sending refill requests. A missing route or an unavailable feature keeps them hidden. The administrator’s account detail page opens **Refill credits** with the person or the organization's members selected. Choose an active schedule there.

**Everyone**, **Selected people**, **Organization members** and **Group members** include only active people eligible for the schedule. Credits go to personal wallets. When a schedule includes a current period, the refill uses that period's frozen amount. **Fill up to the full amount** tops up the current period's remaining credits. Each person gets at most the amount calculated for them in this preview. **Add the full amount again** gives another full grant. In either mode, people who have yet to receive this period's first grant receive just that grant.

**Preview** shows how many people qualify, how many receive their first credits this period, how many need nothing and the highest possible total, including first grants. Retrying the same preview uses the same request ID. Only its creator can **Confirm** before the displayed deadline. Each action requires a separate press. After a request succeeds or fails, the dialog briefly disables the actions to prevent accidental double taps. An expired or out-of-date preview needs a new preview with a new ID.

**Refills** lists jobs page by page. **View refill** reopens a job after a reload. Both views show a short refill ID and the selected people, organizations or groups. Large selections show a count and up to three names. An unresolved name appears as an ID. Closing the dialog stops refreshing that job. The list refreshes every five seconds while it shows unfinished jobs. The processed count includes skipped people. Credits given so far include pending entries. **Stop** ends an unfinished job and leaves credits already given in place.

### Credit-benefit recipients

The admin grant, credit schedule, and allowance dialogs share four choices:

| Recipients                                                 | Wallet receiving the benefit                                                                                                                                            |
| ---------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **All billing owners** (`all_users`)                       | Every active person's and organization's wallet.                                                                                                                        |
| **Selected owners** (`selected_users`, `target_user_ids`)  | Each selected person's or organization's wallet. Selecting an organization funds its shared wallet.                                                                     |
| **Organization members** (`org_members`, `target_org_ids`) | Each active person's personal wallet when they have a non-revoked membership in any selected organization, including viewers. The organization wallet receives nothing. |
| **Group members** (`groups`, `target_group_ids`)           | Each active person's personal wallet through direct group membership. Parent/child groups are not expanded; organization accounts are excluded.                         |

Selected lists contain 1–500 unique ids, with only the list matching the recipient kind populated. Organizations must be active; groups must exist. Overlapping memberships pay a person once. One-shot org/group grants reject more than 100,000 resolved recipients; larger populations use schedules.

One-time grants snapshot recipients when issued. **Calendar schedules** freeze the recipient policy when claimed and page by person id. The ordinary walk excludes later signups and organization joins, while a best-effort step after account creation or an organization/group join grants the already-claimed current period using that frozen policy. An unclaimed period includes the new person in its ordinary snapshot. Revocations/deactivation can remove people ahead of the cursor. Reactivation, target edits and missed steps require **Grant missing credits** to recover the current period. Allowances follow live membership in both the balance display and funding path. Removing membership stops new matching immediately; existing consumption-period rows are retained and reservations already admitted can settle. Reading with an organization `owner_id` never applies member benefits to its wallet.

**Recipient schedules** (`timing: recipient`) enroll new eligible people continuously. A new group member can receive the full configured allocation as soon as the join commits, even after other members have received theirs. Each recipient renews independently from a durable start timestamp. Daily means 24 hours, weekly means seven days, and monthly means the same UTC date and time next month (January 31 → February 28/29 → March 31). There is no prorating. Existing members can begin their cycle when they sign in or when the billing worker discovers them. Account creation and organization or group joins capture the eligibility timestamp directly for matching schedules, including while paused. Active schedules can issue due credits during those operations. Missed enrollment writes are recovered by the discovery worker using the first observed eligibility time. `end_of_period` expires at the recipient's next renewal; `after_days` counts from the individual cycle start; `never` permits rollover. A delayed worker issues only the current cycle, without backfilling elapsed cycles.

Removing eligibility or pausing a schedule stops future issuance; already issued grants follow their own expiry/reclaim policy. Restoring eligibility preserves the original start timestamp, and the same schedule/person/period can be issued only once. Renewals use the current schedule policy; an existing grant's amount, limits and journal entry are never rewritten. Timing and recurrence are immutable: pause and create a new schedule to choose a different cycle. Existing schedules without `timing` remain calendar based. The admin overview advertises `recipient_schedules` separately so older servers retain their existing controls.

Old rows default the new id lists to empty. Older replicas do not understand the new enum values: upgrade all readers/writers before using member targets (rollback requires migrating every persisted new-kind row).

**Grant missing credits** is an admin-only action on active calendar schedules. It gives one full current-period allocation to currently eligible owners who missed it, including older accounts and members behind a completed recipient cursor. The current period's frozen recipient rules, amount, service limits and expiry apply. Any existing grant for that schedule and period counts as received, even if it was spent, expired or reclaimed. Retrying safely skips those grants; past months are not repaid. Paused schedules and expired period benefits cannot be seeded. The confirmation identifies the schedule and amount, and a stale schedule edit or a period change stops the scan. Recipient schedules already seed existing eligible owners automatically and need no manual catch-up action. The action appears only when the backend advertises `schedule_seeding`.

### Free allowance bundles

Admins choose a service and recipients once, then add one or more units with their
own quantity and recurrence. The Free allowances table groups these rows by
`bundle_id` (legacy singletons use their own id). Each bundle lists every unit and
shows **Active**, **Partially disabled**, or **Disabled**. Edit reviews each unit's
before/after values. Removing a unit disables its row on save, retaining its
consumption history. Editing loads active units only when any are active; disabled
units stay disabled unless explicitly re-added. If all rows are disabled, editing
loads all units so the admin can edit and re-enable them by saving. Saving enables
only the listed units, and the change review shows their re-enablement.
Disable/Enable applies to all rows, including previously removed units. A bundle's service cannot change.

A bundle is only an admin grouping: every unit retains an independent allowance
id, period, and exact-metric funding match. Funding order and user balances are
unchanged; the user balance response exposes the optional bundle id read-only.
Legacy single-row API clients remain supported. Bundle mutations use the same
MongoDB transaction requirement as the repository's other atomic multi-document
mutations, so standalone deployments fail closed instead of writing partial grants.

### Visible balance and expandable breakdown

The compact Available credits card is the single primary balance on Billing and
Usage, including the embedded account panel. Add credits, Provision Wallet or
Finish wallet setup sits alongside it, retaining organization selection,
payment readiness, checkout deep links and the existing dialog. Wallet actions
remain accessible while benefits are loading. The wallet's signed balance,
last provider-sync time and accounting rows are inside **View breakdown**, below
the total. A suspension warning stays visible when applicable. Owner IDs and
normal collection-state badges are not displayed.

| Label         | Meaning                                                                                                        | API field                                                 |
| ------------- | -------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------- |
| **Available** | Credits spendable now, excluding reservations, unsettled charges and expiry holds. Does not include overdraft. | `available` (legacy: `available_credits`)                 |
| **Updated**   | Relative age of the provider-synced balance. Does not describe usage freshness.                                | `balance_synced_at`                                       |
| **Balance**   | Last provider-synced exact decimal balance.                                                                    | `balance` (legacy: `balance_credits`)                     |
| **Reserved**  | Exact credit holds for in-flight requests.                                                                     | `reserved` (legacy projection: `reserved_credits`)        |
| **Pending**   | Charged locally, awaiting provider sync.                                                                       | `pending_debits` (legacy: `pending_lago_debits`)          |
| **Expiring**  | Credits held while expired purchases are removed; shown when nonzero.                                          | `pending_expiry` (legacy: `pending_topup_expiry_credits`) |
| **Overdraft** | Configured extra capacity, shown when nonzero. Actual eligibility also depends on plan and payment instrument. | `overdraft_cap` (legacy: `overdraft_cap_credits`)         |
| **Plan**      | Configured plan kind.                                                                                          | `plan_kind`                                               |

All wallet rows are in the expandable breakdown. Its formula reads
`Available = Balance - Reserved - Pending - Expiring`. The API's
`available_with_overdraft_credits` is not used as the spendable balance.

### Available credits, grants and free usage

Billing and Usage, including the embedded account panel, share a prominent current
**Available credits** card. It adds `max(wallet.available, 0)` and the authoritative
`GET /api/v1/billing/benefits` summary's exact `unreserved` grant credits with
picocredit arithmetic. A negative wallet remains visible separately; it does not
reduce grants that can independently fund usage. Overdraft is excluded. Suspension
makes its wallet share unavailable and explains the restriction; pre-restriction
balances remain visible in the breakdown. A missing or unknown wallet does not
fabricate a zero wallet or complete aggregate headline. Independently returned
grant credits, free allowances and usage remain inspectable. The default compact
view shows the total, a subdued credit unit, wallet action and a chevron
**View breakdown** button with expanded state and controlled-region semantics.
Wallet/grant subtotals and allowances are below that disclosure. Allowances
retain native requests, tokens, images or other units, with no monetary conversion.

The endpoint accepts an authorized optional `owner_id` and a one-based grant-history
`page` (50 rows). The complete summary streams all active grants independently of
history pagination. It uses effective holds, including unapplied extra settlements,
and realizable service ceilings. Pending activation/reclaim and expired grants
never inflate availability. The expanded breakdown lists these separate states, held
credits, and restricted availability; individual grants retain available, held,
remaining, status, expiry, scope and allocation-local service ceilings. Paging
keeps the disclosure open and never derives the headline from the loaded rows.

Free usage groups by service. Only identical metrics, recurrence and period
boundaries share a subtotal. Different units and windows retain separate balances.
The Metrics selector and allowance gauges remain inside the breakdown. Escape
and Done return focus to the Edit button that opened the current picker, or to
the main filter if that button cannot receive focus. An outside dismissal keeps
focus on the outside target. Reopening the picker gives focus to Search, and
only the current opening can restore focus when it closes.
Each selected metric/window shows independent frozen-period limits, consumed,
effectively held and remaining units, plus reset/expiry. Patterned holds remain
distinct from consumption; at most five allowances appear per group page.
Selected allowance groups remain selected when their periods refresh while the
service, metric, recurrence and constituent allowance IDs remain the same.
Period dates and response order do not affect selection. Clearing the selection
leaves it empty after refresh.

Queries are scoped to the signed-in identity and selected billing owner. Benefit
and organization wallet reads refresh every 30 seconds while the page is visible.
Personal readiness uses the bounded setup checks and ordinary focus/reconnect,
manual and payment invalidations defined above. Switching
between Personal and an administered organization resets the grant page and
prevents the previous account's balances from carrying over. Incomplete reads show Unavailable, not a
partial total. Failed refreshes label retained balances stale and expose Retry;
authorization denial clears protected balance details. Balances remain independent
of historical usage filters. Funding stays matching allowances first, then eligible
grants in expiry order, then wallet credits.

### NyxBot credit notices

For a person's own NyxBot or specialist using a paid platform or NyxID
default model, **low** means less than 2 spendable credits. Add the current
wallet availability to active, unreserved grants usable for that service,
respecting service limits. A positive allowance for a paid metric on the
same service suppresses the reminder while it has room. Allowance units
never count as credits. An exhausted wallet with spendable grants can
still fund a turn.

The composer says “Your credits are running low (N left)” for a positive
balance and “You're out of credits” for confirmed exhaustion. It offers
**Add credits** and, where enabled, **Use your own model key**. Dismissing
the notice lasts until the level changes or 24 hours pass for that person
in this browser. Unknown, stale, suspended and unconfigured balances show
no notice. See [turn reporting](chat/08-nyxagent-engine.md#personal-credit-notices).

### Empty / error states

Personal clients use the readiness states above and offer read-only **Check again**
when setup is pending, failed or its automatic refresh budget is exhausted. They
show no **Provision Wallet** action. Organization administrators retain explicit
setup for an absent wallet and explicit subscription repair. The legacy client
states below retain compatibility for older clients. Ready balances refresh on
focus/reconnect, manual refresh and confirmed-payment invalidation; completion of
setup polling does not disable ordinary current-balance refresh. Query caches and
cancellation are scoped to authenticated actor and selected owner.

| State                                           | Trigger                                                                                                                                                                                                                                                                                                                          |
| ----------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **"No wallet provisioned." + Provision Wallet** | Only when the wallet request fails with error code **11301 `BillingNotConfigured`** (HTTP 402). The button calls `POST /billing/wallet`, which idempotently ensures the Lago customer, subscription, wallet, and local row. Toast on success: "Billing wallet provisioned" — shown whether or not anything was actually created. |
| **Error banner + Retry**                        | Any other wallet failure. Message is the server's, falling back to "Failed to load billing wallet."                                                                                                                                                                                                                              |

**About 11301.** Across the subsystem it means _Lago client absent_ (`services/billing/mod.rs:98-106`),
_rate-cache entry missing or stale_ (`reservation.rs:1073`), or _no Lago client for a receipt_
(`handlers/billing.rs:583`). On the wallet request specifically it means **Lago is unconfigured** —
not "you have no wallet", since `GET /billing/wallet` auto-provisions when Lago works
(`handlers/billing.rs:334-342`). See gap 3.

---

## 4. Add credits dialog

| UI element                                 | Meaning                                                                                                                                                                                                                                                            |
| ------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **"Add credits through hosted checkout."** | Enrolled wallets open Stripe for an untaxed prepayment; other wallets use Lago-managed checkout. NyxID never touches card data.                                                                                                                                                                                      |
| **Credits input** | Whole credits to buy = whole USD at the wallet rate of USD 1 per credit. New checkouts accept **10 to 10,000,000** credits, step 1. Stripe offers convert dollar budgets at their unit price and share these bounds. The default is **USD 20**, selected on each opening, with **USD 20 / 50 / 100 / 500** budget presets. Each preset is labeled in US dollars; the form shows the actual purchased credit quantity and USD subtotal. Cancel/reopen and externally triggered opening reset to 20 credits; a failed submission keeps the amount editable. The exact decimal value must represent a whole credit before conversion to a JavaScript number. Fractional text is invalid even when floating-point conversion rounds it to a whole credit. Invalid input has no subtotal and cannot continue to payment. |
| **Over-limit amount** | The field preserves the entered amount and exposes an invalid state at either the global or offer maximum. Its accessible description gives the current maximum. A valid edit, preset or restored offer clears the correction and restores the subtotal description. |
| **Continue to payment**                    | `POST /billing/topup` with a fresh browser-generated UUID as `idempotency_key`, then **navigates the current tab** to the hosted `checkout_url` (`openExternal` = `window.location.assign`, `lib/navigation.ts:4-6`). Clicking it does not mean payment succeeded. |

| Concept                     | Meaning                                                                                                                                                                                                |
| --------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **Idempotency key**         | Stops a double-click from creating two payments. Reusing a key with a _different_ amount is a 409 Conflict. The same amount returns an existing hosted checkout (`reused: true`), including purchases below the current minimum. A failed or pending purchase below the minimum is rejected without changing its row or calling Lago. New amounts are validated before provisioning, session writes or provider calls.            |
| **Paid vs granted credits** | A top-up sends `paid_credits` only; `granted_credits` (Lago's free/promotional bucket, which is _additive_) is forced to `"0"` so a purchase never mints double (`lago_client.rs:302-317`, bug #1050). |

For tax treatment, see [Configure Lago taxes](BILLING_OPERATIONS.md#configure-lago-taxes).

**The creation-status enum you never see.** `POST /billing/topup` returns its own lifecycle state,
distinct from the history table's (`models/billing_topup_session.rs:7-13`):

| Value              | Meaning                                                                                        |
| ------------------ | ---------------------------------------------------------------------------------------------- |
| `pending`          | Local idempotent session stored; the provider call has not completed.                          |
| `checkout_created` | Lago produced the wallet transaction, finalized invoice, and hosted URL. Payment still unpaid. |
| `failed`           | Creating the Lago transaction or checkout failed — surfaces as an error toast.                 |

---

## 5. Usage tab

Backed by `GET /api/v1/billing/usage?period=`, aggregated from `usage_meter`.
The API groups detail by service × layer × metric code × model × API key × ack state × billable state;
the overview compares service quantities visually, with grouped exploration available on demand.
A service is identified by its id. Its rows can carry the catalog slug or the slug of the
connection the call came in on, so the page shows each service under one name, category and
filter entry, taken from the slug the catalog knows (else the alphabetically first). Services
used, the category counts and the breakdown entries therefore reconcile.

When `summarized_for_volume` is true, the time filter explains why some
agent, API key and operation details are unavailable and suggests a shorter
period. These rows share the service filter with retained detail. The model
view shows the recorded rollup model and its cost. Only the agent and operation
views use **Summarized usage**. These rows keep allowance units and have no
acknowledgement status. Older permanent rows retain their age label.

**Which rows exist:** a non-null `quantity` and a status of `finalized`, or `dead_letter`
that was actually forwarded. Both wallet-backed and observability-only rows are included.
In-flight work and non-forwarded dead letters are excluded. `billable` is determined solely by
whether `wallet_id` exists. Non-billable meters report zero for every cost/funding field, are
never sent to Lago, and render **Free** with **—** cost.

### Summary and expandable details

| Group                     | Meaning                                                                                                                                                                                                                                                                                                                                                                                  |
| ------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Spend**                 | Estimated credits, covered by benefits (grants + allowances), and wallet-funded cost. When some records cannot be priced, the total is shown as a lower bound (`≥`) over the priced records with a note counting the unpriced ones; it reads Unavailable only when no charged record is priced (free records contribute zero but never make a total known). Empty usage totals are zero. |
| **Activity**              | Metered requests, services used, images and bytes. Request quantity counts metered units and can differ from the number of unique HTTP requests. A missing request, image or byte metric reads **Not metered**. A measured zero appears as 0.                                                                                                                                           |
| **Tokens**                | Total-token metric plus separate input/output and cache-read/write metrics. Missing classes show a dash, not a fabricated count. Token totals and classes may overlap and are never added together.                                                                                                                                                                                      |
| **All metrics & funding** | Exact quantities grouped into Tokens, Cache, and Requests & other units. Funding shows all three sources; allowance-covered units stay separate by metric. All-service API request/byte/event totals remain available here.                                                                                                                                                              |
| **Grouped exploration**   | Optional collapsed explorer for service, model, agent, billing-layer or metric groups. Service rows retain catalog names, quantities, estimated cost and settlement status.                                                                                                                                                                                                              |
| **Service expansion**     | Quantity line graphs and a horizontal funding composition bar, with exact values and allowance units in disclosures.                                                                                                                                                                                                                                                                     |
| **Funding composition**   | Exact known grant, allowance and wallet amounts determine the bar proportions. Missing amounts stay unavailable or lower bounds and are clearly labeled. No pie chart or record list.                                                                                                                                                                                                    |

Estimated cost is the gross cost of the full finalized quantity, including benefit-covered
units. New settlements use persisted exact gross costs; historical rows are priced by the
precedence described below. Funding values are exact credits; wallet-funded cost equals the wallet debit.

**Acknowledged** means Lago accepted a billable event or duplicate, not that an invoice was
paid. **Pending** means a charged row is unacknowledged; forwarded dead-letter rows can stay
pending until operator action. **Free** rows have no charge and display a dash for cost.
Mixed groups say Includes free usage and compute acknowledgement from charged rows only.

For pre-change funded rows, grant funding is the sum of `grant_consumptions.amount_micros`
and allowance units are the sum of `allowance_consumptions.quantity`. The historical rows of
one API group are priced by the first rule that applies:

1. **Grant-settled derivation.** Every historical row is settled with a zero wallet debit and zero
   consumed allowance units. Settlements before exact accounting rounded any positive wallet
   remainder up to at least one whole credit, so a zero debit means the grants covered the full
   gross exactly: gross cost equals the grant consumption, wallet cost is zero. This is exact and
   beats any estimate.
2. **Current cached rate.** The model-specific, then generic, `billing_rate_cache` row prices the
   legacy quantity and the allowance-covered units exactly (rate × quantity). In-place price edits
   keep the same Lago code, so this rule wins for them and reprices that code's history at the
   current rate.
3. **Per-row reservation rate.** Applies only when no cached rate exists for the code. Every
   historical row must carry its own reservation-time rate (`funding.credits_per_unit_pico`, or a
   positive `credits_per_unit_micros`; a zero micro rate without pico counts as no rate). Each row
   is then valued at the rate it was metered under: MongoDB multiplies the rate by the row's
   quantity in exact Decimal128 credits, with no rounding, as exact settlement does. Allowance-covered
   units are valued per row as rate × allowance units, which equals settlement's
   `cost(quantity) − cost(quantity − allowance units)` because exact cost is linear.
4. **Unknown.** Gross, wallet and allowance costs are null; grant amounts remain known from the
   consumption records. A grant-covered charge can therefore show grant funding while its gross
   cost is unavailable; the grant itself is never the cause.

In every priced case wallet funding is `max(0, gross − grant funding − allowance funding)`, and
rows without funding metadata are funded entirely by the wallet. Groups mixing exact settlements
with unpriceable history stay null. Historical costs went missing when a price was removed (a
cleared legacy price, lane, or component), because cleanup deleted the code's rate-cache row;
in-place edits never dropped it. Removal now marks the row `retired_at` instead (usable for
history, refused for new reservations), so only rows metered under codes removed before that
retention shipped, and lacking a reservation rate or a grant-settled derivation, remain unknown.
Pending refers separately to Lago acknowledgement. MongoDB aggregates the consumption arrays
before responses are built. Costs are summed consistently from the API rows into both totals and
service rows; non-billable rows contribute zero.

Settlement stores this display metadata atomically with `funding.settled = true`. Retries reuse
the stored settlement. Funding order (allowances → grants → wallet), exact wallet debit,
wallet-funded Lago quantity, usage identity and ledger encoding are unchanged.

Empty state: **No usage in this period.** This means no finalized or forwarded-dead-letter meters
with a known quantity for this person in the selected period. The backend can expose free meters even when
the person has no chargeable wallet.

---

### Admin usage

`/admin/usage` (API: `GET /api/v1/admin/usage`) is available to platform admins,
read-only operators, and any user holding `nyxid:admin:usage:read` through a
direct or group role (the seeded **Usage Viewer** role carries it). Usage-only
role holders see just the Usage page in the admin navigation and command
palette, including its Dashboard, List and NyxBot tabs (NyxBot activity, model
usage and feedback with comments); Admins and Operators keep their existing
admin navigation. Saving a workspace stays admin-only.

Usage-only readers never see identities beyond the usage data:

- The actor/owner filter pickers and saved-filter labels use
  `GET /api/v1/admin/usage/identities`, which returns only id, label and detail
  (email, "Organization" or "Service account"). Admins and Operators search the
  whole directory. Usage-only readers get only identities recorded as an actor
  or owner in the usage rollups, which hold only the report's eligible usage.
  Usage reaches the rollups when the rollup worker folds it (sweeps run at
  least every minute; charged usage folds once settled), so a brand-new
  identity can show in the report, from the raw tail, before the pickers find
  it. The rollup worker does not run when `BILLING_RECONCILE_INTERVAL_SECS=0`;
  usage-only readers' pickers then find no new identities, while the report
  and Admin/Operator pickers are unaffected.
- The List report's `selected_user` keeps its name and email only when the
  filtered identity appears in that report (or is the caller); otherwise it
  reads "Unknown user", the same as an unknown id.

If a deployment already has a custom role with slug `usage_viewer`, startup
leaves it untouched and does not seed the system role (a warning is logged);
grant `nyxid:admin:usage:read` to a role directly instead.

The report covers all credential classes, including free BYOK,
agent overrides, node credentials and no-auth traffic. **`BILLING_ENABLED` must
be on when traffic occurs** for meters to exist; turning it on does not backfill
past usage. No Lago connection or per-user billing rollout is required to read it.

The default window is 24h; presets are 24h, 7d and 30d. Preset starts round down
to the UTC hour (`hour(now − duration)`), with `to = now`; they may include up
to 59 additional minutes. The footer shows the exact from/to timestamps. Custom
RFC 3339 windows use `[from, to)` and must be positive and at most 31 days;
inverted or longer windows are rejected. The user picker searches names/emails
and matches either the actor or billing owner, so selecting an organization shows
its members' usage of that organization's wallet. Ranking attributes each row to
the actor and separately identifies a differing billing owner. Deleted identities
say **Unknown user**; their IDs are available only in a tooltip.

Only non-null quantities in finalized rows or forwarded dead letters count.
Requests and provider token classes come exclusively from the unique primary
`{billing_request_id}:platform` row; historical component copies and resale rows
cannot inflate them. New component rows no longer store `token_breakdown`.
Events and per-metric quantities include primary, component and resale rows;
quantities are billing units, not a second count of distinct requests. Cache-read
and cache-write retain provider accounting and can overlap input. **Total tokens**
is derived as prompt + completion; cache counts are displayed separately because
no provider-independent non-overlapping grand total can be reconstructed from
historical `token_breakdown` alone. Estimated tokens without a breakdown remain
visible in metric quantities, not in provider token-class totals.

Costs use exact persisted settlements first, then the current cached
model-specific/generic rate for legacy billable groups; free events cost zero.
Unlike the personal Usage card there is no grant-settled derivation and no per-row
reservation-rate fallback. Known costs are summed, unknown groups remain null and
are skipped by totals, and a **Partial estimate** notice exposes missing historical
rates. Grant amounts stay known even without a rate. Retired rate-cache rows are
retained, so a future price removal keeps its history priced here; codes whose rows
were deleted before that retention shipped stay unknown on this page even where the
personal Usage card recovers them through a grant-settled derivation or per-row
reservation rates. The wallet-funded amount equals the wallet debit; other funding comes from allowances and grants.
Ranking is paged by actor × billing owner × service, descending by requests, cost,
a selected metric's quantity, or a token class, with stable identity tie-breakers.
A quantity ranking never adds unlike metrics. Expanding a user shows all their
services in the exact response window. The service picker retains all options in
the selected window/user scope when a service is selected.

Daily operational rollups supply whole UTC days; hourly rollups supply the
remaining edge hours and the partially filled live hour. The worker folds stable
rows older than **60 seconds**, regardless of hour completion; only the most recent one or two minutes ordinarily remain raw. A
journal timestamp bound, published before increments, lets a reader safely use
a partially filled end bucket. Custom windows retain index-supported raw scans
for partial edge hours that contain folded data beyond their boundaries; their
cost scales with those edge rows. One aggregation combines totals, ranking,
service options and live-tail counts. Covering indexes reduce common hourly and
daily summaries without fetching their documents. Rates are read once and joined
through a MongoDB literal lookup map. Exact decimal accumulation and
missing-rate masking remain intact through internal cost partitions; API keys
and ack state are not dimensions of either tier’s primary key.

The footer says **Backfilling history · rollups complete through <time>** when
`freshness.rolled_up_through` precedes the window start; otherwise it says
**Live · includes N unfolded rows**. The watermark is an exclusive source-time
bound, no longer hour-aligned: after a gap-free sweep it reaches `now − 60 s`,
or the oldest unfolded terminal timestamp if an unstable row still blocks it.
It starts at the Unix epoch during initial backfill. Exact charged rows fold
after reservation release and funding settlement without waiting for Lago ack,
so a Lago outage does not grow their tail. Legacy charged rows still need ack
or terminal dead-letter status to freeze their display partition. Unacked
charged rows without `forwarded = true` remain live: a later dead-letter
transition could remove them from the dashboard predicate. Forwarding is
monotonic in the meter lifecycle.

The worker uses the billing reconcile interval capped at 60 seconds; zero disables
it. Raw batches contain at most 2,000 rows; hourly-to-daily bootstrap batches
contain at most 200 hourly documents. Both claims are capped at 4 MiB of
serialized BSON, including source IDs and increments. Bootstrap stops at the
largest fitting prefix; oversized raw claims halve their source count and
recompute the increments before publication. Sources outside the claimed prefix
remain pending for subsequent batches. Ticks have a 45-second inter-batch
budget while the watermark is over two hours behind or the daily bootstrap is
incomplete, and 20 seconds once caught up (at most 100 batches either way). Invalid journal state returns an error and
the worker logs a metadata-only warning and retries on the next tick.

Each source batch increments both tiers under the same journal sequence and
`last_batch` fences, then marks its raw sources. Replica-set folds commit both
tiers and source marks atomically. Reporting validates the journal around idle
reads and uses snapshots during active folds. Standalone readers validate the
journal around their aggregation. Contention and snapshot-expiry retries are
bounded to eight attempts; the last completed result (or one ordinary read if
snapshots never completed) is returned with `freshness.validated = false`. The
footer then adds **Updating totals**. Such results can temporarily include an
in-flight fold; they are not presented as validated. The durable ordered journal
and monotonic sequence fences still provide exactly-once persisted folding on
standalone MongoDB. An interrupted write between tiers replays the same batch;
a fence prevents either increment from being applied twice. Existing hourly-only
history is copied to daily summaries automatically in bounded batches through
that same journal, even if its raw events have expired. Old in-flight hourly-only
batches finish first. Readers keep using hourly summaries until the journal
publishes `daily_ready`; new folds then maintain both tiers together. Journal
reads use majority concern so a reader cannot activate the daily tier before
its completed backfill is available to snapshot reads. This needs no operator
migration or new configuration. Every index is additive. Both tiers have no TTL,
while raw rows retain their existing TTL. Historical whole-hour windows remain exact
from rollups after raw expiration. Exact arbitrary partial-hour boundaries need
retained raw rows; expired event timestamps cannot be reconstructed from hourly
summaries.

The existing 20-second server limit and 22-second complete-request guard remain;
timeouts return HTTP 503 and the client does not automatically retry.

---

## 6. Top-up history card

Backed by `GET /api/v1/billing/topups?page=&per_page=&period=` (`handlers/billing.rs:429-558`),
newest first, 10 per page, with its own period selector and server pagination. The
results are marked busy while a request is pending, including on retry. The period
selector stays available outside the results. Loading failures show a retry
action rather than an empty history. On phones, the same fields
stack into purchase rows. For an enrolled wallet the purchase row records Stripe's
confirmed untaxed prepayment amount, with no purchase-tax line. The Credits column shows the quantity ordered.
After payment clears, **Paid, credits pending** becomes **Credits available**
once Lago confirms delivery. A **View purchase document** action opens the
owner's Stripe prepayment receipt when it is ready. Its footer says it is not a tax invoice. An adjustment shows the monetary
refund and the quantity of credits actually reversed. **Payment under review**
means a payment mismatch, refund or dispute still needs resolution.

For legacy purchases the payment outcome comes from Lago's credit invoices.

| Column            | Meaning                                                                                                                                                                                                                                               |
| ----------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Date**          | When the **checkout was created** (`created_at`) — not when payment completed, and not Lago's invoice issuing date, even on a Paid row.                                                                                                               |
| **Credits**       | Whole credits requested.                                                                                                                                                                                                                            |
| **Credit expiry** | Purchased-credit expiry date, or expired date and exact expired amount. Paid purchases awaiting expiry synchronization show Pending sync.                                                                                                             |
| **Invoice**       | Lago's human-facing invoice number. `—` while unresolved — invoice attachment is asynchronous, and the handler backfills the link through Lago's wallet transactions when it can.                                                                     |
| **Status**        | See below.                                                                                                                                                                                                                                            |
| **Actions**       | **Resume payment** (pending only; **navigates the current tab** to the stored checkout URL). **Download receipt** (paid only; resolves a signed Lago URL and opens it in a **new tab** — `window.open(_blank)`, `use-billing.ts:103`). `—` otherwise. |

### Status values (computed at read time, `handlers/billing.rs:519-535`)

| Status      | Meaning                                                                                                                                                                                                                                              |
| ----------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Paid**    | The Lago credit invoice reports `payment_status = succeeded`. The only status that enables a receipt.                                                                                                                                                |
| **Pending** | No decisive Lago outcome, the local session is not failed, and it is under 24h old. Covers both local `pending` and `checkout_created`. Resumable when a URL was stored.                                                                             |
| **Expired** | No decisive Lago outcome and over 24h old. Stripe checkout sessions expire after 24 hours and Lago returns the same cached session per transaction, so it can no longer be completed — start a new top-up. Computed by NyxID; **not** a Lago status. |
| **Failed**  | Lago reports `payment_status = failed`, or the local session itself failed before checkout existed.                                                                                                                                                  |
| **Voided**  | The Lago invoice lifecycle status is `voided`. Checked before payment status.                                                                                                                                                                        |

**`receipt_available` means eligible, not generated.** It is set `true` for every Paid row
(`handlers/billing.rs:546`). Clicking asks Lago to produce the PDF and briefly retries; if generation
is incomplete the backend returns "The receipt is still being generated; try again shortly".

**Degraded mode:** if Lago is unreachable the endpoint does not fail — it falls back to local session
state (`handlers/billing.rs:470-476`). Everything then reads Pending/Expired/Failed with no invoice
numbers and no receipts.

> **Two status enums share the same words.** The _history_ status above is derived per-request from
> Lago. The _session_ status in MongoDB (§4) is `pending` / `checkout_created` / `failed` and describes
> only checkout creation. Usage `Pending` (§5) is a third, unrelated meaning: no Lago ack.

---

## 7. Limits to keep in mind

- Personal readiness and organization wallet administration use their respective
  contracts; the [owner-selection contract](BILLING_OPERATIONS.md#organization-wallets-in-the-web-app)
  preserves organization permissions.
- The personal usage API returns period aggregates, not hourly/daily time buckets. All time
  is capped at 3,650 days for Usage but unbounded for Top-up history.
- Metered requests and bytes are not unique traffic counts. Each metric keeps its own units;
  reported request/byte/event counts remain in expanded details.
- Historical usage can have unknown costs. The page shows affected totals as a `≥` lower bound
  over the priced records, with the unpriced count, and never presents a partial sum as complete.
  Unavailable appears only when no charged record in the selection could be priced.
- Gross cost equals allowance, grant and wallet funding combined; the wallet debit equals the wallet-funded part.
- Catalog lookup failures have an explicit retry state; a readable slug fallback remains until
  names load. Catalog names are authoritative even when an administrator chooses a slug-like name.
- Forwarded dead-letter usage can remain Pending until operator action.
- Receipt availability means eligible, not already generated. Receipt generation can require retry.
- When Lago is unreachable, top-up history may use its existing local-session fallback and omit
  invoice/receipt data. The frontend does not infer that missing provider information is payment success.
- Personal setup follows the read-only readiness contract above. Organization
  setup and explicit payment actions require their existing readiness and ACLs;
  observing the page never starts payment or enrollment.

### NyxBot model reporting

The NyxBot tab's **Cost and billing by model** shows exact gross, wallet, grant,
and allowance credits for attributed model executions. Its daily chart can
switch funding measure. **Traffic by model** separates request and token charts
and tables; cache/audio/image counts overlap the documented input/output totals.
Model names identify stored billing models or request aliases. **Unknown model**
means no nonblank model identity was recorded on an execution, including
proxied executions settled before provider-reported models were captured.

**Model services** charts requests by the inference service that handled each
model execution (Top 20 + Other), with exact credits and tokens per service on
expansion. The service is recorded for all history, so it also explains usage
whose model is unknown.

**Top billing accounts** uses the Usage dashboard panel (gross cost by billing
account, Top 10 + Other, with its data table). It ranks the complete population
by known gross cost, requests, then account identity; **Models by billing
account** expands each account's model detail. Top model
membership is stable across daily buckets. **Other** is the summed usage beyond
the displayed model/account limit, including unavailable prices. **≥** marks a
known cost subtotal with unpriced events; **Unavailable** means the selected
amount could not be priced. Zero is reserved for known zero cost.

Historical coverage notices distinguish unprovable platform candidates from
confirmed assistant activity that cannot be classified as model execution.
Both are excluded. Scope details show excluded orchestration, tool, and
unclassified requests/costs. Recent activity is included alongside summaries;
validation status indicates whether the reporting journal was stable for the
read. Existing activity/outcome/feedback sections keep their own semantics.

## Current bill, taxes and usage invoices

The personal Billing tab includes **Current bill** and **Past usage invoices**.
The current bill is the open calendar billing period in Lago: each wallet-funded
charge shows its name, units and pre-tax amount, followed by subtotal, named tax
rates/amounts, total tax and total so far. Lago's aggregate amounts are
authoritative. Computed tax rows can differ because Lago rounds fees/taxes to
cents; **Tax rounding** makes differences up to one cent per displayed tax row
plus one cent explicit. If the difference exceeds that tolerance, the bill shows
only Lago's aggregate **Tax**, omitting potentially outdated names and rates.
The bill uses the current cached tax configuration and remains provisional until
invoiced. Currency amounts use two decimals, dates use UTC, and invoice payment
statuses appear as **Paid**, **Pending** or **Failed**.

Past usage invoices are finalized subscription invoices. **Invoice total** is
before prepaid credits. **Prepaid credits applied** explains how much the wallet
paid; **Amount due** is the remaining payable balance. Each invoice includes its
historical named tax rows and a **Download receipt** action. Legacy top-up history
shows the separate untaxed invoices for buying credits. Stripe-funded owners
see prepayment receipts in Top-up history and the same current bill and monthly
usage tax invoices. GST applies at consumption to wallet-funded usage.

Grant- and allowance-funded quantities never reach Lago, are not taxed and are
intentionally absent from these bills. Usage remains the place to inspect those
benefits. Wallet availability, reservations, pending debits and overdraft checks
include tax on the wallet-funded share. The Usage funding split retains the
pre-tax wallet share; the settlement ledger separately records tax.

See [billing operations](BILLING_OPERATIONS.md) for manual merchant enablement,
flag and owner resolution, Lago tax setup, and deployment order.
