# Explicit execution permissions (#2193 / #2194 Phases A–B / #2195 Parts A–B1)

**Status: default-off contract, dispatch, and assistant permission authoring.**
The #2195 Part A flow below adds human permission updates and exact-effect resume
for enrolled private owner, shared-recipient and collaboration chat turns using
MCP or HTTP proxy. Other callers retain #2194 Gap → legacy prompts. The
[#2196 legacy mapping](#legacy-mapping-and-admission-diagnostics-2196a) preserves
existing authority without backfilling consent. Unmarked traffic gains no
preparation or database reads.

Flag enables and clear-that-enables require the same durable activation and live
observed support as proposal creation/decisions, version selection, channel-source
admission and worker execution. Roster/drain declarations are optional advisories;
no operator readiness step is required. Hard readiness loss retains existing
refusals and legacy fallbacks. See [readiness entry points](SECURITY_ROLLOUT_READINESS.md#entry-points-and-what-requires-a-clean-roster).

## Representation and scope

An existing `ApprovalGrant` may carry an optional `execution` block. There is no
new grant collection or policy language. Absent means legacy, not unrestricted
execution permission. `execution.version = 1` selects the `v1` payload; unknown
versions and absent/malformed payloads never cover execution. Unknown envelopes
remain inspectable/revocable. Incompatible future payloads must use a new version
and payload key. New fields on existing records are serde-defaulted.

| Field | Meaning and existing representation |
| --- | --- |
| `subject` | Exact acting person, principal (`agent`, `api_key`, `oauth_client`, `service_account`) and execution lane. A shared recipient never borrows the owner's or another recipient's consent. |
| `binding` | Exact connection/owner, selected credential ID and replacement epoch, existing `execution_authority` digest, and shared-agent behavior digest. Catalog ID or slug alone never establishes account equivalence. |
| `context` | Result audience: private person, group + membership revision, or channel binding + revision. Conversation is exact, or explicitly `same_audience`; absence is not a wildcard. Approval delivery audience remains an independent gate. |
| `operations` | Existing `AgentOperationScope`, `ScopedOperation` and `InputRules`. Checks the resolved method, canonical path, endpoint/catalog and prepared query/body. Ceilings alone are not affirmative consent. |
| `resource_policy` | Optional existing `permissions::Policy`. Requires a supported adapter and trusted live evidence binding policy, prepared operation and authority digests. Generic inputs cannot prove Drive ancestry. |
| `validity` | One operation, one logical task, fixed window, or persistent (below). |
| `satisfies` | Explicit subset of the three eligible floors below. |
| `revision` | Positive permission revision; admissions fence it live. |

`services/execution_permission.rs` is pure: it receives trusted server snapshots,
performs no I/O, emits no cards, mutates no record, consumes no claim and dispatches
nothing. Its `Covered` is evidence for the dispatcher, not authorization to
skip the other gates. The caller must resolve live ACLs, principal/credential
ownership, task state and resource checks; request/model assertions cannot supply
these facts. Failure to load them is an operational error, never permission.

## Exactly which prompts can be satisfied

The evaluator uses a closed `ExecutionFloor` enum. A permission declaring any
prohibited floor is invalid; an otherwise valid permission encountering a separate
floor returns a gap for that floor, leaving its existing approval/claim gate in
control. Nothing in this release changes those gates.

| Floor | May v1 permission satisfy it? |
| --- | --- |
| Access-mode risk prompts (Auto/Ask) | Yes, within the permission's complete scope. |
| Personal service approval layer (Grant/PerRequest) | Yes, only for the acting person's own connection; an explicit key-matched per-request Ask requires a fresh decision and cannot be covered. |
| Originating-owner DM decision for an eligible delegated personal Bitable write | **No.** This independent exact decision remains required for an eligible marked assigned write under required personal Grant or PerRequest policy, including implicit Writes only; unmarked work participates under PerRequest. |
| Shared-agent connection consent | Yes, only that exact actor in the shared lane, their connection and bound agent behavior. |
| Webhook/automation confirmation (untrusted input) | **No.** |
| `machine_confirm` | **No.** |
| Saved-login `confirm_each_sign_in` | **No.** |
| Delegation widening | **No.** |
| Existing organization service approval layer | **No.** Its current access-mode behavior remains unchanged. |
| Organization instruction requirement | **No.** |
| Separately authored org per-operation mandatory review | **No.** |
| Exact approval / durable operation one-use claims | **No.** |
| Any guest execution | **No; prohibited**, even with a matching permission. |

A key-matched fresh Ask stays in its ordinary approval flow and does not add a
personal-service floor to an execution-permission proposal. Other eligible
floors retain their own review requirements.

Full/Auto/Ask remain defaults for uncovered actions; the dispatcher
uses coverage only for the three eligible floors. Existing org NeedsApproval
retains its documented Full-access bypass. The new default-false
`ApprovalRule.mandatory_review` is a reader-only marker for separately authored
org policy, not an interpretation of old rules. Current configuration validation
refuses `true`; participating dispatch refuses this non-satisfiable requirement,
while org-admin authoring requires a later rollout.

## Validity, tasks and credentials

| Human choice | Required evidence | Legacy `expires_at` (TTL storage projection) |
| --- | --- | --- |
| One prepared operation | Exact server operation ID/digest, unexpired, unconsumed claim. Coverage does not consume it; the dispatcher claims atomically using `execution_use` before sending. Uncertain outcomes stay errors. | Operation expiry. |
| One logical task | Exact `TaskRef`, actor/audience, live active root, recorded admitted descendant, hard deadline. | Task's hard deadline. |
| Fixed window | Explicit inclusive start and exclusive end; no extension while waiting. | Window end. |
| Persistent until revoked/binding invalid | Live binding and authority on every use; no permission time expiry. | `9999-12-31T23:59:59Z` (`PERSISTENT_TTL_SECONDS = 253402300799`). |
| Revoked/terminal | No execution permitted; preserve only bounded inspection/cleanup history. | Transition time + 30 days (`TERMINAL_RETENTION_SECONDS`). |

**The existing `approval_grants.expires_at` TTL index is unchanged.** There is no
`purge_after`, index swap or backfill. `execution.validity` is authoritative;
`expires_at` is checked for the expected projection on active records. A terminal
transition must revoke the row and assign bounded retention in the same write.
A task becoming inactive immediately fails live evidence, even before cleanup.
Revocation helpers apply terminal retention only to execution-block rows and
leave legacy expiration values unchanged.

`TaskRef { root_kind, root_id }` normalizes existing message, invocation and group
request roots. It is server-only identity, **never bearer authority**. Continuation
or recovery may retain a root only with a server-recorded admitted descendant
edge and the original actor/audience/deadline. A new request or scheduled run
starts a new root. Cancellation/terminal state invalidates task coverage. Phase A
records these roots and continuation fences only for enrolled work.

Delegation only narrows: every supplied parent/child operation ceiling must cover
the same prepared effect. Changing actor or principal cannot reuse a grant. A
delegated specialist retains the validated task root but needs its own permission;
its parent's consent never transfers to the child principal.

Candidate selection prefers a completely covering persistent/window/task
permission before an operation claim. Partial rows are never spliced. If none
covers, operational failures remain errors; otherwise an eligible requestable gap
precedes unrelated prohibited rows. Live ceiling denial and guest execution take
precedence over all candidates. The eligible human and private card audience must
be established separately; without an eligible decider a gap is prohibited.
Unknown schema versions (`UnsupportedVersion`) and malformed contracts
(`InvalidContract`) fail closed before scope matching because their scope fields
cannot be interpreted or trusted; `expires_at` is checked against
`legacy_expiry` on active rows (`!revoked`), while revoked rows carry 30-day
terminal retention. Revocation (`grant.revoked`) is evaluated after `subject`,
`binding`, `context` and `operations` matching, so a revoked `v1` permission
prohibits only the exact subject, connection binding, audience/conversation and
operation scope it covered; an unrelated operation, conversation, binding or
subject returns a requestable gap rather than a prohibition during the 30-day
retention window.
Fresh calls with no required eligible floor (for example, auto-allowed read
operations) still enforce live ceilings, task/authority/binding checks, explicit
Deny rules and existing-effect deduplication, then proceed without evaluating
historical execution grants or entering proposal authoring. On fresh calls,
completed or unrelated one-operation grants (`Validity::Operation` for a
different `operation_id`) and task-scoped grants (`Validity::Task` for another
task when a live task is active) are excluded from candidate evaluation so they
cannot prohibit a new occurrence or a new live task; unknown versions,
same-occurrence claims and revocations of matching reusable or current-task
grants remain evaluated.

## Binding and invalidation

| Event | Coverage result |
| --- | --- |
| Same-account, same-epoch OAuth refresh/token expiry then successful refresh | Remains covered. Refreshed token bytes/expiry are absent from the execution-authority digest. |
| Refresh/provider/database failure | Operational error; never advice to re-consent. |
| User-initiated account replacement, credential ID/epoch, override or platform/BYOK change | Binding gap; no old permission reuse. Credential replacement bumps the epoch; background refresh must not. |
| Destination, identity injection, contract/authority digest change | Binding gap; live execution projection must be rebuilt. |
| Resource/input outside scope, changed audience/revision or exact conversation | Gap if a permitted human can decide; otherwise prohibited. Resource proof denial stays prohibited. |
| Permission revocation (matching subject, binding, context and operation), revoked key/share/org membership or other live ceiling denial | Prohibited. A revoked v1 grant for an unrelated operation, conversation, binding or subject yields a requestable gap. |
| Task stop/terminal/deadline or unrecorded descendant | Prohibited for that task. |
| Shared persona/skill/behavior digest change | Binding gap. A new actor cannot reuse existing shared connection consent. |
| Access-mode change alone | Not part of the explicit binding; explicit scope remains. Other floors still apply. |

Permission is distinct from the short-lived credential exercising it.
`ApiKey.permission_policy_id` is an optional reader reference to an immutable
native policy. Missing keeps today's one-key pilot semantics; key rotation
preserves a present reference. No endpoint sets it, and native policy resolution
still uses its current key-bound path. Native issuance remains personal,
server-held Google/Drive only, with its existing 90-day credential limit.
No new adapter, org/Machine route or generic proxy permission route is enabled.

## Legacy readers and management

Execution rows must use `scope: "execution:v1"`, never null or a legacy `v1:...`
scope. `approval_policy::ParsedScope::parse` rejects it. Real legacy
`check_approval` tests cover both personal and `org_scoped=true` records (including
the org branch's personal-grant fallback); a future TTL cannot make them legacy
authority. `org_scoped` does not relax the execution payload's exact actor.

| Reader/writer | Handling |
| --- | --- |
| `approval_service::check_approval` / `grant_scope_covers` | Unchanged legacy dispatch logic rejects the marker. |
| `approval_service::list_grants`, `handlers/approvals` | Execution rows independent of legacy Grant-mode configuration; same owner/admin service visibility. Additive `execution` DTO reports effective validity, not sentinel lifetime. A bounded, redacted review is returned only to the first-party human; retained HTTP bytes, resource policy and authority/credential digests are never returned. Unknown versions marked unsupported. `supported` means the schema is understood, not that a live effect is authorized; task/admission/resource checks remain separate. Legacy fields retained for compatibility. |
| `revoke_grant`, `revoke_all_grants`, service-policy reconciliation | Existing ownership/filter semantics; execution rows get bounded terminal retention in the same update, legacy dates preserved. `unscoped_only` still matches only `scope:null`, excluding the marker. |
| `assistant_action_effects_org::grant_for_actor` | Existing owner/admin/resource checks govern revocation; calls the shared revoke helper. Does not execute grants. |
| `org_service` blocker/cleanup queries | Active persistent grants block deletion; revoked/expired grants remain eligible for cleanup. |
| `assistant_group_service` crew retirement | Existing requester-key filter and transaction use the same revocation update. No routing or admission changes. |

Legacy allowlists, AgentGrants, InputRules, native policies and receipts are not
upgraded into explicit consent. Existing Always/Once/cards/exact/durable grants
retain their own scope, consumption and binding rules. #2196 requires explicit
review wherever account, subject, inputs or audience cannot be proven from the
old record; no widening by inference.

## Rollout and unsupported behavior

1. Deploy all readers and dispatchers first, with `permissions:execution-v1`
   default off. Enabling requires recorded reader, dispatch and authoring capabilities
   supported by every live observation; roster/drain assertions are unnecessary. Person/org/global overrides are supported;
   broad activation additionally requires enrollment readiness. Reads and disabling
   remain available.
2. Authoring requires `permissions:execution-authoring-v1` in addition to reader
   and dispatch readiness. Native references and mandatory org markers remain
   unwritable. Reader or dispatch readiness alone never enables new proposals.
3. Old readers ignore the optional payload and reject its scope marker for
   legacy approval. Old listing is acceptable during the reader rollout; old
   replicas must not serve activated cohorts. No TTL migration is needed.
4. Before binary rollback, disable and drain marked roots and claims on upgraded
   replicas. After future authoring, also revoke/drain native references and
   mandatory policies before old binaries return. Persistent records survive
   rollback's unchanged TTL.

#2194 Phase A does not include authoring; #2195 Part A below adds assistant
permission cards and web UI. Phase B adds the bounded adapters below, while
mandatory-org authoring remains excluded. #2196 documents and tests legacy records as-is; it does not backfill consent. Tests cover
the pure contract, serialization/legacy management, real proxy/MCP/LLM admission,
provider attempt counts, task fences, concurrent claims and the unmarked database
command budget. The adapter matrix below defines the exact boundary.

## Dispatch integration: #2194 Phase A

Phase A introduced enforcement; #2195 Parts A and B1 below now supply human
authoring and the consolidated approve → persist → resume workflow for their
listed sources. The registry default remains off, while production is globally
enrolled. Neither dispatch nor enrollment converts a legacy approval or Always
consent into an execution permission.

### Activation and read budget

`permissions:execution-v1` supports active-person, organization and global cohorts.
Global/org activation and clears that enable inherited access additionally require
`permissions:execution-enrollment-v1`. Explicit disabling remains available.
Activation requires
`permissions:execution-v1` (reader), `permissions:execution-dispatch-v1`
(enforcement) and `permissions:execution-authoring-v1` (human authoring) in the observed-support readiness gate (no roster/drain declaration).

A personal override and its `User.execution_permission_enrollment` hint are
written in the same transaction; disabling/clearing recomputes scoped inheritance. Authentication
combines this hint with the bounded snapshot using the person it already loads. First-party turn
admission may persist a server task root; general personal API keys and assistant
thread keys construct a request-local context. Delegated, OAuth-client and
service-account principals never participate. Organization-only reconciliation
and a process snapshot supply hints, never authorization. No population scan or
new environment variable is added; see broad enrollment below.

A non-candidate request performs no execution-permission database command. Only
marked supported calls load a bounded batch of candidate grants for the exact
actor/principal/connection and one request-local policy decision. Candidates keep
their individual claim state; complete reusable coverage is preferred and partial
permissions are never spliced. Marked in-flight work rechecks enrollment and both
readiness capabilities before dispatch, including a gap independently allowed by
the legacy gates. Disabling cannot downgrade already admitted coverage to Full.

Outside a transaction, live enrollment reads the active person and bounded
memberships through one cursor. Each membership travels as a separate row.
Personal overrides retain precedence when the membership limit is exceeded.
Candidate selection, the legacy gap dispatch check and covered permit
revalidation each share fresh fleet evidence across the enforcement and reader
checks. Each capability requires its own activation and live support. Proposal
decisions still check these capabilities separately.

Authority snapshots batch selectors by dependency at admission, after the
transaction and during proposal decisions. They preserve empty sets, membership
limits and row order. The transaction compares and fences each selector
independently. Dispatch always checks live authority again.

### Adapter boundary

| Adapter | Dispatch behavior |
| --- | --- |
| Ordinary bounded HTTP proxy, catalog UUID / connection slug / selected pool member | Participates after concrete resolution and existing ceilings/input checks. Coverage binds one exact connection; it cannot authorize a pool fallback account. |
| Assistant owner, org-member and shared HTTP connection admission | One decision may satisfy the eligible risk/personal-service/shared-actor floors. Existing selection, live key/share/grants, org instruction and model-lane rules remain. |
| MCP endpoint, generic and prepared bounded HTTP | The prepared method/path/query/body/declared headers and exact connection feed the same coordinator; the receipt is carried to final HTTP or node egress. |
| LLM provider and translated gateways | Participates on the final translated request. Stateless model recognition, billing and provider-hosted tool restrictions are unchanged. |
| Native personal Google/Drive permission-bound REST/MCP keys | Existing policy/adapter verification precedes the coordinator. Verification reads cannot consume the primary claim. Admission refusal precedes the primary-send marker; the 90-day credential cap remains. |
| Assistant Machine service HTTP | The signed job/runtime/service ceilings remain; coverage evaluates the actual bounded HTTP effect. External job principals cannot inherit the creator's consent. |
| Async/background watches | Persist original actor/key/turn/TaskRef. Each leased status, result or cancel operation evaluates its own exact effect; submission is not lifecycle permission. Uncertain submissions cannot create another submission. |
| Voice-task service HTTP/MCP | Retain the authenticated source and original request's task root through continuation/recovery. Live voice/WS/media remain excluded. |
| Guests, platform/channel/automation turns, WS/CONNECT, streaming request bodies, SSH/native commands | No execution-permission coverage; existing authority and confirmation rules apply. |
| Managed/composite service adapters, catalog-only calls without an exact connection, resource-policy grants needing a native adapter | No new coverage; no fabricated HTTP/resource evidence. Supported ordinary HTTP still uses its normal ceilings. |

Decision order is ceilings/deny → full coverage evaluation → remaining floors →
claims → final live revalidation → dispatch. **Covered** suppresses only the
three closed eligible floors above, without making fake legacy consents or
receipts. **RequestableGap** uses a consolidated review only for the eligible Part A or B1
source and retainable effect defined below; otherwise it keeps the legacy chain. **Prohibited** returns before a new card
or effect; dispatch refusals preserve the `"Execution permission is no longer
valid for this operation"` prefix and append an accurate cause without exposing
internal identifiers or secrets:
- explicit policy deny: `an approval rule denies this operation`;
- revoked matching grant: `a matching execution permission for this operation was revoked`;
- incompatible permission record (`UnsupportedVersion` / `InvalidContract`): `an existing execution permission record is incompatible with this server version`;
- consumed one-use claim: `this one-use permission was already consumed`;
- resource-policy denial: `this operation is outside the allowed resource policy`;
- inactive task (`tasks::check` or `Prohibition::Task`): `this task is no longer active; start a new message or task`;
- unsupported task version (`tasks::live_filter`): `this task record uses an unsupported version`;
- generic or unreachable prohibitions (`Guest`, `Ceiling`, `IneligibleDecider`): base message only.
Database, provider, billing, capacity and unsupported-adapter failures
remain operational errors. The separately authored mandatory-org marker, when
encountered in participating admission, refuses coverage; its authoring remains
disabled. Existing unmarked org rules keep their Full-access semantics.

The permission binds actual outbound inputs, including stream-usage normalization
and MCP header preparation. The specialized Codex sender also validates the
constructed destination/body and runs the live one-use barrier before its HTTP
send; transport failures retain an uncertain claim and cannot replay. HTTP
redirects cannot extend coverage. Immediately
before each send, live permission revision/revocation, replacement epoch, selected
account/destination, authenticated key ceiling and any presented login credential's
independent revocation/expiry, turn/task, share/behavior and
result audience are revalidated. Transactional write fences serialize the
provider barrier with key/connection/permission edits and cancellation. A group
turn never defaults to a private audience: collaboration groups use their
membership revision; legacy groups bind a stable digest of their exact roster.
OAuth refreshable bytes are excluded from the credential identity; account
replacement is not. The authority snapshot precedes policy evaluation. A final
committed-selector check catches newly inserted policies that a Mongo snapshot
could not write-conflict against; a refused unsent one-use attempt becomes
`not_sent` and is never reopened.

### Task and operation lifecycle

`TaskAdmission` is additive on existing roots/turns/messages and server-authored
continuation events/cards. It contains the `TaskRef`, original actor/audience,
cancellation epoch, immutable 24-hour hard deadline and parent-turn lineage.
New human requests create distinct roots, even when they drain older event context.
Event turns partition queued work by root, and cancelled/terminal roots are
filtered in bounded batches before admission. Direct specialist delegation
fences the source live turn and task root in the child admission transaction;
Stop also stops its marked descendants, expires their pending/allowed task cards,
and fences card creation/decisions against the same root. Private message Retry retains its
validated root, actor and deadline; card continuations use their stored root.
Invocation and GroupRequest roots use their existing terminal/cancellation and
requester fences. Runtime continuations retain the same admitted turn. An
unrecorded or changed actor/audience cannot select a task by supplying an ID.
Destination principals still require their own permissions: a task ID transfers
no consent. Legacy turns without a recorded task can use reusable coverage within
their real audience, but cannot claim task-scoped coverage by inference.

Only `Validity::Operation` uses the versioned `ApprovalGrant.execution_use`
sibling. After the remaining legacy floors pass, an absent → claimed CAS and a
second claim-owned claimed → dispatched CAS fence the live permission and roots.
Provider I/O occurs outside retried transactions. Concurrent duplicates send at
most once; a lost outcome or orphaned claim never resets to available. Completion
or uncertain outcome records the claim state and revokes the operation row with
the existing 30-day retention projection. Reusable permissions are not consumed.
The remote send is linearized at the dispatch barrier; cancellation after it can
stop further sends but cannot undo an already admitted provider effect.

Upgrade readers and dispatchers; once their observed support is recorded, enable
the intended person/org/global cohorts through the serving-readiness gate. Old replicas ignore additive fields and keep their legacy behavior;
they must not serve an activated cohort. Before binary rollback, disable and
drain marked roots and claims on upgraded replicas. The `expires_at` TTL remains
unchanged, including persistent permission sentinel retention. No legacy migration, native-policy-key cutover or version bump is included.


## Permission updates and resume: #2195 Part A

### Eligible sources and one private review

A **Part A (v1)** proposal requires a live, enrolled assistant chat key with a
recoverable server `TaskRef`: private owner, shared-recipient and collaboration-group turns,
through ordinary HTTP proxy or MCP endpoint/generic/prepared HTTP. Guest,
platform/channel/automation, old in-flight turns without recorded lineage,
ordinary API-key/external and standalone LLM-gateway callers cannot create v1
proposals. B1 below adds v2 authoring for eligible external/LLM sources; the other
excluded sources retain their existing gap behavior. Unsupported managed/composite transformations also retain legacy
prompts. Phase B adapters never create Part A proposals; the B1 section below adds separately tagged proposals for eligible sources.

The existing `ApprovalRequest` carries one versioned `execution_proposal`.
Ceilings and prohibitions run before its creation. It consolidates only missing
access-mode, personal-service and exact-actor shared-connection consent floors.
There is no second acknowledgement card, inferred legacy grant or Always consent.
Independent floors remain required; saving permission never approves them.
The active acting person is the only decider. Full access cannot self-approve,
and another group participant, owner or manager cannot see the private review.

The proposal binds exact actor/principal/lane, chat key/source credential,
conversation and result audience, task/epoch/deadline, selected connection/epoch,
agent behavior, authority and endpoint snapshots, prepared inputs and eligible
floors. A keyed digest deduplicates matching pending gaps. Denial and uncertain
outcomes stay task-bound. Duplicate calls from the original or resume turn return
the same receipt; after its delivery, a different server-admitted turn can create
a new occurrence under reusable permission, except for the marked original-task
owner continuations described in [Exact resume and recovery](#exact-resume-and-recovery).
Identical calls within one server
turn are conservatively one occurrence; a model request ID cannot override this.
A task has at most 32 proposal rows. NyxID-generated proxy correlation IDs are excluded from gap/scope identity,
while retention and send-time checks preserve the prepared correlation. Physical
turn egress applies the server-owned correlation contract in [Turn traces](TURN_TRACE.md#identity-and-trust).
Only
the trusted server-generated marker allows this; caller-supplied IDs remain
exact, reviewed and Operation-only.

The encrypted retained prepared HTTP effect, including encryption overhead, is
capped at **256 KiB**. Raw/multipart, oversized, credential-bearing headers,
non-ASCII or ambiguous paths, or unreconstructable destinations use the legacy chain with a metadata-only reason
code, before any proposal is written. Fresh REST wildcard captures have already
been decoded by the router: a remaining `%` cannot match an execution permission
or enter a retained proposal. Task, audience, resume, idempotency and review-source
checks still apply before legacy fallback; a channel-task gap with required floors
refuses instead of creating a legacy review. Policy or scope forwarding may encode
a clean capture: admission uses the original decoded identity and verifies it
agrees with the canonical outbound path. Typed MCP paths and an exact retained
replay accept one well-formed `%HH` layer. Whitespace, controls, malformed/nested encodings,
encoded slash/backslash and literal or decoded dot segments are refused with
`path_not_retainable`. The exact dispatched path bytes enter the effect digest
and encrypted payload and are replayed verbatim. Policy and permission matching
use the same validated canonical path for the original call, replay and covered
repeat. Typed endpoint scopes use the endpoint's validated template and exact
path-parameter input rules, preserving parameter colons separately from the
declared custom method. Concrete paths without an endpoint use generated
captures constrained to their exact literal segment values by the existing
input-rule matcher; request data never enters the admin template grammar.
Creation validates the compiled scope and proves that the normal operation
coverage evaluator covers the exact retained effect before storing a review.
Unrepresentable scope/input values use legacy approval with a stable reason;
admin-authored policy validation is unchanged. Selected catalog destinations (including Google Workspace's `sheets`)
retain service, `target_id` and resolved origin; review displays that destination.
Replay resolves the same live catalog routing and refuses changed, missing or
unavailable bindings before sending. `llm-openai-codex` remains excluded.
Connection authentication credentials are re-resolved at dispatch, never retained in the effect.
Private payloads/results are purged after 24 hours or source cancellation/deletion;
request metadata retains the existing approval-request TTL.

### Web decision and validity

`GET /api/v1/approvals/requests/{id}` returns the additive proposal DTO only to its
first-party human decider. `POST /api/v1/approvals/requests/{id}/execution-decision`
requires that human and accepts only:

```json
{"approved":true,"expected_revision":1,"choice_id":"operation","choice_digest":"server-issued","idempotency_key":"client-generated-uuid"}
```

The client cannot author a connection, audience, scope, validity payload or task.
The review displays the HTTP method and path with its leading slash; relative
proxy storage does not change the displayed resource or the retained effect.
Operation is the default. The immutable choices are this operation, this task,
one displayed hour, and persistent until revoked/binding changes. These existing
choices remain bound to the current conversation, including Persistent. Reusable
choices require an enforceable closed shape: exact path/query and JSON inputs,
no semantic headers beyond JSON Content-Type, and empty bodies for bodyless
methods. Sensitive/large inputs permit Operation only. The same shape restriction
runs on every reusable use and again at egress. Omitted input constraints never
mean an approved wildcard. No Full-access suggestion is shown.

### Explicit reuse across private conversations (#2196b)

An additional, separate choice reads: **This agent, this connection and the
displayed operation/inputs, across my private conversations, until revoked**.
It is never preselected. It is available only for a personal owner's ordinary
assistant request, a personal connection, a private audience and an enforceable,
non-sensitive reusable input scope. Org/shared/group/guest/channel and v2
sources keep their existing choices. The card and saved permission both show
whether the scope is one conversation or private conversations.

This is new authoring, not migration. Existing choices retain their IDs, digests,
validity and Exact context, including already-pending reviews. The new choice's
keyed digest binds the whole selected contract, including SameAudience context
and Persistent validity. The human still submits only the server-issued choice
identity/digest, expected revision and idempotency key.

The writer uses optional `ExecutionProposal.v3`, with v1/v2 absent. Old readers
ignore that slot and cannot decide/resume it; their legacy decision guards still
refuse the extension. B2 retains its v2 Machine source/adapter allocation.
Assistant v1/v3 share effect retention, claim, resume, cancellation, receipt and
maintenance logic, with exact-version selectors and bounded indexed sweeps.
Dedupe checks both versions, so readiness changes do not create a second review.
There is no backfill, TTL change, new feature flag or environment variable.

Approval writes the existing ExecutionPermission v1 contract with
`ConversationScope::SameAudience`. Every use still checks the same actor and
agent, exact connection/credential binding, operation/input constraints, private
audience, live ceilings and current task. A new thread has its own key and
occurrence. Reusable permission never makes the original retained effect reusable;
duplicate decisions and uncertain sends retain the existing no-resend fences.

Activation requires `permissions:execution-authoring-private-conversations-v1`
from every serving replica/worker. This is optional for existing enrollment and
v1/v2 authoring. A definitively unready fresh gap retains v1 choices; a readiness
read failure is operational. Existing v3 work never downgrades: decisions,
resumes and sends recheck this capability. Cancellation, expiry, cleanup and
authorized readback remain available.

Deploy all readers/workers and the v3 indexes before exposing the choice through
fleet readiness. For binary rollback, disable effective cohorts and drain/cancel
v3 work on upgraded binaries first; preserve terminal receipts and unknown
outcomes. Saved SameAudience permissions use the already-supported v1 reader and
remain explicitly authorized until revoked or their binding/authority changes.
Disabling rollout does not silently revoke or broaden them.

The transaction rechecks actor enrollment, source/key, live task/audience,
shared behavior and endpoint/connection authority, then commits the card decision,
`ApprovalGrant.execution` and a server-authored resume event together. A queue
failure rolls everything back. Exact decision replay returns the committed result;
a changed revision, digest, choice or idempotency key conflicts. Legacy decision
handlers, Telegram callbacks and legacy decision waiters reject any proposal
before mutation. Unknown envelopes cannot be decided or resumed.

Web source transcript, requester-private group cards and Approvals inbox render
the same request. Reload/polling distinguishes permission saved from operation
queued/running/completed/not-sent/unknown. Grants inspection shows the approved
scope, audience, source and recent dispatch, and uses existing revocation. It
never displays the persistent TTL sentinel as a permission expiry. Mobile and
Telegram remain link-only, with generic notifications through existing configured
channels and no input preview or legacy Allow/Deny action.
Dashboard Approval History keeps each execution proposal's server-issued Review
destination available for pending and terminal rows on desktop and mobile.
Original-chat decision cues and expiry follow the
[personal supervisor review contract](chat/09-nyxbot-orchestrator.md#personal-supervisor-ledger-write-review-2605).
Ordinary legacy requests retain their Approve/Reject actions.


### Exact resume and recovery

Resume consumes a typed server event and the encrypted original effect, not a
model-authored retry. It re-enters normal proxy admission/coordinator/remaining
floors and live egress checks with the exact connection, inputs and authority.
A proposal's independent queued → preparing → dispatched CAS admits at most one
provider attempt **for every validity choice**. Reusable permission is never
consumed; Operation additionally uses the existing `execution_use` claim.

Pre-send preparation claims, dispatched/unknown recovery, authority/task
cancellation and continuation withholding serialize in the same transaction
against the live worker, exact credential identity, Stop and unexpired turn.
A stale pre-send preparation can be recovered after two minutes. A dispatched
attempt with a lost response is unknown and cannot be sent again. Durable result
receipt replay performs no provider call. Bounded sweeps recover lost queue
wakeups, expire pending reviews and deliver outcomes; fair scheduling prevents
old pending reviews from starving queued work. Remaining independent reviews can
pause the retained effect; their decisions retain their existing semantics.
Cancellation, departure, source deletion and sharing narrowing fence queued work
and purge private payloads. Operation permissions receive terminal retention in
the same terminal update; reusable grants remain subject to their live binding.

For personal owner message-root tasks in private conversations (v1/v3) and
verified-owner channels (v4), a durably recorded successful HTTP effect with an
unreleased owner continuation continues through the normal model runner on the same admitted task. The
runner loads the original human request from that exact live root and supplies
bounded, redacted operation receipts as quoted, untrusted tool data. It preserves
the conversation key, selected model, billing lane, task/source audience and
ordinary model and tool egress checks. The model continues the remaining task;
the retained effect keeps its original operation identity. A server-owned retained
owner turn joins earlier marked successes in that task, including during a later
independent readback review. The current turn's durable continuation release
establishes this context; a client-supplied receipt or an ordinary follow-up event
does not. Ordinary distinct admitted follow-ups may use reusable authority for a
new occurrence after receipt delivery.

Covered writes on marked v2 roots also commit payload-free dispatch evidence on
the existing original owner-message root at the shared final HTTP/MCP/specialized
send transaction. Each
entry binds task epoch, key, conversation, connection, prepared effect digest,
operation ID, grant ID and sending turn. The root retains at most 128 write
dispatches; exceeding the bound refuses before provider send. The marker is read
and required again in that same transaction. An ordinary unmarked root preserves
its authentic covered dispatch, without appending evidence or enforcing the v2
capacity/occurrence limit, including at an existing 128-entry historical array.
A current-turn release is checked before this bypass: old, foreign or mismatched
released authority still fails closed. Only an eligible fresh personal owner root
admitted under v2 fleet readiness is marked as having complete evidence; an older
root is never backfilled. Other lanes perform no optional evidence-readiness read.
An optional readiness dependency failure leaves an eligible fresh root unmarked
and preserves ordinary admission and coverage. An unmarked historical root cannot acquire a new

continuation batch proof or release a model handoff. A released retained-owner turn consults this evidence
even when the prior covered write created no approval row. A repeated digest
returns a truthful conflict without an invented request/card handle. The final
root update repeats the digest fence transactionally, so concurrent different
operation IDs cannot both send the same effect. Released turns with incomplete
historical root evidence refuse writes. Read-only operations keep their ordinary
permission checks. A later independently admitted ordinary event and a genuinely
new human root remain distinct occurrences under live reusable authority.

Original/resume turn retries, pending and uncertain outcomes retain their
existing deduplication. A separately gated readback
may require its own review before continuing. A new human request has its own root
and may execute the same reviewed effect.
Redaction uses the runner's existing verified conversation credential; retained
resume does not decrypt another copy of it. Normal egress still requires the
live conversation-key relationship; reusing the verified bytes does not bypass
revocation of that relationship or the key.

Already completed receipts that are released or delivered remain receipt-only
and do not join a fresh continuation cohort. For a continuation handoff to release, every request has a successful, available
receipt and a version-3 `owner_continuation` marker. Each marker retains its own
original decision group (`batch` and `batch_turn_id`). Fresh decisions co-admitted
with recovery events form their own group; they never rewrite an older group's
proof. The normal named-event admission transaction records fresh groups as
version-0 intent and records their prospective union in `admission_handoff`,
containing its version, sorted request IDs and the actual joining turn ID.
Version 0 cannot release a model or count as an existing eligible continuation.
Admission commits this evidence with the exact events and turn/worker claim,
before fallible resume or optional continuation-readiness work. Only observed
v3 readiness permits promotion to a version-3 marker and an eligible `handoff`.
An existing positive marker retains its handoff until that ready promotion;
prospective admission evidence alone never widens its release. The same
transaction fences the live task, source, actor, conversation and credential and validates every original group and previous
handoff before extending it. An eligible unblocked proof also requires the marked
original root. A crash cannot expose a newly bound group without the corresponding
prospective union. Resume revalidates the exact stored named-event set, worker, task,
source, key, stop and database-time lease fences; a fresh proof update also matches
the current effect state and preparation claim. A complete historical version-2
proof can be adopted under these fences while retaining its original decision
group. Proof binding is independent of outcome readiness: denied or expired unsent
decisions can retain their group proof, but never authorize execution or model release.
Concurrent identical resumes reload proof state inside each transaction attempt;
an already-bound identical group is a successful no-op, while the effect claim
and provider-send fences still admit one operation.

Preparation, provider reservation/dispatch and pre-send cancellation or retirement
recheck one captured live turn authority in the same transaction as their effect
or grant mutation. It binds the worker, execution epoch/claim, semantic task,
conversation key, model/agent, Stop, database-time turn lease and complete stored
event set. Reordering and identical duplicate events do not create new authority.
Worker/event loss is an error, including loss after batch admission; it cannot
become the optional-readiness fallback or retire another worker's operation grant.
An explicit disabled-enrollment result or an exact original task that expires
or completes after named-event admission takes the normal not-sent cancellation
path only after this live authority check. The terminal-root check uses database
time and preserves the original version, root, epoch, actor, audience, source,
deadline and parent identity. A missing or changed root does not qualify. Optional
model readiness cannot prevent this receipt settlement. Cancellation rechecks
the original root and exact still-unsent proposal state/claim before atomically
retiring its eligible one-use grant; it grants no execution or model release.
A concurrent state change requires a fresh status check without another send.
An exact admitted owner-channel task that reaches its source/task deadline can
settle this unsent cancellation locally under the same worker/root/proposal
fences. That local receipt grants no expired channel egress, result delivery or
model release; the ordinary channel expiry checks continue to refuse those uses.
At every observed owner-channel task/source expiry, the whole exact admitted
batch returns through one scoped local retirement transaction. This includes
expiry during binding or between ordered members; accumulated observer notices
are discarded. Ordinary per-member cancellation/result transactions fence the
source deadline and retain their own local unsent IDs atomically, so a later
member's expiry cannot discard a cancellation that already committed. A
definitive `not_sent` receipt can join only when its claim and resume turn belong
to this admitted turn; older terminal observations cannot acquire membership.
The local transaction binds
the complete admitted event set, current worker/claim, original task/source and
live verified conversation-key relationship. Terminal observers are evidence
only: their private result is neither opened nor rendered, and their proposal,
grant, release and first-delivery records remain unchanged in either event order.
The turn's server-only `execution_local_retirements` records the exact locally
retired IDs, including a legitimate local cancellation committed while the
source was live. These IDs remain provisional while the source is live: normal
settlement records first delivery for both rendered terminal observers and
new unsent receipts, preserving any earlier delivery ID on replay. Only the
complete expired-source transaction sets `execution_local_only`. That disposition
limits settlement to the local IDs and suppresses owner-handoff settlement;
an interrupted local receipt can reuse that same turn's durable IDs without
another effect. Neither field grants execution or model authority or introduces
an optional continuation-readiness dependency.
Disabling enrollment after admission still permits this exact local cleanup.
The enrollment lookup must complete successfully, and the active personal
account, exact credential relationship/key and all admitted identity fences
remain mandatory; a false rollout result does not stand in for a read error.
Live-source unsent retirement during disabled enrollment repeats those same
account, cached raw-key hash and exact `assistant_agent_credentials` relationship
checks in the retirement transaction. Missing relationships, key replacement,
inactive keys/accounts and operational read failures cannot retire its grant.
The provider capability carries the same
captured authority through the actual send barrier. A pre-send refusal result
also requires that authority and the exact preparing claim before retiring a grant.
A known dispatched provider receipt retains its exact operation/claim/state fence
so loss of the conversation lease cannot discard an already confirmed outcome.

Only decisions actually present in the admitted wake enter executable resume.
Stored sibling IDs are evidence-only reads. A partial wake observing another
member still queued, preparing or dispatched leaves successful receipts pending;
it neither sends the absent member nor permanently withholds a potentially valid
handoff. Bounded maintenance requeues undelivered successes through their existing
receipt lifecycle. Recovered A from an original `[A]` wake can coalesce with newly
approved B in either event order: A keeps `[A]`, B receives `[B]`, and their
transactionally proven handoff covers `[A,B]`. Once every member has genuinely
succeeded on its own admitted path, an eligible later subset wake can release the
original task once. Different valid original groups are not a refusal reason.
A concurrent, fenced handoff extension is observed again through recovery instead
of being blocked using a stale smaller snapshot.

Denied, waiting, failed, unknown, missing or contradictory original-group proofs
block the handoff; so does ordinary-event coalescence. In the named-event admission
transaction, each fresh eligible member of such a wake receives a blocked
receipt-only marker, and existing unreleased proofs are blocked. This includes an
approved member co-admitted with a denied member or an ordinary event. The refusal
is durable before the first send, between sibling sends and after failed execution
or settlement; individually admitted maintenance wakes cannot replace it with an
unblocked proof. Refusal metadata requires no optional continuation-readiness read
and also protects unmarked legacy roots without enrolling them in automatic
continuation. Their approved operations retain the normal single-send receipt
path. Unsupported source lanes retain their existing admission and resume paths.
A known successful released or delivered observation stays outside a fresh
continuation group, including a delivered historical row without an owner marker
already present in a queued or replayed wake. It receives no new marker and does
not enter fresh membership; maintenance does not enqueue delivered rows. Its
immutable earlier release cannot be joined or launched
again, while independently approved new members can promote and complete their
own proof even when admitted beside that observation. Their final settlement can
publish the old receipt alongside the new result: each release ID and first
delivery ID are preserved. Only an undelivered receipt records the publishing
turn; replay cannot overwrite it. A released but undelivered observation records
its first delivery beside the fresh result. Denied, unknown,
blocked or invalid-authority observations do not receive this exclusion. Historical
proofs without the original admitted turn ID remain receipt-only. Successful
final settlement marks every receipt in the atomically released handoff delivered,
including members absent from that final wake, so maintenance cannot publish a
duplicate sibling delivery. Different task roots remain partitioned by normal
admission; stale task snapshots are pruned before continuation.
The normal source admission also removes missing, stale-key, foreign-conversation
and incorrectly typed entries in the retained-decision namespace under its exact
conversation/key/worker transaction. It renders no foreign proposal data and
preserves unrelated events. Rotation cannot wedge queue removal. A separately
admitted ordinary event completes on its own input and turn; the owner's answer
and receipt delivery stay attributed to their actual releasing turn, independent
of later messages in the same conversation.
After normal model/context preparation, an atomic batch release fences the live
worker, task, source, actor and key before the request can be sealed for model
I/O. The continuation captures the complete turn authority when prepared and
reuses that proof at release, including exact decision events and a legacy
worker identity without an execution attempt. Supplying a later snapshot cannot
rebind the prepared capability. Changed worker/events leave its release unused;
an independently admitted legitimate recovery can prepare and release once.
Release uses MongoDB time for turn/key expiry. An explicit turn lease must

be strictly in the future; null or missing leases use `started_at` plus the
engine's active-turn TTL, with the same strict expiry. An explicit expired lease
never falls back to a fresh start date. Stop and exact worker/epoch/claim fences
remain required. The same transaction writes the exact live
`assistant_agent_credentials` relationship for the original owner, conversation
and key, serializing its revocation or rotation without decrypting redundant
ciphertext. The original verified credential/key identity is required on every
model attempt. A retained continuation cannot mint, adopt or use a successor on
model credential rejection; unrelated ordinary recovery keeps its existing rules.
Task snapshot predicates compare typed fields independently of
BSON key order; absent optional parent/source fields match their null form,
while required identities remain exact. Only one release wins. A crash before release leaves the completed effect
recoverable without another provider send. Preparation failure leaves it pending;
ordinary failed-turn settlement does not mark that receipt delivered or finish
the root. Existing bounded maintenance can wake that exact unfinished task again.
Release is irreversible: an ambiguous launch or lost model/settlement response
cannot start another model task. Existing recovery of the same sealed model
request retains its original lookup, idempotency and egress fences.

Denied, expired, waiting, cancelled, failed HTTP, uncertain and operational-error
outcomes do not establish continuation eligibility. HTTP 202 records
`activity_outcome=pending`, retained state `unknown` and failure code
`provider_completion_pending`, even with a readable response body. Its private
receipt, immediate reply and recovered reply use the literal notice: “The provider
accepted the operation (HTTP 202); completion is pending and unverified. It will
not be sent again.” It cannot launch completion-dependent model work or readback,
and recovery preserves the classification without resending the effect. For a
[program](NYX_PROGRAMS.md#5-dispatch-interruption-and-recovery), a fully
received 202 can separately answer the calling program. Only the bound
private audience can receive the body. The pending notice and wake rules
stay in force. A supervisor write always requires a receipt confirming
the exact update. A rejected or unconfirmed update keeps the program
claim blocked even on a successful HTTP status. The separately bound
assigned-specialist observational read follows the
[personal supervisor contract](chat/09-nyxbot-orchestrator.md#personal-supervisor-ledger-write-review-2605)
and cannot establish completion or attribute observed state to that attempt. Other
readable successful synchronous HTTP responses retain their normal success path.
A mixed terminal wake durably blocks its still-pending success markers before
publishing its receipt; the original batch proof also protects the earlier crash
window. Historical receipts without a complete original decision/admitted-turn
proof, unavailable results and released receipts remain receipt-only. Shared/group/org/platform/delegated/voice/external sources retain
their existing receipt behavior. Release metadata contains only version,
original decision request IDs and admitted turn ID, joined handoff IDs and turn,
prospective admission union, blocked state and the releasing turn ID; the encrypted
receipt remains the single result copy. Release matches both the promoted handoff
and the latest admission union, so a newer unresolved admission cannot borrow an
older release proof.
Private denied, expired, historical and released receipts remain readable after
their task deadline. Their display precedes full execution-task equality, live
root/credential and optional-readiness checks; execution and release retain those
exact authority fences. Owner-message source lookup applies only to a possible new

dispatch or an undelivered eligible continuation marker, never to those terminal
status paths. An expired task cannot dispatch or release a continuation.
Encrypted-result retention removes the ciphertext and its context marker together;
an inconsistent record fails closed. Operational failures report the failing
`permission_resume` or `permission_release` stage without provider data; live
authority refusals at these boundaries settle as cancellation.
Permission refusals carry an internal disposition distinct from ordinary Stop
cleanup. The normal owner driver does not convert them into conversation-wide
machine cancellation. The watcher recognizes Stop only from the current
persisted `stop_requested` flag. Public Stop of a retained turn keeps the
authenticated original target through a lost or successful update and scopes
watch/machine cleanup to that turn. Settlement followed by a new turn cannot
redirect cleanup to the successor. Worker fences reject non-object worker and
attempt parents and non-scalar worker/claim/epoch values; missing/null legacy
workers remain supported only when the admitted snapshot has no worker. Lease expiry reports `turn_lost` at
`lease_expiry`; ownership/event replacement relinquishes execution. Neither
condition creates Stop authorization. Driver conversation-wide job cleanup
requires that persisted Stop and original-turn proof in its transaction.
For `automation_v2`, the authorized Stop handler owns cleanup and carries its
protected run/job set through exact node cancellation; the driver performs no
second, broader cleanup. Retained permission settlement repeats
the originally admitted worker (including legacy turns without an execution
attempt), semantic task/source/key/model and complete decision-event proof in
the message transaction. Stop and lease expiry can settle a still-owned turn;
replacement ownership or changed decisions relinquish it without a final reply,
queue consumption, job cancellation or active-turn removal.
The retained runner verifies that same identity before starting its driver or
stream checkpoint; an unavailable ownership proof leaves the admitted turn
recoverable and is not a settlement receipt.
Retained stream checkpoints repeat the captured turn/event authority in their
write transaction and carry a keyed identity proof. The encrypted replay window
carries a separate `retained-window-v2` proof of the same admitted authority and
its actual request key. An older `retained-window-v1` proof does not bind that key
and follows the unavailable-material disposition below; it is not re-signed as
usable replay input. History, reconnect,
activity projection and final checkpoint recovery validate the saved snapshot's
worker, task/source/key/model and complete decision events before using text,
cursor or upstream replay metadata. An incompatible checkpoint is withheld as
a whole, including its cursor; absence of usable text does not prove a request
never started. A stale or historical markerless retained checkpoint/window
cannot authorize transcript fallback, decryption or a fresh model request.
Retained checkpoint writes and projections also bind their producing request
key and known response to the actual current window. A late delta from request A
cannot write text or cursor into request B under the same worker/decisions.
`reply.window_key` records this ownership; a compatible older checkpoint can
derive it from its existing upstream cursor. A prefix without either proof is
unavailable when a replay window exists. Authorized window authoring/rotation
transfers a validated prefix to the new key and clears the predecessor's upstream
cursor in the same transaction. It does not authorize late predecessor output.
Retained live publication applies the same original/current authority and actual
request/window/known-response checks before every text delta, complete block and
recovered snapshot. Checkpoint refusal is not a substitute for this publication
check. No fragment from a replaced request is broadcast to the connected owner.
An unconfirmed retained settlement emits only a safe `settlement_unconfirmed`
notice: it withholds local terminal text, completion/success frames and live
post-turn handoff. A later recovery can publish the exact durable saved result.
Ordinary enrolled window transitions preserve the authorized accumulated prefix
while transferring its producer key and clearing the predecessor's upstream
cursor atomically. Recovery looks up only the current request and consumes only
that request's own cursor, even before its first output.
An authenticated restart offer and successor claim each verify the original
authority and transfer the checkpoint and window proofs atomically with their
epoch/worker/claim change. A changed same-ID event cannot acquire that transfer,
even when no checkpoint text exists. When the current admitted authority is
intact but its saved material is incompatible or historically unmarked, offer
and claim persist `restart_admission.retained_recovery_unavailable`, discard
the reply/cursor and encrypted replay input/context marker, and retain only
non-replay window metadata. This is a local terminal disposition, never a new
release or proof transfer. The current normal runner or claimed survivor settles
once with empty text and `outcome_unknown` at `retained_recovery`; it performs no
model lookup, cancellation or execution from that material. The direct terminal/
claim-deadline path applies the same disposition without restoring earlier proof.
Stale worker/event snapshots still cannot mutate or settle the current turn.
Sorted orphan passes continue across such rows and return completed unrelated
rows on either side for the normal `after_turn` hooks. A row that loses its exact
ownership between scan and offer is a per-row miss; operational database failures
remain errors. Admission can offer an
expired affected turn without a permanent conflict; a new human admission can
proceed after its safe terminal settlement.

Retained budget recovery validates the original/current decision authority and
saved window proof before lookup or accepting an already-terminal window. An
authenticated failed-budget or not-found result does not bypass this validation.
Refusal recording, saved-refusal retry, authenticated absence/not-started key
rotation, acceptance and terminal confirmation repeat the proof transactionally
against the actual request key and expected window state. An absence rotation
seals input and creates a fresh key-bound proof in that same transition; budget
and image follow-ups carry the resolved successor key, never its predecessor.
Continuation authorization carries the exact resolved window key and requires
that same window's terminal state, or the originally expected absence of a
window. Authoring a replacement window atomically binds the exact predecessor;
another terminal window cannot substitute for it. Every actual retained model
send revalidates admitted authority and its newly saved window. An unenrolled
foreground request requires window absence and does not invent a replay window
for capacity, start or budget retries. A first background request can downgrade
only after an exact pre-execution `background_disabled` or
`idempotency_key_required` refusal, with the original decisions, live credential
relationship/account and actual unaccepted, nonterminal first window validated
atomically. The durable refusal records its key/status/code; the window expectation
then becomes absence. The server-authored `execution_permission_resume` bit keeps
this validation scope after downgrade or decision namespace loss. It only adds
refusal/validation requirements and never grants execution or a fresh release.
Every later iteration still uses the original admitted authority; a current
marker-bearing row without named permission decisions settles safe uncertainty
instead of entering ordinary execution.

Cleanup keeps the key and observed response of the actual in-flight request.
Cancellation and late acceptance verify that original admitted authority and
exact key again; neither can adopt a replacement window or its response, even
with unchanged worker and decisions. A proved ownership loss stays a permission
refusal. An operational read/commit failure stays an operational error with its
stage and no model send or cleanup cancellation inferred from it. Ordinary
continuation and platform-origin update fences keep their existing paths.
Normal stream reconnect validates that captured request before loading replay
input, looking up a response, mutating state or settling. A typed binding refusal
or operational failure propagates directly; it is not a transport interruption.
Recoverable transport interruption reattaches only to the same key and known
response. First-output bookkeeping uses that same authority/window fence.

Authenticated `not_started` with `tool_dispatch: none` can authorize recovery of
an acknowledged response only for the exact saved request/response and without
an accepted output cursor. It fences the actual accepted state and either its
matching running response or response absence before rotation. `not_found`
retains the stricter unaccepted/no-running-response requirements. Database proof
and confirmation each have their own bounded deadline; their timeout retains
operational disposition. The three-second upstream lookup deadline starts at the real HTTP dispatch
barrier, after local catalog, authorization and route preparation. Pre-dispatch
catalog/DB failures and their separate preparation deadline remain operational
for retained permission work; they do not establish an upstream lookup or
authorize cleanup cancellation. Ordinary enrolled recovery retries transient
local preparation failures within its existing recovery bound and can settle
after a healthy lookup, without treating the failed preparation as a dispatch.
Dispatched transport uncertainty may use authorized cancellation of the captured
request.
Neither an outstanding model card nor a foreground/persisted optional-image base
answer consumes a typed authority/operational failure. Those failures cannot
clear the session as an image fallback or complete an earlier answer. Ordinary
optional-image failures retain their existing fallback behavior.

Retained terminal receipts carry a completion fingerprint of the original
admitted authority and exact window or expected absence. The idempotent saved
reply path validates this fingerprint before accepting a deterministic reply ID
or shared attempt ID. A predecessor cannot accept a replacement's completed
message as its own. Terminal publication uses the exact durable reply text and its publication
claim. Settlement also commits versioned pending post-turn work on that same
owner-owned message. Its explicit routing view contains only hook scope: it
omits encrypted replay input, session bindings, stream text/cursors and private
event contents. Event records retain their resolved reply destinations and
source identifiers together, so a reclaimed hook selects each followed or
coalesced destination with its own source association. The dedicated original
channel permission-result path keeps its admitted source instead of using
generic destinations. Gateway replay terminal publication compares the original
event/actor/conversation/turn and rendered message at commit, including after
image preparation. Managed saved-reply text effects repeat their rendered
source projection at the final send barrier. Changed or missing sources refuse
publication without rebinding the rendered answer. Existing
owner/conversation erasure removes the message and its pending view together;
normal DTOs and account export keep their existing projections.
Normal runner, direct survivor, orphan settlement and shutdown share this work.
A partial index on `retained_completion.handoff.available_at, _id`, restricted
to pending version-1 handoffs, supports the due scan. The scan filters free or
expired claims before its 100-row limit. A claim lasts 60 seconds; the worker
revalidates it immediately before invoking the hook, renews it every 20 seconds
while awaiting work, and qualifies acknowledgement by the exact still-live
claim. Ownership loss drops the awaited hook. Ambiguous claim or completion
acknowledgements resolve against that same logical message and physical claim;
a committed completion does not invoke the hook again. Each sorted orphan row
runs its ordinary post-turn handoff before advancing, so later operational
failures cannot discard earlier completed rows. Retained receipt recovery has
an independent worker; its scan failure or stalled hook does not gate ordinary
orphan selection or ordinary per-row shutdown hooks. Stopped enrolled snapshots
still request their rightful window cleanup at settlement. Shutdown reads
canonical saved text/error instead of supplying an empty answer for retained
work. A retained invocation handoff is complete only when the matching durable
invocation-turn receipt has acknowledged its required hooks and exact result
message. A returned hook future without that acknowledgement leaves pending
work retryable. Deferral releases only the current still-live claim; it cannot
release a replacement claim.
A process loss between hook effects and their completion acknowledgement can
repeat the hook after lease recovery. Its existing per-turn/source delivery,
invocation and report identities remain the deduplication boundary; this work
never reopens a model or provider send. A completion row without the versioned
routing view does not manufacture pending work. Historical completion rows
without the ownership fingerprint do not authorize retained terminal replay.
Saved-result retries preserve the durable failure code and exact recorded stage,
including stages outside a fixed allowlist. A permission operational failure keeps
its cause/stage even when the model callback recorded a separate policy refusal;
that policy fact is retained independently as message metadata.
Background cleanup of a model-policy refusal preserves that refusal as the
terminal cause when cancellation confirms a cancelled response. A persisted
human Stop keeps its own settlement precedence.
Model callback markers carry a physical generation plus the admitted authority
and actual request key. Finalization requires the captured generation and
original/current window proof in the same transaction that deactivates it.
An external HTTP model callback authenticated only by the conversation key
does not prove its producing generation. It cannot set or clear a generation's
refusal-card association from the currently loaded window or authority. Its
normal durable action card and refusal remain available through authenticated
owner history and the owner decision route. Automatic card-specific model
fallback uses only an already correlated compatible marker; the HTTP callback
contract supplies no producer-generation carrier for a new association.
The correlated card belongs to the marker's creation turn; its requested turn
may identify the earlier human input that an event continues. A legacy card
without a creation turn must identify the marker's turn as its requested turn.
Authorized authoring, key rotation, downgrade, restart offer and survivor claim
transfer live marker scope with their own transaction. Inactive markers stay
consumed. A live historical ordinary marker with the pre-generation layout is
normalized only under its exact owner, conversation, turn, credential, claim and
unexpired lifetime; retained or partially marked ambiguous records do not take
that compatibility path. A current normal or survivor finalizer consumes its
own pending refusal once.
Capacity acceptance audits only the actual positive wait transition. Repeated
acknowledgement and immediate later continuations do not re-audit accumulated
historical wait time.
Ordinary stream checkpoint and restart behavior remains governed by the chat
engine contract. A stale predecessor checkpoint loses its request-key CAS
without terminating the writer needed by an authorized successor request.

Marker authoring, joining and release require the optional fleet capability
`permissions:execution-owner-continuation-v3`. It requires observed support from
all serving readers, admission, dispatch, settlement and recovery workers; v1/v2
support does not satisfy it. The original-root evidence format and capacity remain
v2. An authentic unmarked retained effect does not read optional continuation
readiness, either during binding or before provider dispatch: its normal
authoring/version/source/credential checks still govern one authorized send and
its legacy receipt. A preceding v2-marked root with only fresh version-0 intent
also sends its otherwise authorized effect once and commits a blocked receipt-only
outcome when optional v3 readiness is unavailable. It publishes no positive v3
marker or eligible joined handoff. Existing eligible v2/v3 pending continuations
refuse on readiness loss. A still-authorized current worker handles enrollment
or task/source failure through ordinary cancellation and grant retirement and
returns a truthful not-sent receipt. Loss of worker/event authority propagates
without preparation or retirement. Optional batch metadata grants no execution
authority. Version-1 pending markers remain receipt-only on upgraded workers.
Version-3 handoff markers
cannot release through v1/v2 readers. It adds no cohort prerequisite, feature flag,
collection or backfill. The versioned release indexes are installed at startup. Before binary rollback, disable effective execution

cohorts and drain/cancel pending owner continuations and marked original tasks on
upgraded workers. Older binaries must not rejoin an activated fleet or continue
those tasks: they cannot preserve batch proofs, complete dispatch evidence or the
pending-release lifecycle. Keep released/uncertain claims intact and recover
unfinished work through authenticated web history.

Production startup installs the partial compound indexes
`execution_owner_release_v1`, `execution_owner_release_v3` and
`execution_owner_release_v4` and `execution_owner_release_v5` on each assistant envelope's conversation and released
turn. Each index selects that proposal version and a string released-turn ID. The
production lookup explicitly combines `$eq` with `$type: "string"` for the turn,
so the planner can use the partial indexes even with competing version/maintenance
indexes. Both ordinary no-match lookups and historical/exact positive lookups are
bounded to their conversation and turn, including a foreign release that must be
refused. Startup installs these indexes before the new readiness capability is
advertised. Historical rows remain readable without a data backfill.


Group receipt publication includes only HTTP outcome, never raw provider account
data. The original requester can read the bounded encrypted result on their
private permission card; other participants cannot. A private source also receives
the bounded response, with conventional secret fields redacted. Errors before the dispatch barrier report nothing sent; after it,
an unavailable response reports unknown. Neither a receipt nor a TaskRef is
bearer authority. The original caller's normal billing lane remains unchanged.

Mobile assistant history retains proposal metadata and the server's `review_path`.
Its normal thread card offers web Review instead of native approval/denial, and
the native decision handler refuses proposals independently of the controls.
Private reviews retain the exact `/assistant?c=<conversation>&card=<request>`
destination, group reviews retain `/assistant?c=<group>` with a `nyxg-` prefix and
32 hexadecimal characters, and supported v2 sources
retain `/assistant/approvals`. Links use the configured first-party frontend;
external paths, duplicate selectors, mismatched card IDs or conflicting top-level
and proposal paths are unusable. Bare UUIDs are not group destinations. Versions
1–5 retain the proposal states `pending`, `queued`, `preparing`, `dispatched`,
`waiting`, `completed`, `denied`, `expired`, `cancelled`, `not_sent` and `unknown`.
Waiting and cancelled proposals display their state and retain read-only web
Review; cancellation is distinct from request expiry. An activity's `failed`
outcome is not a proposal state. Unknown versions or states, malformed metadata and
unsupported proposals remain non-decidable and expose no Review link. Supported
terminal proposals keep their state and may link to their web record without
granting a native decision action. Ordinary approvals keep their native controls.
A failed browser launch shows retryable feedback and retains the exact Review
destination; it never falls back to a native decision.

### Authoring rollout

Deploy readers, dispatchers and authoring support to every replica; observed
support and durable activation permit enabling without roster/drain declarations. Global/org enrollment additionally requires the
broad-enrollment capability below. No new env var, TTL migration or backfill is required. Old replicas ignore proposal payloads and retain legacy
behavior; they must not serve activated cohorts. Disable enrollment and drain
pending resumes/claims on upgraded replicas before binary rollback. The unchanged
`expires_at` TTL preserves persistent rows. #2195 Part B adds non-assistant callers;
#2196 handles explicitly reviewed legacy mapping.


## Dispatch integration: #2194 Phase B

Phase B uses the same effective person/org/global enrollment, reader/dispatch readiness and live
egress fences. Non-candidate keys and unmarked old jobs/watches/voice requests do
not load execution permissions or prepare their descriptors for this feature. Marked
background work cannot fall back to an unmarked context after disabling enrollment.

Native keys keep the personal, server-held Google/Drive pilot. The engine alone
mints a verified primary plan after its adapter checks. Verification reads retain
their existing gates, are accounted separately and never select/consume the
primary operation permission. The provider send marks dispatch; an admission gap
or denial before that marker is not `OutcomeUncertain`. Failure after a mutating
send remains uncertain. Policy pause, account/epoch and live key checks still
apply. This does not enable policy-reference issuance or extend credential life.

Machine jobs and async watches persist server-owned task lineage alongside their
existing actor, key, conversation, source turn and concrete child identity. Each
provider attempt fences that child plus its root. A job's command approval does
not become permission for arbitrary HTTP bodies. Status, result and cancellation
are independent watch effects and retain the operation contract/lease ceilings.
Recovery of an uncertain submission is observation only, never resubmission.
Background children keep a message root alive; cancellation and hard deadlines
fence future calls. External Machine principals retain their own authority path.

Voice tasks copy the server enrollment hint before runtime startup and retain the
original request's visible-message TaskRef through confirmation continuations and
recovery. Cancellation fences the same root. This applies only to bounded HTTP/MCP
calls from the isolated task thread, not the live session, WS or media stream.

Before B1, a Phase B gap kept the native/proxy/MCP/watch confirmation behavior (including
existing background refusal when no live decision can be requested). Covered
suppresses only the three eligible floors; independent Machine, org, webhook,
exact-use and resource ceilings remain. No Phase B gap creates an execution
proposal or retained resume payload; that source expansion belongs to #2195 Part B.

## Global and organization enrollment

Global/org enrollment uses `permissions:execution-v1` as a rollout control, not
as the authority for an effect. The saved execution permission, its exact
bindings, revocation and claims remain authoritative. No enrollment epoch or
linearizable flag-change fence is introduced. A send racing a flag disable may
finish; off → on can let still-pending marked work continue under a still-valid
permission. It does not reopen consumed/uncertain claims or revive revoked
permissions.

`execution_permission_enrollment` now materializes **personal/org** candidacy.
A global change never scans or rewrites the person population. A bounded local
snapshot of this single flag's overrides supplies global candidacy: refresh by
change stream and five-second polling, at most 10,000 rows. Cold, overflowed,
failed or older-than-15-second snapshots provide no new candidates. The existing
person marker remains an independent candidate hint. Org enables cannot be
inferred from a snapshot without membership information. Known memberships may
narrow global candidates; a candidate is never authority.

The shared resolver preserves the existing personal flag precedence, including
Viewer memberships, legacy role/org-user rows and deny-wins org ties. A personal
false overrides global true; clearing an override restores inheritance. Active
membership means `revoked_at: null`, as in the existing flag model. Enrollment
never gives a Viewer resource proxy rights and does not expand supported lanes.
Live resolution is bounded to 256 memberships and 2,048 applicable override rows,
with two-second query deadlines. An incomplete live read is an operational error,
never an allow. A bounded hint computation may instead omit the hint so that
membership departure and account disable remain possible.

Org override changes enqueue one coalesced, leased job for that org, in the
flag/audit transaction. Scans use batches of 100 and a member-ID keyset cursor;
they include soft-revoked members for cleanup. A 30-second claim and generation
check prevent an expired/superseded worker from advancing progress or publishing
stale hints. Completed jobs repair only their org every five minutes to cover
membership/enable races; there is no population job. Signup retains its original
plain insert: a new person has no scoped enrollment to materialize, and global
candidacy comes from the snapshot.

Lifecycle hint reads use standalone queries with a whole-read deadline, applying
the pending membership/account change in memory. They never run a deadline-bound
hint query in the action's Mongo transaction, because a server query timeout can
abort that transaction even if its error is caught. Successful hints commit with
the action. Overflow, deadlines or other hint-read failures leave the hint and
queue the affected org's repair job. Only genuine transaction/write errors can
fail the action because of this bookkeeping. Disable simply clears the hint
without a lookup.

A coalesced, generation-fenced person repair receipt retains the affected actor
when an account-state read could not identify its orgs, or org deletion removes
the membership rows. The worker visits only explicitly deferred people in batches
of 25, resolves current flags, repairs the hint and schedules their org jobs.
Unresolved receipts retry after five minutes. Org deletion queues these receipts
without doing per-person hint reads inside its 100-member transaction; successful
repair removes the receipt and completed deleted-org jobs are retired. Receipt
generations protect repair writes only, never permission authority.

Admin feature-flag list responses add bounded `execution_enrollment` progress (up to
100 recent org jobs plus `has_more`), including cleared overrides' cleanup jobs.

Auth (API keys, first-party bearer/cookie sessions and MCP) computes candidacy
from the already-loaded person, without new queries. Collaboration admission also
uses its already-loaded membership scope; org-group admission reuses its existing
person read. DB-only services share the AppState-owned process snapshot through
weak database-scoped handles. A missing handle is cold, never an implicit enable.

The bounded live resolver runs before creating a new task root or group request,
before queueing a fresh voice task, and at fresh HTTP/MCP/native admission before
permission preparation or proposals. A stale-positive hint resolving off selects
legacy with no durable marked work; a stale-negative stays legacy. A voice session's
boolean is only a candidate hint; the task request is live-checked before marking.
Device-key voice remains excluded. Existing tasks, proposals, resumes, watches,
Machine children and voice continuations recheck the live effective flag at their
existing barriers and refuse/drain when off. They never downgrade to legacy.
Membership revocation therefore removes org-only participation at the next live
barrier even while an old marker remains. A global or user enable can still make
the person eligible under the normal precedence; resource ACLs remain independent.

Production heartbeats advertise `permissions:execution-enrollment-v1` with the
reader/dispatch/authoring capabilities. Global/org enables and clear-that-enables
require these capabilities plus the B1 authoring-v2 capability below. An org-disable clear is conservatively gated when any
global/org-scoped positive could apply, without scanning members to prove overlap;
a personal-disable clear uses live effective resolution. Explicit disables remain
available when readiness is red.

Rollout:

1. Deploy supporting API replicas/workers. Reader, dispatch, authoring and
   enrollment activation converges automatically from their live observations;
   inspect `serving_ready`, not the legacy diagnostic `ready`.
2. Pilot an org or selected users. Watch the admin flag response's
   `execution_enrollment` job progress; new members get scoped hints at membership
   admission, and new people enter a global cohort without a signup hook.
3. Enable the global override when ready. Snapshot refresh normally converges
   within five seconds; cold/overflowed/failed snapshots add no new candidates.
4. To roll back, disable **all effective cohorts** (global=false does not override
   explicit org/user=true), then drain marked work on upgraded binaries before
   downgrading. Do not restart old writers against an activated cohort.

The flag is rollout control. A send racing disable may complete, and off→on can
allow pending marked work under still-valid permission. Exact permission revocation
and claim fences are unchanged. Cache invalidation is neither authority revocation
nor a rollback procedure.

## Permission updates: #2195 Part B1

B1 adds a v2 proposal envelope alongside unchanged assistant-chat v1 proposals.
An enrolled personal API key can request a consolidated permission through the
ordinary UUID/slug/selected-pool proxy or supported MCP HTTP operations, either
standalone LLM gateway, native personal Google/Drive REST/MCP, an admitted async
watch operation, or a human-origin voice task. Assistant Machine service HTTP also participates when the node and server
negotiated `machine_execution_approval_v1` and all replicas meet
`permissions:execution-authoring-machine-v1` readiness. Old nodes keep their
legacy gap path indefinitely. Device-key voice,
delegated/OAuth-client/service-account principals, guests and live sessions are
excluded. Enrollment uses #2246's effective person/org/global flag resolution:
a process-local single-flag snapshot and already-loaded person hints select
candidates, then live single-flag resolution admits or drains marked work. The
registry default is off; production currently enables the flag globally. Every
v2 create, decision, claim, sweep and readback uses the same live resolver.

### External requests and readback

External requests have no server TaskRef and cannot choose Task validity. Parent
keys may choose Operation (default), an enforceable window, or persistent
permission. Login-child credentials offer Operation only, bound to that exact
child: approval cannot silently authorize sibling credentials. Native permission
keys retain their existing personal adapters, resource-policy verification and
90-day credential cap.

Only for callers explicitly opting into NyxID async approval, a bounded
`Idempotency-Key` is a keyed-hash deduplication locator under the full
actor/key/child/source/effect/authority binding. The encrypted HTTP effect retains
the single caller value and sends it unchanged on approved background execution.
Reusing it for different inputs conflicts. Connected callers always
get a per-request occurrence, even when they supply the same idempotency key:
a retry after timeout or disconnect asks again. Without a dedupe key, an async
call also allocates one occurrence; a lost initial handle cannot be matched to
a new, unlabelled request. `x-nyxid-operation-id` retains its existing durable-claim
meaning. Receipt identity expires with retained request metadata; it is not a
permanent provider idempotency guarantee.

Ordinary external proxy (UUID, slug and selected pool), MCP and standalone LLM
requests keep the legacy **connected wait by default**, using the acting person's
notification channel `approval_timeout_secs`. Native permission-key requests use
the same rule. Approval resumes the exact effect on the original connection and
returns the real HTTP response, MCP tool result or LLM stream through its original
adapter. Rejection and expiry retain the legacy error wording. Timeout or
disconnect permanently marks the occurrence `not_sent`, expires the decision and
removes the retained payload: a later approval or sweep cannot send it.
Notifications are claimed once and sent inline immediately after the review
commits; the maintenance sweep is a recovery backstop. Connected waits poll at
the legacy 1000 ms cadence and remain immediately cancellable. Wait and terminal
decision errors include an absolute approval URL based on `FRONTEND_URL`.

Background execution and polling require the explicit HTTP header
`X-NyxID-Approval-Mode: async` (including on MCP POST). Missing or other values
keep the connected wait. `Idempotency-Key` and `Prefer: respond-async` alone never
opt into NyxID background work; they retain their downstream semantics. The
NyxID control header is never forwarded to the provider. Opted-in calls return
`approval_required` immediately; add an idempotency key when retries must join
the same occurrence. Server-owned watches and voice continuations retain their existing
durable source lifecycle. They do not borrow a foreground request's waiter.

For a connected approval, callers can send `X-NyxID-Approval-Wait-Seconds`
with one decimal integer from 10 through 300. The wait and the card expire
together, measured from request receipt, at the shorter of that budget and
the configured approval timeout. Existing route-specific deadlines still apply.
Omitting the header uses the existing connected wait. An invalid or repeated
value returns HTTP 400 before approval creation. On an eligible v2 proposal,
`X-NyxID-Approval-Mode: async` takes precedence over a valid wait budget.
NyxID consumes both control headers before dispatch.

`nyxid proxy request` requests async approval and supplies an 80-second
connected wait budget. Use `--approval-wait <secs>` to change the budget or
`--no-approval-wait` to use the server's connected wait. A pending v2 response
prints the request ID and exits with code 2. Run `nyxid approval status <id>`
with the original credential to read the decision and execution result.

For opted-in requests the approval-required response carries the opaque request ID. Poll
`GET /api/v1/approvals/requests/{id}/status` with the **same parent key, login child
(if any), and actor**. The additive `execution` field reports state, a safe failure
code and an encrypted-at-rest bounded result after completion. Wrong credentials
get not-found-shaped responses. Polling cannot enqueue, approve, claim or send an
operation. Review and decision remain first-party-human-only; mobile and Telegram
remain link-only. The web inbox displays the source and available validity
choices, and existing grants inspection/revocation remains available.

### Resumption and source fences

The decision, permission and source-specific durable resume intent commit in one
transaction. Every occurrence has an independent preparation/send CAS regardless
of whether its permission is reusable. Reauthentication, selected connection,
credential replacement epoch, policy/endpoint snapshot, original task/source and
remaining independent floors are checked again. A stale preparer is recoverable
only before its send barrier. Dispatched/unknown effects never resend. Pool occurrences pin the selected
connection on retries and resume, and fence the original pool configuration and
membership before sending; round-robin changes cannot select a new recipient of
the approved effect.
Transaction lock counters are excluded from connection digests; policy,
credential and destination changes still invalidate the binding.

Native pending review is typed and exits before the permission engine's primary
DispatchMark. Verification reads remain separate and cannot consume the primary
claim. Watches park a single status/result/cancel occurrence and reacquire their
lease; a later poll is a new occurrence, and submission never grants its
lifecycle. Voice continuations retain the original human request and task root.
LLM responses stream to a connected waiter after approval. Explicitly asynchronous
output is a bounded retained receipt and is never reconstructed by calling the
model again. Only opted-in requests can continue after the original caller leaves;
status polling never claims or dispatches an effect.

The encrypted retained adapter input, including overhead, remains capped at
256 KiB. Unsupported/raw/multipart/oversized or unrecoverable inputs (including
translating AI-chat pools, source-bearer forwarding and submissions needing automatic watch registration) fall through
before a proposal write, with a metadata-only reason code. Results/payloads have
24-hour retention, and partial or unavailable results are reported explicitly.
For [programs](NYX_PROGRAMS.md#4-schedule-calls-and-wait-for-decisions), the
proposal records the HTTP status with completion. The encrypted v2
result retains verified images when the encoded receipt fits within
256 KiB minus 2,048 bytes. A larger image leaves the status and the line
“The image was too large to keep.” For large text or JSON responses an
encrypted program answer in the same record supports bodies up to 1 MiB.
An assistant proposal keeps this answer beside its existing human receipt
for private program calls. The program uses normal tool content conversion
after the original audience and authority checks. External text readback
keeps its partial indicator for binary data. Neither a status of
`completed` nor the text of a human receipt establishes a change's outcome.
Older successful activities establish completion but cannot supply missing
business values. The optional program field expires with the result.
Permissions outlive credentials only according to their reviewed validity;
permission does not prolong an expired key, admission deadline or stopped task.

### Rollout

Activation additionally requires `permissions:execution-authoring-v2` across all
replicas, alongside the existing reader, dispatch, v1 authoring and broad-enrollment
capabilities. Global activation is already live, so v2 becomes applicable to that
cohort once every live observation advertises the new capability and activation is recorded.
Deploy readers, source runners, indexes, refusal paths and web DTOs first; no
roster/drain assertion is needed before enrolling a cohort. Unenrolled requests perform no new
preparation or reads. V1 and legacy card decisions are unchanged, and legacy
handlers refuse any proposal before mutation. Disable and drain pending v2 work
on upgraded replicas before rollback. The existing `expires_at` TTL and
persistent-grant sentinel are unchanged; there is no backfill or new environment
variable.


### Machine service HTTP proposals (Part B2)

The original Assistant job's signed node/runtime, context revision and authority
lease bind one bounded HTTP effect. Approval resumes only that service request;
it never reruns the command, launches/restarts a job, renews a lease or lends the
job creator's permission to an external Machine principal. Original actor/task,
service declarations, machine ceilings, independent confirmations and org
instruction receipts remain mandatory at dispatch. Lost job/source authority
blocks both unsent work and result delivery.

Connected waiting remains the default, capped by the original gateway's 120-second
header deadline, the person's approval timeout, job/task and key expiry. Upload
and preparation consume that window. If fewer than 15 seconds remain when a gap
is found, NyxID returns the legacy `ApprovalFailed` timeout-shaped error with an
absolute approval URL and writes no card or proposal. Disconnect/timeout while
waiting makes the occurrence permanently unsent and undecidable. Approval returns
the real provider response on the same connection. A failed final source or
cancellation check before provider handoff records `not_sent`. A failure after
handoff may be uncertain and is never replayed automatically.

Only negotiated `X-NyxID-Approval-Mode: async` opts into background approval.
`Prefer: respond-async` and `Idempotency-Key` retain their downstream meaning and
never opt in by themselves. An async caller may use Idempotency-Key to join the
same occurrence under the exact job/actor/runtime/lease/effect binding. Connected
retries receive new occurrences. The NyxID mode header is not sent downstream.

The local job gateway exposes `GET /_nyxid/approvals/{opaque_id}/status` after
negotiation. The node signs every readback; only that live job/runtime/lease and
original actor may retrieve the retained result. The handle is not bearer
authority, polling never dispatches, and no assistant key is sent to the node.
Readback stops when the job finishes, is cancelled or loses authority.

Result delivery checks live authority once before headers and then at most once
per second or per 1 MiB released, whichever comes first. The periodic check is an
indexed aggregation, not a transaction per chunk. Local cancellation is immediate;
already delivered bytes cannot be recalled. Legacy/non-B2 response delivery adds
no database commands. Retained requests still have the 256 KiB envelope cap;
raw, multipart, oversized, git and unrecoverable effects stay on legacy prompts.

The server change is inert for nodes that do not advertise the capability. CLI
support ships separately when the owner releases the node binary; no forced node
upgrade or version bump accompanies server deployment. All API/worker readers
must support the new closed Machine source/adapter variants before readiness
allows authoring. Keep existing B1 sources available during that rollout. Before
rolling back to B1-only binaries, drain/remove every Machine-variant proposal row,
including terminal rows, since old typed readers cannot deserialize that variant.

## Legacy mapping and admission diagnostics (#2196a)

There is no data migration, backfill, index, TTL change or new environment
variable. The following records continue through their original evaluators.
Missing account, input, audience or lifetime bindings never become authority by
inference. An explicit upgrade requires a new human-reviewed server-built
execution contract; it does not relabel or delete the old record.

| Existing record | Retained guarantee |
| --- | --- |
| Service / Agent / Key allowlists and conversation-key mirrors | Access ceilings and live owner/org/share/platform ACLs; no affirmative operation consent. |
| Scoped operations / InputRules | Compiled method/path/query/body and contract ceilings on each prepared effect; permissions cannot widen them. |
| Legacy ApprovalGrant in grant mode | Recorded service/requester/scope, finite expiry and revocation. Absent `org_scoped` remains personal; true retains deliberate org-member reuse. It satisfies only its own approval layer. |
| Per-request service approval | One original waiter, expiry and cancellation; no reusable grant or inferred exact provider-idempotency promise. |
| Exact approvals and action cards | Exact bindings, one-use claims, expiry and terminal receipts. Management cards amend only their stated ceiling after the authorized decision. |
| Shared Always / Once / Skip | Actor connection, conversation/key, operation, share/behavior/authority bindings and original claim/skip rules. Always is not cross-conversation consent; Once never becomes Always. |
| Full / Auto / Ask | Prompt defaults only. A matching execution permit satisfies only its named eligible floors. Explicit deny, org instruction, webhook, Machine/login and delegation requirements stay independent. |
| Native permission keys | Immutable personal policy, adapter resource verification, live pause/revision/revocation and at most 90-day credential life. Verification is separate from the primary write claim. |
| DurableOperationGrant | Original scheduled owner/key/connection/endpoint, finite validity, input limits, quotas, replay policy and execution journal. No counter reset or persistent conversion. |

Legacy requester identity remains `AuthUser::approval_requester_id()`; it is
not retrofitted to the new contract's explicit API-key principal. In particular,
a general key's legacy token-subject binding must not be mistaken for a per-key
execution contract.

Billing remains on the original resolved credential/execution lane. Shared
actor-owned credentials remain the actor's; platform-key usage is billed to the
acting person. A permission or approval never substitutes a billing owner.

Operational admission telemetry is metadata-only: a single aggregate
`execution_permission_decision` event per request context, including prepared
MCP re-entry and connected-wait recursion. It uses the existing structured server
log pipeline, not product analytics (whose consent lookup would add commands).
There is no synchronous per-request audit write, no diagnostic database lookup,
and no event/extra command for an unmarked coordinator. Legacy outcomes are
logged at debug; covered, requestable-gap, hard-denial and operational-error
outcomes remain info. Diagnostic state tolerates mutex poisoning, including
when an abandoned request is dropped during unwinding. Existing transactional
requested/saved/denied/dispatched audits retain their original coupling.

The fields are the server operation UUID, route, decision, closed cause, stage and
whether this is a resume. Coverage also records the closed lane, validity and
floor enums and whether an operation claim is required. No input values, paths, headers, credential identifiers,
provider bodies or text enter the event. Decision causes distinguish:

- `covered`: `permission_covered`.
- `requestable_gap`: `permission_missing`, `subject_changed`,
  `connection_binding_changed`, `context_changed`,
  `operation_or_inputs_outside_scope`, `validity_not_covering`,
  `additional_floor_required`.
- `hard_denial`: explicit policy/ceiling, revoked or invalid permission, unsupported
  version, used claim, dead task, resource denial or ineligible decider. A marked
  resume that no longer covers refuses. A rejected or expired review reports
  `proposal_not_live`. A duplicate submission that finds an approved occurrence
  reports `occurrence_already_reviewed` and keeps the original review handle.
- `operational_error`: unavailable authority/readiness/enrollment resolution,
  candidate overflow, required resource verification, an uncertain outcome
  (including a retry that finds an `unknown` receipt), or
  `admission_abandoned` when a started admission future is dropped.
- `legacy`: a stale-positive hint resolved off, unsupported source/transport, or
  no eligible floor. This is not a denial of the ordinary legacy path.

The event describes **admission**, not provider completion. Independent floor
prompts and later live fences remain possible; provider outcome/attempt evidence
comes from existing dispatch and result receipts. Candidate failures are not
logged individually or mistaken for the aggregate result when another whole
permission covers. The rollout flag remains a hint plus live admission check,
not authority; disable drains marked work without retroactively undoing a send.

At rollout, an ACK_HEADER retry retains the ingress decision to use an existing
legacy card. This suppresses only new proposal authoring: saved permissions,
ceilings and live drain checks still run, and the normal legacy gate must match
and consume that exact card. A forged ID or changed call cannot authorize a
send. Shared Once and Always decisions are observed under the original exact
actor/key/conversation/connection/operation/behavior/expiry binding. Observation
issues no execution permit: the normal shared gate still checks live authority
and claims Once before egress. A consumed HTTP Once decision cannot authorize
another occurrence; changed consent must pass the original live checks.

Existing assistant choices, including persistent, still bind one conversation.
The separate, explicit v3 choice supports private cross-conversation reuse only
under its readiness gate and eligibility rules above. The v4 source below adds
verified-owner channel review/resume and separate result delivery. Other channel
sources, automation, guests and live voice remain outside that source list; no
migration diagnostic implicitly enrolls them or changes their audience.

### Verified-owner channel proposals (v4)

A personally owned channel bot may admit an enrolled owner's original verified
human message as a Channel audience. Guests, unknown/bot/forwarded senders,
custom events, org/shared agents, org bots and device voice do not acquire this
source. Native permission enrollment uses the provider's actor classification
before legacy chat normalization: current native WhatsApp events report
`unknown` and remain on the legacy path. A stored proof binds the original event,
agent/key, task, exact settings
chat and thread, route/bot/gateway binding and policy generations. Private web
permissions never cover the channel audience. Delegation preserves this source
and audience or refuses; it cannot convert channel work to private work.
Absent policy counters mean zero; the permission audience revision is that
thread counter plus one, preserving the existing positive-revision contract.
Invalid or overflowing counters refuse admission. Source fence counters remain
transaction locks and do not count as policy changes in authority snapshots.

The optional `permissions:execution-authoring-channel-v1` readiness capability
requires durable activation and observed support from every live reader, worker
and channel policy writer; no roster/drain assertion is required. Unknown/unready fresh sources remain legacy; marked work
refuses/drains when readiness, enrollment or original-source authority is lost.
The channel ingress has no loaded person row: its zero-command candidacy uses
only bounded global/personal snapshot hints. Org-only enrollment is not inferred
without membership data. The live single-flag/person check precedes marking.

Only a signed-in owner on the NyxID web review can decide a v4 proposal. Channel
“yes” replies still address legacy acknowledgement cards, never execution
proposals. Reviews explicitly disclose the original channel audience; choices
remain exact-conversation operation/task/window/persistent permissions. No
across-private-conversations choice is offered. Review lasts at most ten minutes
and is capped by the original task and reply-source deadline.

The separate [personal supervisor ledger-write review](chat/09-nyxbot-orchestrator.md#personal-supervisor-ledger-write-review-2605)
uses `yes write-<code>` for one eligible delegated personal Bitable write under
the underlying personal policy: PerRequest for unmarked work, and required Grant
or PerRequest for marked assigned work, including implicit Writes only. A
key-specific Ask uses the specialist key and remains a fresh DM decision in Full
access, including when no satisfiable execution floor is missing. It applies
to enrolled work with exact execution coverage and preserves the underlying
policy's authority snapshot before any approval or legacy-return decision. Coverage can
satisfy its declared personal-service layer; it never supplies this independent
DM decision. A gap retains its required web decision and all other floors. Its
typed retained resume must obtain a fresh exact decision in the original DM
before sending. A DM decision never decides a proposal or creates reusable
execution permission. Marked work retains enrollment/readiness, task, claim,
expiry and final authority checks throughout; no failed delivery downgrades it
to an ordinary approval or unmarked execution.
For an assigned single-record Bitable update, the operation family selects this
floor independently of review serialization. An unrenderable effect or ambiguous
header/provenance binding refuses admission before coverage or proposal creation;
it does not remove the DM requirement.
The marked connected wait reads an existing timeout or its implicit default
without creating notification settings after the permission's authority snapshot.
Retained readback requires a typed `permission_decided` event with its matching
durable assignment and task. The exact request's provider rejection remains
explicit in readback, coalesced and terminal notices; observing a matching row
does not convert a rejected attempt into a successful write.
For this bound retained path, `completed` records a finished HTTP exchange.
Success also requires a completed response with a unique JSON `code: 0` and the
exact selected record receipt. HTTP 202 is provisional. A documented definite
Feishu/Lark rejection records `activity_outcome: failed` with
`provider_http_rejected` or `provider_application_rejected`, including HTTP 200
with a nonzero application code. The classifier uses the same documented
non-application code distinction as `lark_base_writes::classify`. Transient or
unrecognized codes, 5xx, malformed or mismatched receipts and transport ambiguity
remain unconfirmed; none proves rejection or successful application. Provider
prose never supplies the result notice. Recovery preserves the exact receipt's
failed activity and rejection attribution, including receipts predating the
explicit rejection code. Independent reads prove observed state only.

A private assigned-specialist v3 decision uses the same runner's specialist
readback outcome only after one bound decision event freshly dispatches a
confirmed operation. Its active assignment and live owner NyxBot destination
must still agree with the proposal. The follow-up model uses the specialist's
current grants to independently read the affected cells and report observed
values; it receives no owner-continuation release marker. Terminal receipts,
coalesced decisions and superseded assignments remain receipt-only.

Retained effects with this independent requirement use envelope version 5 and
the existing `v4` storage arm, record binding and historical AAD. Their encrypted
payload also retains the admitted original assignment, specialist/key/task and
effect occurrence; no code, raw review or second copy of row values is stored.
Selection, deduplication, decision, resume, cancellation, purge and uncertainty
use the same occurrence/state machine as v4. The shared credential-bearing resume
API returns one typed outcome: terminal notices, a durable original-owner
continuation, or a v5 assigned-specialist readback. The last variant requires one
bound `permission_decided` event, the exact retained assignment/source and
`report_to`, a fresh claimed dispatch and the specialist's live original task.
The task-root proof stays bound to its stored task, and the assignment proof to
its retained original assignment and restored specialist turn. Delegation from a
later admitted Event can refer to a different authenticated message in the same
owner chat. Cross-proof checks bind owner, NyxBot agent/conversation/key, channel,
thread/settings, audience and policy revisions; event IDs, original/assigning
turns, event-specific policy digests and source expiries remain independent.
Both proofs and their deadlines are checked again after the provider receipt is
durable, including the original task and assignment context reset. Display-only
audience labels never supply authority. It creates no owner-continuation release
marker and grants no owner or supervisor credentials;
model/tool execution retains the specialist's own current grants. Owner-only
continuation release and withholding run only when an admitted request satisfies
the owner/version eligibility predicate, captured before source and readiness
checks narrow it. An assigned v5 specialist readback skips this reconciliation;
a mixed wake with an eligible owner request retains it. Both specialist source
proofs remain required after the durable provider receipt. A newly uncertain
attempt permits only a qualified observation; terminal or replayed receipts cannot
start another readback. A terminal failed-HTTP receipt retains that failure
attribution and the unconfirmed final-state qualification. Coalesced outcomes
retain every request's status and never select a readback target. Readers that
do not understand version 5 refuse it. A current reader refuses an older retained delegated write
when the required original assignment proof is absent; missing metadata never
implies consent. The original task/source deadlines cap the DM review. A
positively unsent or uncertain marked review keeps its bound requirement visible
and cannot be approved through the ordinary web fallback.

Deployment requires recorded activation and observed support for
`permissions:execution-supervisor-write-v5` from every live API dispatcher and
resume worker serving this path. Required marked-write admission, v5 proposal
authoring/decisions/resume, original-DM decisions and send claims, and fresh
specialist readback after a durable receipt recheck this capability. Readiness
loss refuses these boundaries without an ordinary approval or unmarked fallback.
The existing `permissions:execution-dispatch-v1`,
`permissions:execution-authoring-v1`, `permissions:execution-authoring-channel-v1`
and execution-enrollment readiness checks remain required; those older
capabilities alone do not attest this behavior. A versioned retained row protects
its own resume, while the dedicated capability also gates direct covered calls.
Drain eligible calls and retained work, and cancel or finish their original task
roots, before rollback to a replica without this capability; enrollment is never
disabled to bypass this floor.

Post-review results have a separate `execution_permission_deliveries` occurrence,
committed with the ordinary stored assistant message. The outbox retains only
references, not another copy of the answer. Deliveries in versions 5 and 6 keep a plan
fingerprint, part count, confirmed-prefix position and receipt identifiers only.
Their 180-second preparation lease uses MongoDB time and is recoverable until
an exact claim/part fence commits `dispatching` immediately before provider I/O.
That send has a fixed 120-second window. Each confirmed receipt advances the
prefix atomically; recovery sends only the remaining suffix. A reclaimed lease
fences the original preparer. `dispatching` is irreversible: a crash after that
boundary, including acceptance without a saved receipt, becomes `unknown` and
is never automatically resent. Source policy, task epoch, enrollment and
readiness are fenced again before release. A pre-effect authority refusal
finishes as `refused` with a skipped audit. A validation database error leaves
an owned `preparing` part eligible for recovery. Only an occurrence in
`dispatching` can settle as an unknown send. A completed task may release its stored receipt;
a cancelled task or changed epoch may not. The original terminal stream/native
replay claim is never reopened. Ordinary initial answers keep their existing
transport behavior.

Direct and gateway-era relay receipts reply through the original local
inbound message/topic, including sources with a sealed target; there is no
fallback to the gateway or a newer local message. Native receipts use a distinct
occurrence key on the original gateway event. Eligible native receipts retain
the 29-minute bound and exact native event; no latest-event, proactive-send or alternate-destination fallback is
allowed. A confirmed native side part commits its receipt and promotes the
occurrence to version 6 atomically. Workers that lease versions 4 and 5 skip the
promoted occurrence. A remaining side part requires the event's side-message
capability. A confirmed legacy prefix keeps its version, plan and event-reply
route. On non-native channels, deliverable tool images (`chat_tool_image`,
excluding `chat_delivery: false` computer-use captures) precede the reply text
using `nyxbot_image_deliveries_v2` claims under live receipt authority and the
canonical audience key, reusing the `event` recovery source variant; any
image-failure notice is pinned in `ResultPreparation.notice` so multipart text
retries keep a stable fingerprint, while non-image attachments and
`chat_delivery: false` captures remain in the web thread. Native gateway
receipts cannot carry relay images and append the standard image-failure note
when a deliverable tool image is present.
Expired/refused/unknown delivery is recovered through authenticated web history.
Terminal outbox metadata is retained for at most 24 hours; TTL is cleanup only.

For an ordinary rolling upgrade, operators do nothing. New workers promote only
version-4 pending or expired-preparing rows; old workers ignore version-5 rows.
Historical dispatching/unknown rows retain their original meaning. A binary
rollback to version-4 delivery workers parks version-5 pending/preparing work
until a supporting worker returns within the existing source expiry. Do not
rewrite those rows or uncertain claims to force delivery.

For rollback of the channel permission feature itself: disable enrollment or
remove channel readiness on upgraded binaries,
drain/cancel v4 work and preserve uncertain claims before rolling binaries back.
Do not restart old readers/workers or policy writers while v4 work is outstanding.
