# Conditional Lago customer tax assignment

This AGPL-3.0 overlay targets Lago v1.50.0 commit
`32efd35931cca340050c2623d811b14e75d78de9` and the same pinned provider image as
[wallet transfer](../lago-wallet-transfer/README.md). It applies one approved
Singapore usage tax only to an existing, matching customer with no applied taxes.
It never creates customers, replaces a tax set, changes buyer details or enables
Stripe purchase tax. NyxID top-ups remain untaxed prepayments.

The overlay installer checks the exact upstream `Customers::ApplyTaxesService`
bytes before replacing its single draft-flag statement with a durable refresh
intent. Application preparation verifies the exact resulting source hash and the
pinned draft-refresh Clock source. `NyxidCustomerTaxGuard` wraps that stock service and the
conditional operation with the same PostgreSQL `FOR NO KEY UPDATE` customer-row lock. This serializes
the tax writers without upgrading a stock customer's existing non-key update
lock or blocking unrelated child foreign-key inserts. Both paths
re-read applied taxes with the SQL query cache disabled after acquiring the lock.
The guard applies to normal REST/GraphQL/worker calls to the stock service,
including tax-only updates where `customer.save!` issues no customer UPDATE.
Stock replacement behavior is preserved under the fence. The conditional path
inserts only when empty, so a concurrent zero-rate exemption is not combined with
positive GST. Database superuser SQL is outside this application-write protocol.

The authenticated endpoints are:

- `GET /api/v1/nyxid/customer_tax_assignment/capabilities`.
- `POST /api/v1/nyxid/customer_tax_assignments`.
- `GET /api/v1/nyxid/customer_tax_assignments/{operation_id}`.

Use ordinary Lago bearer authentication and the dedicated API key ID configured
as `NYXID_CUSTOMER_TAX_ASSIGNMENT_API_KEY_ID`. Requests also require
`X-NyxID-Customer-Tax-Assignment-Key`, compared in constant time with
`NYXID_CUSTOMER_TAX_ASSIGNMENT_SECRET` (at least 32 bytes). No mutation endpoint
is usable without these explicit provider settings. This directory contains
source and a disposable test overlay; it does not install or activate a provider.

POST accepts exactly a `customer_tax_assignment` object with `operation_id`
(UUID), `customer_external_id`, `expected_customer_id` (provider UUID),
`expected_billing_entity_code`, `expected_customer_country` (`SG`),
`expected_currency`, `expected_timezone` (both may be null, matching the raw
customer response), `tax_code`, and `expected_rate_percent` (positive decimal
string, at most 12 fractional digits). These immutable inputs are retained in
the receipt. Under the shared fence, the customer identity/country/currency/
timezone, kept customer/tax, seller code/SG country/non-EU tax management,
active non-archived organization-owned seller entity without default applied
taxes, and exact decimal tax rate must match. Context mismatches take precedence
over a non-empty customer tax set. Missing resources return 404. Non-empty applied taxes or mismatched context
return 409 with a durable conflict receipt and the observed tax codes. No tax row
is inserted on refusal. A successful insertion and its receipt commit in one
transaction. Both stock and conditional tax writers commit a generation-fenced
`nyxid_customer_tax_refreshes` intent instead of touching invoice rows while
holding the customer lock. The intent has a customer UUID primary key and no
foreign key to customers. Immediately after the outermost commit, a short bounded
transaction marks only open drafts and completes only the generation observed before its invoice write. A newer generation stays pending; completion cannot move backward.
It takes invoice locks before intent locks and never locks customers, matching
Lago draft refresh's invoice-before-customer order. Finalized invoices and
previously applied fee tax snapshots are not rewritten.

A pre-commit lock/deadlock failure returns retryable 503 without a committed
receipt. A post-commit flush failure returns 503 `customer_tax_assignment_refresh_pending`
with `receipt_committed: true`: tax and receipt already exist, so the caller
retains the identical operation. Receipt GET stays read-only and exposes additive
`draft_refresh_pending` metadata. Exact same-operation POST replay flushes a
pending intent without changing taxes or the immutable receipt. The byte-pinned
existing `Clock::RefreshDraftInvoicesJob` drains at most 100 pending intents
before its ordinary draft iteration, recovering conditional or stock commits
even after process interruption and without caller replay. Standard Clock
execution is part of the all-replicas activation prerequisite.

An organization/operation advisory lock plus unique database index serializes
identical operation IDs, even when a conflicting payload names a different
customer. Exact replay returns the original receipt without touching current
taxes. Changed input returns 409. Operator removal/change after success therefore
cannot be undone by replay. GET returns committed receipts only: a 404 is an
observation of absence and does not rule out a delayed POST. NyxID retains the
same operation ID and immutable body through uncertainty and its 120-second quiet
window; it reads the receipt first and never allocates a new ID merely on 404.
Independent customer/config readback is required before certifying readiness.

Runtime capability verifies the loaded shared guard and PostgreSQL's valid
unique operation index; receipt GET fails closed when that schema is unavailable.
An optional customer_external_id query scopes receipt readback to that exact payer.
A capability response certifies only the responding process. Before enabling
NyxID country-tax assignment, verify the migration and patched image on every
Lago REST API, GraphQL API and Sidekiq worker replica. An unpatched writer bypasses
the lock; a single-pod probe does not establish fleet-wide rollout. Missing or
unverified capability leaves NyxID in `TaxAssignmentUnsupported` with no fallback
to stock customer-tax replacement. Flag activation, real provider configuration
and Finance acceptance are separate external gates.

Run the isolated Rails/PostgreSQL/Redis contract only through the task's shared
resource/E2E admission, on clean pinned source:

```sh
./run-contract-test.sh --expected-sha FULL_COMMIT_SHA \
  --rust-binary /absolute/pinned/nyxid_server-TEST_HASH \
  --rust-binary-sha256 FULL_BINARY_SHA256 \
  --output /absolute/new/evidence-directory
```

The driver creates private task-labelled dependencies and publishes only the
real HTTP bridge on an ephemeral loopback port. It
checks exact named case proofs, source pins and OOM flags, and removes only its
verified owned containers/anonymous volumes after success. Inspect logs omit container environment values before persistence; output directories and logs are owner-only. Failure preserves all
resources and logs without retry. Its disposable image tag is removed after ownership verification on success and retained on failure. The
suite exercises real PostgreSQL contention in both stock/conditional orderings,
real tax-only and column-plus-tax REST/GraphQL stock service calls and standalone
worker-style calls, delayed commit plus interim missing receipt and both retry
orderings, replay
after operator removal, conflicting payloads, context refusals, auth and HTTP
readback. Runtime execution remains subject to resource and ownership gates.

Applied receipt refresh work is scoped to its organization and checked against
its target generation. Conflict receipts never flush intents or expose pending
refresh state, including when a supplied customer UUID belongs to another
organization. Receipt GET remains read-only. A pre-commit lock/deadlock refusal
returns `503 customer_tax_assignment_retry` with `receipt_committed: false`;
post-commit flush failure returns `503 customer_tax_assignment_refresh_pending`
with `receipt_committed: true`. Both preserve the immutable operation ID.
Clock rotates failed rows within its bounded page so a poison prefix cannot
starve newer intents. Capability metadata independently reports the loaded
writer fence and schema readiness; support requires both.

The final contract driver requires `--rust-binary` and `--rust-binary-sha256`
from the parent's exact-source compiled test lane. After the Ruby/PG races it
creates a private synthetic fixture and serves the same pinned extension on an
ephemeral `127.0.0.1` port. The real Rust country-assignment adapter executes one
exact nonignored case over HTTP: capability, missing receipt, apply, immutable
replay, matching-customer receipt read, mismatched-customer receipt404, context
conflict, credential refusal and independent stock
customer readback. Its exact native pass and `mode=rails_pg` marker are required;
ordinary mocked execution does not satisfy this lane. No Cargo or production
Stripe endpoint override is used. Failures preserve resources and evidence.

The Rust bridge child receives only an explicit environment allowlist: `HOME`,
`USER`, `LOGNAME`, `TMPDIR`, `PATH`, `LANG`, a minimum 8 MiB `RUST_MIN_STACK`,
and the driver's controlled synthetic fixture and loopback URL bindings.
Ambient Stripe/Lago, cloud, database and API-key credentials are excluded;
negative offline cases enforce that exclusion. Parent bridge fixture/URL
variables are not inherited. The binary SHA256 uses bounded streaming reads.
