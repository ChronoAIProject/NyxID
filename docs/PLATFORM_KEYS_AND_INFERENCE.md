# Platform keys, inference discovery, and billing lanes

Admin service creation, provider linking, and legacy vendor retirement are documented in [SERVICE_CONFIGURATION.md](SERVICE_CONFIGURATION.md).

NyxID 0.20.0 adds catalog inference metadata and an authenticated, owner-authorized
platform credential binding. A platform key is the catalog row's existing encrypted
master credential. It is never a new credential store and never appears in a client
response. Catalog availability describes an option; the connection's binding chooses
the credential used for execution.

## Stored data and response contracts

- `DownstreamService.inference` is optional. Its `wire_protocol` enum is
  `anthropic_messages`, `openai_responses`, or `openai_completions`; `model_list` and
  `realtime` are defaulted booleans. `accepts_own_keys` defaults to true and
  governs [personal model keys](PLATFORM_MODELS.md#personal-model-keys) in NyxBot.
  It leaves ordinary connection and platform credential access unchanged.
  The additive, defaulted `voice` block describes
  voice protocol, catalog models/voices, usage source and billing units; its presence
  makes the compatibility `realtime` response true. Unknown text protocols fail validation.
  The defaulted `inference_admin_modified` marker records explicit edits, including
  null clears, so startup never restores an admin-cleared block.
- `DownstreamService.platform_key` is optional, with defaulted `enabled`, an
  `audience` enum (`public` or `restricted`), and `allowed_owner_ids`. Owners are UUID
  strings identifying people or org users. The existing encrypted master credential
  holds the secret. Admin catalog PUT accepts write-only `credential` for replacement. Admin responses contain configuration,
  never secret bytes or lengths. Audit records contain metadata only: identifiers,
  changed field names and configuration state, without credentials or owner lists.
- `UserService.credential_binding` is an optional string: `platform` or `user`.
  Absent means the historical interpretation: no API key plus `auto_provision`
  source uses the platform path; other rows use their own credential. Truly no-auth
  rows still resolve without a credential and meter as `NoAuth`.
- Catalog list, full list, single entry, and MCP discovery carry optional inference,
  `platform_key: { available, pricing }`, and `byok_pricing`. Price views expose the
  metric, exact decimal credits per unit, and synchronization status, without Lago
  identifiers or diagnostic details. Keys expose the binding, availability, and the
  same price views, including immediate BYOK creation responses and assistant-reserved
  connection IDs.
- Inference `binding` and `status_slug` are computed, never stored. A caller who can
  use an authorized platform key receives `binding=platform`, without `status_slug`.
  Otherwise the binding is `user`; provider-linked rows use `ProviderConfig.slug`
  for `status_slug`, and other rows use the catalog slug. Clients look up the former
  in `/llm/status` by `provider_slug` (`ready`, `expired`, `not_connected`), and the
  latter in `/keys` by `catalog_service_slug`, checking `is_active` separately from
  credential status. A configured inference block does not itself grant access.

## Authorization, routing, and precedence

Platform credential availability requires an active HTTP service, enabled configuration, and
nonempty encrypted master credential. Providers requiring a user gateway URL cannot
use platform keys: enabling is rejected and runtime availability is false, preventing
placeholder catalog destinations from receiving the platform credential. Public audience allows authenticated owners;
restricted audience requires an explicit owner grant or an active org membership
whose role permits proxying. Org-owned connections retain the existing owner access,
member scope, and `admin_only` gates. A personal grant never grants another owner's
connection. Admin role alone does not bypass the platform-key execution ACL. Restricted checks
fetch active memberships once and batch-check person/org activity, then intersect
owner IDs in memory; query count is independent of allowlist size. Catalog and key
listings, auto-provisioning and reconciliation, MCP discovery and callable-service
loading, and LLM status/gateway checks share request-scoped `OwnerGrants` across all
service/owner checks. Key listing shares that snapshot with org row traversal and,
for human/delegated callers, provisioning. API-key inventory reads never provision
or reconcile rows. Provider eligibility uses the already-loaded catalog/status provider
batch or one provider batch shared across the other listing/provisioning paths.
`available_with_grants` performs no database calls. Owner validation uses a single
`$in` query. No membership or provider eligibility data is cached across requests.

An absent platform configuration preserves the legacy public/internal/master-key
predicate, including its provider exclusion. Explicit disabled or restricted config
takes precedence over that implicit legacy grant. Existing private consent-backed
master credentials and no-auth auto-connections without a platform configuration
retain their existing behavior.

For an active internal HTTP service with `auth_method = "none"`, no linked
provider and ordinary purpose, `platform_key` acts as an access list. Each
proxy call checks the live list and uses the catalog destination without
injecting a platform credential. Catalog identity settings and caller-token
destination approval govern forwarding of the caller's identity and bearer.
Usage meters as `NoAuth`.

All credential resolvers authorize against the live catalog and owner before
decryption: streamlined and legacy proxy, HTTP and WebSocket, LLM gateway, MCP,
and delegated execution. Existing actor-addressed operation policies and exact
execution-authority approval checks remain in force. Server-selected surfaces retain
the legacy public/internal master predicate and also
accept explicit enabled/public configuration on that same shape. Explicit restricted
or disabled configs are denied without an actor. Anonymous/public execution retains
its existing authorization rules and gains no platform-key access.
Revocation yields the existing not-found-shaped unavailable-service error, including
for previously provisioned connections. Platform usage retains the per-user
`PLATFORM_SERVICE_RATE_LIMIT_*` gate and `NyxidManagedMaster` classification.

Personal connections keep precedence over legacy personal connections and org
fallback. A platform binding uses the live catalog destination and effective catalog
auth injection (including `ServiceProviderRequirement` for provider-linked seeds).

### Model catalogue authorization observation

`POST /api/v1/llm/catalog-authorization` accepts only
`{"version":1,"connection_id":"<UserService UUID>"}`. It evaluates the current
authenticated credential for the fixed `GET models` operation and never reads
the upstream catalogue, invokes a model, refreshes/decrypts a provider credential,
or contacts a payment provider. The request body is bounded to 2 KiB. Unknown
fields/malformed JSON return 422; unsupported versions or identifiers return 400.

The version-1 response binds `issuer`, `subject`, `credential_kind`,
`credential_id` (JWT JTI, session ID, or exact API-key/child credential ID),
nullable `parent_key_id`, `connection_id`, `operation: models:read`, `observed_at`
and nullable `credential_expires_at`. After connection authorization it also
includes `service_id`, `service_credential_id`, `service_credential_epoch` and
`service_credential_expires_at` when known. These are non-secret identifiers;
no raw caller/downstream credential, request URL or content is returned or logged.

`status: allow|deny|unknown` has a finite `reason`. Allow/deny observations use
HTTP 200; unknown uses HTTP 503. Reasons are `authorized`, `insufficient_scope`,
`service_unavailable`, `operation_denied`, `credential_unavailable`,
`credential_expired`, `approval_required`, `credential_refresh_required`,
`credential_route_unsupported`, `route_unsupported`, `authority_changed`,
`authority_unavailable` and `observation_rate_limited`. Authentication failures
retain the ordinary 401/403 response and never imply allow.

Supported callers are ordinary first-party, OAuth-client, service-delegated and
API-key credentials that pass the existing LLM scope and resource restrictions.
Parent and child key authority, OAuth consent, issuer/audience and credential
lifetime use the same verified extractor as proxy execution. This exact endpoint
uses the existing effect-free API-key validator, preserving parent and child
`last_used_at` fields as well as their execution authority. The check reuses
the proxy's metadata-only connection resolver, service allowlist, catalog operation
policy, shared service-layer LLM operation-scope validator and read-only
approval-policy resolver. Operation-scoped callers use the execution guard for
injected method overrides, including query authentication, base-URL queries and
default-header names. Non-secret header names come from the admitted connection
and catalog snapshot; header values are not decoded. Destination selection uses
the existing metadata-only selector for the fixed operation. Owner, canonical catalog identity and operation policy
come from the same resolver result; a concurrent connection retarget cannot mix a
new catalog binding with an older policy. A separate projected read checks catalog
withdrawal without replacing that binding.
Explicit Deny remains deny. Cookie sessions retain execution's approval-prompt
bypass after that Deny check. A required approval for other supported credentials
is unknown; this check neither creates nor consumes approval records or treats
an old card as fresh permission.

The supported route is a direct, catalog-linked AI service with `model_list`
enabled in inference metadata. Node/pool/target/APEX exchange routes, special
assistant turns, organization-specialist/guest contexts, service-account and relay
credentials are unknown rather than optimistically allowed. A credential override
also returns unknown. An expired or unknown-lifetime renewable downstream token
returns unknown until normal connection recovery succeeds; this query does not
perform that recovery. Unsupported metadata is distinct from upstream catalogue
unavailability: with supported metadata and healthy authorization storage, an
upstream catalogue outage does not prevent allow.

Every query performs fresh primary authority reads. OAuth validation retains its
linearizable consent/revocation contract; the additional credential lifetime reads
are primary/linearizable. Connection and grant ACLs reuse the live primary proxy
reads without cross-request caches. A revocation or grant withdrawal completed
before a new check is reflected by that check; overlapping changes may invalidate
the observation immediately. Allow is a point-in-time observation, not a lease,
cacheable capability, model selection or execution permission. Clients perform a
new check for each later catalogue response and enforce their own Sandbox lineage,
ownership, credential expiry and bounded view-only cache policy separately.

All responses carry `Cache-Control: private, no-store`. After normal credential
authentication, the complete read has a five-second budget and a cluster-wide
60-per-minute subject budget. Timeouts, malformed stored authority and uncertain
reads return unknown, never deny or allow. Only ordinary authentication/security
counters change; credentials, connection/grant state, billing and usage are intact.

### Node transport hardening

A platform binding cannot accept a user destination, auth override, or node route that would send
the platform credential elsewhere. Node selection with a platform binding is a
validation error. Legacy internal master credentials also always use server transport;
existing owner-node bindings are ignored for those credentials. Owner nodes inject
only their own credentials. This is intentional hardening at both HTTP/WS and MCP
routing boundaries, including legacy rows without platform configuration. Agent credential overrides retain their existing behavior and
final credential classification; they do not bypass a revoked connection grant.

### Personal and org provisioning

For [no-auth platform services](#authorization-routing-and-precedence), the
access list governs personal auto-connection. An enabled public list admits
every active person. An enabled restricted list admits people listed directly
and active members with `can_proxy()` in a listed active org. A disabled list
admits nobody. These AI services never auto-connect under the org. Each
personal row copies the catalog identity settings, uses auth method `none`
and an empty key name, and has no API key or explicit credential binding.
Loss of access blocks execution immediately. The next owner reconciliation
removes the automatic row and its orphan endpoint. Tools and model-only
records do not participate in this no-auth provisioning.

Public services with a stored platform key auto-provision one personal row per active person when
no active or user-disabled connection to that catalog service already exists.
They never create org-owned auto-connected rows, even when the person is an active
Member/Admin with `can_proxy()`. Restricted services provision a personal row only
when the person is in `allowed_owner_ids`, and an org row only when that org is in
`allowed_owner_ids` and is reached through an active `can_proxy()` membership.
Human grant inventory, human and delegated key listing, Agent Key login delivery (login options), and
device-code approval/onboarding for the acting person's own account invoke this
shared provisioning. [OAuth consent review](OIDC.md#oauth-consent-disclosure)
uses only the personal part of this provisioning. The 0.19.0 guarantee remains: org-targeted device
approval/onboarding resolves existing org services and never provisions rows for
the target org as a side effect of targeting. Legacy no-auth provisioning remains
personal-only during the org walk. Org views badge eligible rows
`auto_connected=true`; removing an org grant removes the automatic org rows and
orphan endpoints on the next owner reconciliation. Stale automatic rows are
removed with orphan endpoint cleanup, allowing re-provisioning after a grant
returns. JWT/API-key authentication itself never provisions rows.

Active connections and inactive non-auto `UserService` rows whose endpoint still
exists block provisioning for both personal and org owners. These disabled rows
retain the user's choice and can be enabled on their original slug. Deleted
tombstones (inactive non-auto rows whose endpoint is gone) do not block a
replacement, and the partial active slug index lets the new auto-connected row
reuse the catalog slug instead of receiving a `-2` suffix. Inactive automatic rows
are reconciled away before provisioning.

The startup sweep `cleanup_public_org_auto_provisions` removes pre-fix public
platform rows owned by organizations, along with orphan endpoints. It deletes
unshared credentials first, unshared endpoints next, and the service row last,
without transactions, so it also works on standalone MongoDB. Interrupted runs
retain the service's resource references for retry; rows whose endpoint is already
gone are hidden by `/keys` and removed on the next sweep. Failures log deletion
counts without failing startup. The sweep is idempotent and leaves personal rows,
restricted org rows, and explicit (`source != auto_provision`) org platform
bindings untouched. Those explicit
public bindings continue to resolve under the existing execution ACL: public
audience permits any active authenticated owner. The personal-only automatic
provisioning rule does not narrow explicit public execution access. Authentication's
`allow_auto_connected_services` union includes active same-owner automatic rows
and explicit platform bindings; it does not require public org automatic rows.
As with listing reconciliation, saved API-key allowlists and agent bindings are
not rewritten: deleted service UUIDs cannot resolve or grant access to a replacement.
Automatic rows never create credentials; startup defensively deletes any orphan
credential attached to a malformed legacy row.

## Connection and administration surfaces

### Credential replacement and audit

`PUT /services/{catalog-id}` accepts a write-only master `credential` through the same
envelope encryption used at catalog creation; the user `/connections/{id}/credential`
route remains a distinct connection operation. Catalog creation, update, skill-curation
and deactivation events (`service_created`, `service_updated`, `service_deleted`,
`service_platform_key_changed`, `service_credential_updated`,
`service_inference_changed`, `service_default_headers_updated`,
`service_lane_prices_changed`, `service_platform_price_set` / `_cleared`,
`catalog_skills_updated`) and connection credential-binding / platform-connection events
(`service_credential_binding_changed`, `service_enabled`, `service_disabled`,
`service_updated`, `user_service_default_headers_updated`) commit metadata-only
`security_effect_intents` inside the same `WriteConcern::majority()` transaction as the
mutation, and the relay appends each to the hash-chained audit log once. No secret value,
ciphertext, length, or owner allowlist appears in those events. `service_credential_updated`
records only when a credential is encrypted and stored or explicitly cleared.

### Admin catalog editing

Catalog responses expose `legacy_public_master` so admin editors and
`nyxid service show <catalog-id-or-slug> --catalog-admin` display
“enabled, public (implicit)” for eligible absent configurations. Explicit enable on
such a row defaults to public. Catalog CLI prices use the shared free/unit/pending
wording; missing discovery fields display “not configured”. Catalog update 404s
explain that a connection ID cannot identify the catalog row. CLI slug lookup uses
the admin service listing, whose responses carry catalog IDs; discovery entries do
not carry IDs. Use a catalog ID for rows absent from that listing, such as disabled
services.

### User platform connection editing

`POST /keys` accepts `use_platform_key` (default false for existing callers). It is
exclusive with credential/OAuth inputs, custom destination/auth, and node routing.
The unified key service owns provisioning for normal, hosted, and assistant callers.
Assistant schema revision v9 opts into `catalogService.use_platform_key`; default
and revisions v4-v8 remain byte-compatible with deployed Aevatar pins.

Key updates accept `use_platform_key`: true selects an available platform key; false
requires a fresh credential or the existing OAuth setup path, including the existing
raw/copy custom-app credential inputs. Explicit platform-bound rows may update
`label`, `admin_only`, `recommended_skills`, `custom_user_agent`, and
`default_request_headers`, plus Disable/Enable; multi-field updates commit the
`UserService`, optional `UserEndpoint`, optional `OrgRoleScope` (`admin_only: false`),
and audit intents in one transaction. Endpoint, auth, node, OpenAPI, identity,
forward-token and delegation fields stay locked with a field-naming “Switch to your
own key to change …” error. Automatic rows remain managed by reconciliation. Switching to platform
retains the personal `UserApiKey`; it does not silently delete credentials or their
other consumers. Actual user credential replacement retains the pipeline-based
credential-epoch bump. Automatic rows may be adopted into a user-managed connection
when choosing a binding; their endpoint becomes editable only for BYOK.

Hosted connect links persist the creator's optional choice, offer the same available
choice to the authenticated human, and complete through the existing serialized,
single-use unified provisioning path. Public previews expose no owner authorization
decision or secret. MCP/assistant connection parameters accept the same choice.

The CLI offers `service add --platform-key`, interactive choice, binding in service
list/show (`nyxid keys` also lists connections), and `service update --use-platform-key|--use-own-key`. Admin update/add
accept inference protocol/model-list/realtime controls, platform enable/audience/
owner grants, the existing write-only credential environment input, and lane metric/
price controls. Owner resolution reuses UUID/org slug/display-name resolution.

The frontend uses the existing compact form primitives and design tokens. Eligible
connections default to “Use NyxID's key” and show both lane prices before submission.
Key details show and switch binding. Admin service editing includes Inference,
Platform key (write-only credential, audience and owner selection), and two billing
lane cards. Legacy billing is labeled superseded while lanes are configured.

## Billing lanes and durable accounting

Ordinary platform-key execution preserves the requesting billing principal and
`PaysFrom::Personal` classification without an owner-type lookup. Org-member
execution bills the member; an org-owned API key retains its org principal and
the same `Personal` classification. The new `OrgWallet` lane is the server-constructed typed
`ExecutionLane::OrgChannelGuest`: a live org-specialist channel binding with
admin-enabled guest exposure, delegated services intersected with agent grants
and guest operation policy, a provisioned org wallet and exact daily budget.
That lane bills the org for the guest's model and tools, including platform keys.
The transport admin is not a sponsor. Ordinary org API keys, personal guests,
shared agents and org members cannot claim this exception. Resource ACLs and
platform-key grant checks still run before credential decryption.

`ServiceBilling.byok_pricing` and `platform_key_pricing` are optional `LanePricing`
blocks. Existing `metric`, decimal `credits_per_unit`, `lago_metric_code`, `sync_status`
and `sync_error` fields remain the primary component. Optional/defaulted `components`
adds objects with those same five fields. Metrics must be unique across the primary
and additional components of each lane. Supported units are `tokens` (provider total),
`requests`, `bytes`, `input_tokens`, `output_tokens`, `cache_read_tokens`,
`cache_write_tokens`, and `images`. Legacy `platform_metric` and `resale_metric` still
accept only tokens/requests/bytes. Backend `BillingMetric` metadata and frontend
`schemas/billing-metrics.ts` / CLI `commands/billing_units.rs` centralize unit names and labels.

### Displaying prices

Customer-facing prices on the web, mobile and CLI quote each token class in credits
per 1M tokens. Shift the exact decimal point six places, group thousands and trim
trailing fractional zeros. Fractional amounts below 100 retain at least two decimal
places (for example, `0.0000046` displays as `4.60`, and `0.00000008625` as
`0.08625`). Whole amounts have no decimal places. Free items display as **Free**.
Other metrics retain their base unit. Admin summaries with a known token metric
show the equivalent alongside the original unit price. Authoring, API and JSON
fields, usage quantities and settlement all retain their base units.

### Operation prices

A lane whose primary metric is `requests` may also define `operations`, a list of
`OperationPrice` objects (`operation`, `credits_per_unit`, plus server-owned
`lago_metric_code`, `sync_status` and `sync_error`). A request that selects a synced
operation price is charged that rate instead of the lane's primary request rate.
Additive components are unchanged, and allowances, grants and wallet funding follow the
usual order because operation rows remain `requests` usage of the same service.

- **Keys.** An operation key is the `ServiceEndpoint.name` of an active endpoint of the
  service (for hosted overlays, the `operationId`), or a channel operation the channel
  billing layer declares for that service (`api-twitter`: `get_me`, `create_tweet`,
  `channel_dm_send`, `channel_dm_received`, `channel_chat_received`,
  `channel_post_received`). Create and update validate added keys; keys already priced
  on the lane stay valid if their endpoint is later deactivated, and simply never match.
  Keys are unique per lane, operation prices are rejected on non-`requests` lanes, and
  validation errors use the ordinary validation error.
- **Lago.** Each price has its own sum metric and standard charge,
  `platform_svc_{slug}_{byok|pk}_op_{key}`, with the key lower-cased and every character
  outside `[a-z0-9_]` replaced by `_`. Keys that normalize to the same code, or produce a
  code longer than 255 characters, are rejected rather than truncated. Sync, plan charge
  round-trips, cleanup markers (`component_cleanup_metric_codes`), reconciliation retry
  and rate retirement reuse the component lifecycle; removing a price or its whole lane
  removes the charge and retires the rate, which keeps pricing historical usage.
- **Selection.** `BillingRouteContext::new` captures the synced operation prices of the
  selected lane only when that lane's primary is synced; `with_operation` then replaces the
  Lago code. Unpriced, pending and failed operations, and unmatched requests, keep the
  primary rate; `"0"` makes an operation free. An unsynced primary keeps the existing
  whole-lane legacy/free fallback and ignores operation prices.
  `platform_charge_nyxid_credentials_only` still applies after selection.
- **Matching.** Tools reuse the operation selected by the publication gate. Other catalog
  HTTP requests on the proxy, pool attempts, the LLM provider and gateway routes and
  NyxAgent one-shot inference read the service's active endpoints once, and only when
  billing is enabled and the selected lane has synced operation prices, then apply the
  same most-specific rule as the publication gate. Equally specific endpoints with
  different names select no operation. MCP tool calls use the endpoint name directly;
  generic MCP dispatch exists only for services without endpoint rows. SSH, voice and
  public anonymous routes have no catalog operation and keep the lane's primary rate.
- **Usage.** Meter rows store `operation` only when an operation price was selected.
  `GET /billing/usage` rows and admin usage `by_service[].by_operation` report it; admin
  usage derives it from the existing rollup `code` dimension, so rollup documents and
  indexes are unchanged.

Upgrade every replica before authoring operation prices: older binaries ignore the field
and charge the lane's base rate.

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

Paid X channels consume `api-twitter` through the **Your own key (BYOK)** lane,
using shared-app OAuth. Configure a synced **Requests** price there: a price on
the **NyxID platform key** lane alone leaves channels blocked. The admin service
response exposes channel consumers and their lane labels for the pricing form.
Grant- and allowance-funded paid channels still require a provisioned Lago wallet
and subscription.

Paid-channel admission fails closed before funding with `BillingNotConfigured`
(code unchanged). The generic billing guard names the service slug and selected lane. When the
X channel preflight runs, it reports exactly: “The X service (api-twitter) has no
synced price on the Your own key (BYOK) lane that shared-app X channels bill
through; configure a Requests price on that lane”. With no lanes the generic
guard states that no lane prices and legacy platform billing is disabled; it asks
to enable legacy Requests billing or configure a synced Requests price on the
selected lane. Provider absence separately reports “The billing provider (Lago) is not
configured; configure Lago before enabling paid channels”. Missing wallet or
subscription reports “A provisioned Lago billing wallet and subscription are
required for paid channels, including grant or allowance funding”. Creation,
Verify and Reconnect preflight the catalog price before owner resolution.

Stable primary Lago codes remain `platform_svc_{slug}_byok` / `platform_svc_{slug}_pk`;
additional components use `platform_svc_{slug}_{byok|pk}_{metric}`. Each price has its
own rate-cache row and synchronization state. Removed components are recorded in
server-owned `component_cleanup_metric_codes`, including when their entire lane is
removed. Completed removals mark the code's rate-cache row `retired_at` instead of
deleting it: usage metered under the old code stays priced, while new reservations
refuse retired rates until a re-authored price replaces the row. The same pricing synchronizer, full Lago plan charge array with IDs, and
reconcile interval handle all charges. Price/metric/code fences prevent stale admin
sync completions from activating obsolete prices; stale writes after removal restore
cleanup intent. Clients cannot control metric codes, sync state, or cleanup markers.

All NyxID plan writers share a renewable `billing:plan:<code>` lease from before
reading Lago through the cache write and publication. An admin save that finds
it busy returns its saved pending price; reconciliation retries it. A writer
verifies the complete target charge after PUT before publishing synced state.
Plan synchronization retains a dirty generation and charge/removal intents.
The audit maintains synced source prices, retained published immutable tariffs,
and removal markers. Pending and failed prices remain with their normal
publication retry; an attempted intent alone does not publish a price or cache
row. Catalog reads select billing-bearing services and recorded intent owners.
Unrelated Lago charges and existing charge IDs are preserved; plan updates
never send tax assignments back to Lago.

Periodic rate-cache refresh captures a singleton generation before reading Lago.
Each bounded publication transaction advances that exact generation before
changing diagnostics, rejected rates or cached values. Explicit cache writers
advance the same generation in their cache transaction. An intervening write
discards the remaining fetched snapshot; the next scheduled pass fetches again.
Periodic refresh preserves retired historical rows, including when Lago still
lists the charge; only explicit re-sync clears retirement. The epoch is separate
coordination metadata, with no price-row or admission-reader changes. Complete
ordering requires every cache writer to be upgraded; old writers ignore it.

Clean matching audits perform only reads, including no tax invalidation. Charge
comparison uses numeric amount and economic flags, tolerating absent defaults
and presentation metadata. Per-code failures do not block other repairs. Each
failure retains one Integrity diagnostic and a retry delay starting at five
minutes, doubling to a one-day cap. An explicit price write resets that delay;
a verified recovery clears the diagnostic. Already-completed dirty generations
with only deferred failures do not repeat tax invalidation or cache writes.

A provider PUT can still arrive after its client or lease expires: Lago does not
accept a NyxID fencing token. Every attempt marks the plan dirty before tax
invalidation, including explicit resyncs of already-synced service and machine
prices. Recovery repeats tax invalidation and cache publication even when no
price is pending, and clears dirty only after those steps and full-set readback
complete for the same generation. A late overwrite lasts until
the next successful eligible plan check (normally the existing reconciliation
interval plus pass and provider latency; a repeatedly failing code also waits
for its backoff). Registered plans are checked even when clean,
so an old replica's uncoordinated writes during rollout can also be detected.
The lease covers only upgraded writers; rollback leaves additive recovery
metadata unused and restores the old concurrency behavior. No migration or new
setting is required; keep billing reconciliation enabled.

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

Each platform component has independent allowance -> grant -> wallet funding,
settlement, ledger reference and Lago event. The primary transaction identity remains
unchanged; additional rows append `:component:{metric_code}`. A durable primary-row
`pending_platform_usage` snapshot lets reconciliation finish partially materialized
component settlements. Repeated opens/settlements reuse the same identities. Estimates
use an opt-in bound on ordinary POST text-generation gateway, token-capturing or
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

## Inference defaults and transports

Startup fills only absent/null inference blocks whose `inference_admin_modified`
marker is absent/false, including admin-created Chrono rows. It never replaces an
admin-authored block or an explicit null clear.

The defaults for `chrono-llm` and `chrono-llm-public` set `accepts_own_keys`
to false. Startup also sets just this field to false on existing inference
blocks for those two services where it is missing, including admin-modified
blocks, because no earlier release could have chosen it. An explicit value and
a cleared (null) inference block are never changed. Other services default to
true. Older replicas ignore the field.
Complete the rollout before editing inference or relying on this restriction.

| Catalog slug                              | Protocol           | Model list | Realtime |
| ----------------------------------------- | ------------------ | ---------- | -------- |
| llm-openai                                | openai_responses   | true       | true     |
| llm-openai-codex                          | openai_responses   | false      | false    |
| llm-anthropic                             | anthropic_messages | true       | false    |
| llm-deepseek, llm-mistral, llm-openrouter | openai_completions | true       | false    |
| chrono-llm, chrono-llm-public             | openai_completions | true       | false    |
| llm-xai                                   | openai_completions | true       | true     |


Voice capability is the additive, defaulted `inference.voice` block:
`protocol` (`openai_live` or `xai_realtime`), `models: [{id,label,default?}]`,
`voices: [{id,label}]`, `usage_source`, and `billing_metrics`. Startup seeds
`gpt-live-1`/documented OpenAI voices with `provider_reported`, and
`grok-voice-think-fast-2.0`/documented xAI voices with `server_measured`.
OpenAI uses cumulative `session.usage.updated` seconds and final `session.closed`;
xAI measures duration on the server and records `response.done` tokens separately.

Existing inference blocks receive a separate null-guarded update of only
`inference.voice`; every seed/backfill except the missing `accepts_own_keys`
fill above checks `inference_admin_modified`.
Admin null clears survive restart. Seeded voice lists are append-only: a voice
ID once seeded is never removed, because call admission, live revalidation,
recovery and dictation all recheck the saved voice against the live catalog.
Startup therefore appends new seeded choices (currently `shida`) only to an
`llm-openai` row whose voice list still exactly equals the original 32-choice
seed (IDs, labels and order) and whose `inference_admin_modified` is
absent/false; the atomic predicate leaves admin-edited, reordered or custom
lists and all sibling metadata untouched, and reruns are no-ops. Retiring a
voice is an explicit admin catalog edit. No unknown-field denial was added, so
old replicas ignore voice metadata. The compatibility `realtime` response is true
when voice exists. Response-only `supports_realtime_voice` uses the same voice
presence and is never independently persisted. Unrecognized future voice
protocols remain readable but cannot execute.

Admins edit voice choices in the existing service Inference section. IDs and
labels are bounded to 128 bytes (IDs allow letters, digits, `_`, `-`, `.` only),
models to 32, voices to 64, metrics to six unique duration/token units, and at most
one model is default. The first listed voice is the fallback. No endpoint or
secret is accepted in this block. Model additions need no deployment; options
intersect metadata with the adapters actually shipped and revalidate at start.

No voice prices are seeded. Add `voice_seconds` beside token components in the
existing BYOK/platform lanes, using the same admin/Lago synchronization, funding
precedence and deterministic settlement IDs. The price editor suggests duration
only for metadata advertising it; already-authored prices remain editable after
a metadata clear. Call setup shows configured rates and the payer. GPT-Live
reports duration only; its silent windows never estimate tokens. For the xAI
adapter in Phase 4, response-ID-deduped tokens settle configured token components
separately from cumulative duration, with zero seconds on token events. A replay
must never debit either component twice. See [voice design](chat/11-voice.md).

OpenAI, Anthropic, DeepSeek, Mistral and OpenRouter document `GET /models`.
Anthropic's list uses the familiar `data` model array with its own pagination fields;
clients must not require OpenAI-only envelope fields. The Chrono contract is recorded
in `docs/chat/direct-chronollm-spec.md`. Chrono public resolves its legacy platform
binding; Chrono BYOK uses `status_slug=chrono-llm`. Google AI and Cohere have no block.
The **ChatGPT subscription** entry uses the `openai-codex` device OAuth provider.
It accepts personal connections and appears in `/catalog?models_only=true`.
Its model-list flag stays off because the subscription backend lacks the
standard `GET /models` contract. See [personal model keys](PLATFORM_MODELS.md#personal-model-keys)
for model choices and [LLM Gateway](ARCHITECTURE.md#llm-gateway) for transport.

xAI is an API-key provider at `https://api.x.ai/v1`, documented at
`https://docs.x.ai`, with a bearer-injected `llm-xai` service. No catalog overlay is
invented. The existing WS URL join maps the xAI/OpenAI `/realtime` proxy paths to
`wss://api.x.ai/v1/realtime` and `wss://api.openai.com/v1/realtime`; upgrade construction
injects the bearer credential server-side. Tests prove URL and credential construction;
this capability describes transport, not upstream account/model entitlement.

## Migration and verification

All stored additions are optional/defaulted. Existing IDs, routes, credential stores,
response fields, metric codes, and ledger encodings remain stable. Omitted connection
choice keeps deployed clients' BYOK creation behavior. New choices and lane pricing
must execute on 0.20-capable replicas; old binaries cannot enforce fields they do not
understand. Upgrade execution replicas before enabling new platform configurations or
lane prices. Existing rows continue working throughout the rolling upgrade.

Coverage includes live Mongo ACL/revocation and binding lifecycle, all resolver entry
points, serialized connect completion, seed/backfill guards, inference response shapes,
WS construction, lane selection and Lago sync/removal, funded settlement and ledger
verification, CLI parsing/rendering, and frontend schemas/components. Required full
Rust tests/clippy/format and frontend lint/test/build run before final commits; wizard
assets are rebuilt when their inputs change. Release versions and lockfiles move
together to 0.20.0.

### Operator examples

```sh
nyxid service update <catalog-id> --catalog-admin --platform-key-enabled true \
  --platform-key-audience restricted --platform-key-allow <owner-uuid> \
  --credential-env UPSTREAM_KEY --platform-key-metric tokens --platform-key-price 0.00001 --byok-free
nyxid service add llm-xai --platform-key
nyxid service update <connection-id> --use-own-key --credential-env MY_XAI_KEY
nyxid service update <connection-id> --use-platform-key
```

Admin catalog flags select catalog administration; `--catalog-admin` also permits
credential-only or name/URL edits. Without catalog flags, add/update retain their
existing user-connection routes. Owner arguments accept person/org UUIDs and the
existing org slug/display-name resolver; the admin UI reuses the people/org picker.
Admin inference flags are `--inference-protocol`, `--inference-model-list`,
`--inference-realtime` and `--inference-accepts-own-keys`.
`--inference-protocol none` clears metadata. Lane flags are
`--byok-metric`, `--byok-price`, `--byok-free`, `--platform-key-metric`,
`--platform-key-price`, and `--platform-key-free`. Repeat `--byok-component <metric>=<price>` or
`--platform-key-component <metric>=<price>` to add/update individual components.
`--byok-clear-components` / `--platform-key-clear-components` removes additional prices
while retaining the primary. Prices accept up to 12 fractional digits. Catalog create uses `service add
<slug> --catalog-admin --endpoint-url <url> --label <name>` with the same controls.

### Upstream capability evidence

- xAI [Models REST API](https://docs.x.ai/developers/rest-api-reference/inference/models.md): `GET /v1/models`, OpenAI-style `data`/model objects.
- xAI [Voice agent guide](https://docs.x.ai/docs/guides/voice/agent): bearer-authenticated `wss://api.x.ai/v1/realtime`.
- OpenAI [Models](https://developers.openai.com/api/reference/resources/models/methods/list), [DeepSeek models](https://api-docs.deepseek.com/api/list-models), [Mistral models](https://docs.mistral.ai/api/endpoint/models), [Anthropic models](https://docs.anthropic.com/en/api/models-list), and [OpenRouter models](https://openrouter.ai/api/v1/models) establish model-list capability. Transport construction tests cover OpenAI and xAI realtime; no paid upstream session is required for the local test suite.

## Service-instance history

Explicit platform/user credential-binding transitions and platform-instance settings are recorded in the service journal. Automatic provisioning and removal use verified system attribution; retained UUID history remains available after physical cleanup under current owner/admin scope. Re-provisioning starts a new instance history even when the slug is reused. Platform credential material is never included. See [SERVICE_HISTORY.md](SERVICE_HISTORY.md) for capture, safe details, archive discovery, and MongoDB transaction prerequisites.

## Billing configuration

The admin page `/admin/billing` (tabs `?tab=overview|rates|settings`) and the API under `/api/v1/admin/billing` are the central billing configuration surface. Reads accept admins and operators; every write is admin-only. Prices stay scoped to each catalog service; the page edits them in place through the same write path and `service_updated` audit as `PUT /api/v1/services/{id}`.

### Routes

- `GET /admin/billing/config` returns the read-only environment mirror, the effective global defaults and their sources. Each mirrored row carries `source: "env"`. `LAGO_API_KEY`, `LAGO_WEBHOOK_SECRET` and `BILLING_LEDGER_HMAC_KEY` are reported only as `secret_set` booleans; their values never leave the server.
- `PUT /admin/billing/config` is a per-field patch. An absent field keeps the stored value, `null` clears it back to the environment default, and a number sets it. Unknown fields and an empty patch are rejected. The write and its `billing_config_updated` audit row (with `before`/`after`) commit in one MongoDB transaction.
- `GET /admin/billing/rates` lists the Lago rate cache with the exact decimal `credits_per_unit`, `synced_at`, `stale_after` (`synced_at + BILLING_RATE_CACHE_TTL_SECS`), `stale` and `retired_at`.
- `GET /admin/billing/overview` lists every catalog service with a billing block, sorted by slug, with its effective billing. `GET /admin/billing/services/{id}` returns one such row; the service editor shows it as "Effective billing".
- `PUT /admin/billing/services/{id}` accepts only `{"billing": {...}}` (unknown fields are rejected) and delegates to the `PUT /services/{id}` handler.
- `POST /admin/billing/services/{id}/resync` reruns the Lago price sync and returns `{synced, service}`. Its `billing_service_resynced` audit row is best-effort: once Lago has applied the change the request does not fail.

The native CLI exposes these routes through `nyxid admin billing config show|set`,
`overview`, `rates [--service <slug|uuid>] [--include-retired]` and
`service show|update|set-managed|resync|verify <slug|uuid>`. File updates accept
`--file billing.json --dry-run`; the typed `set-managed` command validates the
Telnyx contract and exact token prices. `service verify --managed` exits 2 until
configuration and fresh exact cached rates are ready. Its checks can pass before
platform access is enabled. `nyxid admin usage` shows exact funding splits and
`nyxid admin billing ledger verify --all` checks the journal. All require a human
profile; see [CLI billing reference](../skills/nyxid/references/billing.md) and
[Telnyx walkthrough](TELNYX_PLATFORM_BILLING.md#cli-walkthrough-after-verification).

### Global defaults

`PlatformSettings.billing` holds one value, `default_overdraft_cap_credits`. When it is set it wins over `BILLING_DEFAULT_OVERDRAFT_CAP_CREDITS`; otherwise the environment value applies. It is copied onto a wallet only when the wallet is first provisioned (first charge, top-up checkout or backfill). Existing wallets keep their cap. It accepts whole credits from 0 to 1,000,000,000,000.

### Effective prices

`services::billing::config::resolve_service_billing` builds the charge path's own `BillingRouteContext` for each credential class and explains the result. It never decides a charge, so the admin view cannot drift from billing. A unit test compares it with the charge path across every combination of lane, sync and legacy settings. Classes that resolve identically are grouped. For HTTP traffic each class reports `platform_charged`, a `source` and a stable `reason`:

1. `billing_disabled` (`source: env`): `BILLING_ENABLED=false`, so nothing is charged.
2. `nyxid_credentials_only` (`free`): the service sets `platform_charge_nyxid_credentials_only` and the class is neither the NyxID platform key nor the shared OAuth app.
3. When either lane is configured, the class's lane decides. The NyxID platform key uses the platform-key lane; the shared OAuth app, own keys, agent overrides and node credentials use the BYOK lane. The outcomes are:
   - `lane_synced` (`service`): the lane primary, its synced components and, on a Requests lane, its synced operation prices.
   - `lane_unsynced_legacy` (`legacy`): the primary is pending or failed and `platform_billable` is on, so the legacy price applies to the whole lane.
   - `lane_unsynced_free` (`free`): the primary is pending or failed and legacy billing is off.
   - `lane_not_configured` (`free`): the class's lane is missing.
   - `no_auth` (`free`): no-auth traffic, once any lane is configured.
4. With no lanes: `legacy_platform_billable` (`legacy`) when `platform_billable` is on, else `not_billable` (`free`).

Each charged value lists `metric`, optional `operation`, `lago_metric_code`, exact `credits_per_unit`, `source`, `origin`, `sync_status`/`sync_error` and the cached rate (`stale`, `retired`). The possible `origin` values are:

- `lane_primary`, `lane_component` and `operation` (source `service`);
- `service_price`, a synced legacy `platform_pricing` (source `legacy`);
- `legacy_plan`, the Lago-authored plan price, priced from the rate cache (source `legacy`);
- `resale_plan`.

`pending` lists configured lane values that do not charge until they sync, all with source `free`. An unsynced primary lists its whole lane, because synced extras never revive it. Operation prices on a non-Requests lane are always pending.

Resale applies only to NyxID platform-key traffic. It is reported with source `env` when `BILLING_RESALE_ENABLED` or `BILLING_ENABLED` turns it off. Per-owner billing rollout flags and wallet state are not part of this view.
