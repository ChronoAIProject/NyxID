# Billing rollout and merchant taxes

NyxID credits are multi-purpose vouchers under Finance's D6 policy. Top-ups,
including Stripe credit packs, are untaxed prepayments. GST applies to
wallet-funded usage through Lago tax codes, and the monthly Lago usage invoice
is the tax invoice. Stripe issues a prepayment receipt for a credit-pack payment.
See [Stripe-owned credit purchases](#stripe-owned-credit-purchases).

Billing in Studio and the assistant account panel has a **Billing owner**
selector: Personal and organizations where the signed-in person is an admin.
Balance, setup, top-ups/history, usage, grants/allowances, current bill and finalized
usage invoices follow that selection. Organization wallet management and views
require live organization admin access; members retain their existing consumption
and benefit-read access, without wallet-management access.

## Deployment order

Deploy the compatible personal-wallet lifecycle/readiness backend before web or
native clients consume `/billing/wallet/readiness`. The
[personal readiness contract](BILLING_UI_GLOSSARY.md#3-wallet-card) defines bounded
read-only refresh and unsupported-server behavior; there is no mutating fallback.
Eligible personal accounts recover through backend lifecycle work without a
billing-page visit. Organization setup remains an explicit administrator action.

1. Deploy this release to **all** API replicas and workers before assigning any
   Lago taxes. There are no taxed customers before this rollout. Zero-tax
   profiles reproduce the previous accounting behavior.
2. Enable the merchant's billing rollout flag as described below.
3. Provision the relevant owner's wallet, then assign Lago customer taxes.
4. Verify the current bill, gross wallet availability, usage ledger postings and
   receipt ownership using a test merchant and test payments.

New funding rows retain their applied tax snapshot and a tax-accounting marker.
Rows without these additive fields settle pre-tax, as before. There is no tax
backfill, migration fence or ledger rewrite. Once taxes are configured, an older
binary is unsafe for wallet admission.

## Enable a newly signed merchant

In **Admin → Feature Flags**, select `experimental:billing`, add an
**Organization override**, choose the merchant organization and enable it.
This is the supported manual v0 onboarding step; signing up does not enable
billing automatically. `BILLING_ENABLED=true` and an outbound Lago client must
also be configured for charging.

Flag resolution proceeds from the flag definition's default through global,
organization, legacy organization role, legacy organization user, and finally
platform user overrides. More specific decisions win. For a personal wallet,
`billing_rollout_enabled` resolves the person's live active organization
memberships; a disable wins a tie at the same specificity across memberships.
For an organization wallet it resolves the selected organization's member
baseline, then the actor's platform user override. Legacy role/user scopes are
retained in the resolver, though new rollout authoring uses platform scopes.

Ordinary platform-key execution keeps the acting billing principal through
`BillingOwnerResolver::resolve_for_execution`; org members' platform-key usage
bills the person. The explicit org-specialist channel **guest** lane is the
exception: live, admin-enabled guests bill the org wallet for the model and
services, including platform keys, subject to the binding budget and rate limit.
Enabling the billing flag alone never changes an execution's payer. Check that
the Lago customer corresponds to the owner of that execution.

## Organization wallets in the web app

Open `/billing?ownerId=<org UUID>` in Studio or
`/assistant?panel=billing&panelOwnerId=<org UUID>` in the assistant. Owner selection
uses normal URL/history state and resets owner-specific service filters and
pending top-up actions. Only administered organizations appear; an unauthorized
explicit selection is refused, without falling back to a personal wallet.

- `GET /api/v1/billing/wallet?owner_id=<org UUID>` returns the existing wallet or
  JSON `null` for **not provisioned**. It never creates a wallet or subscription.
  Omitting `owner_id` preserves personal GET's existing auto-provisioning.
- **Provision Wallet** calls `POST /api/v1/billing/wallet` with `owner_id`. An
  existing wallet missing its subscription offers **Finish wallet setup**, using
  the same explicit POST to ensure the Lago subscription without changing balances.
- **Add credits** calls the existing `POST /api/v1/billing/topup` with `owner_id`
  and an idempotency key. Lago checkout and payment confirmation remain unchanged.
  Lago's existing `/billing` return restores the selected org and originating shell
  from single-use, account-bound session storage (navigation metadata only, two-hour
  expiry, same tab). Explicit URL selections take precedence. No Lago configuration
  change is needed; a different tab or expired metadata lands on ordinary Billing.
- `GET /api/v1/billing/topups?owner_id=<org UUID>` and
  `GET /api/v1/billing/usage?owner_id=<org UUID>` require the same management ACL;
  existing pagination/period filters still apply. Bills, invoices/receipts and
  grants/allowances use their existing owner-aware APIs. All existing wallet and
  top-up rollout checks still apply; explicit org usage also checks rollout.
- Org-specialist channel guest settings link admins here when wallet/subscription
  setup is missing or the wallet is suspended. Guest admission continues to fail
  closed until ready; enabling a UI view never changes that authority.

CLI parity already exists: `nyxid billing wallet --owner-id <org UUID>` and
`nyxid billing topup --owner-id <org UUID> ...`. Platform-admin credit recipient
pickers already explicitly include organizations.

## Configure Lago taxes

Do not change the Lago billing-entity timezone while configuring Singapore
seller identity, GST registration or taxes. CMA admission verifies the effective
subscription timezone, including an inherited entity timezone, is UTC. Changing
the entity timezone can refuse every new CMA admission. Keep this independent
of display labels and buyer country; profile sync omits `timezone`.


Use the Lago UI or authenticated Lago administration API. Do not put tax rates
or country policy in NyxID configuration.

1. Create a named Singapore GST tax code (for example `sg_gst_9`) at rate `9`.
   Keep `applied_to_organization` **false**: merchant tax policy belongs on each
   customer, not on the default billing entity.
2. Create a named overseas zero-rated code (for example `overseas_zero`) at rate
   `0`. An explicit zero-rated tax is distinct from an empty tax-code list.
3. For each merchant's billing customer, assign the country-appropriate
   `tax_codes`: Singapore → `sg_gst_9`; overseas → `overseas_zero`.
4. Leave plan and charge tax assignments empty. In Lago v1.50 the first nonempty
   scope wins: **charge → plan → customer → customer's billing entity**. Taxes
   within that scope add. An empty customer list inherits defaults; a named 0%
   customer tax overrides them. `applied_to_organization` manages taxes on the
   default billing entity, and other billing entities can have their own taxes.
5. After customer changes, allow the customer webhook to refresh the NyxID tax
   profile. Missing or stale profiles are refreshed once inline before a
   wallet-funded admission. Tax-definition and billing-entity changes have no
   generic v1.50 webhook; their cache refresh follows the existing rate-cache TTL
   and bounded reconciliation sweep. For a rate increase, pause merchant traffic,
   change the tax, wait for the profile refresh, and verify the bill before
   resuming. Do not edit tax assignments while running the demo.

Reconciliation sweeps tax profiles before recovery and again after price
synchronization. Each sweep selects up to 100 due wallets, oldest first.
The second sweep uses spare capacity to refresh profiles up to one reconcile
interval before expiry, capped at one third of the TTL. Failed early reads
leave the verified value and inline retry policy intact. Admission still
refreshes missing or expired data on demand and enforces the original TTL.
Customer and subscription reads run concurrently and must agree on ownership.
Within each sweep, verified billing entities are reused by code for at most
20 seconds or one third of the TTL, whichever is shorter. A new plan epoch
clears the batch. The client checks age again after both parallel reads and
refetches expired entities within the existing deadline. Reuse preserves the original entity read time.
After selection, it starts refreshes for up to 20 seconds and lets the current
refresh finish. Allow for selection, the 20-second budget, and one final
refresh with up to five seconds of Lago time plus its MongoDB work. The sweep
has no fixed wall-clock maximum. If wallets remain when the budget runs out,
an info log records how many were attempted, completed, and left for the next
sweep. The second sweep can pick them up in the same pass. A refresh error,
including a Lago timeout, still counts as a failed unit in Integrity.

NyxID reads the actual subscription's plan, including customized plan/charge tax
assignments, and the customer's billing entity. Price synchronization round-trips
charge IDs and omits response-only tax fields and `tax_codes` on existing
objects, so Lago preserves its tax assignments.

## Buyer billing profile

`billing_profiles` is the canonical editable buyer-details store, independent of
wallet provisioning. `GET /api/v1/billing/profile` is read-only; `PUT` fully
replaces the optional details and advances `version`. Company legal name is
required for a company. The profile form reports a missing name or the 200-character
limit at the legal name field. The limit counts Unicode scalar values after trimming.
In the profile editor and checkout, existing field errors follow the selected
language while the draft, focus and accessible field association stay in place.
Registration/UEN and GST/tax ID remain independently optional. A country or GST ID
never selects or exempts a tax. Both routes require
wallet-management authority and the billing rollout. Delegated `account:read`
credentials cannot read billing profiles or invoice PDFs.

`POST /api/v1/billing/profile/sync` has no body and retries the current version
without changing it. No wallet returns `not_provisioned` without a write.
Provisioning attempts sync after creating the Lago customer; sync failure leaves
`pending_retry` while provisioning completes. An explicit warm-wallet
`POST /api/v1/billing/wallet` also attempts one best-effort fenced sync to repair
a profile saved concurrently with provisioning; an already-synced version sends
no provider write. A bounded claim serializes provider writes. Acknowledgements
match the exact claimed version, so an older response cannot certify a newer
edit. Provider sync has an eight-second deadline. Local preflight failures,
read-only provider GET failures, proved connect failures and deterministic
pre-commit POST client refusals release the exact claim for immediate retry,
including after a newer edit. Opaque mutating POST 5xx responses, post-dispatch
transport failures, response decode/identity/tax-readback failures and the outer
deadline retain a 120-second quiet claim from claim acquisition before retry;
saved details remain available for editing. Audits contain owner,
version and field names, never buyer values. Personal erasure deletes the local
profile; organization deletion deletes its profile. Provider financial documents
retain their existing financial retention policy.

New checkout creation attempts one bounded profile sync before reserving an
idempotency key or creating a payment URL. A saved unsynced profile returns
HTTP 409 `billing_profile_sync_pending`. No saved profile preserves one-click
funding. Bound or terminal checkout replays and already-paid settlement are
independent of profile state. An unbound nonterminal recovery still passes the
profile gate before it can create a payment URL, preserving its stored provider
body and key. An amount mismatch returns ordinary conflict first; expired or
async-failed Stripe stubs retain their ordinary no-longer-open conflict. Fresh
orders validate amount and any known enrolled Stripe offer ceiling before
provisioning or profile sync; invalid amounts reserve no key. Personal clients
wait for backend-owned wallet readiness, then refetch or explicitly retry profile
sync before an explicitly requested top-up. Organization administrators retain
explicit wallet/subscription setup before checkout profile sync. GET never
provisions or initiates profile sync.

The one-way sync sends Lago customer type, legal name, legal number, tax
identification number and full address. Lago `name` is legal name, otherwise the
live owner display name, otherwise owner email. Cleared optional fields are
present JSON nulls, accepted by the pinned Lago v1.50 controller and assigned by
its upsert service. Tax assignments, currency, timezone, billing configuration,
entity and custom sections are omitted. Sync refuses EU automatic tax management
and compares customer tax codes before and after the write; drift holds sync and
appears on Integrity without attempting to repair taxes. Hold metadata distinguishes
`eu_auto_tax` (refused before a write) from `post_write_tax_drift` (codes changed
during the write). Before releasing a drift hold, an operator verifies and, if
needed, corrects that customer's tax assignments in Lago. Release accepts the
current Lago taxes as the next sync's baseline: pre/post checks cannot detect
already-existing drift. A first-party human platform admin can use
`POST /api/v1/admin/billing/profiles/{owner_id}/release-tax-guard` with a required
reason. The chained audit records owner, version, hold kind and reason only.
The action releases an inactive hold to `pending_retry` without changing profile
version or taxes. An unexpired 120-second provider claim returns conflict;
missing, deleting or erasing owners are refused. A repeated release of a
non-held profile returns conflict without another mutation or audit. The next explicit sync checks the EU
flag and pre/post codes again; a still-unsafe entity is held again. Ordinary
charged admission never reads or retries the buyer profile.

Flow A: Stripe customer receives legal name and address; UEN/GST ID appear on
Lago-issued credit and usage documents. Stock Lago does not map these identifiers
to Stripe tax-ID objects. For an enrolled Flow B customer NyxID pushes name,
address and registration-number metadata while preserving `nyxid_owner_id`.
GST ID is not pushed to Stripe, and metadata is not a displayed receipt field.
Profile edits apply prospectively; they do not rewrite downloaded invoices.

## SGD equivalent summary and exchange rates

Finalized USD subscription invoices with a positive tax amount under a configured
`BILLING_SG_GST_TAX_CODES` code (default `sg_gst_9`) can include an SGD equivalent.
A nonzero tax alone never identifies Singapore GST. Zero-rated invoices have no
SGD summary. `BILLING_SG_ENTITY_CODES`, when configured, additionally restricts
eligibility by invoice `billing_entity_code`; an empty list skips this check.

Admin-only `GET/POST /api/v1/admin/billing/fx-rates` lists or creates immutable
USD/SGD rates with exact decimal rate, effective date, source and creation time.
The technical selection policy uses invoice UTC issuing date D: the latest
effective date on or before D within `BILLING_FX_MAX_AGE_DAYS` (default 90) wins,
provided the rate was created before D + 1 day + `FX_SNAPSHOT_GRACE_DAYS` (constant
3). A summary is created only after that cutoff. Before cutoff the API returns
null. No eligible rate returns null and `billing_invoice_fx_missing` on Integrity.
These are technical timing/staleness rules, without a legal validity claim.

`POST /api/v1/admin/billing/fx-rates/{id}/supersede` requires an exact replacement
rate and reason, preserves the old rate and lists affected snapshot invoice IDs.
The affected ID list covers existing snapshots only. Unsnapshotted invoices
continue selecting the original eligible rate on first view. To find them,
inspect issuing dates from the original rate's effective date through the day
before the next automatic rate, capped at effective date plus the configured
maximum age; the created-before-cutoff rule also applies. Explicitly name each
invoice requiring correction. Automatic selection retains the original rate
eligibility; replacements are
explicit corrections only. `POST /api/v1/admin/billing/fx-snapshots/rederive`
requires one to twenty unique, bounded invoice IDs, a named rate ID and reason.
The entire batch is fetched and validated before any write. All snapshots,
histories, diagnostic resolutions and chained audits commit in one bounded local
transaction; any failure rolls back the whole batch. Success returns every
completed invoice ID, and errors leave no partial corrections. Prior
numeric facts remain in history; nothing silently rewrites other invoices.

Invoice listings degrade an individual invalid SGD derivation (amount, date,
rate or arithmetic) to null while retaining original invoice amounts. MongoDB
errors propagate as infrastructure errors. The PDF path fails closed for that
invoice's derivation errors.

Amounts use the authoritative Lago subtotal, tax, total, prepaid credits applied
and amount due. Negative or inconsistent inputs and integer overflow fail closed.
Each USD amount converts independently with exact `Credits` arithmetic and
half-up rounding to SGD cents. The separately converted total can differ from
converted subtotal plus tax; `rounding_adjustment_cents` records that signed
difference. Prepaid is never inferred from total minus due. All new SGD
`*_cents` API fields are canonical base-10 integer **strings**: nonnegative for
subtotal, tax, total, prepaid and due, signed for the adjustment; no plus signs,
leading zeroes or negative zero. `fx_rate` is a canonical exact decimal string.
Snapshots contain invoice identity, numeric amounts, tax codes and rate policy;
they contain no mutable buyer or seller identity.

`GET /api/v1/billing/invoices/{id}/pdf` checks wallet-management authority and
invoice ownership, returning identical 404s for unknown or foreign invoices.
PDF retrieval accepts only the configured Lago API origin or
`LAGO_FILE_ORIGIN_ALLOWLIST`. It follows at most three manual 301/302/303/307/308
redirects with valid `Location`, resolving relative targets and checking each
exact origin before contact. Operators explicitly list the S3/GCS storage origin
when it differs from Lago; Disk-service redirects on the Lago origin are allowed.
Scheme is part of the origin, including HTTPS-to-HTTP changes. No credentials or
cookies are sent; no redirect body is read and no URL, Location or query string
is logged. Retrieval has one overall 15-second deadline, a streamed 10 MiB limit
and PDF magic validation. An eligible summary is an ASCII
"SGD Equivalent Summary" page appended through an incremental PDF update; the
original Lago bytes are preserved as an exact prefix. Checked allocations start
above both declared and loaded object-ID maxima and reserve writer xref/trailer
space. Only the page-tree root is replaced; other original object definitions
retain their numbers and contents. It identifies the invoice
number/date and USD/SGD/rate facts only. Original `/download` and Lago email PDFs
lack the summary. Provider-side PDF/detail/decode/FX/fetch/render failures return
HTTP 503 `invoice_pdf_unavailable` (11310), with a fixed safe message. A fallback
is separately clicked and labelled "Download original invoice (without SGD
summary)" only for 404 or this precise 503 key, with no automatic navigation or
funding UI. Auth failures and MongoDB errors keep their existing responses. Finance
acceptance of the labels, summary and canonical delivered document remains a
separate launch gate. It creates no adviser-letter prerequisite.

## Accounting and bill confirmations

- Purchased-credit/top-up invoices are **untaxed** in Lago v1.50. Credits fund a
  later bill; buying them is not the taxable usage event.
- Allowance and grant funding is consumed before the wallet. That portion never
  becomes a Lago usage event and **is not taxed**. It appears in NyxID Usage,
  and is intentionally absent from the Lago bill.
- Wallet funding reserves its [pre-tax estimate](USAGE_BILLING_LAGO_SPEC.md#31-servicebilling-catalog-pricing-and-resale) plus proportional tax, rounded
  upward at one picocredit. Settlement computes `wallet_funded × summed rate /
  100`, rounded half-up at one picocredit. `wallet_funded` remains pre-tax;
  `wallet_charge_credits` and wallet hold/pending-debit counters are gross.
- The same usage settlement entry journals the pre-tax amount to `usage:<row>`
  and tax to `tax:usage:<owner>`, each against `wallet:<owner>`. Existing append,
  dedupe, settlement-lock, account checkpoint and hash-chain rules apply.
- Lago still receives only the pre-tax wallet-funded quantity. Lago rounds fee
  bases and taxes at currency precision, whereas NyxID settles proportional tax
  at pico precision. The remaining bounded cent-level residue uses the existing
  `external:lago` provider-refresh adjustment. The bound scales with the number
  of rounded fees/tax components; it is not a fixed one-cent bound per period.
- A verified empty profile is 0%. Missing/stale tax configuration fails closed
  for wallet-funded admission after one bounded refresh outside the transaction.
  Inline provider reads share a five-second deadline; the complete refresh has
  a six-second ceiling, including capture/publication and failure-backoff writes.
  A persisted provider-failure marker suppresses inline retries for 30 seconds. Provisioning, webhooks and
  reconciliation bypass that backoff. Fully benefit-funded admissions succeed
  even if the best-effort profile refresh fails. Duplicate charges for one
  metric conservatively use the highest additive tax rate, with provider refresh
  reconciling any difference.
- Tax refreshes capture a profile revision, the wallet's tax generation and a
  plan epoch before provider I/O. Existing verified profiles on the same plan
  publish with one conditional update; cold or changed-plan profiles use a
  small guarded transaction. A losing refresh reuses a fresh winner; inline
  admission alone may recapture and fetch once more within the original
  deadline. A second loss fails closed without starting failure backoff, and
  provider failures never retry. Sweep, webhook and post-provision refreshes
  remain single-attempt. Invalidation advances its counter,
  then marks profiles stale and increments their revisions; both statements
  must finish. An interruption between them needs the source to repeat the
  invalidation (#2467 dirty-plan recovery for explicit writers, webhook
  redelivery for webhooks), or later events/TTL refresh. Old binaries ignore
  these additive fields and remain unfenced; complete ordering requires all
  writers upgraded. Rollback needs no data change.
- Current-period subtotal, tax total and total come directly from Lago
  `current_usage`. Per-tax rows are computed from the cached configuration and
  rounded to cents; **Tax rounding** explicitly reconciles them to Lago's tax
  aggregate up to one cent per displayed tax row plus one cent. Beyond this
  tolerance the bill hides cached names/rates and shows only Lago's aggregate
  **Tax**, because the configuration may have changed. There is no retry loop.
- Past invoices are finalized subscription invoices. Their tax rows come from
  `applied_taxes` on the invoice. Invoice total is before prepaid credits; prepaid
  credits applied and amount due are separate, so a wallet-paid bill remains
  visible even when its remaining due is zero. Receipt requests enforce the
  resolved owner and return the same 404 for unknown and foreign invoices.

Implementation reference: [ADR-014](ADR-014-usage-billing-lago.md),
[exact accounting](BILLING_EXACT_ACCOUNTING.md), and
[UI glossary](BILLING_UI_GLOSSARY.md). Provider behavior was verified against
[Lago v1.50.0, 32efd359](https://github.com/getlago/lago-api/tree/32efd35931cca340050c2623d811b14e75d78de9),
particularly `app/services/fees/apply_taxes_service.rb`,
`app/services/fees/paid_credit_service.rb`,
`app/services/invoices/calculate_fees_service.rb`,
`app/services/credits/allocate_prepaid_credits_by_wallets_service.rb`, and
`app/services/{plans,charges}/update_service.rb`.


## Usage delivery capture

The leased `usage_comparison` step compares acknowledged delivery receipts with
one provider current-usage response per owner, customer and subscription. It
uses the immutable emitted event second and exact emitted wallet-funded quantity,
not total metered usage or wallet balance. Prepared/rejected receipts, benefit-only
usage and acknowledgements without a capture sequence do not enter the totals.
Nothing is repaired, charged or sent again by this comparison. Request paths and
Integrity reads make no provider call.

The background usage push prepares an immutable `billing_usage_deliveries` row
before sending. Retries reuse its target, metric, exact quantity representation,
properties and event second (`finalized_at`, falling back to the original
`updated_at`). Acknowledgement advances the target's sequence in
`billing_usage_comparisons` and marks the receipt in the existing meter
acknowledgement transaction. Replay cannot advance it twice. A duplicate provider
transaction id is recorded explicitly; it does not prove an unknown earlier
payload matched this snapshot. Rejections are excluded until a later eligible
attempt is accepted; their count and last-rejection time remain as history.
An eligible retry reopens a rejected receipt as prepared without an expiry,
preserving that history. Receipt state never decides whether to send. Missing, mismatched or unfamiliar
receipt states cannot block the meter acknowledgement or its wallet generation
bump. Unreconciled evidence records a bounded reason and leaves subscription
coverage unknown; only database errors may abort that transaction. Locally
acknowledged benefit-only usage creates no delivery.

Each push pass scans at most 64 prepared receipts using their own
`state/last_checked_at/_id` index. A live unacknowledged meter leaves its receipt
prepared and moves it to the back of that scan. An already acknowledged or
missing meter closes the receipt as acknowledged outside capture, without an
acknowledgement sequence, with a distinct reason and the 100-day expiry. Coverage
uncertainty is published before closing the receipt and survives later successful
captures. Receipt maintenance errors are logged and do not stop usage pushing.

Receipts contain identifiers, quantities, timestamps, delivery state and only the
emitter's property allowlist: `quantity`, `model`, `service_code`, `layer`. They do
not copy meter documents, request/response bodies, error text, actor/key ids,
names or email addresses. Runtime receipts retain the customer and subscription
from existing verification; ordinary receipts retain the memoized wallet target.

Prepared receipts and [unresolved raw Sandbox refusals](#raw-sandbox-delivery-recovery)
have no expiry. Acknowledgement or ordinary rejection sets `resolved_at` and
an `expires_at` exactly 100 days later. The TTL index removes expired receipts.
Repeated ordinary rejection preserves its original deadline. A later accepted
delivery resolves as acknowledged with a new 100-day deadline.
At a steady rate of N acknowledged events per 30-day month, this retains about
100N/30 (3.33N) acknowledged receipts, plus 100 days of ordinary rejected receipts and one
row per unresolved transaction, subject to normal TTL-monitor delay. Capture
state has one document per distinct owner/customer/subscription, independent of
event count. Owner erasure and org deletion retain both collections just as they
retain financial usage-meter records; those paths do not shorten either TTL.
Comparison keeps this fixed retention: delayed period discovery cannot safely
shorten it. A period starting 100 or more days ago is unverified even if a cached
projection exists; missing incremental sequences are failed units, never zeroes.

Coverage requires durable activation of `billing:usage-receipts-v1` and a
continuous capture interval beginning strictly before the provider period. Once
per leased comparison pass, a bounded lookup checks retained `security_replicas`
heartbeat rows for an unsupported capability or unknown protocol observed since
that interval began. Rows survive seven days; a successful check older than six
days resets coverage, leaving a one-day evidence-retention margin. Ordinary
deployment gaps and failed database/readiness reads do not reset coverage. A
failed check compares nothing and reports failure without changing the interval.
The readiness heartbeat has no added commands.

Unsupported evidence resets the generation, including a generation that lived
and died between passes. If none is still live and activation exists, the new
interval starts at the successful check; otherwise it remains unset. Rollback to
a visible build without capture invalidates the overlapping period. A later
roll-forward starts a new interval. Builds older than the readiness observation
protocol remain invisible. Lease checkpoints and per-row markers cannot certify
coverage. Initial generation publication succeeds before workers or HTTP serving
start.

A capture-unknown reason advances a durable uncertainty revision and invalid-through
time. Duplicate acknowledgements from normal lost-response retries do not advance
uncertainty: the receipt stores the usage row's creation time in its preparation
write. A duplicate counts normally only when that creation time is after the
continuous-capture boundary. Older or missing creation times keep that period
unverified, remembered in its projection; a new period can recover. Future-dated
events invalidate coverage through their event time, preventing fixed-TTL gaps in
a later period. These markers share the existing sequence update and do not
affect delivery. Legacy uncertainty is adopted conservatively on first comparison.
Each read pins both acknowledgement sequence and uncertainty revision. Before
publishing the pass, the comparator reads the live lease and coverage generation
once. Each target publishes through one atomic update guarded by those pinned
values, the capture reason, one publication per pass and database-time period
bounds. The observation time is the database time of the pass's coverage check.
A lease loss after the read can leave a true observation of pinned evidence;
observations from an old coverage generation are shown as stale.
The documented plan is monthly and NyxID creates calendar-billed subscriptions:
the first eligible period starts at the next calendar month boundary after
continuous support is established (or the next provider-returned anniversary
boundary for an externally configured anniversary subscription). No historical
baseline is inferred. A subscription with continuous acknowledgements is not
compared until it is quiet for ten minutes and shows as waiting. Prepared receipts in the returned period also keep comparison waiting:
an uncertain send may already be included remotely. Integrity shows bounded
prepared/rejected quantity samples separately, explicitly not a complete
historical backlog.

Targets are selected by durable next-visit time, at most 20 per pass. Known current
periods are checked locally first: coverage, ten quiet minutes, then unresolved
prepared receipts. Uncoverable periods wait until their end; busy periods wait
until the last acknowledgement plus ten minutes; prepared deliveries wait ten
minutes. Equal observations wait six hours, pending or confirmed differences ten
minutes, and stable unsupported findings one day. Failed visits use exponential
backoff from five minutes up to six hours. Unknown or elapsed period bounds need
one read to learn the current period. For 100 healthy subscriptions, warming
normally costs 100 reads per period (about 3.33/day for a 30-day period), and equal
steady state costs about 400/day.

Provider reads run at concurrency four with a five-second timeout and no retries;
each publication is one guarded target update with no transaction. It never
writes the lease or coverage control row. Billing keeps the existing shared lease
renewal runner unchanged. Persisted reservations count all attempts against 20
reads per rolling five minutes and 5,760 per UTC day. Restarts do not reset these ceilings.
Discovery reads 100 wallets and existing targets in one batch each, writes only
missing or changed bindings, and avoids an unchanged cursor write. Missing or
changed wallet bindings retire old targets; discovery reactivates a binding if
it becomes current again. This also applies to captured runtime targets. Each
visit folds at most 1,000 receipts; period/layout changes rebuild through the event
index, then acknowledgements fold in sequence order. Incomplete projections stay
visible. Responses are capped at 1 MiB and 256 charges.

A nonzero difference becomes `billing_usage_drift` only after two complete
observations in distinct passes at least ten database-time minutes apart, with
identical local/remote totals and differences. New acknowledgements, changed
periods, changed coverage and failed/incomplete observations break confirmation.
Equality clears immediately on a complete eligible observation. Transport, timeout
and 5xx failures are one failed unit each; other targets continue. HTTP 401/403
also fail a unit with the normal outage backoff because credentials or permissions
may affect every subscription. HTTP 429 is a wait. HTTP 404/410 are
subscription-unavailable findings; other 4xx responses are request-rejected
findings, revisited daily without storing response bodies. No subscription means
no work. Confirmed differences retain the existing
`Billing Lago usage drift detected` warning and increment `drift_alerts` once per
differing metric per published visit.

Integrity separates `billing_usage_coverage` (warming, waits, incomplete or stale
evidence) from `billing_usage_unsupported` and numeric `billing_usage_drift`.
Details are sentences bounded to 4,096 characters. Drift includes the affected
target count, up to five owner/subscription examples, period, first/last observation
and one exact signed local-minus-remote metric difference per example, with a count
of additional differing metrics. Unsupported reasons have counts and up to five
subscription ids. The retained prepared/rejected sample has at most five examples. A stale generation, changed
sequence or elapsed period cannot display a live numeric finding.

The provider contract is taken from lago-api tag `v1.50.0`,
`app/serializers/v1/customers/charge_usage_serializer.rb` and
`app/serializers/v1/customers/usage_serializer.rb`.
`app/services/invoices/customer_usage_service.rb` formats the period bounds with
`iso8601` without fractional seconds. The parser reads the inclusive whole-second
`customer_usage.from_datetime` and `to_datetime` bounds and each
`charges_usage` entry's `billable_metric.code`, `aggregation_type`, and `units`.
The metric code must be bounded and non-blank. For sum metrics, units must be
an exact, non-negative decimal string or integer representable in micro-units.

For `sum_agg` metrics the charge-level `units` is the total over all fees in the
charge. Non-empty `filters` and `grouped_usage` arrays each partition those same
fees: their direct entries' units must add up to the charge total. Nested filters
inside a group are not added again. Malformed breakdowns or entry units produce
`breakdown_mismatch`; missing, null and empty breakdowns need no check.

Other aggregations are omitted from the compared quantities and remembered only
by metric code and a bounded aggregation name in the current read. Their units
and breakdowns are skipped entirely, including absent or unrepresentable units. After local deliveries for the period have been
folded, a delivered metric with a non-sum aggregation produces
`non_sum_aggregation:<name>` instead of a numeric comparison. A non-sum metric
without deliveries in that period does not block the sum metrics. Structural
findings, including invalid sum-charge units and duplicate metric codes across
any aggregations, still block the subscription. Duplicate codes are checked
before aggregation or units, including duplicates across sum and non-sum charges.

Every other key is ignored, whether absent, scalar, object, or array. v1.50.0
already sends `presentation_breakdowns`, `pricing_unit_details`, and
`total_aggregated_units`; none replaces or adds to the charge's `units`.
`backend/src/services/billing/fixtures/lago_current_usage_v1_50_0.json` mirrors
that tag's serializer keys with synthetic values: one charge has two filters,
and one has grouped usage with nested filters. It includes the nested
`presentation_breakdowns`, `invoice_display_name`, `values`, and `grouped_by`
fields, and omits `amount_currency` inside breakdown entries as the serializer
does. Smaller fixtures also cover absent metadata and exact `"12.0"`, `"0.0"`,
`"0.000001"`, and integer units.

Integrity records one bounded reason code per finding; only the code and a
validated aggregation name can come from a response in a stored finding:

| Reason code | Integrity sentence |
| --- | --- |
| `missing_customer_usage` | the provider omitted customer_usage |
| `missing_charges_usage` | the provider omitted charges_usage or returned it in a non-array form |
| `charge_not_object` | a charges_usage entry is not an object |
| `too_many_charges` | the provider returned more than 256 charges |
| `non_sum_aggregation:<name>` | a delivered metric has non-sum provider aggregation '{name}' |
| `breakdown_mismatch` | a provider usage breakdown does not add up to its charge total |
| `duplicate_metric` | the provider returned the same metric more than once |
| `missing_metric_code` | the provider omitted a metric code |
| `unsupported_provider_units` | the quantities cannot be represented exactly |
| `invalid_provider_period` | the provider period is invalid |
| `response_too_large` | the response exceeds the comparison size limit |
| `subscription_unavailable` | the provider no longer exposes the subscription |
| `provider_request_rejected` | the provider rejected the usage request |
| `provider_target_mismatch` | the returned customer or subscription does not match |
| `delivered_metric_missing` | a delivered metric is missing from provider usage |
| `unsupported_usage_shape` (retired) | the previous release recorded an unsupported provider usage shape |

For `non_sum_aggregation`, `<name>` is the provider enum only when it is at
most 32 ASCII characters from `[a-z_]` and is nonempty; malformed or absent names
are stored as `other`. Subscriptions carrying the retired
`unsupported_usage_shape` finding can be re-read before their stored next visit.
The original indexed due query runs first. If it returns fewer than 20 rows, a
second query fills the remaining slots from non-retired, future-dated rows with
that exact legacy reason, excluding rows already selected. The future-date bound
avoids scanning legacy rows that were already due. It uses the named
`usage_comparison_legacy_shape_due` index on `{next_visit_at, _id}`, partial on
`{retired_at: null, comparison.reason: "unsupported_usage_shape"}`. Once those
findings are replaced, the index is empty: the fallback examines no documents or
keys, and the original due query still examines only due rows. Startup creates
the additive index through the existing index setup; no migration or operator
action is required. Old replicas' writes naturally repopulate it during rollout.
If the legacy lookup's named index is missing, that lookup contributes no rows
for the pass. A single warning records only the MongoDB error code; due rows
still proceed. The old findings retain their schedule and become due within a
day. Only IndexNotFound (27) or BadValue (2) with MongoDB's specific missing-hint
message takes this fallback; other errors propagate. The due query is unchanged.

The limits remain 20 subscriptions per pass, 20 reads per rolling five minutes,
and 5,760 per UTC day. Ordinary due rows have priority. Successful publication
replaces the old reason and resumes the ordinary schedule; existing coverage
waits still apply. Both versions read the unchanged observation schema and string
reasons.

### Raw Sandbox delivery recovery

Admin → Integrity shows an Action for each unresolved category, with an
example transaction ID and reason. Check again after resolving each example.
The [delivery and wallet rules](CMA_BILLING.md#ledger-and-provider-recovery)
apply to both regular queues and the separate retry step.

1. Match the transaction ID to the frozen receipt and original subscription,
   metric, signed quantity and usage second. Check the provider's event and
   actual charge for that period. Record the evidence in the billing case.
2. For `sandbox_delivery_unsent`, the meter is at least 15 minutes old and
   has never been sent. Check that a worker is picking up rows, then verify
   the original wallet, subscription, metric and pinned price. The age is
   measured from creation, even on repeated pre-send failures.
3. For `sandbox_delivery_retry`, restore the original provider configuration.
   Check both raw switches, credentials, rate limits and fleet readiness.
   HTTP 401, 403 and 429 close a raw attempt as refused. A row becomes due
   after five minutes. The separate `sandbox_delivery_retry` step selects up
   to ten due rows per minute, oldest first, across lease holders. Watch the
   receipt and the next wallet refresh. A timeout or HTTP 408 keeps the send
   open and on the transient schedule.
4. For `sandbox_delivery_uncertain`, an earlier send lacked a definite answer
   or a duplicate lacked transaction-specific proof, even on the first send.
   Publication waits to prevent double counting. Check the exact event and
   charge with Finance. A subsequent confirmed delivery resolves the alert.
   Escalate conflicting evidence and any closed period for manual review.
5. For `sandbox_delivery_closed` or any `closed_period` reason, automatic
   delivery stops. Have Finance verify the invoice, credit notes and any
   late posting. Record its decision on correcting or writing off the amount
   and refer it to Billing. A definite refusal keeps the signed amount
   pending locally. If an unanswered send preceded `closed_period`, Finance
   checks the original transaction ID at the provider. Balance publication,
   top-ups, purchased-credit expiry and Stripe reversals wait indefinitely.
   There is no supported action to resolve this case yet. Nobody edits the
   database by hand. Never force an acknowledgement, change the event date
   or resubmit under a new ID.

## Billing inventories on Integrity

`billing_hold_backlog` and `billing_stuck_requests` are read-only inventories.
They have severity `info` whenever their evidence is readable and complete,
regardless of reservation age or recovery eligibility. An incomplete, truncated
or unreadable scan, invalid rows, or unreadable process-registry evidence makes
the affected inventory `action`; unreadable recovery totals also make the
forwarded-request inventory incomplete. The bounded count of rows with no holds
remains a valid lower bound when its index-key limit is reached, so that count
alone does not require action. Failing recovery steps are reported separately
by `billing_reconcile_steps`, and unexplained holds by the hold observations.

The recoverable `owner_task_exited` class identifies an ordinary task that has
recorded exit even while its process generation remains live. MCP and SSH exec
also recover after generation death; SSH tunnel and web-terminal sessions use
only generation-death recovery. Dedicated execution protocols retain their exits.

The summaries use “holds” because the inventory includes allowance units as
well as credits. Sentences describe counts, hold kinds and the oldest creation-age
bucket in plain English. Counts of billing rows are not counts of individual
funding reservations: one meter row may reserve from several grants or allowance
periods. The sweep can release unused holds from eligible reservations after
rechecking them; it does not promise completion on the next pass. A request may
have both eligible reservations and reservations belonging to running work, so
these sentences retain that distinction. Live work has no new lifetime limit.

Rows with no holds are not necessarily dead requests or eligible for cleanup.
Their remaining count is a lower bound in sent request rows, with no money tied
up in them. Cleanup's closed-row and request counts are cumulative completions
for that category, not a subset of the currently remaining rows. Request counts
are distinct within each described category; categories and hold kinds overlap.

Information entries say “No action is needed. This inventory is read-only.”
Action entries name the relevant checks: the row limit and backlog, query
performance, stored billing fields and schemas, database access and indexes,
process registry records, recovery counters, or the count query for rows with no
holds. They direct the operator to the stages in Details, database health and
available server logs, then to reload the page for a fresh read. These readers do
not guarantee a dedicated server log line for every failure. Multiple causes
combine fixed checks without repeating them, in at most two sentences.

The exact technical inventory is retained in the additive `technical_details`
field, collapsed under **Details** on the page. The `detail` field contains the
short English sentences. Each diagnostic explicitly supplies `severity` as
`info` or `action`. Older frontends ignore the additive fields and retain their
previous diagnostic coloring; new frontends retain the previous code allowlist
when an older backend omits severity. No operator step is required.

For the hold backlog, each kind is an independent consistent snapshot. Age uses
meter creation and database time. Held amounts exclude recorded returns and
matching applied locks. Resources count positive outstanding holds; billing
rows include zero-hold handoffs. Wallets and owners are distinct row identities.
Allowance units remain separated by metric in Details; groups can overlap in
resources and owners. Incomplete totals are not population totals. Each kind
reads at most 10,000 rows within its existing query and client deadlines.

The forwarded-request inventory classifies potential wallet, grant and allowance
holds in one pinned snapshot, reading at most 10,000 distinct candidates in
128-row pages within four seconds. Incomplete groups mean at least the reported
counts and amounts. Its separate count examines at most 100,001 index keys per
source and may undercount overlapping funding or returned holds. Siblings are
bounded at 129 per row; locks and receipts are deducted in the same snapshot.
Live ownership includes the registry's 45-second window plus a two-minute
margin. Legacy eligibility requires an extra hour before every live generation's
registration. Missing or unreadable registry evidence authorizes no cleanup.
Reading either inventory changes no counters, quantities or charging decisions.

## Reconcile ownership and verification status

The periodic billing maintenance pass acquires the MongoDB lease
`billing:reconcile`, including its immediate startup tick. A contender skips its
tick. The holder uses the shared `CLUSTER_LEASE_TTL_SECS` (default 30 seconds)
and `CLUSTER_LEASE_RENEW_SECS` (default 10 seconds), renews throughout the pass,
and releases only its exact token. Crash takeover is eligible at lease expiry;
work resumes on the next `BILLING_RECONCILE_INTERVAL_SECS` tick (default 300
seconds), up to 330 seconds after the last successful renewal, excluding outages
and backlog. No interval or billing admission setting changes.

On renewal loss the pass finishes its current write protocol and stops before
starting another unit. Sweep rows, price components, and schedule chunks have
cooperative stop points. A stopped credit-schedule walk leaves its existing
300-second period lease to expire: that progress row has no exact ownership token
to release safely, and deterministic grant IDs make chunk replay safe. A graceful
shutdown stops future ticks and requests the same cooperative stop, then awaits
the current unit and exact-token release. Renewal continues while that unit
finishes. If the hard shutdown deadline aborts the pass, shutdown deliberately
leaves its lease to the shared TTL (30 seconds by default); bulk shutdown release
never transfers this ownership under an uncertain provider operation. An already
sent provider request cannot be recalled by a MongoDB lease, and an in-flight
unit may finish after expiry. Existing row claims, financial locks and dedupe
remain necessary. This supervisor does not serialize request-time plan writers,
wallet/rate/tax snapshots, or purchased-credit expiry against other entry points.

After exact-accounting readiness, a failed maintenance step records its stable
error code and the pass continues with independent later steps. The caller still
receives one failed-pass result listing failed steps. Integrity's
`billing_reconcile_steps` diagnostic shows each step's consecutive failed passes
and database-time first/last failure; a successful attempt clears that step,
while a drain/configuration skip preserves it. The `credit_offers` step keeps
its last failure while offers are disabled, readiness is missing or accounting
cutover is pending. A successful expiry update clears it even if no offers
are due.

The `credit_refills` step resumes from stored cursors. Preview
filters by audience before paging and continues in pages of 50 in the
same pass, including beyond the ordinary 5,000-person schedule budget.
The default 300-second reconcile interval can consume MongoDB's entire
default 300-second snapshot window before work starts. No audience size
is guaranteed at every point in that interval. An immediate pass covers
5,001 people in the group preview test with default snapshot retention.
Allow for the queue and the full preview time when sizing history or
shortening the interval. If MongoDB loses the snapshot, the job becomes
`stale` and stores `snapshot_expired` in `credit_refills.stale_reason`.

Unconfirmed jobs set `cleanup_pending` when they end. The worker removes
up to 50 items per job per pass and clears the marker after the last
page. Confirmed items remain available as financial evidence. Disabling
allocations or the shared flag, missing either capability or pending
exact readiness skips the step, including cleanup, and preserves its last
failure. A restart resumes unfinished work. Stop jobs before rollback. A stale
or failed job needs a new preview. Check grant ledger recovery for pending
issuance. Status publication uses the existing
fenced release of the `billing:reconcile` lease and adds no database commands.
Holders that predate reconcile status retain the checkpoint and keep their earlier
stop-on-error behavior. Counts cover passes observed by holders that publish status.
No rolling-update action is required. A hard abort or lost lease cannot publish
a completed pass. Leaf recovery markers remain the authority for unfinished
work. Per-document failures already handled inside a step retain their existing
retry and diagnostic behavior. Same-schema failure entries with unknown step
names are preserved and displayed. A newer checkpoint
version is retained as `status_newer_version` without failing an otherwise healthy
pass. Malformed or older formats are replaced with fresh status on release and
reported once in that pass's aggregate log; they do not fail subsequent passes.

Money recovery decodes and processes each selected resource or request separately.
A failed unit retains its financial claims, locks and evidence while other selected
units continue. The pass diagnostic includes `failing_units` for the latest batch;
a query/cursor error has no invented count. Claim loops exclude failed identities only
within that pass. Existing leases, retry times and expiry rotation remain authoritative.
More poison rows than a selection cap can still defer healthy work in non-rotating
steps and are reported as failures. Live claims,
pending journals, expiry quiet periods and retry backoff are waits, not failing units; provider read
outages and malformed documents are failures. Old replicas ignore the additive status
count and retain their existing batch behavior; rolling updates and rollback need no
operator action. No amount, financial fence, receipt or evidence rule changes.

[Background indexes](DEPLOYMENT.md#automatic-setup) cover active settlement
objects on grants and allowance periods, including locks without timestamps.
The grant journal index orders pending issuance and terminal events by creation
time and grant ID. A missing journal timestamp matches an explicit null.
Terminal release recovery selects released failed or abandoned meters with
unsettled funding and sorts them by update time. Each read works while its
index builds. Settlement retries use the existing status and release index
with the same retry and finalization deadlines. The read checks one extra
candidate for ties at the batch boundary. If candidates tie on both dates,
recovery uses the original deadline query and limit to select the batch.

Provider maintenance uses the same per-unit isolation for tax profiles, service and
machine prices, usage emission/comparison, wallet balances and rate-cache publication.
Provider outages fail their units after existing retry state is saved. Plan contention,
readback still pending, event rate limits and stale snapshot publication are waits.
Rate publication retries a definitively rejected row's remaining chunk against the
same captured epoch.

The periodic wallet refresh visits up to 100 wallets in ascending internal `_id`
order using MongoDB's built-in index. It starts after the last completed attempt.
If the first range is short and a cursor exists, a second bounded wallet query
wraps through the original cursor. Completed attempts advance the cursor even
when a wallet fails to decode, Lago is unavailable, or balance publication defers.
A drain keeps the interrupted wallet eligible.
The holder publishes `wallet_after` with the existing fenced lease release.
A lost lease or an older holder that clears the checkpoint can cause replay.
Once all replicas are upgraded, `ceil(wallet count / 100)` consecutive full wallet
scans visit every wallet in a stable set if each scan publishes its checkpoint
and the cursor is retained between scans. The bound also applies with raw billing off.

A permanently deferred wallet keeps its last real `balance_synced_at`, balance,
pending exposure and holds. It is tried again on the next rotation. At the default
log level, use stale `balance_synced_at` to find wallets to investigate. Enable
debug logging for `nyxid` (`RUST_LOG=nyxid=debug,tower_http=info`) to see
`Periodic wallet balance refresh deferred` for the affected `wallet_id`.
For failures, check `wallet_balances` in Integrity's `billing_reconcile_steps`
diagnostic and the provider error logs. Check active
settlement, transfer or expiry operations and outstanding deliveries. For raw
Sandbox wallets, also check `billing:sandbox-raw-finance-v5` in
`GET /api/v1/admin/security-readiness`. Webhooks can refresh eligible wallets
independently of the scan. [Sandbox delivery and wallet publication](CMA_BILLING.md#ledger-and-provider-recovery)

Wait for the [v5 fleet check](SECURITY_ROLLOUT_READINESS.md#reading-the-report)
before selecting the first payer or publishing the first priced epoch. A fleet
without any declaration needs `serving_ready=true` and separate server names.
Once one server declares a roster or a drain, `ready=true` and `activated=true`
are required. A server that sets only `SECURITY_ROLLOUT_DRAINED=true` keeps
finance closed even with separate names, so check both
`SECURITY_ROLLOUT_REPLICAS` and `SECURITY_ROLLOUT_DRAINED` on every server.
The effective time must be at least ten minutes after v5 `active_since`. Keep
debit off until then, and until the deployment shows v5 on every server. A v4
activation cannot satisfy this check. Each delivery to the provider repeats it. Run the rollback preflight
for every candidate without v5, including v4.

Set the standing receiver only after raw debit is active on every server
for the selected person, and clear it before the first server disables debit.
Without an active debit a restriction would skip the wallet confirmation.
No crossing is saved until the receiver is set. Clearing it automatically
removes pending crossings and preserves restriction history.

A v3 standing record alone passes the rollback preflight.
After activation, even with debit off, the next observation can store
a period for an existing restriction and block downgrade. Check the
[CMA rollout and rollback rules](CMA_BILLING.md#rollout-and-remaining-launch-work).

With raw debit enabled, the one-second pass shares the maintenance lease.
It checks for a new crossing after settlement and sends up to 100 regular
raw rows. Check `sandbox_application`, `sandbox_delivery` and the separate
[refused delivery step](#raw-sandbox-delivery-recovery).
A wallet with `raw_ack_pending_refresh` waits for a full provider refresh
before another partial publication. Never clear this mark manually. On a
wallet with raw history, the mark and open or uncertain sends also defer
new purchased-credit expiry and Stripe reversal voids, including retries.
The selected payer's 60-second recheck can wait for ordinary delivery on
the next maintenance pass (300 seconds by default). Check the original
provider wallet and external customer if refresh keeps deferring after
delivery resolves. A pending `cma_crossing` means the producer gets 503
until verification succeeds.
Check the refresh queue, pending deliveries and the last full wallet sync.
A partial refresh drops `cma_wallet_pair`. Never set it or clear a crossing
by hand. See [confirmation and paused disk](CMA_BILLING.md#confirming-a-crossing).

Raw Sandbox settlement attempts one unfinished fact per call, with up to 32
calls per application pass. First attempts have 16 reserved calls. Either queue
can use spare capacity, with up to 16 retries each per producer namespace and
per owner. Failed attempts count and a partial event keeps its rotation hint
across passes. Retry waits start at five seconds and double up to five minutes.
Progress or a different reason resets the wait. A temporary reservation or
settlement lock follows this schedule without an alarm.
Requeued events yield to older due events in their queue.
If a selected receipt cannot be decoded, its attempt counts toward the pass
and the worker reports a failure. The pass continues with other receipts.
The next pass can select that receipt again.
Each attempt rereads the event's application summaries, so larger events
increase database reads. [Investigating held settlement](CMA_BILLING.md#investigating-held-settlement)

The [automatic verification worker](ENV.md#automatic-verification) checks
the ledger and its anchor once per run, including when it walks multiple
audit chunks. Each chunk publishes its own cursor and status. The partial
`audit_log_ledger_anchor` index selects the latest anchor by audit sequence.
It includes only anchor events with a present sequence.

Automatic and manual chain verification discard losing `Ok` scans, always log a local
`Broken` at error level and retry its publication up to three times (on conflict,
keeping the stored break at an earlier or equal sequence, or returning an error on
exhaustion), so a late break after repair may restore an alarm that the next scan
clears by rechecking its break cursor.
The optional status `revision` distinguishes publications even within one
millisecond; missing revisions remain readable. `CHAIN_VERIFY_INTERVAL_SECS=0`
still disables both automatic chain verification and the separate account
reconciliation runner.

Deploy all replicas before relying on these guarantees. Build `a8bb6c617` does
not take the maintenance lease and still replaces chain status unconditionally.
During a mixed rollout an old pass can overlap the new holder and an old status
write can overwrite a new result. The new writer detects a changed starting
snapshot, including an old replacement without a revision, but cannot fence an
old writer's subsequent write. These are the pre-existing mixed-fleet races;
no financial format, movement or per-row fence changes in this release.

## Stripe-owned credit purchases

Stripe Checkout collects an **untaxed prepayment** at the offer's USD unit price
multiplied by whole credits. NyxID credits are multi-purpose vouchers: Finance's
D6 treatment charges GST when credits fund usage. Lago's customer tax codes and
fresh `billing_tax_profiles` determine the gross wallet reservation and settlement,
exactly as for other prepaid wallets. Benefits remain untaxed and Lago receives
only the pre-tax wallet-funded quantity. The monthly Lago usage invoice is the
**tax invoice** and the wallet pays its gross total.

Stripe invoice creation puts this footer on the purchase document:
“Prepayment receipt: not a tax invoice. GST, where applicable, is charged when
credits are used and shown on the monthly usage tax invoice.” This document is a
prepayment receipt. Purchase-time tax is intentionally unsupported; the alternative
implementation is preserved in git history at `7e2de054` pending any IRAS change.
There is no purchase-tax mode to enable in production.

Install the pinned [Lago credit purchase extension](../integrations/lago-stripe-purchases/README.md).
Configure `BILLING_STRIPE_PURCHASES` with this JSON shape:

```json
{"mode":"test","account_id":"acct_example","portal_configuration_id":"bpc_example","offer_version":"d6-v1","unit_amount_minor":100,"maximum_subtotal_minor":1000000}
```

`mode` accepts `test` or `live`. The launch offer charges USD 1 per credit. New
purchases reuse the D7 limits from #3034: at least 10 credits, at most 10,000,000,
and an offer subtotal of at least USD 10 within the configured ceiling and Stripe
payment limit. Web openings select the USD 20 budget and offer USD 20/50/100/500
presets. An offer converts those budgets to whole credits. Existing order replays
retain their original quote. Unknown config keys, including `product_tax_code`,
`automatic_tax`, `tax_behavior`, `tax_id_collection` and `custom_fields`, fail configuration parsing;
remove stale purchase-tax settings before starting the server.

Set `BILLING_STRIPE_PURCHASE_KEY`, `BILLING_STRIPE_PURCHASE_WEBHOOK_SECRET` and
`BILLING_LAGO_EXTERNAL_PURCHASE_SECRET` as secrets. During signing-key rotation,
put the retiring secret in `BILLING_STRIPE_PURCHASE_PREVIOUS_WEBHOOK_SECRET` until
Stripe stops signing deliveries with it. Upgrade every billing reader, writer,
worker and chain verifier before enrolling wallets. Older verifiers do not
understand the chained Stripe payment fields. To pause rollout, stop enrolling
owners and keep webhooks and reconciliation serving existing payments.

Enrollment is explicit and limited to a fresh, empty prepaid wallet with no
purchase or usage history and zero overdraft. Existing owners require a separate
cutover for balances, open usage and documents. The Lago subscription must use a
USD plan with zero base and no fixed charges. Customer usage tax may be nonzero.
The wallet must have no Lago payment provider or saved payment instrument, so
Lago cannot directly charge the customer. Leave `LAGO_PAYMENT_PROVIDER_CODE`
unset while provisioning this payer and inspect the effective overdraft default
in Admin → Billing.

Create a dedicated Stripe Customer with `nyxid_owner_id` set to the owner ID and
configure Customer Portal actions for payment methods only. Disable name, address
and tax-ID editing there: NyxID is the canonical buyer-details editor, and a
subsequent profile sync overwrites provider name/address from the saved profile.
An owner with no saved NyxID profile triggers no customer-profile update. A platform admin
calls `POST /api/v1/admin/billing/stripe/enroll` with `owner_id` and
`stripe_customer_id`. Enrollment verifies both providers and audits the identity.
The ten-minute `usage_verified_until` gate verifies wallet/subscription identity,
provider collection settings and plan shape; it does not certify zero tax.
Reconciliation renews it, and admission can perform bounded fenced readback.
Normal tax-profile freshness checks still apply independently. Refund/dispute
holds refuse admission with `WalletPaymentReview`.

### Optional buyer details in Checkout

`BILLING_STRIPE_CHECKOUT_BUYER_DETAILS=false` keeps new Flow B orders on the
`legacy` parameter version. Enabling it selects `buyer_details_v1` only for new
orders. Each order stores its parameter version, profile version (`0` means no
saved profile), and initiating authenticated actor before session creation.
Recovery always uses the stored form and order ID as Stripe's idempotency key,
independent of later flag, offer or profile edits. An idempotency-mismatch response
is uncertain and never proves that no Checkout was created. Flow A remains on
Lago's Checkout and uses the Invoice details editor.

The pinned Stripe API is `2025-05-28.basil`. BuyerDetailsV1 adds optional
`tax_id_collection[enabled]=true`, `required=never`, and two optional text custom
fields: alphanumeric `companyname` (200 characters, “Company / legal name”) and
`companyuen` (64 characters, “Company registration / UEN”). Labels are single
English strings. There is no `name_collection`, API upgrade, `automatic_tax`,
mandatory company/GST onboarding or automatic wallet enrollment. Offer JSON
cannot supply these code-owned fields. Payment verification still requires an
untaxed USD prepayment with unchanged exact totals.

Credit delivery and its ledger posting complete before buyer capture. Capture
validation, provider errors and tax holds cannot fail or replay credit delivery.
Orders retain only capture state, reason, attempt count and next-attempt time;
company names, UENs, tax IDs and addresses are never cached there. The first
`credits_available_at` write atomically adds a one-shot `customer_resync=pending`
receipt, including for Legacy orders. Historical settled orders without that
receipt are not backfilled.

Capture uses verified paid Checkout identity and the live enrolled wallet. It
rechecks the initiating actor's current wallet-management authority, owner
availability and erasure barrier. Initiating-actor wallet-management authority is
fenced inside the apply transaction after provider readback, including actor
erasure and activity, organization ownership and the exact active admin
membership. Owner erasure, deletion, wallet binding and profile version are
fenced in the same transaction. One transaction checks the exact stored profile
version (version 0 is insert-only), writes the complete validated merge, advances
version and capture state, and appends `billing_profile_updated` with actor,
owner, version, changed field names, `source=stripe_checkout` and purchase ID.
The stored profile and public DTO retain `source=user_profile`;
`source=stripe_checkout` identifies the audit provenance only. No buyer values
appear in capture audits or logs. Concurrent checkouts can conservatively skip
as `stale_profile_version`; current saved details win.

Only `companyname` sets Company/legal name; Stripe cardholder name never does.
Blank company/UEN fields preserve saved values. A nonempty UEN requires a merged
Company profile with legal name, or the entire capture skips as
`uen_without_company`. An address fills only an absent saved address. Eligible
GST adoption requires exactly one nonempty `sg_gst` value; other or multiple IDs
skip the whole merge as `ambiguous_tax_id`. Invalid lengths, controls or country
skip as `invalid_field`. Stripe address capture reads only `line1`, `line2`,
`city`, `state`, `postal_code` and required `country`, ignoring other response
fields without storing them; human Invoice details updates reject unknown fields.
A no-op skips as `no_change`, with no version advance or capture audit. Explicit
clearing belongs to Invoice details.

When saved invoice details already include a GST number, or one was cleared in
NyxID, a GST number entered or shown in Checkout is not copied to NyxID invoice
details. Stripe may keep it and show it on later Stripe receipts, which are not
tax invoices. Change it in Invoice details.

The internal `checkout_tax_id_closed` flag closes only on a human tax-ID change
(set/change/clear) or an actual fenced first adoption. An echo, blank tax list,
refusal or unrelated address edit does not close adoption. The adoption flag and resync epoch
remain outside profile API DTOs and the account-export allowlist. If Stripe has
multiple IDs for a customer who never saved one in NyxID, Invoice details is the
recovery path. NyxID never writes Stripe tax-ID objects or assigns Lago tax codes
from these values; the consumption tax rule remains unchanged.

Capture attempts due `pending` work at most five times, with delays of 60, 120,
240 and 480 seconds before retries. Definite refusals are terminal `skipped`
with metadata reason; transient DB/provider failures remain pending until the
cap ends as `attempts_exhausted`. Immediate metadata work has a 20-second
budget. The lower-priority metadata sweep follows open/recovery orders and
precedes recent-payment observations, with at most 64 rows and a 20-second
budget per pass. No exact wall-clock propagation guarantee exists across
provider failures, process interruption or maintenance lease contention.
The recovery and metadata sweeps share a partial index on open orders and
pending capture or resync work. Separate partial indexes cover payment dates
for recent observations and verification deadlines for activated wallets.
All three build through [background setup](DEPLOYMENT.md#automatic-setup).
The sweeps retain their eligibility checks and ordering during index builds.

Capture runs before one-shot drift repair. A duplicate caller or metadata sweep
cannot consume repair while capture remains pending; backed-off capture rows wait
for their own next-attempt time. Every metadata sweep attempt rotates the order's
last-attempt ordering before work, so a page of persistent repair failures cannot
starve newer orders. Applied capture advances version and syncs best effort
without a second epoch. Otherwise an available owner with saved
details gets an atomic pipeline re-dirty: Stripe synced version becomes zero,
`stripe_resync_epoch` advances once and `synced` becomes `pending_retry`, preserving
`held_tax_guard` and any in-flight claim. Claim acquisition materializes missing
epochs as zero; completion matches the claimed epoch and version. A late response
cannot certify a repaired row. The repair receipt becomes `done` in the same
transaction, so webhook/recent replay makes no additional epoch or profile-sync
call. Pending receipts recover after interruption. A definite successful local read
showing a missing or mismatched enrolled wallet consumes the repair receipt
without profile changes, epoch advance or provider calls; DB/session errors keep
it pending. Settled replay prechecks the loaded receipt and opens no repair
transaction when it is already done. Authorized reversals run before metadata on
first apply and replay; a failed reversal leaves its durable pending repair
receipt for recovery. Human saves preserve epochs
and closed-tax state. Upgrade every replica before relying on this ordering.
A best-effort canonical sync follows repair; pending/held details remain visible
in Invoice details, and a new checkout keeps the existing `409/11309` recovery.

Checkout #1 company/UEN custom fields are **expected not to show** on its own
prepayment receipt PDF: invoice data is fixed at session creation. The name and
address entered in Checkout can appear through `customer_update=auto`, as can
tax IDs collected by Stripe. UEN is Customer metadata and never a displayed
Stripe receipt field. Later receipts reflect the details entered in that
Checkout, prefilled from the saved canonical profile after repair. Monthly Lago
usage tax invoices carry saved invoice details once capture and sync complete.
A later human GST edit can leave a stale Stripe tax ID on future Stripe receipts;
Stripe hides tax-ID input for returning saved-tax customers. The prepayment
receipt footer and monthly consumption tax point remain unchanged.

Enable the flag only after separately authorized live Stripe Sandbox acceptance
records every parameter on basil, rendered blank/filled forms and session JSON,
returning saved-tax suppression, `required=never`, possible duplicate business-name
prompt, and the actual Checkout #1 receipt PDF with both custom fields filled.
Local HTTP fixtures establish engineering behavior; they do not establish
Stripe's rendered form or receipt output.

### Payment observation and merchant acceptance

Deliver Checkout completion, asynchronous success/failure, expiry, charge refund
and dispute events to `/api/v1/webhooks/stripe-billing`. NyxID verifies signatures
and reads authoritative Checkout and PaymentIntent state. Both billing webhook
parsers enforce the public server's 1 MiB body budget before signature processing
and JSON deserialization, returning HTTP 413 for oversized input. Payment/reversal
delivery waits for the exact-accounting cutover marker; analytics normalization
does not block it. Credit delivery requires
USD, automatic tax disabled or absent, zero tax, no discount/shipping, and total
and subtotal both equal to credits × the snapshotted unit price. Any mismatch
delivers no credits and atomically records an audited payment-review hold on the
order and wallet. Inspect Stripe and Integrity; repair the provider observation
or handle the payment with Finance. A later valid readback goes through the
ordinary reconciliation transaction. Never manually mark an invalid payment paid.

The extension atomically records the receipt and purchased lot. Checkout and
PaymentIntent identities are unique; lost responses recover by readback. Credits
expire 365 days after the lot settles, using the standard expiry markers and
claims. Purchased transfers retain their original lot expiry under the separate
`wallet-transfer-v1` capability; enrollment does not change funding-link behavior.

Before merchant acceptance, use the seller's **Stripe test mode** and an intended
demo payer. Verify an untaxed Checkout, payment and signed webhook, one delivery
under replay, Portal editing, and the actual receipt PDF with the prepayment
footer. Assign the appropriate Lago tax code to the actual execution payer;
verify wallet-funded usage reserves and settles gross and that a finalized
monthly usage invoice includes GST and wallet credits. Ordinary platform-key
members bill their personal wallet; the explicit organization-channel guest lane
can bill the organization. Also exercise a refund/dispute and Finance decision.
HTTP fixtures establish engineering behavior, not merchant acceptance.

This implements #2608 item 4's prepayment wording. The seller GST number remains Lago billing-entity configuration. Buyer details
and SGD summaries follow the sections above. Their presence on an actual newly
generated monthly tax invoice requires separate acceptance evidence.

## Prospective Singapore country-tax readiness

`BILLING_AUTO_SG_GST_TAX_ASSIGNMENT` defaults to false. It authorizes prospective
usage-tax readiness independently of Checkout buyer collection and invoice SGD
presentation. Its exact policy and dedicated credentials are listed in
[ENV](ENV.md#billing-meter-and-lago-sink). Empty or invalid policy fails closed.
Enabling the flag does not alter credit-purchase tax, credit quantities, ledger
settlement, historical usage tax snapshots, or existing invoices. Seller tax
registration stays in Lago. Leave the billing-entity timezone unchanged.

The trusted country is `BillingProfile.address.country`. A present canonical
country wins even at the checkout's exact profile version. Only successful
BuyerDetailsV1 capture fills an absent canonical address. Terminal skips and
Legacy orders with no canonical country become `missing_billing_country`;
raw order country is never a fallback. A newer human save supersedes pending
capture in its own transaction. An unchanged-country edit advances the evaluated
profile version without a tax outage. Replacing any verified or managed country
requires immediate review, including after subsequent edits to the same
replacement country.

Before the external Lago credit-purchase call, NyxID commits unresolved readiness
and invalidates tax/Stripe usage verification. A Lago `wallet.updated` can expose
paid credits before that call returns; this cannot enable new untaxed wallet
usage. Paid credits and their ledger receipt remain exactly once. Country
readiness runs after terminal capture, explicit profile sync, cold provisioning,
and the bounded reconciliation sweep. Warm wallet lookup and charged admission
do not synchronize profiles or assign provider taxes. Invoice Details remains
editable during every country hold.

Personal wallet lifecycle readiness and country-tax readiness are independent.
The backend lifecycle worker uses the same cold `ensure_wallet` protocol and
attempts country evaluation after a durable wallet exists. Wallet-readiness
`ready` means that the wallet exists; it never certifies tax policy. Its GET
stays read-only and creates no country obligation or provider write. Existing
wallets continue through explicit profile sync or the country reconciliation
sweep. Organization setup remains explicit. Clients observe the separate
country-tax DTO before treating quotes or wallet-funded work as available.

Full nonempty plan tax or tax on every charge takes precedence. A partial set of
charge taxes leaves uncovered metrics eligible for customer tax. Existing
customer overrides, including 0%, are preserved; a GST ID is optional and never
implies exemption. A qualified non-SG customer policy can be preserved, but an
empty non-SG customer inheriting SG entity GST is unresolved. Existing effective
SG entity GST needs no customer write. Unknown entity taxes, missing/mismatched
seller or customer context, EU automatic tax, a changed managed tax, or an
unexpected tax rate remains held. For SG customer taxes without full plan/charge
coverage, the configured SG code at a mismatched rate is a conflict, including
on periodic Ready verification; distinct operator override codes remain valid.

Assignment uses only the pinned
[conditional Lago extension](../integrations/lago-customer-tax-assignment/README.md).
It requires matching loaded writer/schema capability and explicit seller/rate
policy. Stock whole-set customer `tax_codes` replacement is never a fallback.
The provider serializes conditional and direct stock tax writers on the same
customer row. A single pod's capability certifies that pod only: install the
pinned extension and migrations on every REST, GraphQL and worker process before
activating the NyxID flag. Missing, old, mixed or unverified capability remains
`tax_assignment_unsupported`. Local source/tests do not install or activate it.

NyxID persists the complete immutable operation before POST. Receipt GET is
read-only. A 404 observes current absence and cannot prove a prior POST will not
commit: after the quiet interval, retry uses the same operation ID and identical
payload only while the original tax code/rate policy still matches and no full
plan/charge tax coverage has been added. Policy drift or new full coverage holds
the immutable operation without another POST. This rule also applies to
administrator reverify after quiet expiry and qualified readback: a changed context retains the exact operation, hold and
managed provenance and returns recoverable 409
`pending_operation_receipt_not_definitive`. Only a definitive matched committed
receipt can consume the operation, after recording any applied SG provenance.
A stale country, seller or tax context then remains `tax_config_conflict`;
transient readback failure preserves the operation and provenance for readback.
A committed receipt followed by an operator's removal/change holds as
`tax_config_conflict`, with no automatic reapplication. Draft-refresh intents
commit with provider tax writes; exact POST replay or the existing Clock drain
repairs them without tax re-mutation. A pending committed refresh remains
unresolved. Pre-commit lock503 and post-commit refresh503 retain that same ID.

Profile sync and country reconciliation physically contend on one dedicated
owner claim. Both retain a 120-second token-qualified quiet fence after an
uncertain provider outcome; neither steals the other's active claim. A matched
committed receipt settles future tax mutation under that ID: subsequent readback
or exact replay errors release the read-only claim without a fresh quiet fence.
Every read-only administrator validation error also releases its exact claim.
Ordinary evaluation preserves all country-change, tax-config and EU tax-guard
holds before any receipt/provider work; only qualified administrator recovery
can release them. A concurrent human hold wins over evaluation error handling.
Readiness publishes the exact effective-tax snapshot validated against the live
Lago country policy, replacing even a TTL-fresh cache. Publication transactionally
fences the captured wallet tax generation, plan epoch and previous profile
revision. The final Ready transaction write-fences that published snapshot,
wallet generation and plan epoch again; intervening invalidation publishes
`provider_retry_pending` with no certified fingerprint, including periodic Ready
verification. A concurrent human revision or hold retains precedence.
New wallet-funded reservations require current canonical version/country/customer
and the verified effective-tax fingerprint. Ordinary, managed, public, pool and
Sandbox funding all check after allowance/grant allocation; a zero wallet share
remains eligible during provider failure. `/billing/bill` quotes fail closed while
unresolved; they read readiness, canonical buyer details and the matching tax
snapshot in one database snapshot transaction, reject expired or invalidated tax
rows, and compute from that exact certified snapshot. Previously admitted work
settles from its stored tax snapshot.

The bounded sweep evaluates at most 64 owners within 20 seconds. Status-equality
queries prioritize pending evaluations and provider retries, then discover
legacy wallets without a country-tax state, then evaluate long-backoff unsupported
or misconfigured policy and due Ready verification. Legacy discovery requires a
nonempty subscription and a live owner without accepted erasure. It first reads
at most 128 raw wallet IDs through the primary ID index, then filters their
subscriptions and uses bounded indexed owner-ID queries for existing states,
live users and accepted erasure. Fully evaluated steady-state pages perform no
user or erasure query. A process-local round-robin cursor advances across filtered
rows and attempted owners, retains the position before an unattempted eligible
owner, and wraps after a completed short page. Discovery query timeouts retain
the cursor and continue to lower tiers. Legacy work reserves 16 owner slots and
five seconds for lower tiers and uses at most eight seconds for discovery, claim
acquisition, evaluation and timeout/error recovery cleanup. Discovery queries
are bounded to three seconds. Each owner deadline reserves cleanup headroom of
one quarter of its remaining time, capped at one second; acquisition and
evaluation stop before that reserve, and token-qualified retry publication and
claim release stop at the owner deadline. If recovery itself reaches that
deadline, the bounded 120-second claim TTL remains the fail-closed backstop;
uncertain provider writes retain their quiet claim and persisted operation.
When at most five seconds remain, legacy work consumes at most one third of that
time. All three tiers share the 64-owner and 20-second budget.
Missing-country,
non-SG-review, pending-capture and held states are event-driven and do not consume
the periodic page. Ready verification runs no more often than the configured tax
TTL or 900 seconds, whichever is longer, and detects managed-tax removal or rate
drift while preserving explicit operator policies. Authoritative tax-cache TTL
still governs new quotes and reservations independently. A read-only provider
failure retains Ready and its fingerprint, backs off, releases its claim, and
creates no artificial hold. Unchanged semantic readiness updates refresh only
scheduling/bookkeeping, without a revision increment or HMAC audit row.

`GET /api/v1/billing/country-tax?owner_id=...` uses the profile's wallet-management
authorization and billing rollout gate. It returns `owner_id`, `enabled`,
`status`, `reason`, `country`, `profile_version` and `updated_at` without triggering
provider work. Status is one of `pending_checkout_capture`, `pending_evaluation`,
`missing_billing_country`, `ready`, `tax_assignment_unsupported`,
`non_sg_review_required`, `country_change_review_required`, `tax_config_conflict`,
`policy_misconfigured`, `eu_auto_tax_guard_held`, or `provider_retry_pending`.
Disabled status/reason are null. Enabled owners without an evaluation read as
`pending_evaluation` / `not_evaluated`. Profile sync status remains separate.
The country refusal uses HTTP 402, `billing_provider_unavailable`, 11302, public
HTTP message `Billing provider unavailable: Billing country tax readiness requires verification`.
Its internal reason is `Billing country tax readiness requires verification`;
the existing AppError Display adds the public prefix. Clients show a neutral
verification/Retry state; Add credits cannot resolve this refusal.

A first-party human platform administrator can request
`POST /api/v1/admin/billing/country-tax/{owner_id}/reverify` with
`{"reason":"Verified or corrected the provider policy"}`. The nonempty reason is
bounded to 500 UTF-8 bytes without control characters. The source-only operator
action commits a metadata audit with the old hold and provenance, enqueues or
attempts verification, and returns 204; it does not promise Ready. An active
claim or pending capture returns 409. Erasure, deletion and owner checks fence
all publication. For a previously verified/managed country, verify/correct a
qualified provider policy first; reverify accepts that current baseline and
never silently removes or resurrects SG GST. Poll the read-only state for the
actual result. Read errors retain the existing HTTP 402 / 11302
`billing_provider_unavailable` country-verification response; pending operations,
active claims and unqualified held baselines return recoverable 409. A qualified
baseline can be an explicit customer override, full plan/charge tax coverage, or
exact SG billing-entity GST for a canonical SG buyer. Non-SG recovery refuses any
remaining managed/configured SG customer tax. This action and the separate
profile tax-guard release cannot substitute for one another.

Readiness stores ISO country and provider-operation metadata, with no raw buyer
name/address/UEN/GST ID. Personal erasure and organization deletion remove its
state and transient common claim. Account export includes the documented
readiness allowlist and excludes operation payloads, tokens and coordination.

## Resolve a Stripe refund or dispute

Stripe records the money returned and the outcome of a dispute. NyxID holds
further spending while a refund or dispute needs review. The hold also blocks
outgoing purchased-credit transfers and wallet-backed linked funding,
as specified in the [transfer payment-review contract](plans/org-credit-funding.md#stripe-payment-review-holds).
Incoming transfers retain the destination's hold. A successful refund
requires an explicit credit decision. Refunds use the untaxed offer price: a USD
20 refund at USD 1 per credit corresponds to 20 credits; USD 100 corresponds to
100 credits. The approved reversal cannot exceed that untaxed price conversion;
Finance may reverse fewer unused credits and account for the loss. Finance must
approve only unused credits proven by the lot history. Failed or canceled refunds and won
disputes release their hold when every other event on the purchase is resolved.

A platform administrator can inspect the purchase at
`GET /api/v1/admin/billing/stripe/purchases/{purchase_id}/reversals`. For a
confirmed refund or a closed dispute requiring action, POST to the same path
with `/{provider_id}` appended. Supply a UUID `decision_id`, a `reason`, an
`action` and a whole `credits` quantity.

| Action | When to use it |
| --- | --- |
| `reverse_credits` | Finance approved removing a positive quantity of unused credits from this purchase. Lago checks the remaining lot and protects accrued usage before recording the void. |
| `release` | The event requires zero credits to be removed, when Finance verifies no credit reversal is appropriate. Supply `credits: 0`. |
| `write_off` | Finance accepts the loss on credits that were spent or can no longer be recovered. Supply `credits: 0`. |

For a payment held before credit delivery, `release` and `write_off` authorize
delivery of the full original credit quantity. Use `reverse_credits` to remove
the approved quantity, including the full lot when appropriate. An unresolved
hold prevents spending between delivery and the approved void.

Retry an ambiguous response with the same decision ID and payload. Read back
the decision state. A pending decision is retried by reconciliation. If Lago
refuses the requested quantity, submit a corrected decision with a new UUID
and a reason. Each decision, replacement and applied credit void is auditable.
If Stripe subsequently reports that an already-applied refund failed, compare
the Stripe refund with the recorded Lago void and escalate the discrepancy to
Finance for a corrective credit. Integrity lists the purchase and reversal IDs
under `stripe_purchase_finance_correction`. After Finance records the correction,
read the existing Lago void ID from the admin reversal list. A platform admin
can then PUT to
`/api/v1/admin/billing/stripe/purchases/{purchase_id}/reversals/{provider_id}/finance-correction`
with `lago_void_transaction_id` and the accounting `reference`. An exact replay
uses the original acknowledgment. The operation records the reference and actor
in the audit chain. The manual correction is a separate accounting step.

For a persistently pending reversal, repair provider authorization or connectivity
and replay the existing decision with its original decision ID, action, and
approved quantity. The connector uses that identity to recover either a
committed void or a refusal. A draft or otherwise unfinished Lago subscription
invoice, including its grace period, can delay reversal. The same decision
remains pending through period close and reconciliation retries it after Lago
can verify the unused balance.
