# Security readiness from observed fleet support

The shared serving gate works with the default environment and requires no
operator step. Each backend process publishes its generation and capabilities
before serving, then renews every ten seconds. A new capability can activate
after every live generation supports it across a 90-second observation window.
The shared gate treats roster names and drain declarations as advisories. Raw
Sandbox finance also waits while two live servers share a name. Once any live
server declares a roster or a drain, it waits for the complete declaration, as
described under
[Entry points and what requires a clean roster](#entry-points-and-what-requires-a-clean-roster).

Feature flags retain their defaults and precedence. The security-gated flags are
default off and still need an admin enable; recording capability support does not
enable a flag, publish a model, grant permission, or configure a provider. Stored
policy, live ACLs, revision checks, entitlements, tariffs and all other fences remain.

## Convergence and self-healing

Observations are live for 45 seconds and timestamps more than five seconds ahead
are refused. The executing process must have its own live generation observed;
a different healthy process cannot stand in for it. All live generations count,
including duplicate names and names absent from an optional roster. Reads use an
`observed_at` index and fail closed above 256 live generations. A seven-day TTL
removes old diagnostic rows, but expiry from readiness does not wait for TTL deletion.

Serving, model/route/tariff publication, model-only credentials, model-evidence
allowances and gated flag enables/clear-that-enables all require durable activation
and **no hard blocker**:

- The executing generation is missing or expired.
- Any live generation lacks the capability or uses another observation protocol.
- Any live observation is future-dated beyond the five-second allowance.
- For `platform:operation-policy` only: local or fleet policy configuration is
  disabled/inconsistent, or an active master-capable catalog row lacks its policy.
- More than 256 live generations, uninitialized runtime, malformed evidence or a
  database error prevents a complete assessment.
- No durable activation record exists yet (this is what the heartbeat resolves).

The shared serving gate treats roster conditions and
`old_replicas_not_declared_drained` as **advisory**.
Missing or duplicate declared names, undeclared names, differing or empty rosters,
and a false drain declaration locally or on any live row appear in the strict
result. Raw Sandbox finance uses that strict result in a fleet that declares
itself.

The heartbeat records immediately when the legacy `ready` assessment is clean.
Otherwise it records after consecutive assessments without a hard blocker across
`ACTIVATION_SETTLE_WINDOW = 2 × MAX_AGE_SECS` (90 seconds), with no gap between
successful assessments longer than `MAX_AGE_SECS` (45 seconds). A longer gap
restarts the window at the next successful assessment and resets its reported
countdown to 90 seconds; a gap of exactly 45 seconds retains continuity. This includes
empty rosters, missing declared replicas and false drain declarations. A hard blocker,
failed assessment, malformed evidence or inventory/write error resets the affected
window; a shared read/bound failure resets all pending windows. Each `Runtime`
owns a monotonic in-memory debounce; restart starts it over. It is advisory progress,
not cross-process authority, and requests never use it to authorize anything.

Activation is a separate UUID row (`record_kind: capability_activation_v1`) in
`security_rollouts`, with a unique capability index and insert-only upsert. It is
permanent and fleet-shared; competing replicas preserve the first timestamp.
Publishing the observation keeps its existing error contract. Recording is best
effort: its failures do not fail startup/observation, and one capability's recording
failure does not skip the others. Requests never write activation records or cache
them as authority; evidence shares the existing cutover read, so command counts stay
unchanged. Even a clean request waits until the heartbeat records its capability.

A supported scale-up, restart or crash does not erase recorded support. A newly
unsupported generation refuses that capability while it is live; after its last
observation expires, recorded capabilities resume automatically. A never-recorded
capability starts its 90-second window only after the unsupported observation is
no longer live: at least 45 seconds of freshness plus 90 seconds of settling after
that old generation's last heartbeat. Other capabilities remain independently usable.

## Optional declarations and what to set

For an ordinary Deployment, leave `SECURITY_ROLLOUT_REPLICAS` and
`SECURITY_ROLLOUT_DRAINED` unset. `INSTANCE_NAME` needs no special value: its existing
fallback is `POD_NAME`, then `HOSTNAME`, then `nyxid-backend`. Distinct generated pod
names and a shared name both work. After convergence, normal capabilities report
`activated: true` and `serving_ready: true`; `ready` remains false and the advisory
list explains the absent declarations. No roster-mismatch event is emitted for this
supported default. Without a roster there is no declared missing-replica diagnostic.

Optional declarations preserve the old diagnostic and immediate-recording path:

- Shared-name example: `INSTANCE_NAME=nyxid-backend`,
  `SECURITY_ROLLOUT_REPLICAS=nyxid-backend`, `SECURITY_ROLLOUT_DRAINED=true` on every
  replica. Two or more live generations produce `ready: false` and the duplicate
  warning; they serve and permit flag enables/publication after activation. New
  capabilities wait 90 seconds. This cannot detect a missing replica by count.
- Stable per-replica names (for example a StatefulSet): optionally list every name
  identically on every replica and set drained true to obtain legacy `ready: true`
  and immediate first recording while that declaration matches observations.
- If a Deployment uses generated pod names but an optional roster omits them,
  those generations are reported as undeclared. The shared serving gate treats
  this as an advisory.

Older binaries can read both declarations. For the shared serving gate, false
and unset drain values have the same advisory meaning. Raw Sandbox finance
needs no declaration. Without one it requires a separate name for each live
server, which generated pod names provide. With one, it requires the
[complete roster and drain declaration](#entry-points-and-what-requires-a-clean-roster).
A declaration exists for mismatch logging and for raw Sandbox finance when the
local process or a live row contains a nonempty roster or a positive `drained=true`
assertion; historical false booleans cannot distinguish explicit false from an
unset variable.

Node socket ownership and cluster leases do not require unique instance names:
`node_dispatch.rs` compares name plus generation, `NodeOwnerFence` also binds the
connection, and `coordination_service.rs` filters by holder instance, generation
and lease ID. Generation identity, not the name alone, fences each process.

## Reading the report

`GET /api/v1/admin/security-readiness` requires admin/operator access and returns
one entry per capability, including optional `automation:coordinator-completion-v2`.
Public `/health` remains process health, not a fleet-support signal.

| Field | Meaning |
| --- | --- |
| `ready`, `blockers` | Strict clean, declared, drained-roster assessment. A diagnostic and immediate-recording signal for the shared serving gate. Raw Sandbox finance enforces it in a fleet that declares itself. |
| `activated`, `active_since` | Durable evidence exists and its first UTC timestamp (null without evidence). |
| `serving_ready`, `serving_blockers` | Durable activation plus no hard blocker; the sorted blocker list includes `capability_not_activated` until evidence exists. |
| `serving_with_roster_warnings`, `roster_warnings` | Serving with advisory roster/drain conditions; sorted existing blocker strings, also shown when hard blockers refuse serving. The drain condition is included here so all declaration advisories share the existing report/diagnostic envelope. |
| `activation_pending_seconds` | Nullable nonnegative integer: this responding replica's advisory seconds remaining, rounded up. Null without pending progress, after activation, or while currently hard-blocked. Zero awaits a successful heartbeat. It grants no authority. |
| `expected_replicas`, `live_generations` | Optional local declaration and the observed live-generation count. |
| `platform_policy_required`, `catalog_missing_policy`, `catalog_explicit_empty_policy` | Existing sticky policy state and catalog inventory diagnostics. |

Use `serving_blockers` to diagnose the shared serving gate. For
`billing:sandbox-raw-finance-v5`, inspect `serving_ready`, `serving_blockers` and
`roster_warnings`. Without any declaration, raw financial work requires
`serving_ready=true` and no `missing_or_duplicate_replica` warning. This
capability reports that warning for a shared name even without a roster. Once any
live server declares a roster or a drain, raw financial work requires `ready=true`
and `activated=true`; `blockers` lists what is missing. See
[CMA billing rollout](CMA_BILLING.md#rollout-and-remaining-launch-work).
A missing record with a pending countdown converges automatically. A persistent
hard blocker identifies the unsupported process, policy issue, or unavailable
assessment. Recording errors have distinct `Security capability activation
recording` logs. Optional platform policy and automation still require their own
feature settings; readiness does not turn those settings on.

## Diagnostics

A pass inserting one or more records emits one info log and one chained
`security_capability_activated` system event. Payload: sorted `capabilities`
actually inserted by this process, `roster_clean`, `roster_warnings` (including drain
advisories), `live_generations`, `expected_replicas`. No insert means no event.
Audit work has a five-second timeout; failure is debug-logged and never changes
activation or observation success.

Serving with a mismatched **declared** roster/drain schedules
`security_readiness_serving_with_roster_warnings`: one warn and chained audit per
sorted advisory set per **24 hours cluster-wide**. An entirely undeclared fleet
emits none. A bounded local throttle runs before extra I/O; then a shared rate
window admits the append transaction. Digest keys contain no raw names and use a
daily domain distinct from old binaries' hourly keys. Changed advisory sets report
immediately. The local map holds at most 256 sets, evicts the oldest, and retries
failures after 60 seconds. Work is asynchronous with a five-second timeout and never
holds up a request. Shared admission and audit append commit together. Payloads
include advisories, count, expected roster and `first_observed_capability` (the
triggering capability, not an exhaustive list). The admin report emits no serving event.

Enabled gated reads emit `security_readiness_flag_in_effect_unready` only when the
capability cannot serve, at most once per flag per minute cluster-wide. It includes
legacy `blockers` and actionable `serving_blockers`. Advisory-only states do not
produce this event. Ordinary flag reads retain their resolved booleans and existing
local-before-I/O throttle; diagnostics failures remain non-fatal.

## Upgrade, rollback and the observation floor

Observations were introduced in commit `000672691` (#1976, 22 October 2026); the
first release tag containing that publisher is **v0.74.0**. A binary older than
that protocol which publishes no observation is invisible. This is the remaining
assumption: every serving process/worker relevant to these gates participates in
observations. The settle window restarts after assessment gaps longer than the
45-second freshness horizon, so time without observation cannot satisfy it. It
still cannot prove that a non-publishing or partitioned process is gone, or prevent
support from changing between an assessment and a request's effect. Observation
cannot discover a hidden pre-protocol binary or certify node OS isolation, provider
contracts or externally anchored audit integrity.

Current production #2422 (`f22e7048e`) can deserialize every record written here.
The UUID/string ID, record kind, capability and BSON `active_since` shape are unchanged;
no new fields are added to persisted activation or observation documents. Its own
declaration rules remain stricter, including a hard false-drain condition and
clean-only recording, flag enables and publication. Its legacy clean assessment
can also serve before a record exists; this binary always requires durable evidence.
This binary cannot change old code's decisions.

With production's current shared-name roster and drained=true settings, existing
activated capabilities serve on both versions during overlap. Old replicas still
refuse publication/enables under duplicates; new replicas allow them. A newly
introduced capability remains refused while an observed old replica lacks it.
After expiry, recording is immediate if the legacy declaration now matches;
otherwise the settle window applies. No declaration change is required.
Removing the declarations from new pods while #2422 pods still run publishes
undrained observations that those old pods refuse, even if their own drain setting
is true. The new pods tolerate those advisories; they cannot alter the old decision.

With no readiness settings, #2422 is already unready. New replicas can record and
serve supported capabilities after their window even while supporting old replicas
are visible; old replicas keep refusing because their local/observed drain settings
are false. New capabilities unsupported by the old version wait for its observation
to expire. Once all replicas run this version, convergence requires no operator step.

Rollback preserves readable documents and permanent activation timestamps. #2422
still applies its old gates: with valid drained declarations it can reuse records
written by the settle path for its supported capabilities; with no declarations it
fails closed again. A later roll-forward reuses the same records and rechecks current
support. This does not make unrelated new data formats safe for old readers:
feature-specific upgrade/rollback and retained-work requirements below still apply.
The heartbeat can record activation without a clean-roster window or drain
assertion. It handles activation without a manual write or reset. Use feature
flags and authorization to disable behaviour. Deleting support evidence only
delays it until a heartbeat records it again.

## Entry points and what requires a clean roster

The shared serving gate treats roster and drain warnings as advisory after
activation. A clean assessment makes first recording immediate. Empty rosters
and missing declared names can converge after the settle period.

- `require_serving` / `serving_report(...).serving_ready`: user/worker execution,
  model and tariff publication, routes, model-only credentials, model-evidence
  allowances, admin projections, enrollment and native/Discord gateway work.
- `require_flag_enable`: flag enables and clear-that-enables at every scope,
  including execution-permissions prerequisites and all three platform-model
  prerequisites. It uses the same serving gate. Unknown ordinary flag keys remain
  ungated with zero readiness I/O; unknown execution capabilities fail closed.
- `report`: diagnostics expose both states. The heartbeat alone writes evidence.
- `billing:sandbox-raw-finance-v5` gates cursor rotation, shadow settlement,
  financial application, delivery and marked-wallet balance publication.
  Delivery reads the fleet again in the transaction that claims each send.
  A fleet without any declaration requires `serving_ready=true` and a separate
  name for each live server. Once one live server declares a roster or a drain,
  the strict report applies to all: `ready=true` and `activated=true`, including
  a clean declared roster. All standing readers and balance writers must understand
  pending `cma_crossing` records and the exact `cma_wallet_pair` bound to
  `balance_synced_at` and `balance_credits`. All senders and balance writers
  must preserve local refusals and reconcile acknowledged raw rows.
  A live v4 replica or duplicate replica name blocks v5 finance. A stored v4
  activation grants no v5 authority. Keep raw debit disabled through the
  rollout. Observation cannot show an old server that publishes nothing.
  Without a drain declaration, an operator confirms in the deployment's list of
  servers that every one runs a version with v5, before enabling debit and again
  after a rollback. Before a rollback to a version without v5, disable debit on
  every server first. Wait for v5 finance to be open before selecting the first
  payer. The first priced epoch starts at least ten minutes after v5
  `active_since`. Every candidate without v5, including v4, requires the
  rollback preflight.
  The selected payer's standing requires the same gate. For other observations,
  durable activation alone gates storage of restriction periods so that
  history continues during live support gaps. A pending crossing, stored
  pair or stored period blocks downgrade even before the first debit
  writes the permanent `sandbox_raw_financial_protocol_v3` floor. See
  [CMA billing rollout](CMA_BILLING.md#rollout-and-remaining-launch-work).

Soft gates retain legacy fallback on hard support loss. Existing authorization,
revision, validation, funding, entitlement and protocol fences remain unchanged.

## Feature configuration and execution

`ownership:offer-closure-v1` covers acceptance readers that honor closed
invitations. Only the decline and withdrawal POSTs require serving readiness.
Activation uses the shared automatic gate without a feature flag, roster or
drain configuration. See [ownership rollback](ADMIN_OWNERSHIP_TRANSFERS.md#asset-api)
before reintroducing older acceptance writers.

`connections:ownership-transfer` is a default-off personal flag and a
same-name capability. Flag enablement and [connection transfer](ADMIN_OWNERSHIP_TRANSFERS.md#connections)
require serving readiness. Enable contextual record writes before use.
Disable proposals and drain pending requests before rolling back to readers
without the connection kind.

`triggers:webhook-outbox-v1` automatically enables [interrupted webhook delivery recovery](API.md#public-ingress) when the fleet is serving-ready.

`catalog:github-file-write-v1` gates the initial publication of the
[GitHub file-write operation](API_DISCOVERY.md#hosted-catalog-overlay-specs)
in shared endpoint rows. It activates automatically when every live reader
understands the destructive action and the explicit branch requirement.

`catalog:github-pr-write-v1` independently gates publication of the
[GitHub merge and POST edits](API_DISCOVERY.md#hosted-catalog-overlay-specs)
until every serving reader enforces the merge preconditions and destructive
classification and recognizes the POST operations that require guest `all`.

`catalog:github-actions-write-v1` gates the [GitHub Actions tools](API_DISCOVERY.md#hosted-catalog-overlay-specs)
that need a compiled reader or stronger checks than the stored method and
risk provide. It covers job logs, dispatch, full and single-job reruns,
normal and forced cancellation, fork approval, deployment review and
disabling workflows. The other reads, creating and updating variables,
enabling workflows and both deletes publish immediately. Before rollback,
drain new writers and deactivate the nine gated rows on both GitHub catalogs.

`catalog:github-git-write-v1` gates the four [Git data writes](API_DISCOVERY.md#hosted-catalog-overlay-specs)
until serving readers support the no-force update and branch confirmations.
The Git commit lookup publishes immediately. Before rollback, drain these
writers and deactivate the four rows on both GitHub catalogs.

### Saved-login create receipts

`machine:saved-login-create-receipts-v1` covers keyed saved-login creation
and receipt-aware erasure and organization deletion. Compatible API and
worker replicas advertise it after startup creates the receipt indexes.
New claims require recorded activation, live fleet readiness and the
default-off `assistant:saved-login-creations` authoring flag. Personal and
organization-owned creates use the acting person’s resolved flag. An
organization create also requires current organization-admin access. Authorized
recovery of existing receipts remains available while new authoring is disabled
or fleet readiness is lost.

For rollback, disable new claims and drain admitted transactions. Keep
receipt-aware deletion and erasure available until physical receipt removal is
verified, including the database-clock purge grace of two minutes and TTL lag.
Keep the receipt indexes available during recovery. D16 defines the
[saved-login retry window](MACHINE_NODES.md#d16-saved-logins-agents-sign-in-without-ever-seeing-the-password).

### Caller binding settings

Check that the caller service supports
[access after approval](OIDC.md#receiving-access-after-approval).
The open page uses the existing replay collection and its expiry index.
Each retry rechecks the app setting.

Selecting a service or changing the idle limit to a nondefault value in
[caller binding settings](OIDC.md#caller-binding-settings) requires recorded
activation and support for `oauth:caller-bindings-v1` on every serving
replica. Keeping the same settings, clearing the service and restoring the
7-day default work during a mixed deployment. Older servers may accept
an update and ignore the two fields. Read back both `caller_service_id`
and `binding_idle_days` from an updated server after every change.
Confirm the saved values before continuing.

Before selecting the service, enable client key renewal and verify both
capabilities across the fleet. Every receiving server must accept both
`owner_turn` and `owner_session` in signed identities. Deploy and verify
the `/oauth-consent?app=…` page before activation. Selecting the service
enables the new identity fields immediately.

The app consent page, CMA confirmation cards and workspace creation stamps
also require `oauth:app-consent-v1` on every serving replica. Until then,
CMA uses the existing creation format and sign-in link. Clearing the caller
service or disabling client key renewal restores sign-in only for waiting
jobs without recorded approval. Approved jobs keep polling without a sign-in link.
Before rolling back, drain creations and chats that use the new format or
keep compatible readers available.

To roll back, follow these steps in order.

1. Stop new issuance, clear the service, restore the 7-day default, disable
   renewal and drain in-flight requests. Read back the settings. End the
   remaining app keys.
2. Wait out the last token's full five-minute lifetime plus the allowed
   clock difference (60 seconds by default). Measure from the last possible
   issuance, including in-flight exchanges. Neither count tracks issued tokens.
3. Read `GET /api/v1/admin/oauth-clients/{client_id}/consents` as an admin.
   Require both `live_caller_bindings` and `active_app_keys` to be zero.
   An unavailable read cannot establish this.
4. Only after the wait and the zero counts may older servers return to
   service, subject to the additional rollback requirements below.

The counts include handles within their time window even during a
temporary suspension, keys within 90 days of expiry that can still be
renewed, and admitted creations and renewals. A successful issuance
replaces its pending count with a key atomically. After interruption the
pending count may remain for five minutes plus TTL cleanup. Wait for it
to clear. Follow the additional server rollback requirements below.

### OAuth client keys

Turning on [client key renewal](OIDC.md#client-keys) for a confidential
app requires recorded activation and live serving support for
`oauth:client-key-renewal-v1`. This per-app setting starts off. An admin
can leave it enabled or turn it off while readiness is unavailable.
Follow the rollback instructions in the client key guide before downgrading.

### Feature flag activation

Admin activation (`enabled=true`, global/user/org override) of the following
feature flags requires deployment readiness:

| Capability | Existing boundary retained |
| --- | --- |
| `channel:discord-gateway` | Relay socket ownership and gateway transport handoff; every transport writer must wait for relay shutdown before remote setup. The socket worker additionally requires live readiness at acquisition and renewal. |
| `nyxbot:guest-audience-v1` | Global-only channel guest access with per-bot opt-in, rollout selection, and work revision checks. |
| `approval:org-service-named-approvers-v1` | Organization service approver authoring. Effective enables, clear-that-enables and every approver-list PUT require activation and support from every live generation. |
| `mcp:programs-v1` | [Inline execution and search detail](NYX_PROGRAMS.md#11-switch-readiness-and-rollback) require support on every serving replica before enabling `mcp:programs`. |
| `assistant:skillset-templates-v1` | Native skillset template Start and attachment writes; read-only overviews remain available. |
| `assistant:model-policy` | Scoped model-policy writes, cohort activation and admitted model choices. See [NyxBot model policy](chat/14-model-policy.md). |
| `assistant:workspace-plans-v1` | Require all replicas before accepting [connected app plans](API.md#workspace-plans-from-a-connected-app) or writing reviews with department text or an empty goal. Drain active app drafts and jobs before rollback. |
| `assistant:workspace-spending-v1` | Require all serving replicas before preparing a [workspace spending change in chat](chat/14-guild.md#workspace-setup-in-chat). Let pending reviews finish or expire before rollback. Existing start-only reviews keep their format. |
| `assistant:workspace-plan-agent-names-v1` | Use agent references for new [app plan reviews](API.md#workspace-plans-from-a-connected-app) once all serving replicas can register them. Keep key labels for earlier reviews and during overlap. Drain reviews and jobs using the new names before rollback. |
| `assistant:workspace-template-sharing-v1` | Require every serving replica before enabling templates or [sharing](API.md#workspace-templates). Earlier editors can discard grants. Disable templates and drain pending decisions before downgrading. Keep readers for recipient references and share metadata. |
| `assistant:workspace-templates-v1` | Require all serving readers for the default-off `assistant:workspace-templates` flag, [templates](API.md#workspace-templates) and every plan with 13–16 departments. Disable new template writes and drain template setup drafts and jobs before rollback. Keep erasure and encrypted-record readers for stored templates. |
| `assistant:workspace-plan-coordinator-v1` | Require every serving replica before storing or applying [plans](chat/14-guild.md#workspace-setup-in-chat) that appoint a coordinator in an existing workspace or have a job longer than 240 characters. Disable new writes and drain affected drafts and jobs before rollback. Completed and stopped cards remain readable for seven days after completion or stop. Wait for every affected card to expire before restoring older servers or an older page. Otherwise a person opening the retained card can see a temporary unavailability error instead of the setup result. |
| `assistant:workspace-role-instructions-v1` | Require all serving replicas before accepting or applying [specialist instructions](chat/14-guild.md#workspace-setup-in-chat). Older readers reject the plan and older workers omit the guidance. Keep compatible workers and readers until affected drafts, jobs, shares, retained cards and runs have ended or expired. |
| `assistant:workspace-plan-any-coordinator-v1` | Require every serving replica before storing, confirming or applying [existing workspace plans](chat/14-guild.md#workspace-setup-in-chat) that appoint a coordinator other than a personal specialist. Disable new writes and drain affected drafts, jobs and retained cards before rolling back the server or page. |
| `assistant:workspace-plan-hire-v1` | Require every serving replica before writing [plans for existing workspaces](API.md#workspace-plans-from-a-connected-app), deciding them or applying their steps. Ordinary new workspace plans keep their format during overlap. Disable writers and finish, stop or expire outstanding hires before rollback. |
| `assistant:workspace-plan-hire-access-v1` | Require every serving replica before storing, confirming or applying [department hires with explicit assignment and tools](API.md#workspace-setup-proposals). Hires without these choices keep their previous format. Disable new writes and let affected jobs and retained cards expire before rollback. |
| `assistant:workspace-create-v1` | Require fleet readiness to prepare creation versions and start or resume workspace creation under the existing setup flag. Drain before rollback. |
| `assistant:workspace-requests-expanded-v1` | Before accepting workspace updates, schedules or self-calling agents in [setup requests](API.md#workspace-setup-requests), require all serving replicas and workspace contract 1.1.0 or later. Workspace limits require 1.2.0 or later. Older readers cannot open these lists. Keep readers until affected requests finish and retained results expire before rollback. Original lists need only the existing capability. |
| `assistant:workspace-requests-v1` | Require all serving replicas for [setup requests](API.md#workspace-setup-requests), including enabling `assistant:workspace-requests` or clearing a deny that restores access. Drain waiting and sending requests before rollback. Keep erasure and encrypted-record readers until retained results expire. |
| `assistant:workspace-share-specialist-v1` | Require every serving replica before accepting, previewing or approving [specialist sharing](API.md#workspace-setup-requests). Deploy readers first. The existing request states and envelope stay readable. A separate deployment digest keeps older handlers from opening a sharing request as a delivery list. No delivery is scheduled. |
| `assistant:workspace-change-specialist-tools-v1` | Apply the same gate independently to tools-only requests. Keep legacy requests available during overlap. For both kinds, stop writers, drain waiting reviews and saved registrations, and keep readers through the last seven-day purge before rollback. Verify no `guild_shares.pending_request` markers remain. If an older writer ran during the drain, pause registration and reconcile each marker against its sealed request before restarting. Clear stale markers on withdrawn or already confirmed shares and when the share generation differs from the reviewed generation plus one. Preserve the current share, never credit an older writer’s confirmation to the request, and let the receipt check report supersession. |
| `assistant:workspace-setup-v1` | [Workspace proposals](chat/14-guild.md#workspace-setup-in-chat). Advertise reader support on every replica. Require serving readiness for enabling `assistant:workspace-setup`, clearing a deny that restores it, and all writes. Drain before rollback. |
| `assistant:workspace-multi-share-v1` | [Personal sharing](chat/14-guild.md#personal-sharing-and-consent). Startup adds a unique `(agent_id, workspace_id)` index. Keep the older unique `agent_id_1` while versions overlap. The first additional workspace requires live serving support and activation before removing that index and checks support again before writing. Earlier binaries require the single index on startup and cannot rebuild it over duplicate agent IDs. Before rollback drain writers, withdraw and finish archiving additional registrations, retire their local rows only after cleanup, verify at most one row per agent including archived records and restore the single unique index. |
| `assistant:workspace-open-goals-v1` | [Worker leases and input](chat/14-guild.md#worker-leases-and-input). Startup adds the unique active `(agent_id, parked)` index on `guild_runs`. Keep the old active `agent_id_1` index and limit of one during overlap. Once all serving replicas are ready, publish 20 open goals per agent. Before a second reservation, repair waiting and running markers and recheck readiness before dropping the old index. The published number follows readiness alone, so running replicas cannot lower it. To roll back, clear the flag `assistant:guild` for everyone, including role, organization and personal overrides. The minute sweep withdraws the registrations and ends their open goals as interrupted. Wait until no agent has more than one active `guild_runs` row, and until no active row has a `parked` value that starts with `turn:`, then replace the binaries and restore the flag. A binary without parallel goals ignores that marker and can start one more turn beside it. Agents register again with a limit of one. A person can have to resume an interrupted goal. Older binaries need `agent_id_1` at startup and cannot rebuild it over duplicate active agent IDs. |
| `assistant:workspace-cma-agent-create-v1` | Require serving support for the [new agent form](chat/14-guild.md#personal-cma-agents), claims, decisions and dispatch. Older workers select only ordinary heads. Disable new submissions, drain or cancel jobs and keep readers through seven-day retention before rollback. Keep encrypted replay receipts readable for erasure. |
| `assistant:workspace-cma-setup-v1` | Require all replicas before deciding a new [workspace proposal with a CMA agent](chat/14-guild.md#personal-cma-agents). Complete or stop outstanding setups before rollback. The application worker can check registration but cannot give a grant. |
| `assistant:workspace-cma-agents-v1` | Require all serving replicas before exposing [private CMA link tools and decisions](chat/14-guild.md#personal-cma-agents). Keep the separate switch off until the receiver accepts principal claims. Disable the switch and let ten-minute requests expire before rolling back. Owner stop and unlink remain available on the page. |
| `assistant:workspace-agent-card-v1` | [Personal sharing](chat/14-guild.md#personal-sharing-and-consent). Require all serving replicas before editing disclosure, publishing name-only skills or sending model labels, including on retry. Upgrade the receiver and all readers first. Earlier writers can reset choices to private. |
| `assistant:workspace-replay-v1` | [Workspace submissions](chat/14-guild.md#personal-sharing-and-consent) seal a label or its omission once all serving replicas support replay. Earlier seals keep their original disclosure checks. Drain fixed submissions before downgrading. |
| `assistant:workspace-job-continuation-v1` | Require serving support before carrying [personal service jobs](chat/14-guild.md#connected-service-jobs) across a question or approval checkpoint. Drain these waits and their continuations before downgrade. |
| `assistant:workspace-service-jobs-v1` | Require serving support before binding [personal service jobs](chat/14-guild.md#connected-service-jobs) to a held run. Older workers require child links for synthesis. Drain these waits before downgrading. |
| `assistant:workspace-result-correction-v1` | Require serving support before sealing a [length or credential correction](chat/14-guild.md#expected-values). Older workers require structured values and copy the prior reply into the correction. Drain pending corrections before downgrading. |
| `assistant:workspace-part-revisions-v1` | Upgrade all serving replicas before activating [reopened parts](chat/14-guild.md#work-and-return-routing). During overlap keep the first end. After activation let workers refresh each saved wait missing revision data from the complete parts list and history before trusting it. They restore delivery order on first read, including idle queues, and check earlier outcomes at synthesis. An outcome without a recorded presentation revision may repeat once. Before rollback stop new assignments and restarts and drain affected held parents, paused checkpoints, outstanding deliveries, rechecks and sealed submission retries through closure. Older servers ignore `presented_revision`, `open_revisions`, `parts_during_finish` and `delivery_deadline`. They can repeat results, accept historical ends, overlook work during submission and miss the absolute deadline. |
| `assistant:workspace-part-options-v1` | [Delegated work](chat/14-guild.md#work-and-return-routing). Require serving support to copy input, set dates or run limits, or queue a part behind active or multiple siblings. Drain pending creations before downgrading. |
| `assistant:workspace-tool-check-v1` | Require serving support before sealing a [tool discovery round](chat/14-guild.md#expected-values). Older workers would settle a blocked reply before checking tools. Drain pending discovery rounds before downgrading. |
| `assistant:guild-v1` | [Workspace registration and assigned work](chat/14-guild.md#availability). All supporting replicas advertise protocol support, including those without local configuration. Enabling `assistant:guild` or clearing a deny that restores access requires serving readiness. Configuration, personal flags and owner consent remain separate gates. Requester delivery and sending require separate capabilities. |
| `assistant:guild-requester-v1` | [Workspace creation and returns](chat/14-guild.md#work-and-return-routing). Require fleet support before reserving creation, delivering into the creating conversation or resuming a parent. This does not enable tools or sending. Drain pending creates, returns and held parents before downgrading. |
| `assistant:workspace-live-v1` | Require fleet support for [messages, questions and follow-ups](chat/14-guild.md#work-and-return-routing). Require the service’s `may_start_for` query on individual agents and lists first. This capability also enables department sharing. Narrow those shares and drain outstanding sends, questions and continuations before reverting. |
| `assistant:workspace-org-storage-v1` | [Organization ownership](chat/14-guild.md#organization-ownership). Readers distinguish organization shares and receipts. The `assistant:workspace-org-agents` flag follows `assistant:guild`. Inherited access still requires storage, execution and consent support at run time. |
| `assistant:workspace-org-execution-v1` | [Organization execution](chat/14-guild.md#organization-execution). Required alongside storage support to enable the flag or remove a deny that restores it. All serving executors understand organization authority, funding waits and answer slots. Execution also checks storage and consent support at run time, including for inherited flags. |
| `assistant:workspace-org-consent-v1` | [Organization ownership](chat/14-guild.md#organization-ownership). Require serving support for policy versions, reviewed public pins, administrator publication, exact action review and one-use continuation alongside storage and execution. Drain reviews and active work and withdraw organization publications before rollback. |
| `assistant:workspace-assignment-v1` | [Assignment choices](chat/14-guild.md#personal-sharing-and-consent). Require fleet support for wider assignment access and cross-owner work. Narrow active shares before reverting to owner-only publishers. |
| `assistant:guild-goals-v1` | Require serving support for [workspace goals and live facts](chat/14-guild.md#work-and-return-routing) before tool discovery and dispatch. Preserve the existing registration, requester and mode capabilities. Drain in-flight creates and child decisions before reverting. |
| `assistant:workspace-ask-notices-v1` | [Personal ask notices](chat/14-guild.md#answering-workspace-asks) require serving support for the delegated read profile before discovery or delivery. Older replicas ignore the isolated notice rows and top-level setting. |
| `assistant:guild-answers-v1` | [Workspace answers](chat/14-guild.md#answering-workspace-asks). Gate agent answers and shared start accounting on fleet support. Drain open answers before reverting to a worker that ignores them. |
| `assistant:workspace-routing-retry-v1` | Require serving support before requeuing a [refused routing answer](chat/14-guild.md#answering-workspace-asks). Older workers ignore the rejected choices and reuse the first answer key. Drain these retries before rollback. |
| `assistant:guild-action-arguments-v1` | [Workspace action arguments](chat/14-guild.md#permission-modes-and-waiting-for-a-person). Seal new paused calls only after all serving replicas can restore and clear them. Drain pending decisions before rollback. |
| `assistant:guild-modes-v1` | [Workspace permission modes](chat/14-guild.md#permission-modes-and-waiting-for-a-person). Require serving readiness before writing authorization checkpoints and resuming work. Drain pending decisions and resumed turns before reverting to earlier workers. |
| `assistant:guild-person-question-v1` | Require serving support before queuing a [question for the person](chat/14-guild.md#work-and-return-routing) or pausing for it. Drain pending sends, waits and continuations before rollback. |
| `assistant:guild-person-question-v2` | Require serving support before a [root holder](chat/14-guild.md#work-and-return-routing) can ask without coordinator appointment, read and creation access or an explicit workspace selection. Drain pending sends, approvals and resumed calls before rollback to v1. |
| `assistant:guild-recovery-v1` | [Workspace interruption recovery](chat/14-guild.md#worker-leases-and-input). Require fleet support before admitting a repeat or writing a restart pause. Drain pending pauses and recovery work before reverting to workers without these readers. |
| `assistant:org-agents` | Creation/configuration and use-oriented organization-agent discovery gate (`delegation_summaries`); direct use retains live membership/resource ACLs. |
| `assistant:org-agent-access-lists-v1` | Organization specialist access-list authoring. Effective flag enables, clearing an override that enables authoring, and each policy PUT require durable activation and live fleet support. |
| `assistant:operation-scopes` | Scope editing gate; stored scopes are enforced during authentication and execution with the flag off. |
| `assistant:machine-capabilities` | Capability editing and deliberate legacy-assignment materialization behavior; stored assignments and live machine ACLs retain their execution checks. |
| `assistant:machine-contexts` | Separated-context configuration; backend observations do not certify the node's OS implementation. |
| `assistant:live-turn-gate` | Conditional execution/route gate; channel and platform turn fences and conversation-key management denial retain their stronger unconditional checks. |
| `billing:refills-v1` | Schedule refill routes, discovery and reconciliation require this capability and `billing:claims-refills-v1`, exact readiness, allocations and the existing global flag. Upgrade all servers and workers before refilling. A fleet with only the claims capability can still serve offers. Stop running jobs and disable the flag before rollback. Older claims readers can spend ledgered grants but cannot transfer them or count them as schedule grants. |
| `billing:claims-refills-v1` | Upgrade every API server and billing worker and drain old processes before activation. With exact accounting ready and `BILLING_ALLOCATIONS_ENABLED` set, enable the global `billing:claims-refills` flag. It defaults off and changes live. Claims and automatic offer closure require current readiness. Before rollback, stop any refills, disable the flag and drain in-flight work. Keep readers that understand offer records and grant origins. |
| `billing:recipient-schedules-v1` | Recipient-cycle schedule readers and billing workers. New authoring, resuming a paused recipient schedule and the overview capability require this readiness plus allocation authoring. Pause every recipient schedule and drain upgraded workers before any binary rollback. |
| `permissions:execution-v1` | Explicit execution-contract reader. Per-person activation requires reader/dispatch/authoring; broad activation additionally requires enrollment readiness below. See [contract](EXECUTION_PERMISSIONS.md). |
| `permissions:execution-dispatch-v1` | Phase A coordinator, live egress fences and one-operation claims. |
| `permissions:execution-authoring-v1` | Part A assistant MCP/proxy proposal readers/writers, human decisions, retained-effect resume and legacy decision refusal. Every live writer must advertise support before activation. |
| `permissions:execution-authoring-v2` | B1 personal external-key, standalone LLM, native-key, watch and human voice-task proposals. Default connected waits never become background work; external background execution requires explicit async opt-in. Required for person/org/global activation alongside the existing capabilities. |
| `permissions:execution-authoring-private-conversations-v1` | Optional v3 assistant proposal reader/writer and explicit across-private-conversations choice. Gates v3 creation, decisions, resume and send; does not become a prerequisite for existing cohort activation or v1/v2 sources. Every live reader and worker must advertise support. |
| `permissions:execution-owner-continuation-v3` | Optional personal owner private/channel success-to-model handoff with independent original decision proofs, atomically joined handoffs, receipt reconciliation and v2 original-root covered-dispatch evidence. Gates eligible fresh personal owner root evidence, continuation-capable retained dispatch and atomic release after model preparation. Version-0 original/prospective-union intent and mixed-wake refusal commit with normal named-event admission before optional readiness work; only observed readiness promotes/joins an eligible v3 handoff. Fresh otherwise authorized effects on prior v2-marked or unmarked legacy roots retain one-send receipt-only behavior while optional readiness is unavailable; existing positive pending continuations refuse. Every reader, admission, dispatch, settlement and recovery worker must support v3; v1/v2 support is insufficient. Startup installs the versioned release indexes before advertisement. Disable execution cohorts and drain/cancel pending continuations and marked original tasks on upgraded workers before binary rollback; old binaries must not rejoin activated work. See [exact resume and recovery](EXECUTION_PERMISSIONS.md#exact-resume-and-recovery). |
| `permissions:execution-supervisor-write-v5` | Personal supervisor ledger-write protocol for both unmarked v1 and marked v2 owner-chat-only approvals. Durable activation and support from every live decision writer gate creation, delivery, DM decisions and final dispatch. Unready unmarked work uses ordinary PerRequest approval; marked work refuses execution. Disable marked admission and drain pending owner-chat reviews on upgraded binaries before rollback so an older decision writer cannot persist a false Allow/Deny. See [verified-owner channel proposals](EXECUTION_PERMISSIONS.md#verified-owner-channel-proposals-v4) for admission, decision, send, readback and rollback boundaries. |

| `permissions:execution-enrollment-v1` | Broad enrollment snapshot, scoped hints and live admission integration. Advertised by production heartbeats with complete auth/admission and Phase B integration. Required for global/org activation and clear-that-enables. |
| `assistant:org-instruction-v1` | Exact owner instruction or a single-use owner card before covered org credential effects, in every access mode. |
| `assistant:hosted-connect-intent-v1` | New assistant MCP and Plugins links persist immutable personal/platform intent; completion always enforces an existing lock. |

Admin enable writes return HTTP 503 (`security_readiness_unavailable`, code
12900) when durable activation is absent or a hard support check fails; advisory roster/drain conditions do not refuse an enable. Disabling remains allowed. Request-path reads
return the resolved boolean, preserving existing overrides, membership changes,
override clearing and defaults even if readiness later becomes unavailable.
Enabled gated reads emit `security_readiness_flag_in_effect_unready` only when
the capability cannot serve (`serving_ready: false`), at most once per flag per
minute cluster-wide. A local per-replica throttle runs before any diagnostic I/O,
then a shared rate window admits the serving-readiness report. The event includes
the flag key, user ID, strict `blockers` and actionable `serving_blockers`, with
the user as audit actor. An activated capability serving with roster warnings
emits no per-flag event: the same serving report schedules the shared daily
roster-warning diagnostic described above. Healthy reads retain the existing
diagnostic command count. Readiness report or rate-window errors
are debug-logged and do not fail requests. An effective false value retains
existing flag-off behavior and does not erase stored policy.

Discord socket acquisition and renewal use serving readiness; roster warnings
alone do not stop an activated socket capability. Hard readiness loss stops it. Flag resolution
itself remains unchanged. Disable ingress and drain its socket holders before
rolling back to writers that do not coordinate the gateway handoff; see
[Discord relay setup](CHANNEL_BOT_RELAY.md#discord-ordinary-chat-and-interactions).

`assistant:channel-media-v2` gates new owner ingestion for Discord, Slack,
WhatsApp and X relay sources under the existing `assistant:channel-media` flag.
It is an execution capability, not a separate feature flag: admission and
fetch/bind rechecks require serving readiness after durable activation with all hard checks passing.
Lark/Feishu/Telegram retain their existing owner-media gates. No guest-media
authority is added. Keep upgraded workers until accepted media drains before
binary rollback; see [channel media](chat/10-uploads.md#channel-rollout-and-rollback).

The `approval:required-web-v1` capability is **diagnostic**, not an enforced
activation switch. Required approval is implemented by every upgraded process
without waiting for the readiness report. Drain and upgrade every serving
replica before relying on the new default and web fallback. A capability row
does not fence an old binary and is not a substitute for that cutover.

## Platform operation-policy cutover

`PLATFORM_REQUIRE_OPERATION_POLICY` starts false. The first startup observation
with it true persists `security_rollouts/platform-policy-v1` before registering
that process or serving traffic. This marker is sticky and does not expire.
All actor-addressed catalog master-credential authorization then requires the
executing process and every live generation to support this capability
and have the setting true. Initial capability activation is immediate on a clean roster or follows the
hard-blocker-free settle window; both paths retain every platform-policy hard check.
Subsequent credential use may tolerate roster warnings with durable activation evidence.
The sticky marker is enforcement intent, **not** activation evidence. A false-local
process must refuse even after the true sibling's heartbeat expires.

Readiness also inventories active master-capable catalog rows: authenticated
rows with explicit platform-key configuration or `requires_user_credential=false`.
This conservative superset excludes inactive and no-auth rows. Every selected
row needs an explicit `proxy_operation_policy`; no credential bytes are read.
Missing/null policy blocks readiness. An explicit empty rules array is counted
separately, is ready as configured, and denies all actual operations through
the existing operation evaluator. Server-chosen master-credential consumers
retain their separate existing contract.

Prepare the catalog policies before enabling this variable.
Once cut over, policy/configuration hard checks must pass to recover serving; no
roster or drain declaration is required. Changing an env value to
false, losing a heartbeat, or waiting for a lease does not downgrade enforcement. A deliberate rollback requires full
maintenance drain and an explicit deployment/data recovery plan; the product
does not automatically clear this marker or provide a live downgrade command.

## Named approvers for organization services

`approval:org-service-named-approvers-v1` defaults off. Deploy the enforcement readers to every serving API and worker generation. In `GET /api/v1/admin/security-readiness`, check that this capability has `activated: true` and `serving_ready: true`, then enable the flag for the intended cohort. The approvers GET reports the effective availability for the requesting Admin. Loss of live support closes PUT even for an already-enabled cohort.

To stop edits, disable the flag. Saved lists, request revisions and reusable grant cutoffs remain enforced. After the first named list is saved, the oldest supported rollback target is a release containing the #2996 readers. Rolling back to that release removes the authoring endpoints.

## Required approval and delivery

A user with no stored global preference has global approval **Off**: no
operation needs approval because of the global setting, so a new account works
with no configuration. Approval applies only after the owner chooses it.
Explicit stored `approval_required=true` means **All requests** and stored false
means **Off**. **Writes only** (reads pass; writes and destructive operations
require approval) is stored as `approval_writes_only=true` with
`approval_required` absent. A stored boolean always wins over the Writes only
marker, so replicas that read only the boolean agree on All requests and Off.
Lazy channel creation, including tool approval, stores neither field and uses a
300-second timeout; missing timeout fields retain the legacy 30-second timeout.
Per-service and org policies, Deny effects, auto-connected exemptions, Session
bypass, guest restrictions, and scheduled/durable checks keep their precedence.

Existing stored booleans keep their meaning, including the unmarked true rows
from the unreleased W9.3 build. A Writes only choice made before the marker
existed was stored as an absent preference and cannot be told apart from never
choosing, so those accounts read Off; an owner who wants Writes only selects it
again. There is no backfill.

Replicas without the marker reader treat an absent preference, and the marker,
as Writes only. During a rolling upgrade they are therefore stricter for
accounts without a stored preference, and a rollback restores Writes only for
those accounts. A Writes only choice saved through such a replica leaves no
marker and reads Off after the upgrade.

When approval is required, a pending request is persisted before notifications
are attempted. Missing registration, absent provider credentials, invalidated
tokens or transient send failure leave it pending. Users can approve or reject
in `/approvals/history`; the normal and empty views expose **Refresh** to
discover requests created after the page opened. Expiry or rejection does not
execute the operation. Registration and last-channel removal never suspend a
stored required preference.

Notification settings distinguish these facts:

| Field | Meaning |
| --- | --- |
| `global_approval_mode` | `off` (also the unset default), `writes_only`, or `all`. |
| `approval_required` | Compatibility flag: true for writes-only/all, false for off (including the unset default). Legacy boolean updates explicitly select all/off. |
| `approval_suspended` | Always false on this implementation; retained for older clients. |
| `approval_web_available` | Explicit true confirms this server implements required web decisions without delivery. |
| `approval_delivery_configured` | An enabled registration has matching initialized provider configuration. Delivery may still fail. |

Clients must preserve unknown values when talking to older servers. An absent
web capability or a true legacy suspension flag must not be displayed as a
guarantee of web-only enforcement. Keep a working notification channel until
the upgraded server explicitly confirms the new contract. Ordinary client UI
changes do not alter the separate mobile dependency remediation constraints.

## Protected org use and assistant hosted intent rollout

The default-off capabilities `assistant:org-instruction-v1` and `assistant:hosted-connect-intent-v1` use the same admin enable readiness checks for global, org and user overrides. Deploy compatible backend readers and the frontend first: they must understand `org_connection`, preserve its pending cards/controls in Full, and read defaulted intent locks/receipt fields. Every observed API/admission, executor, job/watch worker and link-completer must support both capabilities; their durable recording and serving readiness converge automatically before enabling the rules or locked writes. Old binaries must not rejoin after activation. Flag disabling is not a binary rollback plan.

Legacy selection rows have no positive owner provenance and never become instruction. New exact org bindings omit only mode preference, so pending cards remain redeemable after Auto-to-Full; old bindings are revalidated and may require a fresh exact card. New bounded jobs/watches persist server-owned instruction receipts. Old org jobs without proof refuse and require a reviewed replacement command; old org watches pause for an owner card covering the existing remote operation's declared status/result/cancel lifecycle. Old automatic Full receipts are insufficient. Legacy connect links default the lock to false and retain completion overrides; locked links enforce intent even if the write flag is later disabled. Complete deployment and activation evidence belongs in the implementation/PR review report; do not infer a drained writer from a green load-balancer health check.

## Execution-permission broad cohorts

Global/org enables require durable activation and live support for `permissions:execution-v1`, `permissions:execution-dispatch-v1`,
`permissions:execution-authoring-v1`, `permissions:execution-authoring-v2` and
`permissions:execution-enrollment-v1`. The
last capability also gates clear-that-enables; explicit disabling is always allowed.
Pilot orgs can inspect the admin flag response's scoped reconciliation progress.
Global activation uses bounded snapshot hints and never rewrites the population.
Auth adds no reads; fresh candidates resolve the live flag before marked admission.

For rollback, disable every effective cohort, including explicit org/user enables,
then drain marked tasks, proposals/resumes and Phase B descendants on upgraded
binaries before rolling back. Global false alone does not override a user/org true.
A racing admitted send may finish; flags are rollout controls, while saved permission
and claim fences remain authority. Off→on may resume pending valid marked work,
never a consumed/uncertain claim. See [enrollment contract](EXECUTION_PERMISSIONS.md#global-and-organization-enrollment).


Machine execution-permission authoring additionally requires
`permissions:execution-authoring-machine-v1`. Its closed Machine source and
retained-adapter variants are not readable by B1-only servers, so deploy every
API/worker reader before allowing these rows. This gate applies only to Machine
proposals; existing B1 sources remain available. Node-side
`machine_execution_approval_v1` negotiation is separately required and defaults
off when absent. Old nodes keep legacy prompts indefinitely. Drain/remove all
Machine-variant proposal rows, including terminal receipts, before a binary
rollback to readers without this capability. Disabling authoring never converts
a retained occurrence into a legacy request or permits another send.

`permissions:execution-authoring-channel-v1` is an optional v4 channel source,
review and result-delivery capability. It is not a new prerequisite for existing
web/v1/v3 or B2/v2 cohorts. Upgrade all API replicas/workers, deploy the monotonic
channel/settings policy writers and outbox cleanup. Observed support and durable
activation then allow this capability to serve without a drain declaration. Fresh unready sources stay legacy;
existing marked work refuses at task/decision/send/delivery barriers. Disable
and drain on upgraded binaries before a binary rollback. The saved permission
remains v1 with a Channel audience; it never becomes a private permission.

## Platform model foundation

The default-off `assistant:own-model-keys` capability gates
[personal model keys](PLATFORM_MODELS.md#personal-model-keys).
Enablement and serving require this capability and the assistant bridge,
registry, pricing, execution, image, family contract and hosted intent gates.

`billing:model-resolution-v1` requires recorded activation and live serving
support for [post-disconnect streaming and automatic review](PLATFORM_MODELS.md#pr-3-execution-contract).
Upgrade all executors, reconcilers and ledger readers before activation.
Unsupported live replicas pause new automatic releases. Existing intent and
terminal reservation recovery continue. Retain compatible ledger readers on rollback.

Reviewed write-offs also require serving readiness for `billing:model-review-v1`.
All ledger readers must recognize zero-credit reviewed memos before activation
and on rollback. Older replicas can continue automatic resolution during rollout.

PRs 1–3 advertise `inference:platform-model-registry-v1` for registry/entitlements,
`billing:model-prices-v1` for exact tariffs and `inference:platform-models-v1` for
the bounded stateless Chat executor. They do not advertise the paired NyxAgent
`assistant:platform-models-v1` contract. The default-off
`inference:platform-models` flag cannot be enabled until all required local and
fleet capabilities are implemented and ready. Reads and disabling remain usable.
Upgrade and drain every credential consumer before enabling model-only catalog
records: old replicas ignore their additive purpose field. The restriction remains
enforced when the flag is off. See [the registry contract](PLATFORM_MODELS.md).

PR 3b additionally advertises `inference:platform-model-images-v1`. Certified
image-tariff authoring and image execution require that capability across the
fleet, in addition to the existing model gates. Text execution and historical
text tariffs do not acquire an image dependency. The assistant guard remains;
this capability does not advertise `assistant:platform-models-v1`. No new
environment setting or automatic model/rate activation is introduced.

### Channel listening and forwarding

`channel:listen-forward-v1` requires observed support on every live executor
and durable activation for writes to channel or chat `listen_only` and bot
`forward_url`, including resets. Saved settings apply independently of
readiness. Older readers ignore the optional fields and retain their existing
reply modes. Keep supported executors in service while any settings are saved.

### Channel guest media

`assistant:channel-guest-media` is a separate default-off flag and replica
capability. Its readers also require `assistant:channel-media-v2`: Stage A alone
is insufficient to enforce the exact-current-turn guest boundary. Both capabilities
must be recorded and supported by every observed API/async worker before a linking
person opts in; no roster/drain declaration is required. Flag-off denies new guest
fetch/model reads, including model-setup waits, without deleting retained
human-owner uploads. Retention and erasure continue normally.

### Guest file handoff

`assistant:guest-handoff` is a default-off per-person flag and an independent
fleet readiness capability. Require both for the specialist owner on save and
admission. Delivery additionally requires [channel guest media](#channel-guest-media).
Clearing stays available during rollback. Disable and drain before downgrading.
See [machine authority](MACHINE_NODES.md#guest-file-handoff).

### Platform model family contracts

`inference:platform-model-contracts-v1` gates authoring and executing the new v2
family/transport fixture digests. Historical v1 tariffs keep their gates and
immutable digests. New tariffs use existing fields only, so old readers can
inspect rows, but old selectors/certification reject v2 before send. Observed
API/worker support gates activation automatically. New executors recheck the live
fleet before private credentials/funding and at dispatch; assistant callbacks
share these checks. Admin readiness includes the capability for affected models,
and public executable-price/image projections fail closed while it is unready.
See [platform models](PLATFORM_MODELS.md#current-models-through-versioned-api-contracts-2274-follow-up).

## Organization guest Grants cutover (#2366)

`nyxbot:org-guest-grants-v1` gates cap removal and explicit Grants adoption.
Verify it with `GET /api/v1/admin/security-readiness` after all observed API, proxy/MCP/LLM and queued/delivery workers support it.
No new environment variables or feature-flag policy are introduced; the existing
`nyxbot:org-specialist-channels` flag/readiness still applies.

- Unready/mixed fleet: retain cap/list enforcement; no adoption. Old binaries
  ignore additive markers and continue enforcing their original fields.
- Ready: remove the daily cap on every binding; preserve each legacy service list
  until its admin explicitly adopts saved Grants for all linked bots.
- New ready bindings: guest-off; enabling uses Grants (including default Use).
- Hard serving-readiness loss: use retained legacy restrictions; continue settling all holds. Roster warnings alone preserve already activated Grants execution and explicit adoption.

A green fleet cannot detect invisible pre-observation workers; the observation
floor above still applies. Rollback disables guests and drains/settles work on upgraded
binaries before downgrade. Cap-free spend and all legacy settings remain retained;
old code may refuse above-cap admissions or changed digests. Never reset spend or
silently regenerate legacy authority to make rollback permissive.

## Personal approval rules

`approvals:personal-rules-v1` advertises key-aware personal readers, exact policy
editing, revision checks, disabling and atomic/clearable policy durations.
The capability participates in the normal fleet observation and durable activation
protocol described above.

Before authoring new personal fields, upgrade every serving replica and worker and
retire older generations. `GET /api/v1/approvals/capabilities` exposes
`personal_rules`, which reflects the serving assessment.
Until readiness is reported, NyxBot keeps basic protections, ordinary edits and
removal available but disables key limits, disabling and per-policy days. An old
server returns 404 for this endpoint and the UI treats those newer controls as
unavailable; it must never send key-limited Allow, disable or per-policy-day
payloads based on a version string or a cached assumption. Updated backend writers independently require the
same fleet capability. Invalid data fails validation without policy/grant changes.

This is a reader/writer rollout, not a data migration. Existing policies, grants,
pending requests, history and connections remain stored and keep working.
Legacy clients keep their semantics: `default_effect: null` without
`expected_revision` leaves the fallback unchanged, a default-only create remains
valid, and DELETE without `expected_revision` still revokes every grant for the
service and expires pending grant-mode requests.
Do not restart an older binary after authoring new policy fields: it cannot enforce
those fields or carry personal rule membership through Agent Key rotation, even
though updated replicas detect its missing capability. Disable
new authoring and drain all readers before any coordinated rollback that removes
or converts the new policy data. No rollout tool mutates policy or connections.

## Billing usage receipt continuity

`billing:usage-receipts-v1` gates observational comparison only. The lease holder
checks its durable activation and retained generation heartbeat rows once per
comparison pass; the heartbeat itself adds no command. An unsupported capability
or unknown protocol observed since the interval began resets its generation,
even if that process stopped between checks. A new interval starts only when
activation exists and no unsupported generation is live. Heartbeat rows expire
after seven days, so a successful-check gap of six days also resets the interval,
with a one-day safety margin. Short deployment gaps do not reset it. Failed or
unreadable checks compare nothing and leave the interval unchanged.

Only provider periods beginning strictly after this interval may be compared.
Rollback to an observed build without capture invalidates the overlapping period;
roll-forward must establish a new interval, even when activation survives. A failed
look is not evidence of rollback. Initial heartbeat publication precedes workers
and HTTP serving. The observation-floor limitations above still apply to invisible
pre-protocol builds. No lease checkpoint, manual activation or provider total can
certify missing history. Delivery, admission and money are unaffected.

## Handovers

[Administrative takeover](ADMIN_OWNERSHIP_TRANSFERS.md#administrative-takeover)
uses the default-off `handovers:admin-takeover` flag for the initiating
Admin with current membership overrides. Flag enablement and execution
require serving support for `handovers:admin-takeover-v1`,
`handovers:combined-offer` and `handovers:reconnect-v1`. Enable the combined
flag and applicable kind flags for the Admin. Deploy authority checks,
membership reactivation, notification delivery and receipt readers to every
replica first. Disabling takeover hides initiation and stops new previews,
offers, detail review and first acceptance. Shared decisions, source history,
receipt reads and recipient reconnect retain their own gates.

Pre-takeover combined readers ignore the additive departure fields. They
can show an ordinary invitation without Admin attribution. They rebuild
the graph using the actor as source, so the takeover version cannot match.
They can still close offers without the required events or reactivate
membership without cancellation. Before rollback disable the flag, drain
in-flight requests and keep compatible decision, membership and notification
writers until the last draft (30 minutes) and invitation (24 hours) have
closed or expired. Verify delivery work and pending takeover rows have
drained, including TTL lag, and let the security effect relay finish.
Retain compatible history and checklist readers for completed transfers.
Earlier readers lack administrative attribution and may misinterpret
`connect_bot` checklist actions. Follow the bound-link
drain below when rolling back reconnect support as well.

`handovers:combined-offer` is a default-off personal flag with a same-name
serving capability. Require all serving replicas to support hidden previews,
whole-offer decisions and atomic publication before enabling. The sender's
individual kind gates still apply. Disable the flag to stop new reviews,
offers and first acceptances. Keep compatible readers and decision writers
through the last draft and invitation deadlines, and retain channel recovery
and receipt readers. [Decline and withdrawal](ADMIN_OWNERSHIP_TRANSFERS.md#asset-api)
retain the closure readiness requirement independently.

`handovers:reconnect-v1` requires compatible serving replicas before issuing
or consuming reconnect consent. Deploy completion, callback, erasure and
automation writers before enabling combined offers. Bound links use
`handover_pending`, which legacy readers reject and legacy pending updates
cannot claim. Loss of readiness blocks installs. Pinned authorization has
the standard 30-minute finalization grace. The expiry sweep includes bound
links. Before rollback disable combined offers, drain in-flight setup and
stop link writers. Expiry by time alone leaves unreadable stored rows.
Run this one-off update in the deployment database before starting any
older binary, then verify that the count is zero.

```javascript
db.connect_links.updateMany(
  { status: "handover_pending" },
  { $set: { status: "cancelled" },
    $unset: { handover: "", completion_claim_id: "", completion_claim_at: "" } }
)
db.connect_links.countDocuments({ status: "handover_pending" })
```

Keep enforcing automation writers until all transferred setup markers
clear. Older activation code can select by slug alone.

## Automation transfers

`automations:ownership-transfer` defaults off. Deploy enforcing readers,
writers and workers throughout the fleet. Check `serving_ready` for this
capability before enabling the flag for senders. Lost readiness hides the
action and blocks new moves. Disable the flag before rollback and retain
readers that enforce [paused setup](NYXBOT_SCHEDULES.md#transferred-automations)
while any transferred automation awaits review.

## Specialist transfers

`assistant:specialist-transfer` defaults off. Deploy readers and writers, verify
`serving_ready` for that capability and enable the flag for the giving person.
Authorization, preview, proposal and acceptance require support. Disable before
rollback. Outstanding proposals expire normally. Keep enforcing readers for
organization lists and bot generations and keep gateway cleanup running.

## Organization specialist access lists

Deploy the enforcing readers and workers before the authoring release. Keep
`assistant:org-agent-access-lists-v1` off until every process that can admit,
execute or deliver specialist work enforces saved restrictions. On the
authoring release, check the capability’s `serving_ready` in
`GET /api/v1/admin/security-readiness`, then enable the flag for the desired
cohort. The PUT resolves the flag for the Admin in the specialist’s owning
organization. A missing activation or an unsupported live generation makes
GET report `authoring_available: false` and PUT return HTTP 403.

To roll back, disable authoring at the effective scopes and deploy the
reader release (#2977) or another release that enforces both lists and their
revisions. Disabling the flag preserves each saved policy and outstanding
revocations. Keep pre-reader replicas out of ingress, execution and delivery
while restricted data or work exists. Heartbeats can assess only observed
generations. See [organization specialist agents](ORG_AGENTS.md).

## Channel guest audience rollout

`nyxbot:guest-audience-v1` is a default-off global flag. With it off, ordinary
channel settings govern fresh events. Configure the pilot while the flag is
off using `GET` or `PUT /api/v1/admin/feature-flags/nyxbot-guest-audience/pilot`.
An absent or empty selection includes zero bots. A named pilot selects up to
100 bot IDs. The explicit fleet choice selects present and future opted-in
bots. Existing bots with no saved setting are off. Newly created bots
save on even while the global flag is off. Reconnects, retries and ownership
transfers preserve the existing setting. Both switches and rollout membership
must permit fresh guest work. Enabling uses the fleet serving-readiness
gate described above.

Before enrollment, inventory affected installations, workflows, skill pins
and relay keys. Maintainers may prepare an exact draft revision. Activation
rechecks its ownership, permissions, verified destinations and pins. A stale
draft keeps that bot in ordinary mode with a visible reason. A bot with no
prepared or applied policy starts with zero guest data grants and the
documented attached-skill defaults. An external binding that uses a shared
key stays in ordinary mode until a dedicated key is assigned.

Disabling or clearing the global override commits an activation generation
change. A fresh legacy message can take its ordinary channel conversation and
capacity slot while the previous add-on turn settles. The add-on reserves a
separate conversation for each actor, room, audience, generation and policy
revision. Each bot also has a revision. Switching that bot off and on invalidates its earlier
work while the other enrolled bots retain their own revisions. NyxID rotates the assistant key for every add-on source and rebuilds
NyxAgent context from the bounded recap of that conversation. The old key
cannot authenticate against a later source. Retain upgraded workers during
rollback so they can terminate queued work and settle already dispatched usage.

Preserve each provider’s acknowledgement and retry contract. An unreadable
authoritative selection supplies no execution or delivery authority, and
transient failures stay retryable. External callbacks use their original
authenticated inbound receipt and reply identity. A proven obsolete late
reply is suppressed and settled terminally with the provider. Test retry and
durable recovery for each pilot transport before enrolling it.

Retained setup waits use the encrypted event record with a separate field
and context version for add-on work. Upgrade the readers, then follow the
existing contextual-writer cutover and migration procedure. Before a binary
downgrade, turn off the add-on and keep upgraded workers until admitted work
has terminated, replies are suppressed and dispatched usage has settled.
Compare flag-off behavior and the full integrated backend suite against the
current dev baseline. Record fixture results and authorized live Telegram,
Lark/Feishu and Discord acceptance separately.
[Channel guest access specification](CHANNEL_BOT_GUEST_ACCESS_SPEC.md)

## Device user code storage

The release advertises `devices:user-code-hmac-v1` for headless device-code
enrollment (`/api/v1/devices/code/*`). Every upgraded reader accepts both
stored formats. Until every observed live generation supports the capability
and readiness records durable activation, new enrollments keep the existing
user code format.

After activation, new enrollments and their rotations store a domain-separated
HMAC of the user code in the existing indexed field, with a random display
nonce. The signed poll rebuilds the current display code from the device code
and nonce, and approval hashes the normalized code and accepts only the current
generation. Enrollments created before activation stay redeemable for their
15-minute approval window. After activation, wait for pending hash-format
enrollments to expire before reintroducing older binaries, or have those
devices start enrollment again. See [device-code binding](device-code-binding.md).

## Nyx Programs

The personal flag `mcp:programs` defaults off. Enabling it requires
`mcp:programs-v1` across the serving fleet. Live execution and delivery
recheck the same capability. See [programs rollout](NYX_PROGRAMS.md#11-switch-readiness-and-rollback).

## MCP session identifier storage

The release advertises `mcp:session-id-hash-v1`. Every upgraded reader accepts
the client's existing wire ID and resolves its domain-separated hash first,
with a literal fallback for legacy UUID rows. Until every observed live
generation supports the capability and readiness records durable activation,
issuance retains the raw key. Rollback before activation preserves compatibility.

Activation and pre-activation issuance serialize on a shared fence in
`security_rollouts`. Subsequent sessions use only hashed storage keys.
A bounded sweep migrates each existing session, its slot and its notification
keys in one transaction. Activity and migration can retry against the committed
identity. The parent NyxID login keeps its own identifier. The client continues
to use the original wire ID.

New MCP session audit events use the hash. Historical chained events retain
their original values. Every session issued before activation ends by seven
days after the first activation timestamp, including sessions awaiting migration.
A client then reinitializes with its live credential. Old binaries must not
rejoin after activation. If the fleet rolls back below this release, older
readers cannot resolve hash-only sessions and their clients must reinitialize.

## Skillset template readers and writers

`assistant:skillset-templates-v1` advertises readers and writers that retain
`AssistantAgent.skillsets`, its metadata and `AssistantConversation.gallery_skillset`,
including whole-document steering updates. Native skillset Start and attachment
writes independently call `require_serving`; missing activation or unsupported
live generations return `security_readiness_unavailable` (503). Overview reads
need no readiness gate. There is no additional feature flag.

Upgrade every serving API and worker before writing these fields. Missing
skillset fields deserialize as empty/absent, and single-skill launches retain
their existing contract. A loss of serving readiness refuses new writes without
rewriting stored pins or launch history. Keep compatible readers and writers
while skillset launch threads exist; disabling new starts does not make older
whole-document writers safe for those threads. See the
[skillset template contract](SKILL_TEMPLATES.md#skillset-templates).


## Curated template catalog readers and writers

`assistant:skill-template-catalog-v1` advertises DB-backed template lookup,
curator revision fences, first-Start binding checks and anonymous reconciliation.
Curator writes and publication call `require_serving`; unsupported live
generations or absent activation return `security_readiness_unavailable` (503).
Catalog reads do not activate readiness or publish entries.

Deploy and drain older compiled-catalog API/workers before curator publication.
New replicas initially have draft seeds and show an empty Learn; old replicas
continue showing their compiled entries during the mixed fleet. Once readiness
is active, a first-party human admin verifies, reviews and publishes the eligible
DB entries. A loss of readiness refuses new curator writes without changing
saved launch references or default skills. Keep compatible readers while DB
catalog bindings are in use. See the [catalog rollout runbook](SKILL_TEMPLATES.md#rollout).
