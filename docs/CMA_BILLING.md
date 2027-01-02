# CMA allocation billing through NyxID

Billing is disabled by default. Deployment seeds the first immutable rate card
from the approved resource prices in PR #2151. Admins can publish subsequent
versions at runtime on **Admin → Billing → Settings**, without redeploying.
Prices live in `sandbox_rate_cards`; quote snapshots, exact usage settlement and
version-specific Lago codes preserve historical prices. The implementation
reuses NyxID's decimal validation, Credits arithmetic, funding, tax-aware Lago
charge synchronization, rate cache and chained audit infrastructure.

| Metric | Quantity unit | Initial credits per unit (USD, pre-tax) |
| --- | --- | --- |
| `sandbox_cpu_millis_seconds` | Allocated CPU millicores × seconds | `0.000000010000` |
| `sandbox_memory_mib_seconds` | Allocated RAM MiB × seconds | `0.000000001000` |
| `sandbox_disk_gib_seconds` | Retained disk GiB × seconds | `0.000000040000` |

The seed is idempotent, audited, and never overwrites runtime changes. It does
not enable billing. There is no separate wallet or top-up path. Ordinary HTTP
proxy calls cannot create allocation-time usage. Sandbox usage reaches the
existing meter through dedicated window admission or the raw evidence API.
Zero-price trials stay outside paid admission.

## Authority and account eligibility

The unique active catalog service with slug `cma` owns Sandbox entitlements,
funding and producer settings. No CMA-specific environment configuration is
required. On the CMA service edit page, a platform admin selects **Sandbox
billing → Authorized producer service account**. An active General-purpose
account qualifies with `billing:sandbox:write` for paid windows or with both
`billing:sandbox-usage:read` and `billing:sandbox-usage:write` for raw evidence.
Either scope set is sufficient to select the account. The selector saves through
`PUT /api/v1/admin/billing/services/{service_id}/sandbox`; reads allow
admin/operator, and writes require platform admin. Unset or ambiguous producer
settings, or a missing/ambiguous active CMA service, refuse new paid admission.

The service-owned `sandbox_billing_settings` row stores the selected account and
revision. Its update and chained audit commit together. Saving also marks the
account platform-protected, so organization admins cannot manage its credentials.
Paid-window operations require `billing:sandbox:write` on both the issued JWT
and the live account. Raw-only producers use the route-specific scopes described
in [Raw usage evidence](#raw-usage-evidence).
AuthUser verifies the JWT/token row. Each money/evidence transaction rechecks the settings
revision and fences account activity, purpose, scope, credential generation,
token expiry and revocation. Human, delegated, relay and API-key authentication
is rejected. Producer authentication reads authority settings independently of
catalog prices, preserving early flag exclusion and historical recovery.

Changing or clearing the producer is refused while its funded windows still need
evidence. Rotate credentials on the same account for continuity. Account
protection remains after removal; only a platform admin can manage that account.
Catalog changes never retarget accepted quotes or historical usage. These settings
select authority only: immutable prices and their existing rate-card editor stay
on **Admin → Billing → Settings**; service credential-lane prices do not replace them.

Only this trusted producer can assert an owner and lifecycle operation. CMA must
establish owner authorization and price consent before requesting a window;
these routes must never be exposed as an arbitrary-owner public billing proxy.
Personal owners need both `experimental:billing` and
`experimental:cma-sandbox-billing` rollout flags, an active account,
provisioned wallet, good collection state and ordinary service entitlement.
Allocation billing applies per personal owner regardless of whether the Sandbox
was created through NyxID or directly at CMA; billing reads never depend on
`assistant_cma_sandboxes`.

A new raw Sandbox debit requires a selected active, undeleted personal owner, both
billing rollout flags, a provisioned wallet in good collection standing, and
ordinary CMA entitlement on the pinned subscription. The worker verifies
entitlement through a bounded Lago read and rechecks both rollout flags before
writing wallet exposure. If a flag changes concurrently with the final commit,
the transaction may commit using the rollout state it observed at that check.
The settlement transaction fences the owner, wallet, producer and authority.
A correction that only returns funds, or a wallet-only correction with no
increase in net exposure, can settle with its accepted owner and
producer binding, pinned prices and provider target, compatible fleet, wallet
operation locks, and atomic deduplication. See [Raw usage evidence](#raw-usage-evidence)
for the prepaid limit.

The APIs do not provision any provider objects. Keep ordinary CMA control-plane
proxy services (such as `cma`/`cmaeg`) on their ordinary pricing. The CMA rate card
is the authority for allocation prices; editing a service credential lane does
not edit the CMA rate card.

The effective subscription must be active, bound to the accepted customer and
configured plan, monthly calendar billing, effective customer billing timezone
`UTC`, and USD denomination. Readback uses Lago's `applicable_timezone`, allowing
an inherited UTC timezone with a null customer override. Only when
`applicable_timezone` is absent does it fall back to an explicit `timezone: "UTC"`;
a present null, malformed or non-UTC effective timezone fails closed.
Readback verifies exactly one standard
charge per metric, the accepted exact price, no charge filters/minimums/proration,
and nonrecurring `sum_agg(quantity)` definitions. Missing proof, stale cache,
partial sync and provider failures deny new admission.

## Standing and notifications

The [standing read](API.md#sandbox-credit-standing) and a worker use the same
settled credit calculation. On the CMA service edit page, a platform admin
can select an active OAuth client with an identity event URL under **Sandbox
billing → Credit standing receiver** and set **Low credit limit (credits)**.
Both fields start empty. Clearing the receiver disables standing and leaves
the saved limit in place. Upgrade all readers, writers and outbox senders
before configuring either field. Older readers ignore them, older PUT handlers
reject them and replacing settings can drop them.
Require raw ingest and exact accounting. Rerun the one-shot raw usage
migration before activation, even on a database that already accepts receipts.
It indexes recent validated arrivals, watched wallets and hourly spend and
records index readiness separately from ingest. An admin
[publishes a policy](#publishing-a-usage-policy) to select the payer.
With raw debit enabled, a missing selection or insufficient low limit
makes standing unavailable and prevents new charges. With a valid
selection, other people receive `normal/not_billed`.

Set the standing receiver only after raw debit is active on every server
for the selected person, and clear it before the first server disables debit.
Without an active debit a restriction would skip the wallet confirmation.
Stop enforcement before clearing the receiver. Preserve wallet history and
retire pending hints before downgrading.

Only active people in both personal billing and Sandbox billing rollouts can
be restricted. Unknown, organizational and excluded owners get the same
`normal/not_billed` answer with low false. The initial revision is zero.
Disabled or deleted accounts are outside the active personal rollout and
receive `normal/not_billed`. Standing says nothing about whether the account
can still be used. The receiver learns that from identity events.

A missing or incomplete billed wallet, a future sync or a failed refresh
gives unknown. Automatic wallet setup runs independently.
After 300 seconds, refresh the balance outside the publication transaction
and reread it unless the confirmation rule below applies. With raw debit on, [confirm a crossing](#confirming-a-crossing)
even on a recent balance. An unchanged provider pair can also verify a
restriction when pending journal rows prevent a full refresh.

Count active, journaled, unreclaimed grants valid for this service, earliest
expiry first, up to each applicable service limit less settled consumption.
Add the signed wallet balance after pending debits, expiry and outgoing
transfers. Debt counts against gifts. A gift no larger than existing debt
can still fund model usage while Sandboxes remain restricted.
Ignore reservations, overdraft and prepaid buffers. A matching Sandbox unit
allowance yields unknown until unit funding is supported. Other metrics have
no bearing on eligibility. A suspended wallet or a collection state other
than good, including past due, gives `restricted/wallet_on_hold`. Otherwise
positive credit gives `normal/ok` and exhausted credit gives
`restricted/credits_exhausted`. The answer expires in at most five minutes,
by the wallet sync or confirming read plus five minutes and at the first
grant expiry that takes credit down to the low threshold or changes the reason. A gift expiry can
expose enough debt to exhaust credit even if another grant lasts longer.

Count the wallet and grants still valid ten minutes from now. Enter low
when that sum is at or below the larger of the configured limit and the last
hour of settled spend across services (including signed corrections and
wallet tax). Store the entry threshold. Clear only when current credit
reaches twice that value and the forecast exceeds the current threshold.
If an admin sets the limit too high, lowering it still leaves the person
low until their credit reaches twice the old limit. Size the limit for peak allowed
Sandbox and Agent usage over 300 seconds plus notification and read latency.
The low limit must also cover the full prepaid buffer, even with no recent
spend. Recheck after price or quota changes.

Every five seconds the elected worker checks the selected debit payer,
owners with validated usage accepted in the last ten minutes and owners
last restricted or low, including
silent owners until recovery or rollout exit. It caches hourly spend in memory
for up to 60 seconds. GET always recomputes. A change of reason, state or low
increments the retained wallet revision and enqueues one
[identity event](SECURITY.md#identity-events) in the same transaction.
The wallet, read and hint share `restricted_since_revision` for one notice
and pause per restriction. It stays at the first restricted revision across
reason changes, low changes and outages. A normal answer, including rollout
exit, clears it from the wallet and returns `null`. A later restriction uses its new revision.
A restricted record missing its start gives unknown until credit is back.
Time renewal alone leaves the revision unchanged. Revisions survive rollout
exit and re-entry. Record the highest revision before acknowledging delivery.
Reread before pausing, using an unexpired answer at most ten seconds old and
at least as new as that revision. A hint alone never authorizes a pause.
At zero, start no new work. Preserve files, output and conversation. If
one credit remains and a two-credit fact settles within the buffer, credit
shows −1. Adding more than one credit restores access.

## Raw usage evidence

Raw evidence capture uses the same authorized General-purpose producer account.
The issued token and live account require *billing:sandbox-usage:write* for
submissions and *billing:sandbox-usage:read* for reads and capability discovery.
The configured producer namespace and NyxID JWT issuer bind received evidence.
Raw custody operates independently of the wallet and payment provider.

The operations live under */api/v1/billing/sandboxes*.

| Operation | Result |
| --- | --- |
| OPTIONS /usage-events | Returns supported event schema versions and the receipt and completeness versions. |
| POST /usage-events | Persists one exact UTF-8 JSON event and returns a receipt. |
| GET /usage-receipts/{event_id} | Returns the same receipt and current processing status. |
| GET /usage-cursors/{stream_id} | Returns contiguous custody and validation positions and paged gaps. |
| POST /usage-completeness | Persists one immutable, revisioned completeness statement. |
| GET /usage-completeness/{statement_id} | Returns its receipt and current validation status. |

The request limit is 512 KiB. The receiver accepts allocated schemas 1 and 2
and measured schema 1. It rejects duplicate JSON members, unknown fields and
noncanonical integer representations. Every receipt hashes the exact accepted
bytes and is returned after majority-journaled custody. First custody returns
201. Identical bytes replay with 200 and the original receipt. Conflicting
event identities, stream positions or statement revisions return 409.
Reads use *Cache-Control: private, no-store*. An invalidated cursor page
returns 409 and the producer starts with an unpaged read. GET and OPTIONS
reject nonempty bodies with 400 and `{"error":"invalid_request"}`.
For capability discovery, send the authenticated `OPTIONS /usage-events`
request with neither `Origin` nor `Access-Control-Request-Method`. The private
CORS layer handles OPTIONS requests carrying either header. Completeness
scope, capture and interval times use whole-second boundaries.

An event's `produced_at_ms` may be up to five seconds ahead of the NyxID
clock. This covers small clock differences and times rounded up to the next
second. `accepted_at_ms` in the receipt is never earlier than `produced_at_ms`.
A later time returns 400 with `{"error":"produced_at_in_future"}`. It is the
only 400 worth repeating: the same bytes are accepted once the clock has caught
up. An event dated ahead is stored at once and validated when the clock has
reached it.

A completeness statement that names an event NyxID does not hold yet stays
`pending`. The first checks are five seconds apart. The interval grows with the
time the statement has waited, up to five minutes.

Validation checks the stream chain, trusted owner binding and completeness
references. Receipt processing advances independently of custody. Financial
application requires validated allocated schema 2 and an authorized prospective
policy epoch for a charge. A first application selects the latest epoch on the
account and service timeline effective at or before the fact's start. If the
start precedes the timeline, use the earliest epoch already effective at proof
time and begin pricing at that cutoff. A future-only timeline holds the fact.
A fact crossing a later policy cutoff keeps its start epoch and buffer.
Tariffs can still split the priced interval. Held retries repeat selection for
the original start.

Use the NyxID account ID in canonical version-4 UUID form for
`owner_ref.subject`. An otherwise valid event with a subject outside that
format stays `pending` with `owner_status` set to `unresolved`.

List every source revision. Carry zero-duration lifecycle revisions in the
next allocated usage event's `source_refs`. Omit zero-duration slices. Keep
every positive-duration slice needed to cover the scope, including intervals
with zero usage.

For an allocated non-correction event, NyxID compares its lowest
`(revision, part)` with the preceding non-correction event's highest. It
expects the next revision at part `0` or the next part of the same revision
with matching source ID and digest. The first usage event may repeat the
opening's revision and part when the source ID and digest match. A boundary
gap gives the event reason `source_gap`, keeps validation `pending` and stalls
the stream's validated position. Validation keeps retrying, but the event
stays pending until the stored source evidence is repaired. A lower revision,
or a different source ID or `source_digest` within the same revision, gives the
event reason `invalid_evidence`. Validation
marks the event `rejected` and stops automatic validation retries for that
stream head. The check misses interior gaps within an event's `source_refs`.

An allocated correction is a new event with `kind` set to `"usage"` and
`evidence_revision` of `"2"` or higher on every fact. Each corrected fact keeps
its `fact_id`, interval and resource binding and advances its evidence revision
by one. The event keeps the same set of `source_refs` and the original
`source_digest`. Validation can accept a different `source_refs` set, such as
a subset, if each submitted reference is proven by earlier validated
non-correction evidence with the same `source_digest` and the other validation
checks pass. Settlement holds a correction whose source references differ from
the original application's references with reason `lineage_invalid` and
applies no adjustment. A new completeness statement revision covers the
correction and links to the previous statement through `previous_statement_digest`.

Every new epoch must list all streams for the account and service whose usage
should be billed. Usage under an epoch that omits its stream stays held.

The selected epoch must match the producer namespace and supply exactly one
fence for the stream. Positive fences require matching validated sequence and
digest evidence. Missing or invalid evidence holds the fact. A sequence at or
below the selected fence or an empty priced interval produces shadow records.
Each metric revision applies once. Corrections inherit the original epoch from
the predecessor applications, with all three metrics agreeing. They carry forward
the original prices, provider target and shadow history, and apply the signed
difference. Missing or inconsistent lineage holds the correction. The existing
wallet, meter, delivery and audit ledger record the same transaction. The balance
calculation subtracts pending Lago exposure until provider reconciliation. Financial
application requires fresh fleet readiness before provider proof and again
at the start of the MongoDB transaction, in the writer's snapshot. Turning
either raw switch off pauses raw application and delivery and preserves
pending wallet exposure and receipts.
The pause applies to the raw meter rows defined in
[Ledger and provider recovery](#ledger-and-provider-recovery).

Receipt custody and retrieval remain available independently of wallet and
entitlement readiness. The worker holds and retries financial work when a new
debit lacks eligibility or prepaid capacity. An eligible retry applies the
fact once. A validated allocated schema 2 fact before the prospective boundary
records zero-priced shadow applications and heads for CPU, memory and disk.
These rows preserve lineage evidence and are excluded from financial application
counts. Corrections inherit the original shadow history and policy epoch. Later
eligible facts continue through the worker. Schema 1 and measured evidence
retain their existing shadow behavior.

Each pass reserves half its calls for first attempts. Pending events and
held events with untried siblings share one queue ordered by due time.
Either queue can use the other's spare calls within the retry limits.
Each settlement call selects the oldest due validated event in its queue,
breaking ties by receipt ID, and attempts one unfinished fact. The transaction
claims the event before changing shared balances. A worker that loses the claim
uses one call and skips that event for the rest of the pass without a hold or
warning. Fact selection starts at the stored rotation hint and follows
the event's `fact_id` order, wrapping once and skipping facts with a complete
matching application triple. Each fact proves its own minute.
A missing minute or a held debit can leave its siblings eligible, including a
refund in the same correction. Success requeues the event immediately while
facts remain. Except for temporary funding holds and disk waiting for
confirmation, a failure requeues it immediately if fleet readiness still holds and an unfinished fact follows
it in stored order. If readiness is lost after
selection, the worker keeps the hint and waits. Failure at the highest unfinished
index or before selection also starts a wait. The first wait is five seconds.
Subsequent waits for the same reason double up to five minutes. A new reason or
successful application resets the delay.
The event finishes only after every fact
is complete. Its final status is applied if any fact was priced and shadow
otherwise.

Before spending any gift, check the entire revised fact at pinned prices
including all-wallet tax against the prepaid buffer `B`. An oversized charge
requires review. Pure reversals remain possible. The transaction verifies
the original price and evidence plan, then recomputes the standing sources.
It spends eligible grants in expiry order across CPU, memory and disk and
taxes only each remaining wallet share. A matching Sandbox unit allowance
holds a new charge. Model allowances have no effect.

Admission and payment use the same grant eligibility and service ceilings.
For a correction that increases any segment, retain the previous grant
shares and round tax on the remaining wallet base per segment. Require
debit authorization if the resulting wallet adjustment is positive, a
share must be released, or an eligible gift is available.
A grant for another service or an exhausted CMA ceiling does not require
debit authorization for a wallet-only correction that returns funds or
leaves net exposure unchanged. Gift selection and the crossing timestamp
use the same MongoDB time in the settlement transaction.
MongoDB checks gift expiry when selecting grants and again when booking
each share. If a selected gift expires before booking, the whole fact rolls
back. On retry a new transaction selects the remaining eligible
gifts before charging any uncovered amount to the wallet.

For a positive wallet adjustment `D`, require `A − D ≥ −B`, where `A` is
the signed settled wallet less reservations. Ignore ordinary overdraft.
Reservations and settlement locks follow the quiet retry schedule. They
never justify a pause. A gift-only charge can leave an already negative
wallet unchanged. A fact with positive settled credit and full cost within
`B` fits because wallet tax only decreases as the gift share increases.
There is no unpaid usage list.

The same transaction records ordered grant shares and service limits, wallet
base and tax per segment, signed meter and ledger entries, wallet pending
exposure and revisions, all three heads, and receipt progress. Replays
contribute zero. Decreases reverse the wallet and its tax first, then the
original grants in reverse order. Expired or reclaimed amounts receive a
matching write-off. An increase uses current eligible gifts. Keep the
original price, tax, provider target and the immutable service prepaid policy
effective at the original epoch cutoff. Drift or ambiguous cutoffs hold work.
The first revision and any correction that increases a segment require
the current payer selection and a low limit that covers both the pinned
buffer and the currently effective buffer.
Other corrections use the original policy even after deselection or a lower
standing limit. An unchanged charge advances the evidence revision without
a new delivery so the next correction can use it as its predecessor.
Check the historical policy and lineage again in the transaction.

### Confirming a crossing

Settlement uses local gifts and wallet entries regardless of sync age.
Without a receiver settlement saves no crossing. Once the receiver is set,
the first read or worker pass that observes exhaustion records its own time.
Clearing the receiver atomically removes pending crossings and retains
published periods. With a receiver, when a debit exhausts the selected
person's credit with no open restriction,
the same transaction saves the first time and token in `cma_crossing`.
It opens no waiver and sends no hint. The application pass requests
confirmation after commit. The elected worker and GET can also take over.
They share a durable retry schedule of 5, 10, 20 and then 30 seconds.

Before entering restriction, read the active Lago wallet once after the
crossing. Compare both `credits_balance` and `consumed_credits` to the exact
pair saved at the last full refresh. Consumption distinguishes a top-up and
invoice of equal size. When both are unchanged, recheck the claim, balance
and eligible gifts in the publication transaction. If still restricted,
open the period at the recorded time, remove the marker and publish once.

While the same restriction continues (`wallet_on_hold` or
`credits_exhausted`), GET and the worker reuse a fresh snapshot with a
valid pair and no pending crossing. Moving from hold to exhaustion requires
a new provider read and keeps the same restriction start revision. A partial
refresh cannot renew a restriction. If the restriction still applies, return
503 until a full refresh restores the pair. A stale wallet with unsent usage
can verify a follow-up GET the same way as the initial confirmation.
This check leaves the shared balance and sync time untouched.

When confirmation is needed, a missing pair, a difference or provider
failure queues a normal refresh. Return 503 while confirmation is pending.
Positive local credit in good standing clears any pending crossing, even
during backoff. The next GET or worker observation immediately releases
a published restriction and closes its disk waiver. This needs no pair or
provider read, including after a partial refresh that retains all pending
debits. A stale answer still requires its usual refresh.

Lago can still be counting when a snapshot first looks positive. Once that
snapshot is 60 seconds old, the worker requests another for the selected
payer even without new usage. If credit is exhausted then, a new crossing
starts at the next observation. No positive result authorizes a pause.

Only a full refresh can save `cma_wallet_pair`. It retains the exact signed
[raw charges and refunds still local](#ledger-and-provider-recovery).
It must match the active wallet, `balance_synced_at` and `balance_credits`.
Journal entries and acknowledgments advance `snapshot_generation` independently.
An ongoing balance cannot supply the pair. A partial refresh retains pending
exposure that may include charges already in current usage, so it removes
the pair. Transfers, expiry and reversals also remove it.

Confirmation can be late when Lago counts events late, during a month
change before invoicing, or while delivery blocks refresh. Credit notes
covering a full invoice can leave both numbers unchanged until the next
sync. Near zero, fees rounded by the provider may differ from local charges.
A provider outage has no fixed recovery bound.

**Paused disk.** The first observed positive balance in good standing
closes an open period. A switch between restricted reasons keeps it open.
Leaving selection returns `normal/not_billed` and clears the published
restriction, but the disk waiver stays open until verified recovery.
Keep every `cma_restrictions` period. While confirmation is pending, an
otherwise billable paused-disk interval ending after the crossing retries
quietly on the same schedule. Already waived intervals, running usage and
intervals ending at or before the crossing proceed immediately.

`is_usage_waived` waives an entire interval of positive disk with zero CPU,
memory and runtime if any part overlaps a restriction. Use the reported
interval and the stored millisecond boundaries. An unobserved recovery
leaves the period open in the person's favor. For a restriction inherited
without any stored times, treat the start as unknown and waive all eligible
earlier disk until observed recovery. In the disk application,
`cumulative` retains quantity, price, `gross_waived_base`, `gross_waived_tax`
and `waived_reason` of `paused_disk_while_restricted`. Billed base and tax
are zero. Never collect it later. A paused correction keeps the waiver.
Evidence of running time is billed from the actual prior charge.

**Buffer sizing.** Use `sandbox_settings::minimum_prepaid_buffer` for the
service policy. The minimum is `max(Dmax, N × R × (ceil(L) + ceil(T)))`.
Use the selected account's effective concurrent quota for N and the highest
tax-inclusive cost per Sandbox minute for R. Dmax covers one maximum fact
with tax rounded up per segment. Round reporting and processing lag L and
measured stop time T including a retried pause up separately to minutes.
Include in-flight work. Recalculate on changes to prices, tax, allocations,
quota or timing. Preview shows the minimum and publication refuses a smaller
buffer or a low limit below the proposed buffer.

### Publishing a usage policy

Platform admins use **Sandbox usage policy** on the CMA service edit page
to read history, preview changes and publish the next version. Operators
can read history and preview through the [API](API.md#sandbox-usage-policies)
only. All three operations require a person signed in directly to NyxID.
Publishing never turns a switch on.

One publication writes three things and its chained audit entry in one
transaction. It adds an epoch for the person, a prepaid policy for the service
with the same start and version, and selects that version on
`sandbox_billing_settings`. The settings row names the version, and the payer is
the account of its epoch. Earlier records are never changed. Debit starts only
through its own switch.

The preview takes the person and the sizing values. NyxID reads the prices and
the tax itself and uses the highest cost among the present and every scheduled
rate card. The admin enters the concurrent quota N, the largest allocation, the
reporting lag L and the stop time T, each as measured. The audit entry keeps
them. The preview returns the latest published version, the earliest and
latest allowed starts and the minimum buffer. It writes nothing.

The preview lists up to 1,000 validated allocated streams for the person,
current producer account and namespace. The most recently accepted usage
comes first. Each stream includes its validated position. When the page
reports a shortened list, no admin endpoint returns the sequence and digest
for the omitted streams. Publication can include an older stream only if
you already know its ID, validated sequence and digest. NyxID checks each
position and accepts at most 1,000 streams per publication.

Publication gives a separate reason for each refusal.

- an older `expected_version`, so a lost reply or a stale page adds nothing
- a start that is not a whole second, less than 301 seconds or more than
  31 days ahead, at or before the latest version, or less than ten minutes
  after durable v5 activation
- a person who is inactive or outside either rollout, or who has no wallet
- **a second person, or another person in place of the first**, also when the
  settings row lost its selection. This gate stays until the restriction history
  on the wallet is bounded.
- an empty or oversized list, a duplicate or unknown stream, a stream outside
  the eligible set, or a position that does not match validated evidence
- a buffer below the minimum, or a low limit below the buffer

To change the buffer or to add streams, publish the next version with the whole
list. Compare the preview with the latest version after adding Sandboxes.
The audit entry counts all omitted eligible streams, including those outside
the preview. Listing a stream later never bills its earlier usage. Settings
reject a new low limit below the buffer of the version in effect or of a
scheduled version. Clearing the receiver and the low limit together always
works. Credit standing is off then, and debit stays on hold until a limit
covers the buffer again. After a smaller buffer takes
effect, wait for late usage to settle before lowering the low limit because
earlier usage still needs the larger buffer and stays on hold until the
limit covers it.

Upgrade every server before the first publication. **Turn debit off on every
server before going back to an older version.** Follow the
[rollback preflight](#rollout-and-remaining-launch-work) and respect the
permanent compatibility floor. Older servers can drop the selection when
saving settings. To recover, upgrade every server, restore a low limit that
covers the effective and every scheduled buffer, and publish the next version
for the same person with the full stream list if the selection was lost.

With debit enabled, invalid local settings prevent startup. Enable ingest
and billing, set the producer namespace and a positive reconciliation
interval, configure a Lago client and keep `BILLING_FAIL_CLOSED=false`.

If a database or provider check fails, the server starts with Sandbox debit
paused on that server. It logs the reason once. The application worker repeats
the full check 30 seconds after each failed one.
It verifies the usage schema, exact accounting migration, active CMA catalog
entry, payer selection, fleet activation and [first epoch cutoff](#rollout-and-remaining-launch-work).
It also checks the synced rate card and plan, the prepaid policy for the
latest effective epoch in this producer namespace, the wallet and provider
prices. Both payer reads must succeed and the low limit must cover both the
effective buffer and the buffer at that epoch.

During the pause the worker leaves usage events untouched and sends no
Sandbox charges. When all checks pass, the server logs recovery once and
the worker starts processing usage in that same pass. Each charge still
requires its own checks. If the selection disappears later, affected usage
goes on hold and retries automatically.

Both raw usage switches default off. Before opting in, run the one-shot
`nyxid-server migrate-sandbox-usage` command. It installs the versioned indexes
and publishes raw usage schema readiness after backfilling resolved stream
owners from validated receipts whose stream identity and owner fingerprint
match. Ordinary startup leaves the schema and historical owner attribution
untouched. A stream's owner fingerprint continues to bind its evidence.
Successful owner resolution and validation record the resolved account UUID
as `owner_id`. Unresolved streams remain eligible for validation retries.
A conflicting owner binding postpones that stream's validation while other
streams and completeness statements continue, and prevents migration readiness.
Debit requires a positive billing reconciliation interval.
See [billing environment settings](ENV.md#billing-meter-and-lago-sink).

### Counting stored usage

Platform administrators and operators read
`GET /api/v1/admin/billing/sandbox-usage/summary` with a first-party human
session, even when intake and charging are off. Optional `producer` (service
account UUID) and `namespace` filters match exactly. Supply both `from` and
`to` in Unix milliseconds for a positive window of at most 31 days. The
default is the last 24 hours. NyxID uses `accepted_at`, including `from`
and excluding `to`.

The response echoes `from` and `to`. Each entry in `rows` groups one
`producer` and `namespace` with stored events or statements, including
groups with no activity in the window. Both `window` and `total` report
`events`, completeness `statements`, `first_accepted_at_ms` and
`last_accepted_at_ms`. Times refer to events and are null without events.
Replays count once. `streams` counts distinct streams in the window.

Window counts reflect current receipt states. `validation` groups by
`status` and nullable `reason`. Each entry gives the `count` and the subset
with financial status `held`. A hold with pending or rejected validation
is a validation hold. A hold with validated evidence is a settlement hold.
`owner_status` and `financial_status` count each observed value. Only
`financial_status.held` counts all holds. The breakdowns overlap.

Run `nyxid-server migrate-sandbox-usage` on existing installations to add
the stream and acceptance-time indexes. The read has a ten-second MongoDB
time limit and leaves intake and billing data unchanged.

### Investigating held settlement

A worker with hold-reason support stores the latest failed attempt's internal
`hold_reason` on each validated held event. It replaces the reason on a failed
attempt, retains it through nonterminal success, and clears it at completion. Writers
without hold-reason support leave the field untouched. During a mixed rollout
or after a rollback, a held row can show the previous fact's reason until a
writer with support retries the event. If a writer without support finishes the
event, the terminal row can retain its last reason permanently. The
validated/held query below excludes terminal rows.

Temporary reservations, active settlement, transfer or expiry locks and
paused disk waiting for confirmation use `internal_retry` with the same retry schedule and no warning or failed sweep.
For other failures each process logs the first hold and then at most one
warning per reason every five minutes. Logs include the reason and any canonical stream and event IDs.
The worker includes the selected fact index when selection succeeded. A failure
before selection, such as unavailable fleet readiness, has no index.
Each reconciliation worker warns on the first application sweep
failure and again if its text changes or five minutes elapse. The warning limit
persists across successful application passes.
Failed maintenance passes always warn. Public receipts expose financial status.

Count held events once each. Inspect pending or rejected evidence separately
by `validation_reason`. Held events without a reason appear as `unclassified`
until a writer with hold-reason support records one.

```javascript
db.sandbox_usage_events_v1.aggregate([
  { "$match": { "validation_status": "validated", "financial_status": "held" } },
  { "$group": { "_id": { "$ifNull": ["$hold_reason", "unclassified"] }, "events": { "$sum": 1 } } },
  { "$sort": { "events": -1, "_id": 1 } }
])
```

Use the same status filter and the selected reason to project `stream_id`,
`event_id`, `hold_reason` and `next_attempt_at` for internal investigation.
`next_application_fact` is a rotation hint. The warning log identifies the
failed fact index when an attempt selected a fact. Match the receipt and inspect
the epoch at the fact's original start or the pinned epoch for a correction.

| Reason | What to check |
| --- | --- |
| `policy_unproven` | Verify the selected payer, epoch and unique prepaid version at its cutoff. Check the low limit and any matching Sandbox allowance. |
| `stream_missing` | Escalate an omitted historical stream to Billing and Finance. |
| `namespace_mismatch` | Verify the selected epoch's producer namespace against the validated stream. |
| `evidence_unproven` | Verify the stream fence's sequence and digest, and the completeness evidence. |
| `lineage_invalid` | Check for partial or conflicting application rows for the current fact revision or a correction whose source references differ from the original application's. Verify predecessor heads and applications, their epoch, and the original price and provider references. |
| `fleet_unready` | Restore the [fleet check](SECURITY_ROLLOUT_READINESS.md#entry-points-and-what-requires-a-clean-roster): v5 on every live server, activation, and separate server names or the complete declaration. |
| `provider_unproven` | Check provider availability, the wallet and subscription binding, provider prices, and tax proof. |
| `fact_over_buffer` | Review allocation evidence, pinned prices, tax, arithmetic bounds and buffer sizing. This hold gives no authority to pause. |
| `debit_ineligible` | Check rollout, entitlement, wallet standing, and available credits. |
| `internal_retry` | Check service and database health and CMA catalog service resolution. Check for authority changes since proof, including an inactive or deleting owner, a fenced producer, an inactive catalog service, or changed owner resolution. Investigate persistent failures and proof drift. |

Restore genuine evidence or service readiness and let the worker retry.
Verify cursor progress and exactly-once financial effects or shadow application.
Publish complete future epochs. A historical fact keeps its selected epoch,
so a later epoch leaves an omitted historical stream held. Escalate such gaps
to Billing and Finance for reviewed disposition. Keep published policy and
evidence immutable, and let the settlement worker advance the cursor and apply
any authorized financial effects.

## Producer API

All paths below are relative to `/api/v1/billing/sandboxes`. JSON rejects unknown
fields, prices and amounts. Identities and operation/request keys are canonical
UUID v4; Sandbox IDs use CMA's `sbx_` plus 32 lowercase hexadecimal characters.

`POST /quotes` accepts:

```json
{
  "owner_id": "<owner UUID>",
  "sandbox_id": "<CMA Sandbox ID>",
  "allocation": {"cpu_millis": 2000, "memory_mib": 8192, "disk_gib": 64}
}
```

The response contains `quote_id`, owner/Sandbox/catalog identities,
`maximum_allocation`, `rate_card_id`, `rate_card_version`, a `prices` array with
one `{metric, credits_per_unit}` entry per metric (`credits_per_unit` is an exact
decimal string without trailing zeros) and
`accept_before` (15 minutes). The quote alone reserves no money. Each dimension
of the full profile must be positive. With the initial rate card:

```json
{
  "quote_id": "<quote UUID>",
  "owner_id": "<owner UUID>",
  "sandbox_id": "<CMA Sandbox ID>",
  "service_id": "<CMA catalog service ID>",
  "maximum_allocation": {"cpu_millis": 2000, "memory_mib": 8192, "disk_gib": 64},
  "prices": [
    {"metric": "sandbox_cpu_millis_seconds", "credits_per_unit": "0.00000001"},
    {"metric": "sandbox_memory_mib_seconds", "credits_per_unit": "0.000000001"},
    {"metric": "sandbox_disk_gib_seconds", "credits_per_unit": "0.00000004"}
  ],
  "accept_before": "<RFC 3339 time 15 minutes after the quote>",
  "rate_card_id": "<rate card ID>",
  "rate_card_version": 1
}
```

`POST /windows` accepts:

```json
{
  "request_id": "<new request UUID>",
  "quote_id": "<quoted UUID>",
  "owner_id": "<owner UUID>",
  "sandbox_id": "<CMA Sandbox ID>",
  "runtime_generation": 1,
  "operation_id": "<durable owner-authorized lifecycle operation UUID>",
  "previous_window_id": null,
  "seconds": 300,
  "allocation": {"cpu_millis": 2000, "memory_mib": 8192, "disk_gib": 64}
}
```

All resource holds, existing `usage_meter` rows, quote acceptance, the window
receipt and the per-Sandbox cursor commit in one majority transaction. Funding
uses the existing allowance → grant → wallet order, service limits, taxes and
exact Credits arithmetic, with no overdraft. Any failure rolls back all holds.
A paused window may specify zero CPU/RAM and positive retained disk, within the
accepted maximum profile. All-zero windows are rejected.

The receipt returns `window_id`, `request_id`, `quote_id`, `owner_id`,
`sandbox_id`, `runtime_generation`, whole UTC `covered_from` and exclusive
`covered_until`, `allocation`, `components`, `evidence_accepted`, and nullable
`last_evidence_revision`. Each component has `usage_row_id`, `metric`,
`reserved_quantity`, and nullable `finalized_quantity`. The request UUID binds
the original operation and predecessor; those two fields are not echoed. First coverage starts prospectively. Coverage is
at most 300 seconds and shortens at a UTC month boundary or a scheduled rate
change; use the returned cutoff. A renewal names the immediate prior window, keeps its generation,
accepted quote and operation, and starts exactly at its cutoff. Renewal is
admitted only in the final 30 seconds before that cutoff. An expired generation
cannot be revived by a late renewal. After a rate cutoff, an old-quote renewal
returns 409 `conflict`. Complete prior evidence, obtain a fresh quote and new
owner-authorized operation, then start the next generation. This prevents an
old authorization from silently accepting a higher tariff.

The next generation requires the next integer generation, a fresh unaccepted
quote and unique accepted operation, ended prior coverage and complete evidence
for all earlier windows. This conservative boundary does not yet support early
generation replacement inside existing coverage. An owner/Sandbox binding cannot
be transferred by changing a request.

Persist the receipt in CMA before changing provider desired state. After a lost
response, retry the exact request or call `GET /receipts/{request_id}`. The same
key and payload recover the same receipt even when new admission or the provider
is unavailable. A changed payload conflicts. A receipt is finite coverage, not
permission to restart an already stopped or superseded lifecycle operation.

`POST /windows/{window_id}/evidence` accepts a bounded retained ledger range:

```json
{
  "owner_id": "<owner UUID>",
  "sandbox_id": "<CMA Sandbox ID>",
  "runtime_generation": 1,
  "intervals": [{
    "revision": 42,
    "started_at": 1793690000,
    "ended_at": 1793690060,
    "allocation": {"cpu_millis": 2000, "memory_mib": 8192, "disk_gib": 64},
    "quantity": {"cpu_millis_seconds": 120000, "memory_mib_seconds": 491520, "disk_gib_seconds": 3840}
  }]
}
```

The request body is limited to 512 KiB and 1,024 intervals. Only retained CMA
events qualify; projected read-time tails are not evidence. Revisions and UTC
intervals must be contiguous, original allocation arithmetic must match, and
every funded second needs explicit evidence. The service intersects intervals
with funded coverage, excludes historical/unfunded time and rejects allocation
above the reservation. Missing tails and future observations cannot imply a
refund. An explicit zero-use interval may release unused holds after that period
has elapsed; there is no early-cancel or inferred-zero shortcut.

Finalization atomically pins original ledger revision digests across windows
and all component quantities, then uses existing settlement/journal recovery.
Identical evidence replay is idempotent; changed evidence conflicts. The receipt's
`evidence_accepted` means evidence was persisted, not that every journal/provider
operation has finished. Receipt recovery and evidence submission continue when
new admission is disabled; owner deletion/suspension does not erase an admitted
liability.

`GET /cursors/{sandbox_id}` returns the durable consumer checkpoint:

```json
{
  "owner_id": "<owner UUID>",
  "sandbox_id": "<CMA Sandbox ID>",
  "runtime_generation": 1,
  "last_window_id": "<latest admitted window UUID>",
  "covered_until": 1793690300,
  "last_evidence_revision": 42,
  "evidence_covered_until": 1793690060,
  "last_evidence_window_id": "<latest evidenced window UUID>"
}
```

Evidence fields are null until the first acceptance. Submit windows in increasing
`covered_from` order: an earlier window missing evidence blocks a later one.
Adjacent windows must continue at the last revision or its immediate successor;
the same boundary revision may straddle windows only with identical retained
payload. The cursor, original evidence, window receipt and finalized usage rows
commit atomically. A restart reads this checkpoint and resumes from CMA's durable
outbox/retained per-Sandbox events, retaining any boundary revision until all
intersecting windows are acknowledged. It must not use a global maximum revision,
a bounded inventory/UI listing, or an Agent conversation `through_seq`.
`last_evidence_revision` in an individual window response is that window's last
accepted revision; the cursor endpoint gives the Sandbox-wide checkpoint.
Evidence ingestion is this authenticated push consumer, not a second poller or
Lago exporter. There is no unbounded historical import or backcharge.

## Errors, idempotency and retries

All successful calls above return HTTP 200. The `request_id` JSON field is the
window idempotency key; there is no additional idempotency header. Persist its
exact payload before the first POST and reuse it for every retry. Quotes have no
monetary effect and may be requested again after a lost quote response. Evidence
idempotency is `(window_id, exact parsed payload)` with cross-window retained
revision digest checks. Unknown JSON fields are rejected.

Application errors use the existing envelope `{"error":"...","error_code":1004,"message":"..."}`.
Axum JSON/body rejections may instead return plain text: malformed JSON is 400,
an unsupported content type is 415, invalid field types or unknown fields are
422, and an oversized body is 413. Correct those requests before retrying.
The authoritative numeric registry is `nyxid-core/src/errors/mod.rs`; clients must
branch on both HTTP status and `error`. The exact exclusion contract below is
the sole exception that also pins `message` for compatibility with the CMA client:

| HTTP | Error | Retry rule |
| --- | --- | --- |
| 400 | `validation_error` | Fix malformed IDs, arithmetic, coverage, or evidence before retrying. |
| 401 | `unauthorized` / token error | Obtain a fresh service-account JWT, retaining the original request key/payload. |
| 403 | `forbidden` | Stop admission; operator must repair the configured producer/live scope or owner authority. |
| 404 | `not_found` | Receipt/cursor absent at this read. An in-flight transaction may still commit; retry the **same** request, never allocate a replacement key for an ambiguous attempt. |
| 409 | `conflict` | Recover receipt/cursor first. Changed-payload or generation conflicts are terminal for that payload; earlier missing evidence must be delivered before a later window. |
| 402 | `insufficient_credits`, `wallet_suspended`, `plan_entitlement_required` | Do not extend funded capacity. Retry only after funds/account/entitlement changes. |
| 402 | `billing_provider_unavailable` / `billing_not_configured` | Admission remains closed; recover the receipt first, then retry the same request with bounded exponential backoff. This repository currently maps provider billing errors to 402. |
| 429 | `rate_limited` | Honor `Retry-After` when present; use bounded backoff. |
| 5xx or transport timeout | database/internal/unknown outcome | Treat as ambiguous. GET the receipt and retry the identical POST with bounded backoff and jitter. |

### Explicit exclusion on the money-free quote endpoint

After authenticating the producer and validating owner identity, NyxID evaluates
`experimental:cma-sandbox-billing` using the existing global → matching
organization → personal override resolution. This check precedes accounting
readiness, ordinary billing configuration, catalog, rate-card/cache, wallet,
subscription and Lago dependencies. A flag-resolution failure remains an error;
it is never inferred to mean exclusion.

For `POST /quotes`, CMA may proceed unbilled **only** on HTTP **402** with
`error: "billing_provider_unavailable"`, numeric `error_code: 11302`, and exactly
this `message` string:

| Exclusion | Exact message |
| --- | --- |
| Owner's CMA cohort flag is off | `Billing provider unavailable: Sandbox owner is outside the billing rollout` |

This pins the client contract in CMA PR #1322 at `2d31bf36b`. Excluded quotes
create no quote, hold or usage row, even when paid-billing dependencies are
missing or failing. Ordinary `BILLING_ENABLED`/fail-closed state, general billing
eligibility, missing prices/wallets and provider failures use distinct messages
and remain fail-closed. Any different status, key, numeric code, message or
malformed response is **not** permission to run unbilled.

New window admissions check the same flag before paid-billing dependencies,
after the existing idempotent-receipt recovery path. A window refusal is never
proof that an earlier ambiguous request created no hold. `GET /receipts`, exact
committed-request replay, evidence ingestion and settlement of already-funded
windows remain available when the admission flag is disabled.

Never extend a provider deadline without an accepted matching receipt. Retry
receipts/evidence even when admission is disabled. On evidence timeout, GET the
window receipt by its admission `request_id`; `evidence_accepted=true` acknowledges
its retained payload, while settlement/provider completion may still be pending.
A 512 KiB body limit also applies; oversized JSON receives HTTP 413. Do not split
an incomplete window into independent finalization calls; use smaller future
windows if a full retained range would exceed 1,024 intervals.

## Ledger and provider recovery

The existing NyxID reconciler is the only Lago emitter. It verifies the accepted
quote, exact usage row, frozen settlement price and effective subscription before
emission. It never redirects historical usage through the wallet's current
subscription or silently reprices it through the current cache. Only the shared
wallet-funded quantity goes to Lago. Grants and allowances use existing accounting.

Raw splits use a dedicated carry in `billing_lago_carry` by payer, metric
code and rate. Each delivery carries the signed change in cumulative wallet
units rounded down to millionths. The meter and application pin the same
quantity. For a zero wallet quantity, set the local acknowledgment and
the standard 30-day meter expiry together at insertion. Rows awaiting a
provider acknowledgment have no expiry. Earlier whole-unit deliveries and
their signed corrections retain their original format. Verify negative
fractional quantities and late corrections against Lago before rollout.

The meter row's `finalized_at` is the last covered second, placing delayed
evidence in its usage month. The window's `finalized_at` records receipt time.
Provider late-event limits and finalized invoice behavior must be verified on
a controlled subscription before activation. Verify transaction uniqueness
for the deployed provider and subscription. Upgrade every sender and balance
writer before selecting the first payer.

A raw Sandbox delivery has operation `raw_usage_v2` and a metric of
`sandbox_cpu_millis_seconds`, `sandbox_memory_mib_seconds`, or
`sandbox_disk_gib_seconds`. The delivery worker uses this classification to
hold raw deliveries while either raw switch is off or fleet readiness is
unavailable. The one-second application pass and the maintenance pass share
a lease. Each selects up to 100 eligible rows. New raw rows bypass the
30-second maintenance grace. Transient failures wait five seconds on the
application pass. Ordinary usage keeps its existing rules.

A failed check of the wallet, subscription or pinned price precedes the
POST. The sender retries the check without opening a send. For a raw POST,
a 4xx other than 408 or a duplicate is a definite refusal, including 401,
403 and 429. A refusal leaves the meter finalized, released and
unacknowledged. The frozen receipt has no expiry while unresolved. A retry
rechecks the binding and uses the same target, transaction ID, original
second and signed quantity without settling usage again.

Both normal queues exclude refused rows at rest before their batch limits.
After five minutes a separate step can retry up to ten due rows per minute,
oldest first. The holder saves `raw_retry_after` in the shared reconcile
checkpoint before dispatch. A closed period awaits Finance review. On every
raw send, including the first, a duplicate counts as acknowledgement only
when the single-event 422 response gives `transaction_id_taken` or
`error_details.transaction_id = ["value_already_exist"]`. A generic uniqueness
error leaves the delivery uncertain and visible in Integrity.

For each wallet, the provider balance and local exposure follow these rules.

- Every raw POST, including the first, records an attempt token and advances
  `snapshot_generation` together before sending. An open attempt blocks
  publication. HTTP 408, 5xx, timeout or connection loss leaves the token
  open on the transient retry schedule. A refusal after an unanswered send
  keeps publication blocked until acceptance is proved. See the
  [Integrity actions](BILLING_OPERATIONS.md#raw-sandbox-delivery-recovery).
- A finalized, released, unacknowledged row with neither an open attempt nor
  uncertainty is still entirely local. This includes new rows, failed
  pre-send checks and definite refusals. A full refresh replaces pending
  with the signed sum of their `funding.wallet_charge_credits`, including
  tax and refunds. The resulting credit governs ordinary use and Sandbox
  standing. A top-up can restore both while those rows wait.
- A partial refresh retains signed pending. A raw acknowledgement sets
  `raw_ack_pending_refresh` on the wallet in the transaction that updates
  the meter, receipt and generation. This mark blocks partial publication
  until a full provider refresh replaces pending and clears the mark.
  Transfers, top-up expiry operations, refusals and failed reads leave it
  alone. The comparison needs neither the meter timestamp nor its retention.
  Ordinary usage has a 30-second delivery grace, so a busy person's partial
  refresh can wait for ordinary usage to drain after a raw acknowledgement.
- With 6 settled credits, 1 local raw charge and ordinary charges of 3 and 1,
  a partial refresh after Lago counts the 3 can show −2 available instead of
  1 because it subtracts all 5 pending from the provider balance of 3.
  The raw charge counts once, the next full refresh corrects the ordinary
  double deduction, and the partial read has no pair to justify a stop.
- On a wallet with raw history, a provider response naming another wallet
  or external customer cannot publish a balance or release a restriction.
  Missing consumption alone leaves the balance usable without a pair.
- New purchased-credit expiries and Stripe reversal voids, including void
  retries, wait while a raw acknowledgement needs a full refresh or a raw
  send is open or uncertain. A definite local refusal alone permits a
  reversal. Pending must equal the signed sum of local rows, with no
  reservations. The void protects current provider usage plus each positive
  local charge. A local refund cannot reduce that protection, and the same
  holds for purchased-credit expiry. Each reversal attempt
  checks the wallet generation and pending amount when claiming dispatch
  and retains the original purchase, refund and decision IDs.
- If an unanswered send later receives `closed_period`, automatic delivery
  stops. Balance publication, top-ups, purchased-credit expiry and Stripe
  reversals wait. Finance checks the transaction ID at the provider. There
  is no supported resolution yet. Nobody edits the database by hand. See
  [Integrity actions](BILLING_OPERATIONS.md#raw-sandbox-delivery-recovery).
- A definite refusal also commits the receipt, meter and generation together.
  A read begun before booking, dispatch, refusal or acknowledgement cannot
  publish across that transition. A recovered acknowledgement queues a
  fresh wallet read in the same transaction.
- After acknowledgement, Lago may still be counting an accepted event.
  With 10 credits and a charge of 1, a lagging full read can show 10 instead
  of 9. The selected payer's positive snapshot triggers a recheck after
  60 seconds. If another raw acknowledgement sets the mark, the recheck
  cannot publish until ordinary usage is acknowledged too. This can take
  until the next maintenance pass (`BILLING_RECONCILE_INTERVAL_SECS`,
  300 seconds by default). Backlog, continuing usage and provider lag
  can extend the wait.

After a raw financial application sets `sandbox_financial_revision` on a wallet,
provider balance refresh for that wallet defers while fleet readiness is lost.
It can resume once the full compatible fleet is ready and the delivery checks
pass. Operators can inspect the fleet in `GET /api/v1/admin/security-readiness`
and see deferred Lago webhook refreshes in the `wallet_refresh_deferred` log.

Zero-priced shadow applications retain evidence lineage for later corrections
without meter deliveries or wallet or journal movements. Financial applications
keep their signed metric deliveries while applying the net pending-exposure
change once per fact. Provider reconciliation replaces the resulting pending
exposure under the existing delivery and snapshot rules.

Each rate version owns separate Lago metric codes (for example
`cma_sandbox_cpu_millis_seconds_v1`). New versions add charges through the existing
full-plan update machinery, preserving unrelated charge IDs and prior versions.
Historical rate cards, cache prices and provider charges are retained; no edit
reprices accepted usage. Missing/unsynchronized current versions deny admission
instead of falling back to a previous price. Provider readback still proves the
owner's effective subscription before admission and delayed emission.

The new collections contain lifecycle/evidence state only:

- `sandbox_rate_cards`: immutable configured prices, effective-from timestamps, actor and provider synchronization state.
- `sandbox_billing_quotes`: accepted rate-card and provider snapshots.
- `sandbox_billing_windows`: atomic request receipts and usage-row references.
- `sandbox_billing_cursors`: ordered, nonoverlapping coverage and atomically committed evidence checkpoints per producer/Sandbox.
- `sandbox_billing_evidence`: original retained revision quantities and digests.

The raw usage path adds seven collections. `sandbox_usage_events_v1` holds
exact evidence and custody receipts. `sandbox_usage_streams_v1` holds
custody and validation positions and the validated owner binding.
`sandbox_usage_completeness_v1` holds revisioned coverage proofs.
`sandbox_usage_applications_v1` holds metric applications and delivery
references. `sandbox_usage_fact_heads_v1` holds correction lineage.
`sandbox_usage_policy_epochs_v1` holds prospective policy cutoffs and
evidence fences. `sandbox_prepaid_policies_v1` holds shared, versioned prepaid
configuration. The shared BSON models live in
`nyxid-core/src/models/sandbox_usage/`. See the
[financial record retention rules](security/PERSONAL_ERASURE_INVENTORY.md#ownership-and-lifecycle-rules)
and the [owner-index rollout](security/PERSONAL_ERASURE_INVENTORY.md#owner-index-rollout).

Existing wallets, allowances, grants, rate cache, usage rows, exact settlement,
ledger and Lago emission remain authoritative for accounting. Runtime rows are
excluded from generic abandonment/release; absent evidence retains holds.

## Enablement and runtime rate configuration

`experimental:cma-sandbox-rate-sync` independently controls CMA rate-card writes
to Lago. It defaults to **true** and accepts **global overrides only**, because
the provider plan is shared across owners. Admins can change it at runtime on
the existing Feature Flags page or with
`PUT /api/v1/admin/feature-flags/experimental:cma-sandbox-rate-sync` and
`{"target_kind":"global","enabled":false}`. Set `enabled` to true to resume.
The reconciler reads the live flag before each sync batch; no redeploy or new
environment variable is required. Disabling prevents new sync batches, leaves
already-synced cards and provider charges untouched, and retains pending/failed
versions for a later retry. A sync batch already in flight may finish.

CMA sync errors and the bounded batch timeout are logged with metadata only.
Pending/failed cards remain retryable; an ambiguous timeout retains the existing
lease until expiry. Ordinary tax refresh, usage emission and wallet/rate refresh
continue in the same reconciliation pass. The sync flag does not enable or
disable admission: the existing admission gates below and synchronized-price
proof still apply.

The existing admin Feature Flags page and
`PUT /api/v1/admin/feature-flags/experimental:cma-sandbox-billing` control the
runtime rollout. No separate editor or end-user self-activation API is added.
Use `{"target_kind":"user","target_key":"<person UUID>","enabled":true}` for one
person, or `{"target_kind":"global","enabled":true}` for the global baseline.
The default is false. Producer authority is stored on the CMA service's Sandbox
billing settings. Existing resolution applies global, matching organization
cohorts, then a personal override; an organization cohort targets its members'
personal wallets and does **not** authorize an organization payer. Set the same
override to false to disable it. A global false override changes the baseline;
organization and personal overrides still take precedence. To disable admission
for every owner, clear or disable any enabled organization/personal overrides as
well as disabling the global flag. No environment switch overrides this resolution.

With the flag off, no new quote/window or charged coverage is admitted. Previously
funded windows retain their contractual liability: receipts, evidence ingestion,
and settlement remain recoverable after disablement. Disabling does not refund
unproven usage, discard evidence, or backcharge unfunded intervals. The general
billing and CMA admission flags, `BILLING_ENABLED`, authorized producer/CMA service,
approved synchronized prices, and account/provider eligibility must permit admission.

`GET /api/v1/admin/billing/cma-rate-cards` lists the latest 100 versions for
admin/operator inspection. `POST` on the same path is admin-only and accepts:

```json
{
  "expected_version": 1,
  "effective_from": "2026-12-01T00:00:00Z",
  "rates": {
    "sandbox_cpu_millis_seconds": "0.000000010000",
    "sandbox_memory_mib_seconds": "0.000000001000",
    "sandbox_disk_gib_seconds": "0.000000040000"
  }
}
```

All three rates must be positive decimal strings with at most 12 fractional
digits and within the existing per-unit price cap. Unknown/missing resources,
negative/zero rates, exponent notation and excess precision are rejected.
`effective_from` must be a whole UTC second at least 301 seconds in the future
and later than the latest published version. `expected_version` prevents a
stale editor or lost-response retry from publishing an unintended second version;
a 409 requires reloading the history. Versions cannot be edited or deleted.

Publication and its chained audit entry commit together. The existing billing
reconciler synchronizes pending versions in bounded leased batches while quote admission verifies
both the local version and effective Lago subscription. Publication does not
enable billing, and a sync failure does not erase a published configuration.
Failed provider readback schedules durable synchronization repair for the same
immutable version. A shared transaction fence serializes price publication with funded admission;
the notice period exceeds the maximum funded window and windows stop at the
next price cutoff. Existing receipts remain valid at their original prices.

Each card stores the `LAGO_PLAN_CODE` configured when it was seeded or
published, and a quote requires the effective card's plan to equal the
configured plan. The seed only inserts version 1 when it is absent, so changing
`LAGO_PLAN_CODE` does not reseed. After a plan change, publish a replacement card
(at least 301 seconds ahead); quotes return 402 `billing_provider_unavailable`
until that card is effective and synchronized.

The initial seed asset is `backend/assets/cma-sandbox-rates.json`. Its exact
rates correspond to $0.036/vCPU-hour, $0.0036864/GiB RAM-hour and
$0.000144/GiB retained disk-hour, as specified in #2151. Lifecycle requests never
contain client-supplied rates. The seed is deployment configuration only;
charge paths always read the persisted effective version.

## Rollout and remaining launch work

**Before a downgrade, stop enforcement, clear the standing receiver, let
pending hints drain and turn debit off on every server.** Preserve the
wallet history.

Finance's rollout condition ([PR #2204](https://github.com/ChronoAIProject/NyxID/pull/2204#issuecomment-6651534655))
allows merging/deploying and an internal-team pilot with the current card.
Before enabling any external user, publish a revised rate card aligned with the
final pricing policy, confirm its Lago synchronization and effective date, and
align the website and policy with that card. Seeding or deploying does not satisfy
this external-rollout prerequisite; Finance supplies the pricing detail privately.

Keep `experimental:cma-sandbox-billing` disabled for every owner until all API
readers and billing workers know the three new enum units. Disabling admission
after writing these units does not make rollback to old readers safe.

Before enabling raw Sandbox debit, include all serving API processes, standing,
delivery and reconciliation workers and all provider balance writers
sharing the database in the rollout. Each process advertises
`billing:sandbox-raw-finance-v5`. Keep debit disabled until every old server has
stopped, every live server supports v5 and the capability is durably activated.
A fleet needs no roster. Without one, two live servers with one name hold the
work. If any server declares a roster or a drain, the complete declaration must
match. A live v4 server blocks readiness. A stored v4 activation grants no v5
authority. Existing meter rows, receipts and periods remain readable.
Cursor rotation, shadow settlement, delivery and balance publication
for marked wallets require this fleet evidence. Settlement checks readiness
before provider calls and again at the start of the fact transaction.
The selected payer's observation and balance refresh check live support
and durable activation in the writing transaction. While readiness is
missing, the selected payer's standing returns 503. A wallet without a
Sandbox financial revision still receives ordinary top-ups. A refresh
removes any saved pair, clears a recovered crossing and installs no new
evidence.

With debit off or for anyone outside the selection, standing remains
available during rollout. Before durable v5 activation, the writer publishes
standing, revisions, `restricted_since_revision` and hints as on v3.
It leaves `cma_restrictions` untouched. Resolution of a crossing remains
independent of period storage. Opening or closing a period requires the
activation record in the writing transaction. Once activated, these
observations keep recording periods through gaps in live support. The
next GET or worker observation adopts a restriction inherited from v3
with a start time of zero, even when the answer is unchanged. Adoption
alone leaves the revision and hint count unchanged.

A stop that ended before activation leaves no period. The first pricing
epoch for each account and service must take effect at least ten minutes
after durable v5 activation. A missing activation or an earlier first epoch
pauses debit at startup, even if a later epoch uses a new producer namespace.

1. Deploy v5 everywhere with debit off. In
   [security readiness](SECURITY_ROLLOUT_READINESS.md#reading-the-report), wait for
   `billing:sandbox-raw-finance-v5` to show `serving_ready=true` without a
   `missing_or_duplicate_replica` warning. A fleet with a declaration waits for
   `ready=true` and `activated=true`. Nobody records the activation by hand.
2. Only then [publish the first policy](#publishing-a-usage-policy), which
   selects the first payer. Set its effective time at or after v5 `active_since` plus ten minutes.
   Round up to a whole second if needed.
3. Wait until the epoch is effective. Confirm in the deployment's list of
   servers that every one runs a version with v5, because an old server that
   publishes nothing does not appear in the report. Repeat this after every
   rollback. With the payer selected and the low limit covering the prepaid
   buffer, enable debit on every server.
4. Set the standing receiver only once debit is active everywhere.

The first raw financial transaction writes the permanent
`sandbox_raw_financial_protocol_v3` floor. Waivers, refunds and net-zero facts with
delivery components also establish the floor. Shadow-only applications stay
below the financial floor.

Raw activation requires verified enforcement by the reviewed release controller.
The controller must run the primary, majority-read
`scripts/mongodb/check-sandbox-usage-rollback.js` preflight before replacing
any image with a candidate that lacks v5, including v4. Disable debit on every
server first. This
includes automatic rollback and manual recovery. The controller uses reviewed
candidate-build capability evidence and serializes this decision with raw
financial activation. The preflight refuses on any durable financial floor, raw
financial evidence, either wallet field `cma_crossing` or `cma_wallet_pair`,
any stored restriction period, or unknown state. `restrictionPeriodCount`
counts open and closed periods without reporting owner IDs. Late facts
and corrections have no final cutoff, so even a closed period can still
waive disk. An empty array contributes zero. The refusal persists after
either raw switch is turned off and after the delivery queue drains. Keep debit
disabled throughout a clean downgrade. Resume partially settled events under
v5 with their existing evidence and floor. No historical usage is backcharged.

The CMA lifecycle adapter is a separate required change: persist generation and
owner intent, consume these receipts, fence provider `shutdownTime` to coverage,
checkpoint/send retained intervals, recover ambiguous responses, and pause
compute on failed renewal. Paused retained storage must not be deleted when
funding fails; unfunded residual allocation is platform cost under the pending
retention policy. Native shutdown deadlines are desired control-plane state,
not a physical stop guarantee during a node/control-plane partition.

Paid launch additionally requires controlled subscription/invoice verification,
end-to-end crash/race tests across both systems, and exactly one enabled Lago
emission path. CMA's existing direct exporter must remain disabled when using
NyxID. The user enables billing after deployment; seeding prices never activates charging.
