# CMA Worker v1 NyxID Design

## Goal and scope

Implement one personal-owner Sandbox slot for resources created through this NyxID instance, durable creation and Agent references, model-facing CMA operations, first-party Sandbox management, and a cloud assistant Conversation/Desktop view. The existing `cma_operation` and assistant watch path remains responsible for returning task results to the originating chat.

This document describes the implementation contract; it does not itself establish that every target-deployment scenario has passed.

The work includes backend persistence/admission, the catalog gateway with remote OpenAPI discovery, native attachment and read-only guidance bridges, feature-gated frontend routes, history/events, and an RFB Desktop viewer. It does not change CMA's production quota or callback producer, remove Remote Machine, introduce Agent pooling, import externally created resources, add a Sandbox-level Desktop API, or introduce separate compute billing. CMA's own account limits remain independent; origin-aware upstream quota is not required.

## Durable records and creation identity

`assistant_cma_sandboxes` stores an owner/service-bound local reference, optional remote Sandbox ID, local label, admission and observed states, occupied-slot flag, generation, capability/capacity facts, and retirement timestamps. A partial unique index on `user_id` where `occupies_account_slot=true` protects the local account slot across chats, roles, keys and connection aliases. Only server-written creation provenance (`source=nyxbot`) establishes a NyxID-created resource. Legacy discovered/claimed/conflict references are excluded from management and parent resolution; stale external occupancy is released only when it has no creation/recovery identity. Direct CMA resources and another NyxID deployment do not consume this allocation. Raw catalog proxy reads retain CMA's response and may list external resources.

`assistant_cma_agents` stores the exact owner/service/remote-Agent identity, immutable parent Sandbox/Workspace/Worktree IDs, the parent generation, safe profile/status observations, and bounded chat/turn/watch metadata. Its partial unique remote-identity index prevents duplicate references. Source chat metadata is attribution, not an exclusive ownership binding. The Agent execution DTO does not expose that metadata or encrypted creation material.

`assistant_cma_creations` stores each allocation intent separately from chat and watch retention, including Agents created inside an existing parent. It binds the personal owner, catalog service and catalog execution fingerprint, original HTTP method/path, stable idempotency key, exact request hash, local Sandbox/generation, optional selected Workspace, submission state, and any observed lifecycle/Agent/Sandbox IDs. New creation records and same-key retries use the validated catalog fingerprint, so receipt confirmation and recovery compare snapshots from the same source. The `nyxid:cma-management-execution:v1` algorithm is unchanged: normal old records admitted when connection and catalog fingerprints matched remain compatible while the catalog is unchanged; actual catalog drift still refuses confirmation or replay without overwriting the saved fingerprint. It also stores a revision, submission generation, first-dispatch time, and recovery-check time. Required and optional dates use the repository's BSON datetime helpers; encrypted bytes use the BSON byte helper.

All three collections use MongoDB's default field-based index names; uniqueness and partial-filter constraints remain defined by their index specifications.

Creation hashing and envelope encryption preserve the **exact original outbound request bytes**, including whitespace, object order, and JSON escapes. JSON parsing validates structure, size and prohibited transport credential fields without rewriting those bytes. Recovery never normalizes a body or silently substitutes a new idempotency key. Each encrypted record uses its own `RecordContext` and does not appear in API DTOs, logs, audit metadata, or `Debug` output.

Creation writes commit with the persistent account-erasure fence and a write to the exact parent generation. `agent_reference_version` serializes parent/reference changes with receipt association. Creation-local `submission_generation` advances only when an explicit no-resource result allows the same intent to be reacquired; it rejects late replies even when an existing parent Sandbox keeps its generation. All three collections participate in personal erasure and startup index creation.

An exact creation receipt is associated with its original local reservation transactionally. Compatibility handling can fold a legacy metadata-only duplicate into that reservation while preserving its permanent key, label/retirement intent and Agent generation bindings; discovery never manufactures new creation provenance. Timeout, 404, missing inventory entries, failed provisioning, paused state, and permission loss do not prove that a resource was absent or retired. Only an authoritative no-resource refusal or an exact `retired` read can release the appropriate slot. Separate creation ciphertext is cleared after confirmed resource completion or confirmed no-resource; Sandbox recovery material is cleared on confirmed no-resource or retirement.

## Retry and observation rules

CMA has two different idempotency contracts:

| Creation endpoint | Remote identity | NyxID retry rule |
| --- | --- | --- |
| `POST /api/v1/agents` | Permanent lifecycle operation ledger | An explicit replay retains the original key/body and creation identity, subject to live owner, deployment, generation, and retirement checks. |
| `POST /api/v1/sandboxes` | Generic command cache with 24-hour retention | Uncertain replay is allowed only within a conservative 23-hour window from the persisted first dispatch. |
| `POST /api/v1/workspaces/{id}/agents` | Generic command cache with 24-hour retention | The same 23-hour fence applies; creating another Agent must not be confused with recovering an old request. |

A saved direct Sandbox/Agent receipt switches recovery to observation instead of another POST. Unknown legacy generic records without a dispatch timestamp fail closed. A clock rollback cannot extend the retry window. Expiry retains the slot and original recovery material; it does not authorize a new key or allocation. Proven no-resource reacquisition resets the dispatch timestamp while advancing the submission generation.

Sandbox list/detail refresh calls bounded, read-only recovery over saved lifecycle/resource IDs: at most eight records, a three-second observation budget, and a short persisted polling cooldown. This recovery survives chat deletion and watch expiration. It never resubmits a creation request. A lifecycle response must match the saved operation ID; its resulting Agent is read live and checked against the original parent and any explicitly selected Workspace.

The Agent lifecycle and older generic Sandbox command use different idempotency contracts. A generic-command refusal suggesting a new key does not prove a lifecycle same-key incompatibility. NyxID never silently rotates the approved key/body. First credential setup followed by exact request recovery remains deferred and lacks a never-delegated test account; successful lost-receipt recovery does not cover that prerequisite.

## Services and final dispatch

- `assistant_cma_gateway` defines the typed `CmaGateway` boundary and production `CatalogCmaGateway`. The production adapter resolves the canonical active `cma` catalog entry, validates the personal owner and live catalog access, requires its supported signed-identity/HTTP configuration, pins service identity and execution fingerprint, and sends bounded requests without redirects. Upstream authorization loss becomes an unavailable observation; an explicit local owner mismatch remains forbidden.
- `assistant_cma_sandbox_service` owns slot reservation, exact-byte Sandbox recovery storage, created-resource filtering and refresh, safe DTOs, local labels, lifecycle commands and confirmed retirement. It does not import or claim external resources.
- `service_dispatch_registry` selects protection once for REST/MCP from the strictly resolved `ProxyTarget.catalog_slug`. Only after selecting protection does it canonicalize the admission path and prepare its effective headers. Ordinary services retain their existing global path-safety checks and forwarding semantics, including trailing slashes and legal percent encoding. Catalog connections carry the authoritative catalog ID and slug; missing or unreadable catalog records fail resolution. A private neutral admission binds the policy, authenticated actor, resource owner, UserService, credential connection, destination and parsed base URL. Every common HTTP wrapper verifies the admission against its current trusted caller and target, including calls without admission. Protected targets refuse missing/mismatched admission, missing callers and streamed request bodies; ordinary targets accept no admission or explicit `Unprotected` without a guard.
- `assistant_cma_admission` implements `ServiceDispatchGuard` directly. Its `before_send` checks the final built request and persists dispatch state; `observe_response` records the receipt before later observation completes resource association. The registry owns policy selection and credential construction; the generic proxy knows neither CMA paths nor its permit type. Existing HTTP egress, billing, resource-proof and execution-permission fences remain independent. Local rejections, transport errors and failures after a received response retain their existing dispatch-stage classifications. Lifecycle creation, direct Sandbox creation and workspace Agent creation preserve their existing quota, same-key/body binding and recovery rules. Reads do not reserve capacity; writes require the supported personal context and a NyxID-created parent, or the verified pre-tracking proxy exception below, when applicable.

Ordinary CMA REST/MCP admission and final dispatch bind the resolved catalog service ID and exact actual base URL to the catalog deployment. They allow stable differences between the connection's identity configuration and the catalog's identity configuration, including the three identity include flags. The request still uses the resolved connection's identity configuration, and applicable generic approval/execution checks continue to compare that connection with its live authority. The gateway pins the complete catalog fingerprint within each operation, and creation confirmation/recovery compare the persisted catalog snapshot with the live catalog. Native catalog-snapshot checks retain that complete fingerprint comparison. No identity defaults, production configuration or creation retry windows change.

CMA classifies the once-decoded policy path and binds a parsed URL built from
the actual admitted wire path and query. Immediately before the send, the guard
compares the final request URL to that binding along with the method, body
digest and applicable idempotency key. This also applies to read operations.

Concrete and universal MCP calls retain the typed provider outcome through async submission tracking. `ProviderOutcomeUnknown` produces the existing `submission_uncertain` reason; a proven unreachable provider or pre-dispatch refusal retains `submission_failed`. The existing card renders uncertain submission as unconfirmed. This classification does not release a creation's slot, change its original key/body or authorize a new attempt.
- `assistant_cma_agent_service` registers owner-authenticated observations and resolves exact local Agent references. It validates immutable parents/generations and exposes safe detail and Desktop capability projections. It does not choose, create, or delete an Agent itself.
- `assistant_cma_tools` provides the native bridges. Its live grant/key/access-mode/input checks run at the actual gateway request boundary, including real paginated queries and attachment JSON.

Creating an Agent with an existing Sandbox or Workspace verifies a NyxID-created parent for the same owner, or uses the verified pre-tracking proxy exception below. Existing Agents do not prevent additional Agents within that environment. Configured CPU/memory is read from the exact pinned profile or verified owner runtime allocation. The first complete positive pair and its source are persisted for that creation identity; later lifecycle reads skip capacity enrichment and preserve the saved values through pause, revive and unavailable observations. Initial enrichment has at most eight reads and a two-second budget per call, not an overall management-request deadline. Missing or unverifiable capacity remains unknown without making resource management unavailable; values are resource specifications, not utilization or charges.

A retirement intent closes new Agent/task admission. Known cleanup operations remain addressable, and CMA's state machine resolves accepted remote races.

## Pre-existing Sandbox proxy compatibility (#2587)

The proxy forwards supported operations on an untracked Sandbox only when an
owner-authenticated CMA detail read proves the canonical Sandbox ID, explicit
personal owner equal to the caller, and a valid `created_at` strictly before
this deployment's fixed cutoff T. Workspace and Agent selectors resolve their
parents through authenticated CMA reads. Missing, malformed, conflicting, future
or boundary dates, a foreign/shared owner and unavailable evidence grant no
exception. Post-cutoff untracked resources retain `404 Not found: Sandbox was
not created through NyxID`. Existing personal-caller and transport restrictions
remain; organization, service-account and guest callers gain no access.

Startup creates one majority-durable `assistant_migrations` marker with
`_id=cma-legacy-sandboxes-v1`. T is the earliest `created_at` among retained
`assistant_cma_sandboxes` rows with `source=nyxbot`, including creation intents
without a remote ID. If none exists, the atomic aggregation upsert evaluates
MongoDB's `$$NOW` in the marker write. The marker records the rule that supplied
T. Concurrent replicas preserve the winning marker; restart, deletion of managed
records and catalog edits never advance it. There is no operator step, environment
variable, request-time marker write or per-Sandbox memo. Missing or unreadable
markers leave the exception closed on that replica.

**Accepted exposure window:** the earliest retained record is only an upper
bound on when tracking began. An external Sandbox created between the actual
start and that first record can qualify. If no managed records remain, the
window extends to marker creation. Each request still requires live ownership
proof and consumes no managed allocation.

This is pass-through without adoption. Legacy requests preserve their outbound
body, headers and query and CMA's response. They need no NyxID managed-creation
key and acquire no creation receipt, Sandbox/Agent reference or account slot.
CMA can still require its own key, trust confirmation or funding; its refusal
is forwarded unchanged. First-party management and NyxBot's resource listing
remain tracked-only, including Desktop access. Ordinary async result watches
keep their delivery behavior without creating a managed Agent reference.

| Supported operation | Verified pre-existing parent |
| --- | --- |
| `POST /api/v1/agents` with `sandbox_id` or `workspace_id`; `POST /api/v1/workspaces/{id}/agents` | Forward all three selectors without managed creation/registration. |
| Agent input/files, streamed responses, targeted controls/interrupt, stop/delete | Resolve the Agent's parent and forward. |
| Sandbox Workspace creation (profile or inline), pause/revive, delete | Forward; no NyxID slot is changed. |
| GET/HEAD/OPTIONS, including lifecycle/status reads | Existing behavior. |
| New Sandbox; Agent creation without an existing parent | Existing managed admission. |
| Other writes/launch/visitor routes | Existing unsupported-operation refusal. |

The single code decision `legacy_runtime_enrollment_policy` is
`AllowProspectiveBilling` (owner decision, 17 November 2026). It applies only
after a provenance miss and successful legacy proof, to
`OPERATIONS_THAT_CAN_CAUSE_RUNTIME_ENROLLMENT`: all three Agent creation selectors,
Workspace creation, revive, Agent input, v1/v2 responses and text-replacement
interrupt. Pause/delete, Agent stop/delete/file writes and targeted controls do
not require that decision. An active-state read cannot substitute for it, because
a concurrent pause could make the forwarded operation require revival.

CMA's existing funding path bills the verified Sandbox's personal owner at the
ordinary effective Sandbox rate card. There is no special legacy rate or new
NyxID billing path. Forwarding can lead to a quote and first funded window when
CMA next needs runtime; a quote alone does not charge. For a previously unfunded
Sandbox, coverage begins prospectively, not at T or its original creation time.
Earlier runtime is never charged retroactively. Existing cohort, wallet,
subscription, allowance/grant/wallet funding, evidence and renewal rules remain
in force. Pausing compute does not necessarily stop retained-disk charges.
A queued Agent receipt can precede a later funding failure; ordinary proxy/model
usage is independently metered. See `docs/CMA_BILLING.md`.

### Provenance-miss cost

These measured admission counts use the public CMA catalog with a personal
owner and no additional RBAC or visibility queries. Each pair is **MongoDB
commands / CMA GETs**. They exclude the forwarded operation itself and ordinary
proxy authorization/billing. Every covered mutation appears below; controls
include cancel, steer, approval decisions and text-replacement interrupt.

| Operation on an untracked parent, valid key and no query | Before | Verified legacy | Added |
| --- | --- | --- | --- |
| Sandbox pause, revive, delete; Workspace creation (profile or inline) | 5 / 0 | 8 / 1 | 3 / 1 |
| Agent creation selecting `sandbox_id` | 6 / 0 | 9 / 1 | 3 / 1 |
| Agent creation selecting `workspace_id`; `POST /workspaces/{id}/agents` | 10 / 2 | 11 / 2 | 1 / 0 |
| Agent input, files, stop, delete; v1/v2 responses; targeted responses, controls and interrupt | 7 / 1 | 10 / 2 | 3 / 1 |

The added command is one majority marker read. Direct Sandbox and Agent forms
also add the authenticated Sandbox GET and its two owner/catalog reads;
Workspace forms retain the Sandbox evidence already read while resolving the
Workspace. Each additional gateway resolution can add the existing RBAC and
catalog-visibility queries when those policies apply: a new GET costs
`2 + R + V` database commands, so the ordinary miss increment is
`3 + R + V` for direct/Agent forms and `1` for Workspace forms.

Keyless or query-carrying mutations previously stopped after **2 / 0**, before
parent resolution. They now cost **8 / 1** for direct Sandbox selectors
(including Agent creation by `sandbox_id`) and **10 / 2** for Workspace or
Agent selectors: increases of **6 / 1** and **8 / 2**, respectively. These
counts cover missing keys, queries with keys, and queries without keys.
File writes already permit a missing key: without a query they retain the
ordinary Agent row above; with a query they follow the former early-refusal
case. Restored owner/catalog resolutions retain their ordinary conditional
RBAC/visibility work.

When a formerly early-refused request resolves to a tracked parent, it keeps
its original managed validation error and performs no observation or write.
It necessarily pays for bounded parent lookup (5 / 0 for direct selectors,
7 / 1 for Agent selectors, 9 / 2 for Workspace selectors); it never reads the
marker. The zero-added-work guarantee applies to **valid tracked requests**.
Their ordered BSON commands and outbound request bytes are pinned against the
base implementation, normalizing only per-run session/time/fixture identities,
encrypted bytes and signed tokens. Non-CMA registry admission does no database,
header-preparation or gateway work. CMA GET/HEAD/OPTIONS retain their existing
behavior without provenance or marker reads.

A forwarded legacy request then performs the existing final-send deployment
check (2 database reads here, no CMA GET), with no managed dispatch transaction.
Upstream responses are returned directly. Ordinary async watches may retain
watch/session metadata; their existing registration preflight can verify indexes,
but a missing managed parent ends registration before any Sandbox, Agent or
creation-row write. These watch costs are separate from proxy admission.

During a rolling deployment old replicas still refuse these legacy writes and
new replicas forward them after proof. Requests can therefore alternate between
refusal and forwarding until the fleet is upgraded. Rollback restores the old
refusal; there are no adopted resource rows for an old binary to interpret.

## First-party HTTP surface

The method/path table, authorization and lifecycle response rules are in [NyxBot CMA Sandbox management scope](../../API.md#nyxbot-cma-sandbox-management-scope).

## CMA discovery, native tools, and assistant guidance

CMA no longer uses a NyxID-hosted OpenAPI overlay. Its operations come from the
current OpenAPI document discovered from the configured CMA connection. Operation
names may follow CMA's upstream names and can change between document revisions;
the CMA adapter therefore selects operations by HTTP method and path. In
particular, work uses the discovered
`POST /api/v2/agents/{agent_id}/responses` operation with `stream=true`, response and
controls reads use their discovered GET paths, and task controls use the
discovered `POST /api/v2/agents/{agent_id}/responses/{response_id}/controls`
operation. Agent and Sandbox deletion remains an explicit DELETE operation. The
local CMA risk markers are gone; existing generic HTTP method classification now
provides the default effects. The existing CMA adapter still binds the exact
Agent, response, turn sequence, revision, and approval identity where applicable.
The producer-owned execution boundary validates the full tagged control union.
The controls snapshot does not invent pending approval IDs; approval identities
come from bound Agent events.

For answer deliverables, a specialist with the owner's CMA grant can select
`GET /api/v1/agents/{id}/answers/{answer_id}/deliverables` and
`GET /api/v1/agents/{id}/answers/{answer_id}/deliverables/{delivery_id}/download`
from that document. Pass the completed answer's event ID as a parameter, such
as `event:42`, and use the delivery ID returned by the list. In a live owner
turn the file response becomes an encrypted attachment handle. A granted Drive
media upload can consume the handle under its own operation and approval rules.
Older replicas can refuse the colon-bearing request during a rolling upgrade.
The operations use the existing grant, scope and attachment records.

The three native tools are `nyxid__list_cma_resources`, `nyxid__cma_save_attachment`, and `nyxid__cma_guide`. Listing returns only created resources, preserves pagination and fresh creation-key behavior, and does not reserve/select resources. Attachment copying reads an original file from the current conversation, applies action policy and verifies the selected Agent. Its path is relative to CMA's `/home/` API root; it returns path, absolute_path, size and SHA256 without raw bytes. An identical existing file is idempotent; different content is not overwritten. These bridges exclude guests, shared/collaboration and organization contexts and require the live personal feature/grant authority.

`nyxid__cma_guide` returns versioned local Markdown from `docs/assistant/CMA_WORKER_GUIDE.md` after the existing live-authority and eligibility checks. Its native discovery description covers short-video production from supplied images and captions, MP4 export, cloud environments, cloud assistants and shared desktops, including creating an assistant without running a task. It requires no Ornn installation/binding and performs no provider requests, resource queries/allocation or confirmation-card creation. Only CMA native tool descriptions point to the guide; general catalog operation descriptions do not name assistant-only tools. Detailed operation rules have one source in the guide. Models read instructions and current resources on demand; the generic turn runtime performs no CMA guidance or snapshot injection, and eligibility changes do not enter the stable instruction fingerprint.

Observed external callbacks retain their existing `cma_operation` validation.

Web chat video delivery uses the discovered CMA `GET /api/v1/agents/{id}/files/download`
operation. The producer authenticates the selected Agent and returns its file bytes.
NyxID validates and retains MP4 responses using [the private attachment contract](../../chat/10-uploads.md#cma-video-files).

## Frontend and Desktop transport

The frontend routes are `/assistant/sandboxes`, `/assistant/sandboxes/$sandboxId`, and `/assistant/cma-agents/$agentId`. Agent links may include an exact `response` and `tab=desktop`. The page presents the assistant's conversation; a supplied response is a precise navigation target, not a reason to substitute the latest task. NyxBot manages the environment as part of the task. The execution view links to its associated Environment. An explicit search for “Sandbox” or “Sandboxes” opens the feature-gated inventory for owner recovery, including when creation stopped before an Agent was available.

Sandbox list/detail cover created-resource states, allocation status, nullable capacity/activity, local rename, stable-key lifecycle commands and retirement confirmation. External linking/claim UI and routes are removed. The removed billing disclaimer and fee cards are not shown. Sandbox pages contain no Agent management or Desktop controls and do not allocate resources on open.

The mobile **Machines** screen lists Cloud sandboxes when the personal feature is enabled. A sandbox row shows its reported state and opens that sandbox's Web detail for pause, resume and retirement review. The inventory link opens the Web list, and the app refreshes reported status on return.

The Agent page has one Conversation view beside Desktop. The additive transcript `turns` preserve sequence, start time, per-turn status and messages; the compatible flat list still deduplicates identical messages. Reused input remains present in each authoritative turn, while conflicting identities and duplicate/non-increasing turn sequences are rejected. An exact response link must match the Agent and a consistent V2 turn binding; missing/conflicting bindings stay unresolved. Old links expand the matching request, View latest removes the response selection, and new activity does not move the reader. Execution details respect authoritative turn boundaries; terminal outcomes remain terminal. Agent snapshot pagination, Agent stream cursors and numeric Response cursors remain distinct. Closing the page does not cancel work or change original result delivery.

CMA Desktop uses **RFB binary WebSocket traffic rendered by a pinned `@novnc/novnc` client** in `cma-desktop-panel.tsx`. It does not use NyxID Machine Desktop's JSON protocol. The backend fixes the upstream Agent path, signs the owner's identity, forwards bounded binary/ping/pong traffic, and persists no frames. Cookie sessions require the exact frontend Origin; unrestricted first-party bearer sessions follow the explicit bearer Origin policy. Live session, feature, service, parent/generation and capability checks recur during relay. CMA remains authoritative for shared-Sandbox viewer contention. Stopped/deleted/failed/paused, no-desktop, busy and unavailable-auth states expose a reason without switching resources.

## Verification status

Validation evidence must distinguish:

- Rust compilation and pure model/parser/handler/state-machine tests;
- actual replica-set MongoDB execution of slot, receipt association, erasure and recovery regressions, with explicit reporting of any skips;
- frontend type/build/lint and focused Vitest results;
- Playwright transport-fixture browser checks, including desktop/mobile layouts and unavailable Desktop states;
- live CMA acceptance for login/key recovery, real SSE and real RFB, which fixture tests do not establish.
