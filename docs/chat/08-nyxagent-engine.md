# NyxAgent assistant engine

Owner execution and settlement live in `services/assistant_nyxagent_runtime.rs`;
HTTP adapters retain authentication and channel notice delivery. The shared
`services/proxy_http_response.rs` relay owns bounded admission rejection capture,
synchronous zero-usage funding release, and model stream observation. Both HTTP
owner turns and the typed personal-platform egress use this relay; neither path
may return a proven capacity refusal until its funding reservation is released.
Scheduler jobs, shared owner admission, and terminal audit transactions box
their large futures at call boundaries to keep nested polling within the
worker's normal stack, including confirmation continuations.

Connected-source image references use the shared [`nyx__resource_get` contract](10-source-resources.md).
The first adapter recognizes published Notion page and block reads. Display-only
resource images set `image_inspection=false`, so they do not trigger an extra
model image round; legacy tool images preserve automatic inspection.

## Turn diagnostics and context continuity

The private [phase histograms](../SERVICE_MONITORING.md#listener-and-metric-contract)
measure the original live POST, shared engine execution and model callback
separately. For perceived latency, compare the server's first nonblank
`block.delta` with a client-side SSE measurement. A reasoning delta may precede
text, and a response header alone does not indicate either milestone.

For a direct slug proxy callback, `Proxy exchange phase diagnostics` reports
integer milliseconds for the original phases. `authentication_ms` measures
the extractor before the
handler starts `target_resolution_admission_ms`. That interval ends at the
forwarding marker. It includes `connection_resolution_ms`,
`execution_permission_ms`, `assistant_admission_ms`, `billing_admission_ms`,
`assistant_revalidation_ms` and the remainder `admission_other_ms`, which
includes approval, forwarding bookkeeping and rounding.

Two measurements overlap those phases. `credential_load_ms` totals platform
rate limiting and credential decryption, including reloads during revalidation.
`funding_transaction_ms` measures the transaction within billing admission.
Skipped phases report zero. The final send guards run in the downstream interval.
Direct model response diagnostics also report `model_http_attempts` and optional
`model_final_revalidate_us`, `model_dispatch_permit_us` and
`model_http_headers_us` in microseconds. These are totals for completed
operations since the last forwarding marker. A missing field means there
was no completed observation. HTTP time includes all followed redirects
and does not establish when the model generated its first token.
Streaming responses retain the timing snapshot through termination.
The [private metrics contract](../SERVICE_MONITORING.md#listener-and-metric-contract)
defines MongoDB command counts and cumulative client time for these phases.

For an LT-08 timing sample, set `NYXID_LIVE_TOKEN` to a dedicated first-party
QA access token in the environment. Each invocation posts one arithmetic turn,
writes history and may incur charges. Supply `--conversation nyxa-…` to reuse a
dedicated thread. Omit it for a new thread. The probe never retries a POST.

```sh
python3 scripts/test-nyxagent-timing-live.py --origin http://127.0.0.1:3001
python3 -m unittest discover -s scripts -p 'test_nyxagent_timing.py'
```

The JSON sample times response headers, the first SSE event, the first
`engine_accepted` status when present, the first nonblank `block.delta` and
`turn.completed` from the start of the POST on one monotonic client clock.
Keepalives and notices do not count as text. This measures protocol arrival
before rendering. A separate GET checks the latest saved pair in the idle QA
thread. Exit 0 indicates a correct sample within `--target-ms` (default 3000),
1 a correct but slower sample, and 2 an invalid sample. The threshold is
diagnostic. A single sample cannot establish a percentile.

The `server` fields come from the same terminal event. Missing observations
remain null. `admission_wait_ms` covers engine request start through acceptance,
distinct from proxy admission above. `first_output_ms` starts at server turn
start and can include reasoning or tool output before visible text. Compare
client intervals within a sample and use its turn ID to find the matching
[turn trace](../TURN_TRACE.md#admin-reader). Server and client durations have
different origins and cannot be subtracted to isolate network latency.

A browser or mobile **live reply interrupted** notice describes a lost client
subscription, not a failed server turn. It is transient and keyed to the exact
turn. History refresh (polling, live invalidation or foreground recovery) clears
it when a saved assistant reply proves settlement, even if another turn is now
running. A saved approval continuation can also resolve it through
`continuation_of` → acknowledgement `creation_turn_id`; an unrelated reply or
an allowed card alone cannot. An idle snapshot without the matching reply keeps
the outcome unknown. Stored failures, Stop and `turn_lost` retain their normal
outcome UI; a lost turn says to check completed actions, not that it may still be
working. Interruption notices are not persisted or restored on reload, and
recovery never replays the send automatically.

Failed replies retain a normalized NyxID `error_code` and, only when the
upstream named one, its sanitized `upstream_error_code`. NyxID's own classes
(timeouts, Stop, preparation, settlement) never fill `upstream_error_code`.
Their `error_detail` is metadata only: stage, HTTP status, upstream request id,
response id (from `response.created` once the stream started), continuation
count, turn id, and timestamp. The original upstream response, prompts,
credentials, and tool arguments are never stored. When the model itself reports
an error in its answer, the server log gets one warning with the turn id, the
event and the provider's error code. Only codes from a fixed list are logged;
any other value appears as `unrecognized`. Stages name where the turn failed: `prepare` (before any egress), `connect` (proxy or billing refusal),
`first_byte` (no headers or no body bytes within the bounded startup wait), `upstream_response`
(non-2xx or non-SSE), `stream` (malformed stream or `response.failed`),
`idle` (no transport bytes for 120 s), `no_progress` (keepalives only, no data
event, for 610 s), `continuation`, `recovery`, `stop`, `permit`,
`turn_deadline`, `settlement`, `lease_expiry` (a stale fence reclaimed by the
next send) and `sweep` (the orphan sweep). Keepalive comments satisfy the
first-byte bound; any data event, including MCP tool-progress events the
decoder otherwise ignores, resets the no-progress bound. A reclaimed orphan
turn carries its activity and attachment checkpoint forward; running
activities become `error`.

Failed replies include an `action_outcome` summary, a `complete` flag, actions
keyed by activity ID, and an optional `retry_warning`. The activity count must
match the list, the total cannot exceed its length, and a full 40-entry
list is incomplete for both the report and Retry. An upstream
`outcome_unknown` can follow any failed stored reply, even if no tool ran.
It makes the record incomplete only if a call was still running. Failed
turns mark unfinished calls as errors and leave their end time absent.
Empty legacy lists without a count omit `action_outcome`.

A complete empty record says “No actions were taken.” A complete record
with only reads or proven refusals says “Nothing was changed. You can try
again.” Neither has a retry warning. Otherwise the warning lists only
completed changes or asks the person to check the results if an effect is
uncertain or the record is incomplete. The web failure notice describes
the error in the current language while it waits for history. It omits
review instructions when the record is complete and has no warning.

Each action keeps its metadata-only label. A completed call stays
`completed`. Completed schedule creation says “Created a scheduled
automation”. A failed call with `policy_refusal`, `invalid_request` or
`connection_unavailable` is `refused`. Other failed calls known to have
no effect are `failed`. A possible change without a confirmed result is
`uncertain`. Permission and machine receipts keep their own wording.
Permission alone cannot prove completion.

An assistant turn's own closed stateless catalog model call is its thinking,
not a service action. A live conversation key using POST, without method override
or pool, and passing the existing closed request contract skips actor-personal
RequireApproval (explicit config/rule/default or global mode). Deny and org policy
remain authoritative. Connection consent, guest/shared access, operation scopes,
billing and rate limits are unchanged. Other callers and payloads keep approval
policy. The exemption adds no database reads and records
`approval_exempt: "assistant_model_transport"` only if a requirement was skipped.

A denied model call settles once as `model_policy_denied`; unsatisfied org model
approval settles as `model_org_approval_required`. A non-stateless model call
requiring approval on a Crew/event/channel/background surface that cannot present
it settles as `model_approval_required`. All use stage `model_approval` with a
metadata-only `failure_reason`. Ordinary interactive non-stateless approval keeps
its existing connected card/wait. Execution-permission failures cannot repeatedly
create proposals for the same turn. Stop wins. The existing model-refusal record
and stop poll implement this fence; no stored struct or enum format changes.

Saved replies and Crew/channel notices carry fixed policy-specific guidance and
an AssistantPage Approval settings link. Old clients can display the saved text.
`service_request` records a closed denied/approval outcome and
`model_egress_admitted`, so a cancelled approval wait is distinguishable from a
provider stall. Known response status and genuine send-error diagnostics are
metadata only. No header/body deadline or engine transport retry policy changes.
Old replicas continue to gate personal model approvals during rollout; rollback
restores that gate. No new environment setting is needed.

A first-byte failure is not proof of no execution. NyxAgent sends lifecycle events
before tools and keepalives every 15 seconds, but buffering or transport delays can
hide them. Dropping its stream signals cancellation; completed remote effects are
not undone, and an already dispatched MCP call can finish after disconnect.
NyxID records activity before dispatch and settlement preserves uncertain calls;
callbacks without a live turn fail the existing live-turn fence.

Every settled owner turn writes a durable checkpoint (`assistant_checkpoints`,
`_id` = conversation id) in its settlement transaction: the goal (the owner
request the task is working on, 1,000 characters), the actions completed and
the actions failed or interrupted since the last successful turn (a run of
failed turns accumulates; a successful turn starts a new window), a
500-character output excerpt, the outcome and error code, and the last
successful turn and time. Guest turns never write it. `GET
…/conversations/{id}/context` returns the checkpoint, the live turn's running
actions, the binding state, the last reset reason and `session_input_chars`; the
browser's Working context sheet shows them. `session_input_chars` counts the
Unicode characters NyxID has sent in the current upstream session: the initial
instructions, including any recap, plus the text parts of accepted requests.
It excludes images, replies and upstream tool exchanges. It is a size
indicator, not the upstream context window or a billing figure. It travels in
the fenced instruction binding, refusal retries don't add to it, and it returns
to zero when the binding is cleared. It is `null` for a session NyxID has not
measured (legacy or mismatched binding metadata, or a count above the 32-bit
range).

After a reset (failed or stopped turn, recovery, instruction, model, audience
or credential change), the next turn receives a bounded **Previous context
(after reset)** recap: up to 4 KiB for the owner's durable checkpoint, followed
by independently bounded owner requirements (newest 40 owner-provenance
messages plus the earliest, oldest first, excluding tail duplicates), the newest
20 stored messages, and this conversation's message-bound upload manifest.
The three latter sections reserve approximately 5 KiB, 5 KiB and 2 KiB, with a
framed recap below 12 KiB. Each requirement is at most 1,000 bytes. UTF-8 is
never split. Recent messages preserve bounded head/tail text, failed codes,
activity labels/statuses and attachment labels. Channel origin is preserved for
guest messages and replies so their channel-only recap remains available;
retry eligibility separately requires an explicitly owner-authored input.
Stored guest user messages keep
their `user (guest)` label even in an owner recovery recap. Guest recaps omit the checkpoint,
owner requirements, tool, upload and error metadata. Recap queries run lazily
only for reset/recovery, at most once per turn.

When owner requirements are omitted or truncated, the recap points to
`nyx__conversation_history`. Truncation is recorded by the renderer, and messages
that cannot fit in the tail remain eligible for the owner section or omission
count. The tool reads complete owner-provenance messages from
this conversation only, newest first. The exclusive `before_seq` bound and
character `offset` continue a split message before older messages; follow the
returned cursor until `complete`. Its final MCP envelope stays below 9,000
characters; guests, stale turns and credentials for another conversation cannot
read it. The attachment manifest includes retention-expired markers, and
`nyx__attachment_list` discovers older uploads omitted from its bounded display.
This recap is quoted prior context, not a new instruction. The conversation DTO
exposes `context_reset_reason` (`turn_failed`, `stopped`, `session_lost`,
`instructions_changed`, `model_changed`, `audience_changed`, `guest_turn`,
`credential_replaced`, `user_reset`) so clients can explain what was preserved.

An owner reset (`POST …/context/reset`, first-party human only) is fenced like
a model change: it fails with `turn_active` (409) while a turn runs, clears the
binding and deletes the checkpoint in one transaction, and records
`user_reset`. The next turn then starts without any recap.

Memory notes are delivered in the input of each turn's first request (and of
recovery requests into a fresh session) and are excluded from the stable
instruction fingerprint. Updating memory therefore does not reset any thread's
binding; guest turns receive no owner memory. Deploy note: the first turn of
each memory-bearing thread after rollout resets once (the fingerprint no
longer contains memory), and while old and new replicas serve the same thread
its turns can alternate resets until every replica runs the new build.

**Retry.** The owner retries a failed reply with `retry_of` (its turn id) on
`POST /turns`. History and `GET /conversations/{id}/messages/{message_id}/recovery`
return a server-owned `available` or `review` decision for a failed owner reply,
independent of which input page the browser has loaded. The focused read is
owner-only. The browser refreshes it before posting the exact original text;
attachment-only requests send empty text and no new attachment IDs. An
unavailable or stale read offers a non-executing status check and request review.

History, focused recovery and admission refresh open decisions before
assessing the same evidence, including earlier replies in a retry chain.
A call that requested a decision can run in another turn. Only a confirmed
completion resolves its effect. For `outcome_unknown` the phone drops its
warning and offers Retry only when the decision is `available` and
`action_outcome` is complete without a `retry_warning`. Otherwise, also
without these fields, it keeps the warning and withholds Retry.

Admission rechecks the evidence in its claim transaction and consumes the
failed reply once. It restores only original, still-bound uploads. Missing or
expired uploads, destroyed agents, active turns, consumed replies, uncertain
effects, incomplete records, completed calls without a digest, capped activity
history and missing or overlong retry ancestry require review. Failed calls
known to have no effect do not block Retry. Completed reads retain the same
duplicate protection as other completed calls. A blocked repeat keeps
the original read class when the stored identity establishes it. Legacy
turns without a complete activity count also require review because no
backfill can infer omitted effects. Upgrade every serving replica before
relying on these retry claims and evidence checks, since old replicas do
not enforce them. A retry of a retry inherits every ancestor's completed-action
digest. A completed chat-key `tools/call` with the
same canonical tool and arguments is refused as `retry_duplicate_action` before
execution. This is a fence for known completed calls, not an exactly-once
guarantee for unknown outcomes. Ordinary turns are unaffected. Pending
acknowledgement cards keep their own expiry and are not re-presented by Retry.
The closed native `get_agent_skills` and `get_agent_operations` readers may run
again to verify saved setup, through their live target ACLs. Bound skill downloads
and retained result reads keep the existing exact-call fence; a retained reference
also expires with its original turn. Source recovery never replays a completed
write. If a source read remains fenced or unavailable, request review and report
setup incomplete. Ordinary new turns can read the enabled pin again using the
[source continuation contract](../AGENT_SKILLS.md#packages-and-disclosure).
The web client displays `retry_warning` and requires confirmation before retrying
when a change completed or may have occurred, or the record is incomplete.
Schedule creation uses `nyxid__create_schedule`. The server generates its UUID
outside the canonical tool arguments, so identical create calls are fenced
even if no reply arrived.
An additive v2 activity `business_identity` binds the decoded business tool and
literal arguments, independent of direct, JSON-string, nested or flat universal
wrappers. Dispatch and identity share JSON-string → nested → flat precedence;
malformed preferred JSON refuses without falling back. A provider field named
`arguments_json` retains its original type and string bytes. Outer `result_query`
projection metadata binds separately from provider fields, using the validated
nonempty string with leading/trailing whitespace trimmed; explicit null is
refused. Schedule creation
alone omits its one-use acknowledgement handle; memory recovery omits its
presentation link. Other provider/native arguments, routes, input types and
arrays remain significant. Existing exact-effect and action-card rules remain.

The legacy exact `digest` and normalized native `retry_identity` remain in the
fields base readers consume. Schedule and memory writers persist the unprefixed
normalized native hash even for nested/flat wrappers, alongside the v2 business
identity. Base admission gathers `digest` and `retry_identity` into
`retry_digests`; its direct/JSON native matcher still fences a changed or omitted
one-use schedule handle or memory presentation link. Base readers cannot
normalize a changed nested/flat Retry request. The additive v2 field may also be
discarded when an older replica finalizes an activity. Upgrade every serving
reader/writer before relying on cross-wrapper normalization or literal provider
input distinctions; native compatibility evidence does not extend old readers'
matching algorithm. New readers also accept persisted v2 identities in
`retry_identity` from the initial v2 layout.

Additive `retry_match` separates v2 identities from historical hashes, so modern
matching preserves input distinctions that legacy parsing erased. It is built
from the bounded ancestry during Retry admission; the existing point lookup
checks it without an additional database call. Ordinary turns do not expand
historical wrapper hashes. Historical derivations distinguish conclusive hashes
from lossy ones. A direct provider field named `arguments_json` has ambiguous
legacy preimages for every value type, including literal strings and their
whitespace. A universal wrapper is conclusive only when the legacy parser's
possible successful JSON-string and nested/flat interpretations bind the same
business input. Type-faithful direct, nested and flat representations still fence
proven completed calls across invocation forms. Solely lossy hash matches return
`retry_evidence_requires_review`; they never create a completed v2 identity or
an activity in the current turn. Later Retry retains the original ambiguous
ancestor, including when the refused request changes type or literal bytes.
Ignored historical wrapper decorations and retired handles in raw nested/flat
native hashes cannot be reconstructed. Every historical native label retains
ambiguity evidence, including `run_schedule_now` and tools whose effects depend
on arguments. An unmatched request for that native tool, or an unmatched
historical provider request for the same canonical provider tool, returns
`retry_evidence_requires_review` before activity creation or dispatch. Changed
arguments alone cannot establish new intent when that historical evidence is
ambiguous. A provably different canonical tool remains eligible. Generic
historical labels require review for unmatched provider calls and native writes.
Only a current call recognized as a read by the closed native registry and
argument-aware action classifier avoids ambiguity review; unknown calls require
review. Established native reads remain eligible, subject to the existing exact-call
fence and closed saved-state read exceptions. Native provenance uses the closed
registry and action classifier, never a provider-name prefix or a guessed HTTP
method. A Retry admitted by a base replica without additive matching evidence
retains matching-hash protection and requires review for unmatched writes or
provider calls. Unknown outcomes keep their existing admission review gate.

Modern business identities distinguish intentionally changed arguments.
Refused proven duplicates retain all three identities through activity
finalization and chained Retry, with `retry_duplicate_action` metadata so the
outcome does not claim a second creation. An ambiguous refusal creates no
completed or unknown-effect activity and retains its historical ancestor's
review requirement through later Retry. A later conclusive match can establish
a truthful v2 identity for that completed effect. Subsequent Retry of that same
semantic call returns `retry_duplicate_action`, even while ambiguous historical
evidence remains in its ancestry.

Normative NyxID 0.24.0 contract, verified against the read-only NxyAgent clone
at commit `58f647e4`. The retained design records are
[nyxagent-engine-plan.md](nyxagent-engine-plan.md) and
[nyxagent-chat-authority-plan.md](nyxagent-chat-authority-plan.md); this document records the
implemented contract and resolves its assumptions against upstream source.

## Engine and trust boundary

New-draft precedence is `assistant:nyxagent-engine` (default **on**), then
`experimental:direct-chat-engine` (default off). Disabled drafts and retired
actor links display an unavailable page. Existing NyxAgent and Direct links
stay on their own engine. An upstream error never switches engines.
Shared action-effect routes remain available.

All NyxAgent routes live under the human-only `/api/v1/assistant` router.
API keys, service-account, delegated, and relay tokens cannot use them. Each
handler independently enforces the effective per-person engine flag. Disabled
routes and another person's conversation return not-found-shaped responses.
No request accepts an owner, upstream URL, secret, or upstream session ID.

### Conversation-key live-turn gate

Every per-thread `nyxid-assistant` credential carries a request-time
`AssistantTurnFence` loaded with its conversation. When the runtime flag
`assistant:live-turn-gate` is enabled, MCP tool execution, provider/proxy
execution, pinned skill reads, conversation attachment reads and exact-approval
redemption require `live_turn` and
`active_turn.stop_requested=false`. Discovery/list/search, human session
routes and Stop remain available. Dedicated channel-agent keys are a separate
credential class and are not subject to this gate; a conversation credential
must not be used as a channel route or event-gateway key.

The fence uses the existing 2,100-second execution plus settlement lease and
adds no grace period. A request admitted before a concurrent Stop keeps its
request snapshot; the next request is refused with `assistant_turn_required`.
Voice delegation must enter through `begin_turn` on the same thread and must
not call tools with the bare key after the voice session or turn ends.

Trusted async service watches have a separate, narrowly bound background reader:
it may call only the declared status/result/cancel operations with the saved ID,
using the original key and live authority. It never fabricates a live turn. Results
resume the thread through event admission; see
[asynchronous service results](09-nyxbot-orchestrator.md#asynchronous-service-results).

The flag is default-off for rollout safety: deploy every auth, MCP, proxy, LLM
and worker replica with fence support, then enable `assistant:live-turn-gate`.
Rollback disables the flag before rolling back binaries. Existing fences are
always computed, and ordinary API keys, sessions, service accounts and public
requests keep their no-extra-read path.

## Deployment prerequisites

The active admin-managed catalog row `llm-nyx` supplies the destination.
Required settings: `requires_user_credential=false`, `auth_method=none`,
`forward_access_token=true`, `inject_delegation_token=false`. Readiness reports
`master_credential_configured` the way the admin API does (decrypted content;
legacy create paths stored an encrypted empty string), but it does not fail the
contract: with `auth_method=none` the service-credential layer never injects it. A user-owned service cannot shadow this row. `execute_admin_proxy`
performs the existing billing/proxy checks. Turns, model discovery, and upstream
session deletion carry `Metered(Proxy)` billing policy. The initial hop uses
server transport; user credential-node settings cannot reroute it.

The **NyxAgent deployment** must set `NYXAGENT_SERVICE_SLUG=llm-nyx` so its
`self_prefixes` recursion guard excludes `llm-nyx__*` tools. An orchestrator key
can access all services; this guard prevents it from calling NyxAgent recursively.
NyxID cannot inspect or verify that upstream environment setting. This introduces
no NyxID environment variable.

## Per-conversation credential

The first `begin_turn` transaction creates one ordinary key for the conversation,
its encrypted credential row, its user message and its active-turn fence together.
Keys are named `NyxID Assistant chat <first 8 hex of the conversation id>`, have
platform `nyxid-assistant`, purpose General, and no expiry. Its authority follows the
conversation's role (see Authority below) and is re-applied at every turn start,
so a rotated, replaced or hand-edited key converges back. Conversation keys always
allow all nodes, including after rotation and replacement, because nodes are
reachable only through services and service consent is the node consent; a
subagent's service allowlist remains its execution gate.
The ordinary key registry does not accept `llm:proxy` or `assistant:account` as
user-assigned scopes; `proxy` already authorizes MCP and LLM proxy access.

`assistant_agent_credentials` stores UUID `_id`, `conversation_id`, `user_id`,
`api_key_id`, BSON binary `key_ciphertext`, and BSON `created_at`/`last_used_at`.
Conversation and key indexes are unique; owner + descending last-used is non-unique.
Startup retires legacy per-person credentials and their keys before removing the
old unique owner index. Concurrent first turns cannot produce duplicate keys.
`EncryptionKeys` supplies envelope encryption; raw material uses `Zeroizing`.
This per-conversation record is the deliberate exception to hash-only API-key
storage: NyxAgent HMAC-binds its session owner to the exact raw key. Debug is
redacted. No API, audit, log, or error includes the raw key or its ciphertext.

Every turn verifies owner, active state, expiry and the decrypted hash. Invalid
credentials are replaced for that conversation only. Revoke removes the encrypted
record. Rotation re-encrypts its successor in the same record/transaction; it never
strands an additional key. Replacement and rotation expire pending and allowed
acknowledgements, carry the conversation's role authority (Full for an
orchestrator, the durable grants for a subagent) to the successor, and clear the
upstream binding with `credential_replaced`. Assistant rotation
returns empty `full_key`; browser and CLI explain that its secret remains encrypted
on the server. Ordinary key rotations retain their one-time secret delivery.
Settlement writes the credential record to fence concurrent invalidation.
Provisioning and replacement audit `assistant_agent_credential_provisioned` and
`assistant_agent_credential_replaced` with metadata only, after commit.

Conversation deletion revokes its current key (including a rotated successor),
revokes child credentials through the key service, and removes credential,
acknowledgement, transcript and conversation rows in the same transaction.
Account disable removes all encrypted assistant credentials; account deletion
erases the assistant collections listed in the
[personal erasure inventory](../security/PERSONAL_ERASURE_INVENTORY.md). Model discovery uses an existing valid
credential from the caller's ordinary private threads: prefer their NyxBot home,
then the most recently used thread. Hidden collaboration/group, shared/org-agent,
guest, automation and other execution-only lanes are excluded, as are destroyed
agents. It never provisions a key. Missing credentials or an unavailable upstream
return the default model list. Successes and failures are cached per owner for
60 seconds, with at most 64 entries per replica.

Assistant keys are hidden by default on the API keys page behind **Show assistant
chat keys**. Key metadata includes only `assistant_conversation_id`; the detail
page links **Used by assistant chat** to `/assistant?c=<id>`. Channel route creation,
updates and dispatch reject assistant keys, and the route selectors exclude them.
Native chat tools cannot delete, widen, relabel, bind credentials to, or select any
assistant key as a route agent, including keys belonging to another chat. The user
deletes the conversation instead. Rotation and revocation remain available to the human user.

## Authority: NyxBot access modes and granted specialists

`assistant_acknowledgement_service::known_action_class` is the closed
classifier for native, meta and machine tools. For service operations use the
catalog/HTTP effect classification. Keep `confirmation_needed` and
`confirm_action` as the common gate for direct and routed actions.

NyxBot is involved in a specialist's work only when the turn's admission
snapshot says so: `ActiveTurn.report_to` (the exact assigning NyxBot thread) or
`ActiveTurn.with_nyxbot` (a personal group whose current members include the
owner's NyxBot). A direct chat with a specialist, in the app or on a channel, is
handled by that specialist alone: an ungranted call returns `missing_access`
(no card, no NyxBot event, a link to the agent's details) and the specialist
continues; the owner grants access in the agent's details. See
[NyxBot orchestrator §8](09-nyxbot-orchestrator.md#8-permission-requests-specialist--nyxbot).

The personal NyxBot attachment archive uses a one-use owner action card in
every access mode. The tool's selectors, private byte handling and receipt
are documented in [API discovery](../API_DISCOVERY.md#archive-one-zoho-mail-attachment-in-lark-drive).

Every owner has one persistent **NyxBot** agent. The workspace access mode is
selected in NyxBot settings and is visible in the composer toolbars; an agent may have its own override, shown on the agent page and in its
thread. The server resolves the effective mode from that persisted policy, so a
client cannot widen access by submitting a different mode. The three modes are:

- **Full access** (`autopilot`) bypasses ordinary mode, webhook,
  machine/saved-login, service approval, pairing/update and skill-publication
  confirmations. Covered organization connections still need trusted owner
  instruction this turn or an exact owner card after org-instruction activation.
  Successful bypassed actions leave automatic allowance receipts.
- **Auto** (`nyxmode`) proceeds automatically for ordinary actions and asks before
  sensitive or destructive actions, and before organization connection use (including reads) without trusted owner instruction.
- **Ask every time** (`ask_every_time`) asks before every action that changes something; reads do
  not prompt unless they use an organization connection without trusted owner instruction.

Confirmation cards identify the action and requested scope, the risk class
(`change`, `sensitive`, or `destructive`), the effective mode, and why the card
was required. Webhook `confirmation_policy`, per-machine `machine_confirm`,
saved-login `confirm_each_sign_in`, per-service `approval_mode`, machine-update
cards and skill-publication review apply in Auto and Ask every time. Full access
bypasses these ordinary policies. Covered org connections retain their separate instruction requirement. Explicit deny rules, grants, guest restrictions, live
turn/key fences and publication leases remain enforced. Guests cannot confirm
or widen authority.
Specialist requests and grants are still owner/orchestrator-authorized;
specialists hold only their explicit grants on every thread:
`allow_all_services=false`, `allow_auto_connected_services=false`,
`allowed_service_ids`/`allowed_platform_service_ids` from the agent's `grants`,
and `assistant:account` only with an `account_read` grant. Lower-scoped agents
cannot mutate grants or assistant management state through conversation keys or
delegated routes.

The agent document is the durable source; thread keys mirror it at every turn
start, rotation and replacement. NyxAgent calls its model through NyxID's proxy
(`/api/v1/proxy/s/{model service}`, e.g. `chrono-llm-public`, `llm-deepseek`)
with the thread's own key. During an owner turn, the proxy lets a live assistant
conversation key (an `assistant_agent_credentials` row, which people cannot
create) reach active catalog services with `inference` metadata even outside
its grants (`proxy::assistant_model_call`), whether the owner's own row, an org
row or the catalog row resolves it. Nothing else widens: the key's allowlist,
inventory, delegation tokens, consent screens and MCP tools stay its grants.
Webhook automation threads use that same credential provisioning. Their raw
HTTP effects gate recognizes the closed stateless inference contract before
applying webhook confirmation, including when the model catalog has no endpoint
rows. Stateful/provider-hosted effects, unknown request shapes, method overrides
and destructive operations retain their checks. No inference grant is needed;
model selection, input admission, live turn/key fences and owner billing still
apply.
For an [organization workspace turn](14-guild.md#organization-execution),
the service, connection and credential class must match the route admitted
for the administrator's model choice. The exception allows only closed model
transport.
For a live guest turn, the exception requires an exact server-established
model route. A normal owner model admission during the engine's active model
attempt records `owner_model_route` on the thread and, when its profile matches
the agent's configured profile, on the agent. A successfully initialized route
for that acting owner/profile can repair a stale thread binding; otherwise the
thread binding precedes the agent default, which applies only to the same profile.
It pins the catalog ID, saved connection ID (or explicitly catalog-only),
model/endpoint/query/semantic-header identity, and the resolved execution digest
with durable credential identity/epoch. Prompts, input-admission tokens,
process-local fingerprints, refreshed token bytes and thread keys are not route
identity. A changed route still requires a new owner admission; NyxID performs visitor setup automatically through that admission path.

Owner and guest model callbacks share the closed stateless generation classifier.
Codex's bounded `client_metadata` correlation object is recognized on Responses:
`root_turn_id`, `session_id`, `thread_id`, `turn_id`, `x-codex-installation-id`,
`x-codex-turn-metadata`, and `x-codex-window-id`, with string values at most 8 KiB.
It contains telemetry, not provider resource handles. Classification removes it
only from the executable-handle projection; forwarding preserves the entire
request. Unknown fields, nested metadata, stateful handles, background/storage
and hosted effect tools still fail closed. Provider web search is permitted by
the existing read-only contract; chat and research profiles enable it.

The old owner-only metadata exclusion classified these model rounds as HTTP
changes. Under Ask every time, each evolving body got another action card,
including the continuation after Allow (#2004). Admitted live model rounds now
use the existing raw-inference selection, model consent and server-recorded
input admission path. Read-only model generation raises no access-mode action
card. Explicit service/org approval policy and Deny still apply; billing,
concurrency and exact selected-connection authority remain live. This does not
grant tool permissions or let guests establish model consent.

Captured synthetic requests from actual Codex 0.164.0 and 0.165.0 app servers,
including all three profiles and the bridge's semantic headers, live in
`backend/specs/assistant/codex/`. NyxAgent's checked-in runtime channel is
`latest`, not a deployment-version attestation. These bodies already pass the
guest shape gate; a failure must be diagnosed at the specific route gate,
not inferred from `guest_model_route_required` alone.

Model refusals add `failure_reason.model_route` with a closed `reason` and at
most eight safe top-level unknown field names (`[a-z0-9_-]{1,64}`). No values,
request text, headers, prompts, credentials or provider error prose are stored
or logged. One structured `nyxid::assistant_model_route` diagnostic also covers
an owner's generation callback falling back to HTTP. Attempt/turn fences and
the existing attribution window prevent a late or parallel callback from
explaining the wrong failure.

The human-only, engine-gated `GET /assistant/nyxagent/agents/{id}/guest-readiness`
computes `status` (`pending` / `setting_up` / `ready` / `not_ready`), `reason`, and `fix` for an owned agent.
Optional `conversation_id` must belong to that same owner and agent. The default
read also projects conversation IDs whose profile or recorded route differs;
this list is capped at 512 with an explicit truncation flag (then visible chats
conservatively request their own result). Agent Grants and open channel Chats
settings share one agent query, requesting a chat-specific result only when
needed. Sidebar/agent, REST channel and chat lists do no readiness work; their
optional fields remain absent/null. Audience-setting write responses retain one
readiness computation. NyxBot's channel-list tool computes at most once per
distinct agent, and only for channels open to visitors in private chats or groups.
Readiness is a model setup check, not permission to use services, and is never
stored or evaluated on unrelated turn paths. Execution rechecks live authority.
Enabling visitors (`private_chats=everyone` or group `members=everyone`) starts
setup immediately. Relinking an open bot starts it for the new specialist.
The settings UI polls while `setting_up`; it displays “Model ready for visitors”
after successful setup and the specific fix after an actual setup failure.

Setup uses a hidden automation conversation with the linking person's ordinary
identity, billing, owner pool, event-turn rate budget and transactional turn
admission. The existing typed server transport checks its hidden setup claim,
owner turn, key, administrator authority and Stop fence before dispatch; a phone
or SMS session's guest transport never becomes owner authority. Its configured
profile is server-selected. Its fixed input asks only
for “OK”, with no automatic continuations. NyxAgent's strict Responses API does
not accept `tools`, `tool_choice` or `max_output_tokens`; NyxID therefore projects
only the authenticated setup model callback to an empty tool list, `tool_choice:
none` and a 16-token output bound before admission/billing/egress. Model, target,
headers and the runtime's prompt are unchanged. Once that genuine owner model
call is admitted and accepted upstream, setup can stop through normal turn
cancellation; the text of the hidden answer is not needed to establish a route.
Before publishing acceptance, the direct model relay gives setup response
handling an independent task lifetime. Closing the model callback's own client
connection still cancels response IO; settlement then records observed usage
(or the existing bounded usage estimate), outside that cancellation. Non-SSE
setup bodies are capped at 512 KiB and use `PROXY_STREAM_IDLE_TIMEOUT_SECS` as
a total body-read deadline. These bounds apply to response IO, leaving
settlement able to persist its durable intent after a timeout. Ordinary model
callbacks keep their existing request lifetime.
The setup key has no service, account or machine grants; setup MCP and non-model
callbacks are refused. Only a genuine admitted owner model callback can record
the exact route. Guest text, service selectors, models and credentials never
enter setup. Shared recipients never establish owner routes. Organization bot
links keep their existing linking-person authority; organization-agent use
continues to require its existing administrator/member checks.

A fenced, metadata-only `guest_model_setup` record in `assistant_service_execution`
coordinates one attempt per acting owner/agent/profile across replicas. It has a
seven-day TTL. A first guest waits up to 60 seconds, including any mapping-drift
retry. Channel waits retain an encrypted, source-bound payload on `nyxbot_events`
(maximum 32 waiting entries per owner), with the ordinary event TTL and delivery
barrier. The pending owner-event queue is deliberately never used for guest
work: older replicas would wake it with owner authority. New replicas recover
waits through the existing 15-second sweep. Live audience, channel, agent and
thread authority are checked again before guest admission; binding the source
and claiming the turn commit together and remove the sealed pending input.

Setup conversations are omitted from transcript/thread lists and are deleted
through the normal credential-revoking conversation cleanup after completion.
The sweep cleans crashed hidden turns. Failed setups retain closed reason codes
and a durable notice outbox, never provider prose. Notices are deduplicated per
acting owner/agent/reason for 24 hours, with a 48-hour notice TTL. The existing
sweep appends fixed text to the owner's agent home and attempts verified private
chats on bots linked to that agent. Guest callbacks themselves do not notify.
The visitor receives “Visitor setup could not finish. The owner has been
notified. Please try again later.” only for an actual setup failure. Other
refusals retain the generic message. Failed attempts that reached model dispatch
back off per acting owner/agent/profile: 60 seconds, 2, 4, 8, 16, 32 minutes,
then at most once an hour. The counter and deadline are durable and shared by
completion, timeout and crash recovery. Pre-dispatch failures (including credits,
capacity and readiness) keep the 60-second retry without increasing or clearing
that counter. Success resets it. Explicit owner setup/settings actions reset it;
model/connection/credential changes reset it on the next guest turn. Routine
credential refresh and guest retries do not reset it. A settings save during an
active attempt preserves its lease and resets its eventual retry, so it cannot
start an overlapping paid turn. Old replicas retain their previous short-retry
behavior; the increasing delay is enforced once setup workers are upgraded.
Hidden setup never appears as an ordinary user/assistant exchange or wakes
another agent.

New channel threads, including passive transcripts, inherit their linked
agent's configured profile. A blank stored profile is unset. Visitor setup
and turn admission use the thread's agent profile, falling back to
`nyxagent/chat` if that too is blank. Normal model policy and entitlement
checks still apply. Existing threads retain nonblank models, including legacy
channels created with the global `nyxagent/chat` default. Owner replies on
those threads establish a thread-local
route even when the agent's current default differs; they do not overwrite its
agent-wide default. This fixes successful owner replies that previously skipped
recording at the `agent.model == conversation.model` gate. Both direct native
relay and gateway ingress use this same channel admission path: Telegram
(including telegram-new), Lark/Feishu, Discord, Slack, WhatsApp, X and Aurinko.
Telegram manager provisioning creates bot routes, not a separate specialist
turn engine. Its personal manager thread already inherits the agent profile.
Telnyx/Twilio voice and SMS and ElevenLabs Custom LLM use the same engine with
`model: None`, inheriting the specialist profile. Personal and organization web
group member threads do likewise; their authorized participants are not external
channel guests. An organization bot linked to a person's specialist still
creates channel guest turns under that person's live authority.

A visitor needs an owner-established route for the thread's configured profile.
With no route or setup record, the read-only readiness check returns `pending`
with no reason or fix. The first visitor starts automatic owner setup before
the visitor’s model request. Only a failed setup queues an owner notice. If a callback reveals route
drift, setup can refresh the route and retry the visitor once within the
original deadline. The visitor's model, service selector and headers cannot
establish a route. NyxAgent's model listing supplies no proxy path.

Guest admission checks the exact catalog service, connection, generation
operation and live execution authority recorded for the profile. A BYOK
connection must still have the admitted credential identity. Catalog master
and no-auth routes follow their ordinary execution rules. Readiness checks
the same legacy master auth fields and explicit platform bindings without
decrypting credentials. An explicit platform binding excludes its unused
BYOK key from the authority digest, so rotating that unused key leaves the
platform route valid.

Every path still requires a closed stateless generation endpoint, non-empty
exact model, no method override/pool, and the current turn's server-written
`input_admission`. This binds generation rounds to an admitted turn, not literal
prompt bytes (context and tool results evolve). Saved-connection admissions
revalidate the route at egress.

An absent, changed or mismatched callback route still returns HTTP 403 / `9000`,
`guest_model_route_required`, at the proxy boundary. The runtime waits for setup
and retries a route mismatch once within the original setup deadline. It does
not retry unrelated errors, admit a guest-chosen route or weaken approval/billing
checks. Setup failure is retained as closed `failure_reason` metadata. All new
state is additive; old replicas ignore the guest queue and hidden marker. They
may still refuse their own cold guest turns until upgraded, while new replicas
can resume the safe source-event queue. No migration widens guest authority.
The model connection does not need to be a specialist tool grant. Guest service
limits, explicit approval requirements, platform-key ACLs, billing and concurrency
still apply. NyxBot guest tool calls remain refused; specialists keep their
configured per-service guest access. Guest model and allowed service calls use
the bot/agent owner's thread key and billing principal, never the external
sender's identity. Platform master usage is person-billed to that owner; owner
BYOK usage also settles to the agent owner, including granted organization
connections. Resource access is still checked against the connection's actual
owner before assigning the guest payer. Owner turns retain existing resource-owner
billing. Proxy, LLM gateway and MCP apply the same authenticated guest payer rule.
The owner model path is unchanged.

Legacy settings rows without `access_mode` are read with the Auto default and
are migrated on settings writes. The retired
`PATCH /conversations/{id}/access-mode` endpoint remains a compatibility route
that returns `410 Gone` with `{"error":"access_mode_retired"}`; current clients
change the workspace mode through settings or the thread switcher. Agent
overrides are changed through the human-only agent policy route and may be
cleared to inherit the workspace mode.

## Acknowledgements

Card presentation is stateful (#2072). Tool results include `code`, `status`,
`expires_at` for pending requests, and an `AssistantPage::ReviewCard` link
(`/assistant?c=<source conversation>&card=<id>`). Only `pending` is a waiting
request. Expired, denied, allowed, used and unavailable results describe their
real state; invalid one-use retries keep `acknowledgement_invalid` for older
consumers and add the specific `code`. A failed creation/check never claims a
card exists. Creation re-reads the committed card before returning it. Expiry
also appears in the next turn's server-authored decision note. New deadline
expirations carry query-only `expiry_reason: "timeout"` metadata; policy-retired
Full-access asks and legacy unclassified expirations are not retry prompts.
The model must
use the latest state and expiry, not an old request or a creation notification.

History restores all pending owner cards, plus bounded terminal history and
page-linked receipts. Expired ordinary cards remain standalone and visibly
terminal, including expiry while the page is open. “Ask for a new confirmation”
sends an explicit owner message asking to recheck the action; it neither reuses
the expired card nor replays the operation. Authored-skill renewal keeps its
existing dedicated review flow. Full-access receipts remain receipts.

Proxy approvals are separate from `assistant_acknowledgements`. Their waiting
call returns `approval_expired`, `approval_denied`, `approval_wait_timed_out`, or
`approval_unavailable` on failure and links to `/assistant/approvals` (pending
and history). The web history response adds bounded `approval_history`, scoped
to the same owner/chat key as before, while `approvals` stays pending-only for
older clients. History also loads exact service approvals linked by server-recorded
activities on the requested page and its active turn, including HTTP cards without
a key label. New clients render terminal proxy cards after reload; an approval
receipt says “Approved”, not that execution or delivery succeeded.

The turn summary's “Completed” describes the model turn, “actions” counts tool
activity, “expired” counts card decisions, and “failed” counts failed activity.
It is not an execution-success receipt and does not identify which action the
expired card belonged to. Failed creation has no card: its failed tool activity
and truthful error remain the evidence, rather than a fabricated pending card.

`assistant_acknowledgements` is a transcript collection with UUID `_id`, owner,
conversation, credential key, kind (`service`, `account`, `action`, `operations`,
`skills`, `machine`, `saved_login`), applicable
service id/slug/name or tool/argument digest/summary, status, creation/decision/
expiry dates, and the last persisted user turn that requested it. Debug is
redacted. Index `(conversation_id,status,created_at)` has no TTL. Pending requests
expire lazily after 15 minutes; allowed actions expire after 10 minutes and can
be consumed only once. Decisions and key mutations serialize against the current
conversation and credential generation. Service and account requests come only
from specialist threads and carry `decider: "orchestrator"` (NyxBot decides) and a
bounded `request_excerpt` of the message that started the requesting work (the
user's own words when the user spoke to the specialist). Action confirmations
keep `decider: "user"`. For a [workspace message](14-guild.md),
the private card includes the exact text in `confirmation.workspace_message`.
The summary identifies the work, recipient and workspace. Message text
stays out of summaries, notifications, audit and automatic receipts.
Decided rows record `decided_by` (`user`, `orchestrator`, or `access_mode`)
and NyxBot's bounded `reason`.

The first-party human Approvals view reads `kind: action` cards for the
signed-in person through `GET /action-cards`. Waiting requires a live pending
owner card and its current thread key. History includes human decisions
(`allowed` and `used` mean approved, `denied` means denied) and expired cards.
An overdue pending card counts as expired even before lazy expiry runs. A
human approval remains a decision if its unused allowance later expires.
Automatic `decided_by: access_mode` receipts, orchestrator decisions and
permission requests stay out of this list. The read never consumes or decides
a card.

Each page scans up to `limit` owner candidates, earliest expiry first for
Waiting and newest creation first for History, with the card UUID breaking
ties. The cursor advances past filtered rows even on an empty page. Each
source must pass conversation history access and applicable live group
participation checks. Hidden collaboration and guest execution are excluded.
The response contains the card ID, fixed action title, agent label, status,
creation, expiry and decision times and a server-built review path. New cards
can also include the server's [display lines](09-nyxbot-orchestrator.md#access-modes).
Keep the raw summary, separate identifier list, arguments, excerpts,
credentials and routing details out of the list response.
Owner action-card inserts and status changes emit the same metadata-only
`approvals` event to the acting person. Automatic receipts emit no such event.

Automatic allowance receipts are action rows with `status: allowed`,
`decider: user`, `decided_by: access_mode`, and
`confirmation: {risk, access_mode: autopilot, reason: access_mode|webhook|policy|approval}`. They are
written best effort only after success, with creation and decision at the same
instant and expiry equal to creation. They never satisfy card consumption,
never count as pending and are excluded from the model's user-decision note.
Their metadata-only audit is `assistant_action_auto_allowed`. Cards and receipts
raised inside a tracked tool call record that call's turn activity ID as optional,
presentation-only `activity_id` (streamed HTTP receipts capture it before the body
is drained); it never authorizes, consumes or retries anything. History folds non-expired
settled decisions of a turn into that reply's single turn summary line, beside its
tool call when `activity_id` matches and otherwise as one grouped line per identical
action; denials stay visible on the line. Pending cards, expired cards and authored-skill reviews
keep their own transcript rows, and the full receipt text (including the bypassed
automation, machine/saved-login or service-approval policy) is shown on hover.
Live requests requiring the current person's decision appear once in a stacked
card surface pinned above the composer: owner acknowledgements, proxy approvals
and this conversation's shared-connection consents. The header counts pending
decisions separately from the active card's position. Previous/next navigation
keeps the active identity stable across polling and arrivals; inactive cards stay
mounted but hidden and inert, preserving review inputs. Transcript markers link
back to the stack instead of duplicating its interactive cards. The stack may
collapse to its header and leaves the composer available. Short requests have
direct actions in a fixed card footer. Long requests show a compact summary and
Review/Deny controls; Allow appears only in full review, presented as a desktop
dialog or full-height mobile sheet with one scrolling body and a fixed decision
footer. Review choices survive closing and reopening. Promotion after removal guards decisions for 750 ms to
prevent an old button's second click from deciding the next card.
Allowed, used, denied, expired, bypassed and orchestrator-owned requests remain
in history. Publication recovery belongs there too; it is not a new pending
decision. Full access retains the organization-instruction and delegation floors.
The personal attachment archive also retains its typed mandatory owner card;
its visibility, legacy-card compatibility and decision floor are specified in
[Archive one Zoho Mail attachment in Lark Drive](../API_DISCOVERY.md#archive-one-zoho-mail-attachment-in-lark-drive).
Settled proxy approvals return to their creation timestamp as one compact inline
status line in the transcript flow (matching acknowledgement receipts, without a
bordered card box), so decided approvals scroll with messages instead of pinning
or stacking. Deep links reveal pending cards in the stack and settled
cards through the existing transcript navigation. This changes presentation only;
the existing handlers, exact bindings, expiry checks and continuations still apply.
Automation-started messages expose `origin: "trigger"` and, while the run record
is retained, `automation: {trigger_id, run_id, label}` from two owner-scoped,
projected reads only when the page holds such a message. Full-access
authored publication uses the same leased publication-and-pin core, under the
chat owner's signed identity, and links the persisted proposal for inspection or discard.
Switching to Full access retires ordinary pending owner confirmations, respecting agent
overrides; org_connection, shared delegation and mandatory archive cards remain pending. Policy writes and an idempotent startup sweep visit only pending owner
action rows and chat-key approvals in bounded batches, resolving each user/agent's
mode once. History, group and voice reads do not retire asks or re-read mode policy
for retirement. Approval expiry uses the approval service's pending status guard,
decision time and unique expiry marker. Retirement records expiry, not success;
the retried action writes its automatic receipt after it runs.

Permission-mode receipt rollout: deploy the frontend accepting `decided_by: access_mode`,
optional `continuation_of` and routed `machine`/`saved_login` requests before backend
writers, or ship both in one release.
Unknown future deciders are tolerated. After allowance the agent reports what it
did and the result in plain words; after denial it reports what it skipped. Skill
attachment reports name, version and target agent. Asking channel modes retain
the “yes NNNN” owner protocol.

Full access publishes authored skills without a permission request, including
when a skill declares reduced scope. The encrypted declaration remains bound to the
proposal, and the automatic publication receipt records only the omission count
and that separate consent was bypassed. Its proposal link shows decrypted
omissions to the owner; omission text stays out of plaintext receipts, audit and
events. NyxID does not create a human scope acceptance for this path. Auto and Ask every time retain explicit, revision-bound
reduced-scope acceptance on the complete review card. Successful automatic
publication returns the outcome for narration in the same turn; reviewed
publication queues one durable completion event. Package failures retain their
safe rules and queue one repair event to the original drafting conversation,
even when Full access produced no review card. An unconfirmed skill save
carries `publication_ambiguous` in the drafting tool's error details and in
the failed activity's `failure.reason`. On a reviewed draft, history resolves
the reason from the proposal linked to that card. NyxBot reports the incomplete
setup and the offered recovery step. It must neither infer a cause nor issue
another draft to retry an unconfirmed write.

Only keys identified by their actual credential row get this authority; a platform
label alone grants nothing. Their MCP listing/search includes all services visible
to the owner, with `chat_access: "granted" | "acknowledgement_required"`, plus the
virtual `nyxid` account service. Node and proxy approval enforcement remain in the
execution path. Refusals are MCP `tools/call` **results** with `isError: true`, never
JSON-RPC errors (which NyxAgent would flatten to opaque 502s):

```json
{
  "error": "acknowledgement_required",
  "kind": "service",
  "acknowledgement_id": "<uuid>",
  "service_slug": "github",
  "service_name": "GitHub",
  "summary": "Use GitHub",
  "decider": "orchestrator",
  "instructions": "NyxID asked your orchestrator for this permission. End your turn now with a one-line note about what you are waiting for; NyxID resumes you with the decision."
}
```

Full chat-key `nyx__search_tools` results and `nyx__list_connected_services`
carry a top-level `chat_access_hint`. The `names` and `signatures` levels
include it when at least one returned row has access other than `granted`,
has `owner_kind: organization` or carries `shared_connection`. The server
prompt tells the model that `acknowledgement_required` tools are callable and that
the card, not settings, is how access is granted. Without this the model read the
flag as "no permission" and never made the call that creates the card.

Unrestricted owner chats can discover and call the
[SSH tools](../SSH_REMOTE_EXEC.md#2-mcp-tools). For supported personal
connections both `nyx__list_connected_services` and `nyxid__list_my_services`
include `run_commands_with: "nyx__ssh_exec"`. `nyx__search_tools` finds a
connection when the query shares a distinctive word with its name or slug, so
"disk space kitchen laptop" finds "Kitchen laptop shell". Words that every
computer shares, such as "server" or "shell", name none. `nyx__machine_list`
also returns these connections as `ssh_connections` (at most 20), because a
person asks for a computer and not for how it is connected. Guests and keys
with service, node or operation restrictions receive neither SSH discovery nor
the hint.

Platform-source services have a DownstreamService ID and no owner-visible
UserService row. A subagent requests them the same way: the refusal is the ordinary
`acknowledgement_required` result, the card summary reads "Allow this chat to use
<name> (NyxID platform credential)?", and Allow records the catalog ID on the key's
`allowed_platform_service_ids` (never on `allowed_service_ids`, whose REST
validation admits only UserService rows). Only assistant chat keys hold platform
grants; `ensure_service_in_scope` honours them for chat keys alone, execution
still resolves the service through the owner's visible platform grants on every
call, and orchestrators are granted everything. `full_access_required` is no
longer produced. NyxBot's owner chat keys may mint hosted connect links for any
visible catalog with a supported personal setup flow (`nyx__connect_service`
skips their service allowlist). Specialist keys cannot mint links; the owner
asks NyxBot to send one, then grants the resulting connection separately.

Account/action refusals use the same fields (`service_slug`/`service_name` are null)
and `kind: "account" | "action"`; action instructions require a retry with
`acknowledgement_id`. Denial returns `error: "acknowledgement_denied"` and instructs
the model to wait for an explicit request in a later user message. Repeated calls
in the same user turn, including after settlement, reuse that denial. Pending
requests deduplicate transactionally. Allowed service requests add the UserService
ID through the key-mutation service, incrementing `state_version`; allowed account
requests add exactly `assistant:account`. This scope never grants REST management
access, and public key creation/edit scope validation excludes it.

Action confirmation binds SHA-256 of recursively canonical JSON arguments, removing
only the top-level `acknowledgement_id`. Consumption matches the conversation,
owner, current key, tool, digest, allowed status and expiry in a transaction.
Mismatch/expired/used confirmations return an `isError` body with
`error: "acknowledgement_invalid", kind: "action"` and retry instructions.

`POST /conversations/{id}/acknowledgements/{ack_id}` accepts closed
`{"decision":"allow"|"deny"}` through the human-only router. Other owners see 404;
non-pending decisions return 409. Each successful decision audits
`assistant_acknowledgement_decided` with conversation, kind, service/tool and decision;
arguments, summaries, secrets and ciphertext are excluded from audit data.

For pending workspace work, messages and questions to an agent, coordinator or person,
Allow requires the web session. Installed phone clients omit the full preview.
Token-authenticated history points the person to a browser in the localized summary
and hides the tool name. Allow returns 403 and leaves the card pending, even
for a cached card. Deny stays available. This check uses the stored action
and authenticated session, independent of client headers and preview fields.
Drain old decision handlers before relying on the restriction.

History includes all pending and the last 20 decided records. Core fields are
`id,kind,status,summary,service_slug,service_name,tool_name,created_at,decided_at,
expires_at`. The full review can include `review_ids` and optional
`confirmation.presentation`. Only the private pending
[workspace review](14-guild.md) can carry `workspace_arguments`.
The conversation index includes `pending_acknowledgements`. Pending
cards appear at the transcript tail; expired and cancelled cards stay visible at
their creation position, and other decided cards become compact status lines at
the request's timestamp. Allow/Deny are explicit human actions with a 750 ms
minimum throttle. The selected history refreshes when the owner's live stream
(`GET /assistant/nyxagent/live`, identifiers only) reports a change to it,
including metadata-only `{"type":"approvals"}` events emitted when an approval
request affecting the user is created, changes status (approved, rejected,
expired, or cancelled), or changes its owner-chat decision destination. Removing
a proven-unsent v1 binding refreshes the open Approvals list and thread history;
the event contains no binding, code or request payload. If a live refresh arrives
while a history read is already in flight,
the client schedules one follow-up refresh once that read settles so decided
approvals do not stay stale; while
that stream is open, the two-second poll (while a turn runs or a pending card
exists) becomes a 30-second backstop, and without it the two-second poll
applies. The index refreshes at settlement/count changes, mutations and live
events; it does not poll every two seconds.

Native chat cards show a busy state for the selected decision and display a
failed decision beside its buttons so the owner can retry. A successful decision
response immediately updates the native acknowledgement or commits the proxy
approval status in the cached thread history (fencing slower pre-decision polls)
and removes it from the pending cards. History and index refresh separately; their
failure does not undo the accepted decision, report its write as failed, or keep
other cards locked. Pre-decision history reads are invalidated before applying
the response, and late responses cannot update a different conversation or
account. Allow records permission; it does not report the action as completed.

Web chat treats a pending approval whose deadline elapses as an expired receipt
without changing its stored status on a history read. Expiry re-evaluates while
the chat stays open and on focus. Cancelled and expired receipts stay at their
creation position; completed or otherwise non-pending execution proposals do not
remain in the pending tail. Legacy decisions refresh every review-card variant
of that conversation history; execution-proposal state changes, including
completion after permission is saved, also refresh it. Private v3 proposals
appear through their conversation key without a proposal-specific URL parameter.

The refusal tells the model to retry after approval, and NyxAgent cannot wait for
the decision inside its own turn, so the turn that requested the card ends before
the decision. A subagent's request is resumed by NyxID: the decision (by the
orchestrator through `nyxid__decide_permission`, or by the user on the card in the
subagent's thread) queues a `permission_decided` event and wakes the subagent with
an event turn; the browser sends nothing. A [workspace card](14-guild.md#permission-modes-and-waiting-for-a-person)
has a server continuation receipt. Its exact review link shows only the
owner's card, with no transcript. The worker resumes it after a new claim.
For user-decided cards in an ordinary
orchestrator's thread (action confirmations), a successful **Allow** resumes the
assistant: when no turn is running, the browser sends a continuation turn with `acknowledgement_id` (`Approved: this
chat may use <service>. Continue.`, `Approved: account management for this chat.
Continue.`, or `Confirmed: <summary> (acknowledgement_id <id>). Retry it now.`).
The server validates an allowed/used user-decided card in the same conversation
and stores its ID as the user message's optional `continuation_of`. The message
DTO carries this field; the browser shows “Continuing after your decision” as a
muted system line. The continuation is a normal turn with no extra authority; the allowed grant is
what the retried tool call consumes. If the user allows a card while a turn is
still running (cards appear as soon as the tool call is refused, usually before
the reply finishes), the running turn cannot observe the decision: NyxAgent ends
a turn on a card and answers same-turn repeats locally. The browser therefore
queues the continuation and sends one marked continuation turn covering every card allowed
during that turn as soon as it settles. A newly settled Stop for the decision's
turn suppresses that decision's continuation; a cancellation already settled
before the owner's new explicit Allow does not suppress an otherwise valid card.
The browser captures the active turn and latest transcript sequence at the click
and checks for a later failed assistant reply with `cancelled` on that exact turn.
If an idle source becomes busy while the decision is pending, its queue binds the
turn active at queueing. Other turns' cancellations do not suppress the decision,
and cards sharing a queue retain their individual turn fences. Backend card
validity and task-cancellation checks remain authoritative.
**Deny** sends nothing.

The browser captures the source conversation and acting account, including its
identity revision, when the owner submits the decision, before asynchronous
mutation middleware. The request, continuation and history invalidation retain
that source across navigation. An idle source resumes immediately; an active
source keeps its own queue until settlement, even while another thread is open.
The transport owns this in-memory queue and pending decision completion across
chat-view unmounts, including navigation into a crew or a restricted specialist.
A view's disabled state fences only that view's source; it cannot discard another
thread's work. For queued sources without an active history observer, the browser
refreshes history every two seconds, with at most one such read in flight per
source and identity revision. A selected, enabled source uses its existing
history observer. This also observes server-started turns that have no local
stream subscription. The additional timer and reads stop when every queued
source has an observer or no queued work remains. Every transport history read
captures its source, acting identity and source authority revision before I/O,
including selected refreshes, older-page reads and internal stream/recovery/final
refreshes. A read's 403/404 discards all surviving entries for that same identity
and source authority revision, including cards queued while the read was pending,
even after navigation or unmount. A refusal from an earlier identity or authority
revision, a transient error or a refusal for another source cannot erase valid work.
Before sending, the browser requires a positive user decision and filters
non-allowed decisions and malformed deadlines against the latest loaded source
history. An allowed action must also be before its exact expiry; allowed
non-action grants and used receipts retain the server's post-deadline semantics.
If history has changed since the decision response, an absent card is also
unavailable. The continuation text
and `acknowledgement_id` use only the surviving cards, with the first survivor as
the marker; an empty queue sends nothing. Idle-source decisions apply the same
eligibility rules to the returned card and start before mutation-refresh
completion. These checks do not grant authority; server card and turn admission
remain decisive.
Automatic continuations never change the selected thread, and a late decision
does not restore composer focus in another thread or account. Account transitions
(including switching away and back) discard queued continuations. Queue state is
not restored on a browser reload. Server-owned continuations remain server-owned.
Each allowed-card instruction includes the shared task-continuation wording in
`shared/allowed-card-continuation.json`, which instructs the assistant to continue
the original task until it finishes or needs user input.

Independently, every turn's input context includes a note listing the cards the
user allowed or denied since the previous user message, oldest first and at most
ten (`- allowed: service <slug>`, `- denied: account management`,
`- allowed: action <tool> (acknowledgement_id <id>)`). Only identifiers are
rendered, never display names or summaries. Each decision is reported to exactly
one turn, so the model learns about decisions made in another tab, after a
reload, or by Deny, the next time the user writes.

## NyxID account tools

The virtual `nyxid` service is named **NyxID account**, category `internal`, executable,
and uses `McpToolSource::Internal`. Dispatch is in-process through the same service
layer as REST; there is no HTTP loopback. Every tool has a closed input schema,
bounded JSON output (100 list rows, 64 KiB), and an explicit destructive description.
NyxBot reaches every tool; destructive tools add the single-use action
confirmation unless the owner turned confirmations off. Specialists reach only the
read-only tools (`list_*`, `get_*`) and only with an `account_read` grant; every
other tool returns `orchestrator_only`, whose guidance names the NyxID page the
owner uses instead and never tells a direct specialist chat that NyxBot must
take over. NyxBot also gets the agent and channel
tools, and every agent gets its memory tools (see NyxBot agents). The closed
account inventory is:

| Area | Tools (prefix every name with `nyxid__`) | Destructive |
| --- | --- | --- |
| Agent keys | `list_agent_keys`, `get_agent_key`, `get_agent_key_operations`, `create_key_request`, `request_key_rotation`, `update_agent_key`, `delete_agent_key`, `list_agent_key_bindings`, `bind_agent_key_credential`, `unbind_agent_key_credential` | `request_key_rotation`, `delete_agent_key`, `unbind_agent_key_credential` |
| Phone and speech capabilities | `list_channel_adapters` | None |
| Channel bots/routes | `list_channel_bots`, `get_channel_bot`, `update_channel_bot`, `delete_channel_bot`, `list_channel_routes`, `set_channel_route`, `delete_channel_route` | `delete_channel_bot`, `delete_channel_route` |
| Everyday account | `read_my_account`, `change_display_name`, `update_notifications`, `end_session`, `revoke_permission` | `end_session`, `revoke_permission` |
| Connected services | `check_my_services`, `list_my_services`, `set_service_enabled`, `delete_service` | `delete_service` |
| Nodes | `list_nodes`, `delete_node` | `delete_node` |
| Approvals | `list_approval_configs`, `set_approval_mode`, `list_pending_approvals` | None |
| CMA | `list_cma_resources`, `cma_save_attachment`, `cma_guide`, `list_cma_access_requests`, `approve_cma_access_request`, `deny_cma_access_request` | None |

For both cloud Sandbox inventory and adding an Agent, use
`list_cma_resources` with the [personal Sandbox management scope](../API.md#nyxbot-cma-sandbox-management-scope).
`sandbox_presence` includes linked and tracked personal environments.
Only a complete empty inventory without unresolved slots establishes
`none`. The guide is local, and neither the creation slot nor an Agent
count establishes presence, absence or spare capacity.

Only an active person's live, private message to personal NyxBot can discover
or use the everyday account tools or `check_my_services`. An enrolled private
owner message qualifies. Specialist account grants, shared or organization
chats, guests, channels, voice, invocations and background work never qualify.
The server checks again at execution, including card retries.

`read_my_account(what)` reads the display name (`profile`), active memberships
and roles (`organizations`, with `org_id` for the visible roster), `spending`,
live authenticated `sessions`, personal `permissions` and past decisions, or
`notifications`. Lists accept a one-based page. Spending uses the billing
page's period (default 30 days), exact credit amounts, service totals and
coverage, stored wallet, dated purchases, active grants and current allowances.
Purchase amounts are original amounts. Use wallet availability for the balance. Each view keeps
its rollout and owner check. Organization benefits do not imply wallet access.
Reading never provisions a wallet.

`change_display_name` and `update_notifications` are Change actions. The
latter changes only push, Telegram and group mentions, subject to existing
registration and linking. There is no email toggle. NyxBot push categories
use the existing settings tools. The destructive tools accept one reference
from the owner's live list. `end_session` revokes one session and its dependent
access, including the current session if selected. Chat cannot identify the
current browser and warns of that possibility. `revoke_permission` takes
back a standing grant. Neither can approve a request. All four follow the
existing access mode, exact card retry and automatic receipt rules.

`check_my_services` checks up to eight personal connections per call, optionally
selected by `service_ids` from `list_my_services`. It uses the owner's latest
dispatched response on the exact connection within five minutes and since the
last connection change, reporting its age. Otherwise the server alone selects a
published catalog GET marked read with no required input. A mounted operation
uses the stored row of the same method and path, resolving multiple matches
only by a unique matching name. Both contracts must permit the read. Dispatch
keeps the live operation and its own identity. An explicit free read takes
priority. For missing cost only, the server allows one reviewed identity or
list operation per bundled specification, matching its exact name and path
in the shipped spec. It requests one item where the operation supports it.
This list is independent of credential verification.

Each check has a four-second deadline and independent MCP scope, permission,
consent, rate and billing checks. A charge or approval stops that check before
payment or a card. Results contain HTTP status guidance and next step, never
response content. For services that report errors inside HTTP 200, a response
establishes reachability only. Without an eligible check, NyxBot can try one
small, permitted free read through ordinary tools when the owner wants to know.
Neither a saved connection nor a skipped check establishes success or failure.

In a private personal NyxBot user turn, `create_key_request` (Sensitive) and
`request_key_rotation` (Destructive) prepare an [owner-only issue request](../API_KEY_ISSUANCE.md#nyxbot-key-requests).
Use the usual action card or automatic receipt. Resolve the requested
personal connections and exact key version before asking. If unclear, ask
which services the owner wants. Use `list_my_services` with `for_key: true`
for eligible connections and add `service_id` for stable operation IDs.
Pass `services` with one to eight distinct entries containing `id` and
exactly one of `all_operations: true`, `read_only: true` or a nonempty
`endpoint_ids` list. Legacy nonempty `allowed_service_ids` means all
operations on those connections. Report any services in
`excluded_no_known_reads`. Never widen unavailable read access. Report the
pending step and give the returned link. Never ask for or display the key
in chat. The tool result is evidence of preparation only. A specialist,
guest, channel, shared or group chat, voice task, automation, invocation
or workspace turn cannot prepare a request. `get_agent_key_operations`
reads the owner's ordinary key operation metadata under the existing
account read policy. It omits input values and literal rules.

`list_agent_keys` excludes managed chat keys before counting and truncating.
`list_pending_approvals` keeps `total` and `items` scoped to service requests.
In the owner's private NyxBot user turn it also returns `action_cards` with
the visible count, earliest expiry and a truncation flag. It uses the same
pending candidates and visibility checks as the Approvals view, scanning
at most 100 candidates. A truncated count is a lower bound. Other contexts
get an explicit scope notice and no card metadata. The tool never decides
a request or returns card contents, IDs or retry arguments.

The CMA tools follow their own eligibility instead of the specialist rule above:
they are listed only when the owner has `assistant:cma-sandboxes` and the chat's
agent has live CMA authority (NyxBot when the `cma` catalog service is available;
a specialist through a CMA service grant), and never in guest, shared,
collaboration or organization-agent chats. See
[NyxBot CMA Sandbox management scope](../API.md#nyxbot-cma-sandbox-management-scope).

`list_channel_adapters` returns the compiled capability catalog, rollout status
and a link to owner setup. Binding management and secret issuance require the
first-party owner UI or API. See [NyxBot service adapters](../NYXBOT_SERVICE_ADAPTERS.md)
for phone/SMS and ElevenLabs setup, guest FAQ access and live instruction updates.

Key updates accept metadata, callback URL, rate limits, service/node flags,
`allowed_service_slugs` resolved to owner-visible IDs and node IDs. Bot updates
accept label/app ID only. Service listing uses the unified `/keys` service,
including `is_active`; lifecycle uses the existing enable/disable/delete paths.
Keys, bindings, bots, routes, services, nodes and approval settings retain owner
checks and not-found shaping. Responses explicitly project safe fields.

Only a signed-in person can issue and receive keys, enter credentials, decide
approvals, administer organizations or manage billing. Credential
entry through the existing MCP connect helper is likewise refused for conversation
keys. Full access does not bypass these boundaries or the ban on
self-widening/assistant route agents, which covers subagent keys too.

Every native call writes one `assistant_account_tool_call` audit with `api_key_id`,
`conversation_id`, `tool_name`, validated target UUID when applicable, outcome,
agent `role` and presented acknowledgement UUID when applicable. No arguments,
response bodies, credentials, user-controlled URLs or raw errors are recorded.
Execution/state-changing chat MCP requests (`nyx__call_tool`, `nyx__connect_service`,
`nyx__wait_for_connection`, `nyx__ssh_exec`, `nyx__oracle_*` (retired: every call
returns the Oracle retirement error), and `nyxid__*`), including refusals, additionally record an
`assistant_mcp_tool_call` entry with the conversation, key, `agent_role` and
`requested` outcome. Only closed native/meta tool names are recorded at this boundary;
resolved service execution events supply the service/tool identity. Service
proxy call audits also include the chat's `agent_role`. Read-only discovery
(`nyx__search_tools`, `nyx__list_connected_services`, `nyx__discover_services` and
SSH service listing) does not add an `assistant_mcp_tool_call` event; existing
execution audits remain unchanged. Service-layer
errors become bounded `isError` results with existing `AppError` codes and static
safe messages; internals never enter the model context.

## NyxBot agents

This document is the engine contract; the NyxBot team and channel design is
[09-nyxbot-orchestrator.md](09-nyxbot-orchestrator.md).
`assistant_agents` holds one `nyxbot` per owner (unique partial index, created on
first use) and persistent `specialist` agents with a name, role description,
`grants`, `memory` (≤ 50 notes of ≤ 500 characters), `home_conversation_id`,
`created_by`, `destroyed_at`, and an optional `display_name` (≤ 40) and
`persona` (≤ 2000, style only). Conversations are threads of an agent
(`agent_id`; legacy rows are NyxBot's) with a denormalized `role`, `report_to`,
`pending_events` and `event_streak`. Optional metadata-only `wake` references
are rendered and consumed in the existing admission transaction; preparing
watch events stay queued until completion or lease expiry. Their source fences
and any verification-code hash changes commit with admission. Ordinary events
without a reference keep their existing path and database command count. See
[durable wake admission](09-nyxbot-orchestrator.md#durable-wake-admission-and-rollout).
Personal-group turns admitted with `group_reply_in_settlement` also publish
their public reply, safe machine receipts and bounded hand-offs in their
settlement transaction. Repeated settlement or a late callback cannot duplicate the post
or its budget spend. The marker defaults to false for older active turns.
NyxAgent is unchanged: every thread is an
ordinary conversation with its own key.

Native team tools use the `nyxid__` prefix. The authoritative registry is
`backend/src/services/assistant_team_tools.rs`: `TOOL_NAMES` are NyxBot's tools
(specialists, personal and collaboration groups, channel bots and chats,
schedules, sharing, operation and skill management, learning, `settings_link`,
`get_settings`, `update_settings`, and setup links and guides such as `channel_bot_setup_link`,
`channel_setup_guide`, `machine_setup_link` and `machine_pair`);
`AGENT_TOOL_NAMES` are available to every agent (`task_status`, memory,
`post_to_chat`, machine, operation and skill tools). A name can appear in both:
`draft_agent_skill` lets NyxBot draft for any agent it maintains and a specialist
only for its own agent. Feature-gated tools such as
`list_notifications` and `draft_agent_skill` are listed only when their feature is
on, and shared, guest and collaboration chats receive a reduced set.
`wait_for_subagents` waits at most 120 s. Every agent also has the owner-turn-only, read-only
`task_status` tool: bounded correlated execution evidence for the acting person's
other private threads of that same agent (including hidden voice tasks). Guests
cannot list or call it. It returns thread/turn/request/result IDs, state, last
completed activity label, bounded settled answer or stable error, and timestamps.
Stale/absent evidence is unknown; question excerpts must never substantiate progress
claims. The stable instruction fingerprint includes this rule, so resumed sessions
receive it too. The tool is not offered to external MCP callers. See
[the cross-thread contract](09-nyxbot-orchestrator.md#grounded-cross-thread-task-status) for scope
and limits. Every agent has `remember` and
`forget` (which refuses obvious credential shapes); its memory notes are
supplied in each turn's input and are not part of stable instructions. A specialist calling a NyxBot-only tool gets
`orchestrator_only`. Grants resolve slugs or IDs through the owner's MCP catalog.
Native `remember` errors carry content-free `details.reason` and `details.category`
in the MCP `isError` text. Reasons are `note_too_long`, `note_empty`,
`secret_detected`, `invalid_note`, `memory_full`, `replace_target_not_found`,
`memory_conflict`, `memory_unauthorized`, `memory_storage_error`, and
`memory_internal_error`. For `invalid_note`, a field error from the caller's
schema precedes the guidance on note length and the current replacement ID.
The activity projection retains the closed reason in an
optional `failure.reason`; old rows and unknown reasons retain generic copy.
Only native diagnostics populate it, never downstream tool text. Neither audit
nor activity stores rejected note contents or secret matches. Storage/internal
failures mean the write is unconfirmed: inspect notes before retrying, since the
write may already have committed. A definite rejection eligible for a retry of
the same operation can return
`details.failed_activity_id`. To recover that intent in the same live turn and
for the same agent, pass it in `recovery` with a 1-based `part` and a fixed
`total` of 1–10. A split can only recover a failed new note. A replacement uses
one part and the original replacement ID. NyxBot can address a personal
specialist by its name or ID. The server resolves the name before writing.
Validation and owner confirmation run before reserving a part. A part stays
reserved while its outcome is running, committed or uncertain, and can be
retried after a definite rejection. If the original activity has left the
live turn when the exact approval is consumed, the authorized save runs
independently and returns
`recovery_status: unlinked_after_approval`. The settled web activity preserves
the original failure and counts confirmed saves that NyxBot explicitly linked
to it. The count describes write receipts. If a note committed before its
activity receipt could be recorded, history shows that part as unconfirmed.
Copy contains no note text. The agent must report unresolved parts using the
tool receipts.

During a rolling upgrade, an older replica can reject the new argument or
settle a turn without preserving the new receipt. Older history still renders
ordinary write outcomes. Verify linked recovery after the backend rollout.

Owner/team appends use an atomic capacity fence; replacements return the atomic
post-write snapshot, so later edits cannot change the receipt. Destroyed agents
refuse writes as a conflict. Shared-recipient private notes use the existing
snapshot/majority transaction retry helper with a live sharing fence on each
attempt; definite aborts retry, unknown commits retry only the same COMMIT.

Creating a specialist fences the owner's NyxBot row; `max_live_subagents`
(default 8, at most 32) bounds live specialists.

NyxID starts turns itself: specialist work in the agent's home thread
(`origin: orchestrator`, with the turn's `report_to` snapshot set to the
assigning NyxBot thread), wake-ups (`origin: event`) and channel messages
(`origin: channel`), with the owner's identity and billing. Every turn snapshots
`report_to` and `with_nyxbot` once at admission, inside `begin_turn`'s
transaction: an `orchestrator` turn keeps its assigning thread only if every
event drained into it is bound to that same target; an `event` turn takes the
one target every drained event is bound to and is otherwise `None`. An assigned
owner-decided action-card `user` continuation retains its target only under the
live assignment, destination and unmixed-event checks in
[orchestrator §8](09-nyxbot-orchestrator.md#8-permission-requests-specialist--nyxbot). Other `user`,
`channel`, `trigger` and `group` turns are `None` (a group turn sets
`with_nyxbot` when the owner's NyxBot is a current member of that personal
group). Unbound, legacy or mixed events never create involvement.
`conversation.report_to` narrows an assigned card continuation or fresh v3
readback against superseded work; it never supplies assignment or execution
authority by itself. Steering continues the running turn and keeps its snapshot. A turn whose snapshot has
`report_to` reports there as a `subagent_settled` event when it settles; a
direct chat does not wake NyxBot and is listed in its next turn's input context
instead. A specialist's permission request exists only for an involved turn and
goes to the card's stored `routing` (its `assigned` thread, or NyxBot's home
thread for `group_with_nyxbot` after a live membership recheck); non-involved
work gets `missing_access` and continues. Events queue on
the thread (at most 20) and one event turn drains them when it is idle; other
turns carry drained events in their input context. Loop guards: at most 20 event
turns per owner per hour, and a NyxBot thread stops after 3 consecutive event
turns without a user message. Specialist and event turns draw from an owner pool
of `max_concurrent_subagent_turns` (default 3, at most 8) plus one for NyxBot; a
full pool returns `pool_full`. A background task runs every 15 seconds: it
resolves watches (connect links and channel bot setup links a chat handed out),
retries deferred wake-ups and starts group members that were busy. Anything the
owner finishes outside the chat (a connect link, a bot setup, owner
verification) resumes the waiting thread with
an event; the owner never replies "done". Agents are never destroyed automatically. Destroy requests Stop on live
turns, revokes every thread key and ciphertext, expires cards, disconnects the
agent's channel bots and keeps read-only threads; a destroyed specialist can be
deleted with its threads. Deleting a thread deletes only that thread.

For a [standing employee](09-nyxbot-orchestrator.md#7-native-tools),
only successful creation can start one introduction. It requires a
positive personal balance or eligible credits for the model. An older
balance may show that credits exist, never that none are left. Unknown
or suspended funding, a personal key and an allowance alone do not
start it. Before its first turn, an agent on a built-in model uses the
model route the same person's NyxBot already established. The ordinary
model billing checks still apply.

The specialist pool admits this server turn as an orchestrator start
with no task or report target. Its transaction requires the exact owned
home to be empty, idle and free of pending events. The introduction
instruction is transient. The specialist reply is the first stored
message. There is no automatic continuation, restart, queued wake-up
or report to NyxBot. A later visit only reads the existing conversation.

Group chats (`assistant_groups`, `assistant_group_messages`, routes
`/assistant/nyxagent/groups[/{id}[/messages]]`) hold the owner plus 1–8 agents.
Server-issued `/assistant?c=<group>` links select the same crew as `?g=<group>`.
The shared browser search parser recognizes group IDs with the `nyxg-` prefix
and 32 hexadecimal characters before choosing a chat engine; an explicit `g`
selector takes precedence and draft selection keeps its ordinary behavior.
A user message goes to the members it `@mentions`, else to the lead (NyxBot when
it is a member); members hand work on with `@name`, bounded by the owner's
`max_group_handoffs` (per request, default 6) and `max_group_handoffs_per_hour`
(default 60) settings. NyxBot posting work into a group from its own thread is
woken with the members' replies (`group_settled`) once the group is quiet. Each member answers through a hidden member thread
(`group_id`, `group_seen_seq`) with its own key, grants and memory, seeing only
the transcript lines it has not been given.

See [NyxBot model policy](14-model-policy.md) for Auto and scoped model choices.

## Channel bots

`nyxid__connect_channel_bot` (or `POST /channels`) links one of the owner's
channel bots to NyxBot or a personal specialist (`link_channel_bot` / `PATCH /channels/{id}`
relinks it). Telegram bots always use the Agent Event Gateway (catalog slug
`cmaeg`); bots on other platforms use it when that platform's
`nyxbot:gateway-{platform}` feature flag is on for the linking person and the
gateway accepts the platform; a WhatsApp bot is eligible only as a dedicated-app
BYO bot (managed Embedded Signup bots stay on the relay; see
[the WhatsApp exception](../CHANNEL_EVENT_GATEWAY.md#native-whatsapp-dedicated-byo-apps-track-2-checkpoint)). On the gateway, NyxID mints a dedicated route key and gateway agent key, creates the
gateway channel using a separate delegated creator bearer for the owner,
points the route key's callback at the gateway, and is the
gateway's `nyxbot` provider under `/api/v1/nyxbot` (Agent Card, bindings,
conversations, Responses SSE, event context). Other bots use NyxID's own relay:
the route key's callback is `/api/v1/nyxbot/relay/{id}`, verified with NyxID's
relay callback token. Each chat partition maps to one thread of the linked
agent, owned by the bot owner (`channel` set on the row). Only senders verified as the
owner act as the owner: NyxID's Telegram notification link, or a one-time link code the
owner sends from the chat app (a `t.me/<bot>?start=<code>` link for Telegram).
Other people reach the agent only as guests, when the bot's audience settings admit them
(per-bot `private_chats`, per-chat `members` and `reply_mode`; see
[chats, groups and guests](09-nyxbot-orchestrator.md#12a-chats-groups-and-guests)).
Guest turns carry no owner authority. Senders who are not admitted get a short
refusal in private chats and silence in groups, and no turn runs. Admitted gateway events keep their `event_context` encrypted for 24
hours for `readEventContext`. Asynchronous replies (event turns) go back through
the gateway's `replyToEvent` while the newest event reference is valid, or through
the relay reply API for direct channels. The gateway operator must register the
`nyxbot` provider before Telegram channels can be created.

## Browser routes

Paths below are relative to `/api/v1/assistant/nyxagent`.

| Method and path | Request | Response |
| --- | --- | --- |
| `GET /conversations` | `limit` 1–100 (default 50), optional `cursor`, optional `agent_id` | `{conversations,next_cursor}` |
| `GET /action-cards` | First-party human with engine enabled, `status=pending\|history`, optional `limit` 1–100 (default 50) and `cursor` | `{cards,next_cursor}` per [Acknowledgements](#acknowledgements) |
| `GET /conversations/{id}` | `limit` 1–100 (default 50), optional positive `before_seq` | `{conversation,messages,acknowledgements,approvals,before_seq}` |
| `PATCH /conversations/{id}` | closed `{title}`; trimmed nonempty, max 200 Unicode scalars | conversation DTO |
| `DELETE /conversations/{id}` | no body | 204; stops/cancels active work, then locally hard-deletes, with best-effort upstream session delete |
| `POST /conversations/{id}/stop` | no body | 204; owner-only, idempotent for an idle turn |
| `GET /conversations/{id}/capabilities` | no body | `{steer: null \| {max_chars,max_per_turn}}` |
| `POST /conversations/{id}/steer` | closed `{text,turn_id,clientRequestId}` | `{client_request_id,outcome,code}` on acceptance; safe error code on refusal/uncertainty |
| `PATCH /conversations/{id}/access-mode` | ignored | `410 Gone` (`access_mode_retired`) |
| `GET` / `POST /agents` | `POST`: closed `{name,description,services?,account_read?}` | `{agents,limits}` / `201 {id,name,home_conversation_id}` |
| `GET /agents/activity` | First-party human only; engine enabled; viewer-scoped active turns and pending acknowledgements ([activity contract](13-agent-avatars.md#roster-aggregation-and-visibility)) | `{agents:[{agent_id,threads:[{conversation_id,state}]}]}` |
| `GET` / `PATCH` / `DELETE /agents/{id}` | `PATCH`: closed `{name?,description?,avatar?,display_name?,persona?,voice_instructions?,model?,access_mode_override?,channel_checking_notice?}` (`avatar` object sets, null clears; [avatar contract](13-agent-avatars.md); `name`, `model`, `access_mode_override` and `channel_checking_notice` require an agent maintainer); `DELETE` only after destroy | `{agent,memory,threads}` / agent / 204 |
| `PUT /agents/{id}/grants` | closed `{services,account_read,guest_access?,machines?,logins?}` (specialists; `guest_access` maps a granted service to `read`, `use` or `all`) | `{id,services,account_read}` |
| `POST /agents/{id}/destroy` | no body; specialists only | `{id,destroyed_at}` |
| `DELETE /agents/{id}/memory/{note_id}` | no body | 204 |
| `GET /settings/organizations` | no body | `{organizations:[{org_id,name,slug,role,can_edit,live_specialists,max_live_subagents}],max_live_subagents_limit}`; [organization limit contract](../ORG_AGENTS.md#specialist-limits) |
| `PUT /settings/organizations/{org_id}` | closed `{max_live_subagents}` | fresh organization limit entry; [organization limit contract](../ORG_AGENTS.md#specialist-limits) |
| `GET` / `PUT /settings` | `PUT`: closed, any of `{access_mode,skip_destructive_confirmation,max_live_subagents,max_concurrent_subagent_turns,max_group_handoffs,max_group_handoffs_per_hour,max_auto_continuations,specialist_access_requests,timezone,schedule_minimum_minutes,trigger_runs_per_hour,trigger_runs_per_day,notifications,voice}` | settings with limits |
| `GET` / `POST /channels` | `POST`: closed `{bot_id,agent_id?}` | channel agents / `{channel_agent,link}` |
| `PATCH` / `DELETE /channels/{id}` | `PATCH`: closed `{agent_id?,private_chats?,private_chat_posts?,apply_to_existing?}`, at least one of the first three | `{channel_agent_id,...}` with `agent,changed` for a relink and the saved access fields for an access change / `{disconnected,platform,gateway_released}` |
| `POST /conversations/{id}/acknowledgements/{ack_id}` | closed `{decision:"allow"|"deny"}` | acknowledgement DTO |
| `GET /conversations/{id}/attachments/{attachment_id}` | no body | image bytes (owner only; see Tool images) |
| `POST /turns` | closed `{conversation_id?,agent_id?,text,model?,attachment_ids?,retry_of?,acknowledgement_id?,access_mode?}` (`agent_id` for new threads; `access_mode` ignored) | NyxID SSE events |
| `GET /conversations/{id}/turns/{turn_id}/events` | `after_cursor` is the last contiguous event applied to this reply, or zero | Read-only NyxID SSE replay followed by live events for this active turn |
| `GET /models` | no body | `[{id,label,available,description?,input_modalities?}]` |

Conversation DTO: `id,title,model,access_mode,created_at,last_message_at,message_count,
pending_acknowledgements,active_turn,context_reset_at,role,agent,pending_events,channel,handoff_eligible`.
`access_mode` is always `full`; `agent` is `{id,kind,name,destroyed}` (a destroyed
agent's threads are read-only).
`handoff_eligible` is a server-derived presentation flag for private personal
specialist threads. Channel, personal or collaboration group, shared,
organization-agent, native platform-thread, guest, guest-model-setup and
invocation-controlled threads are ineligible. The flag
grants no execution authority. The browser's per-message activation and artifact
format are defined in [Specialist setup handoffs](05-frontend-ui.md#specialist-setup-handoffs).
`active_turn` is null or `{turn_id,started_at,activities,response_id,steering_allowed,stop_requested}`.
Message DTO: `id,seq,turn_id,role,text,status,error_code,created_at,activities,attachments`,
The optional `steering` field is `{client_request_id,outcome,code}`.
Here `role` is `user`, `assistant`, `orchestrator` (an instruction the orchestrator
sent a subagent) or `event` (a NyxID-authored wake-up notice).
Acknowledgement DTO adds `decider`, `decided_by` and `reason`.
`active_turn` also carries `attachments`. An attachment is
`{id,content_type,size,label}` (see Tool images).

`approvals` lists pending proxy approval requests raised by the chat's key:
`{id,service_slug,service_name,summary,presentation?,decision_destination?,approval_mode,agent_key_prefix,created_at,expires_at}`.
The optional `decision_destination: originating_owner_chat` marks a request
whose decision is bound to the verified original private NyxBot chat. Live cards
show guidance without web decisions or a re-request control; terminal receipts
retain their factual state. See
[personal supervisor ledger-write review](09-nyxbot-orchestrator.md#personal-supervisor-ledger-write-review-2605).
The optional `presentation` object (`{operation,target?,raw_request?,agent_note?}`)
is computed on read by the server (never stored in MongoDB) from the matched
`ServiceEndpoint` or embedded catalog specification and allowlisted decoded
non-opaque path captures (such as a Google Sheets A1 range or GitHub
`owner/repo`), never exposing opaque IDs or promoting model-written text into
the headline. Approval cards and settled transcript lines lead with the service
name and plain-language operation/target, tucking `raw_request` behind a
collapsed **Details** disclosure and rendering any `agent_note` as a clearly
labeled secondary note. The same optional `presentation` field is computed on
`GET /api/v1/approvals/requests` and `GET /api/v1/approvals/requests/{id}`.
Per-service approval policies (per_request or grant, decided on the approvals
page, Telegram or the mobile app) are enforced in the execution path and block
the tool call for the channel's approval timeout. For an interactive NyxBot
per-request service write over HTTP or MCP, the deadline is the earlier of
the owner's timeout and 80 seconds, both measured from callback ingress.
The card counts down to the stored deadline in seconds. After expiry the
tool reports that nothing was sent and the owner must make a fresh request.
The chat surfaces these
requests as approval cards at the transcript tail. Server-recorded activity
links identify current API-key calls, and the key name still identifies older
labelled cards. Both paths check the acting user and the owner or notified
approver. The card decides through `POST /approvals/requests/{id}/decide`.
On a live connection the tool then proceeds within the same turn. Losing an
HTTP or MCP waiter or reaching the card deadline expires its undispatched
per-request card. Grant-mode decisions can serve several connected callers.

`activities` lists the tool calls the chat's key made during that turn, oldest
first: `{id,label,status,started_at,ended_at}` with status `running`, `completed`
or `error`, plus optional metadata-only `failure`, `decision`, `machine`,
`memory_recovery`, and `service_outcome` (see
[Service tool outcomes](#service-tool-outcomes)). The upstream stream carries text only, so NyxID records activity at
its own MCP boundary: every `tools/call` authenticated by a conversation key whose
turn is live appends one entry (bounded to the newest 40, label capped at 120
scalars) and settles it when the call returns. Only a 2xx transport response
with the typed outcome `ToolOutcome::Completed` marks the activity `completed`.
An MCP result with `isError: true` marks it `error` even over HTTP 200.
A linked decision can show a pending approval separately. The label is the
effective tool identifier (`nyxid__…`, `<slug>__<tool>`, the inner `tool_name` of
`nyx__call_tool`, or the meta-tool name) and never arguments, results or secrets.
Settlement copies the entries onto the assistant reply, marking any still-running
entry with the turn's outcome. The browser shows the running label beside the
streaming indicator and the full list as the reply's collapsible actions; it
learns of new entries through the two-second history poll, which also runs while
this tab's own turn streams.
Dates are RFC3339 JSON strings. Index ordering is latest update first, with ID
as the tie breaker; cursor is an opaque timestamp/ID pair. History returns an
ascending sequence page, initially the newest messages. Metadata and messages
are read in one transaction snapshot. The browser drains the index and offers
Load earlier messages for older transcript pages.

Turn text is nonblank and at most 32,768 Unicode scalars; ingress is capped at
256 KiB. Profiles use `nyxagent/` plus 1–64 lowercase letters, digits, hyphens or
underscores. Default is `nyxagent/chat`; platform `nyxid/...` models are also
accepted (see [NyxBot model selection](#nyxbot-model-selection)). The first send
stores the conversation's model; later sends reuse it until the owner changes it
through `PATCH /conversations/{id}/model`. The initial title is described in
[Thread titles](#thread-titles). Rename is allowed during a turn; Delete
stops/cancels the active turn before removing the thread.

Models use authenticated `GET /v1/models?include_capabilities=true` through the admin proxy, with a
60-second per-owner cache of both successful upstream lists and failed loads.
Failures and missing eligible ordinary credentials return `[nyxagent/chat]`.
Optional per-model `input_modalities` are omitted when unknown. Image planning
uses the same cache; see [per-model image support](10-uploads.md#per-model-image-support).
Discovery does not provision a key: users without one initially see the default
profile. The browser refreshes profiles after a send; a cached fallback can
remain until its minute expires. Concurrent misses for the same database and
owner share a refresh. A cancelled refresh releases the next waiter.

When restart enrollment is active, a successful first-party model list refresh
also starts a best-effort capabilities lookup with the existing credential and
a two-second deadline. This runs outside the list response and skips services
with billing configuration. When proxy policy requires interactive approval,
the warmup stops before creating an approval request or sending a notification.
Foreground requests retain their normal approval checks.
Cache hits, failed discovery and missing credentials
schedule no work. Turn admission retains its own deadline and fallback.

## Steering a running web turn (0.68.0)

The owner can send text guidance to the same running response without starting
another turn. The original SSE stream and event types do not change. This uses
NyxAgent's `nyxagent-steer-v1` contract (`origin/main` at `fe97457`,
`docs/api.md`, “Steering an active turn”).

`GET /assistant/nyxagent/conversations/{id}/capabilities` returns
`{"steer":{"max_chars":32000,"max_per_turn":20}}`, or `{"steer":null}`.
The authenticated upstream capability lookup shares a bounded 60-second cache
with image capability discovery, keyed by database, catalog service and base URL.
Only successful deployment metadata is cached; every operation still checks live
owner/key authority. A failed lookup affects only that turn, keeps its explicit
image fallback notice, and never disables images or steering for other owners.
Concurrent cold reads for the same owner and destination share successful
refreshes. Public execution uses its own key scope. A failed or cancelled
lookup lets a waiter retry with its own credential. Lookups run outside the
cache lock and log only failure class/status metadata.
No additional upstream lookup runs on ordinary text turns. Missing/unknown
steering capability preserves the existing blocked composer and `turn_active`
response. Existing image protocol fields are unchanged.

`POST /assistant/nyxagent/conversations/{id}/steer` accepts only
`{"text":"new direction","turn_id":"<NyxID turn UUID>","clientRequestId":"<stable client ID>"}`.
It requires a first-party human and exact acting-person conversation ownership.
Text must be nonblank and at most 32,000 Unicode characters (or the advertised
lower limit); images and unknown fields are rejected. The client ID is 1–256
printable ASCII bytes and is forwarded unchanged as `Idempotency-Key`.
The handler loads the conversation's existing encrypted thread credential;
it never provisions/replaces a key or accepts a caller destination/session.
Calls use the same catalog-controlled proxy destination as `/v1/responses`.

The worker records `active_turn.running_response` (response and session IDs) as
soon as it decodes `response.created`. The write is fenced by the turn ID and
Stop flag. Every automatic continuation clears it before dispatch and writes
its new response ID on creation; the last committed response head is never
used for steering. A missing ID returns `409 starting` with `Retry-After: 1`.
Stop-pending turns return `409 stop_pending`, and expired leases or stale
heartbeats refuse guidance. Steering does not acquire or bypass a Stop fence.

A valid dispatched steer is appended as a user transcript row on the original
turn, with an additive `steering` receipt and no new turn/admission/event budget.
The receipt is reserved transactionally before proxy dispatch. A unique index
on conversation + client request ID and the conversation write serialize
replicas; changed text or turn under the same ID returns
`409 idempotency_conflict`. Concurrent retries wait for the durable outcome,
without forwarding again. A process crash after reservation conservatively
leaves `may_not_have_applied`; it never becomes a new request after restart or
continuation. For a workspace return, a failed conversation read after
reservation and before the steering request records a definite refusal.
The parent can then take the result at its next synthesis.
Receipts are removed with the conversation's ordinary transcript.

Only a validated upstream `200 accepted` records `applied`. Upstream 400/404,
409 `no_active_turn`/`response_mismatch`/`idempotency_conflict`, and 429
`steer_limit` record `refused` with their safe code. A 503, network failure,
unrecognized response or the bounded 15-second request deadline records
`may_not_have_applied`. No upstream error prose, credentials or request bodies
enter metadata audit/logs. Local validation, unsupported scope and `starting`
refusals do not reserve a receipt or dispatch.

The composer keeps Stop available alongside Send guidance: while a reply runs, a
hint above the field says that sending steers this reply, and the send control is
labelled **Steer** beside Stop. It shows acceptance,
retains definitely refused drafts, refreshes state on a response mismatch, and
offers an explicit **Send as new message** action for `no_active_turn` once idle.
Uncertain guidance is shown as such and never automatically resent under a new
key. Persisted outcomes remain visible on the steering message after reload.

Steering rows are not later user instructions or previous-message anchors.
Acknowledgement windows, events since the previous turn, channel thread facts,
specialist activity summaries, learning evidence and title generation exclude
them. A recap after a context reset may include the text as quoted history,
labelled `steering` and its outcome. The upstream stored thread already contains
accepted guidance, so normal later turns do not replay it.

Scope is the web composer, including event/automation work on an eligible owner
thread; steering preserves its existing turn origin, guards and delivery. Group member threads are deliberately
unsupported: they are hidden execution contexts and need an explicit member
selection plus a corresponding shared transcript action. Channel and voice steering remain unsupported. Group targeting and channel/voice
steering are follow-ups; no new NyxID environment variables are required.

## User uploads

[10 — Assistant uploads](10-uploads.md) defines owner uploads for conversations and groups. Documents are read through `nyx__attachment_read`; user images use the advertised `nyxagent-input-image-v1` protocol and the exact thread key. Older deployments explicitly report that images cannot be viewed. This does not change tool-image delivery below.

Upload classification uses sniffed bytes and case-insensitive filename extensions,
never the browser's MIME guess. The picker has no restrictive `accept` filter, so
`.text` and extensionless UTF-8 files reach the same server validation as paste
and drop. Markdown accepts both `.md` and `.markdown`; JSON and CSV are validated
before their verbatim text is retained. Empty MIME, `application/octet-stream`
and Windows' `application/vnd.ms-excel` CSV MIME do not change classification.

## Managed attachment writes

Published stored catalog Binary operations also accept server-resolved
`attachment_id` for every eligible live, non-guest owner chat key, without a
feature-flag read. Discovery advertises both the original base64 `body` and
`attachment_id`, requiring exactly one: use body for content the assistant wrote
itself and attachment_id for an existing uploaded or downloaded file. Both inputs
together are refused. During a rolling deploy, a handle call reaching an old
replica gets its existing base64-body-required error until that replica is upgraded;
body-only calls continue to work. Confirmed binary files captured within the byte
and memory limits become encrypted tool files and return metadata handles.
Textual candidates and unavailable capture preserve the legacy response reader.
See [Assistant uploads](10-uploads.md#binary-tool-files) for limits, extraction,
confirmation, egress fences and rollout. This generic capability changes only
rendered chat schemas; the Lark multipart contract below remains separate.

`bitable_media_upload` is available for trusted Lark/Feishu catalog operations
in a live, non-guest owner chat with the default-off, per-person
`assistant:attachment-writes` flag enabled. It resolves an authorized
`attachment_id` from the chat, derives its size, and uploads canonical
multipart bytes to the selected Base. A successful response returns a
`file_token`; it does not create a record. User uploads retain conversation,
key, and retention checks. Both Base operations accept tool images and
[eligible tool PDFs](10-uploads.md#binary-tool-files) only in the producing turn.
Ordinary Agent Keys, external OAuth plugin connections, exact/durable/async execution,
and mounted copies of the OpenAPI document cannot use this capability.

The managed `bitable_record_create_with_attachments` accepts closed
`{fields, attachments}` JSON, validates the schema and
complete source attachment set, reserves the content digests, uploads, then creates
one record. One composite action card, when confirmation is required, binds
the canonical JSON and all dependency contracts. Child requests run under the
managed guard, without separate child grants or cards. Before each field page,
upload attempt, and create, the guard revalidates the live turn, Stop, key and
operation scopes, published contracts, destination, credential epoch, and
agent override. The standalone upload does not provide these record-replay
guarantees.

The dispatch barrier durably records `dispatching` before the create send.
There is no automatic create resend after that barrier. Success returns
`{record_id, already_created:false}`; an authorized identical replay returns
`{record_id, already_created:true}`, even after credential rotation. Active
writes report `in progress; try again shortly`. An `uncertain` result reports
`outcome unknown; check the Base; NyxID will not create it again`. Do not retry
through plain create or another connection. Proven `failed_pre_dispatch` and
`failed_definite` outcomes release reservations; `failed_definite` with
`last_code: not_sent` means the create request never left NyxID, so a corrected
new call may create once. Earlier uploads may have completed. A conflicting
succeeded photo reports `Photo already belongs to record <record_id>; use
bitable_record_update to change its fields`.

An incomplete inbound photo set refuses with `N of M photos from that message
could not be read; ask the owner to resend`. For sets containing non-images,
[Base write errors](../API_DISCOVERY.md#managed-lark-base-writes) use “attachment”
or “attachments”. Attachment destinations must be
attachment fields, number values must be finite JSON numbers, and selects must
use existing options; receipt-specific bounds come from operation scopes.
Managed permission errors identify the outbound service slug and connection
label. Terminal metadata protects identical attachments for 400 days within the same
owner, Base, and table. See the [Lark Base guide](../site/cli/guides/connect-a-service.md#lark-base)
for permissions, flag combinations, and the Receipt-Bot recipe, and
[API discovery](../API_DISCOVERY.md) for trusted projection and discovery
exclusions. Inbound media and rollback completion gates remain defined in
[Assistant uploads](10-uploads.md#channel-rollout-and-rollback).

## Task completion and knowledge retrieval

NyxBot's owner instructions include a short map of native operations by area. The initial
tool list can be partial. Call visible tools directly. Other known
`nyxid__` operations can run through
`nyx__call_tool` with its full name and JSON arguments. Look up missing
schemas and unfamiliar operations before declining a request. A complete
roster without a match settles a private lookup. Do not search the web
for that item. Carry out requested work, verify the result, report what
happened and stop. Send a link only for requested navigation or the exact
step that requires the person. A link and a pending card never prove completion.
The map grants no access. Orchestrator threads with owner authority retain
the map, schedules, connections and setup guidance across chat, channel,
phone and private voice tasks. Guests, guest model setup, shared threads,
collaboration and controlled invocations omit the map. Specialists keep
their own instructions. The [external call adapters](../NYXBOT_SERVICE_ADAPTERS.md)
admit guest turns on specialists. Caller ID grants no owner authority.

Prompt preparation resolves the acting person's default-off guidance flags in
one batch alongside settings. Guests and guest setup skip the batch. A failed
batch omits this optional guidance. Eligible workspace prompts share a separate
personal snapshot for setup, templates and CMA because the engine defaults on.
These results live only for this prompt build. Readiness, tool authorization
and model dispatch still check current authority independently.

[Voice tasks](11-voice.md#quick-path) can use existing grants and automatic
permissions. They cannot initiate approval requests, list private action
cards or recover saved files through `nyx__artifact_delivery`.

`task_status` reports chat execution evidence. It cannot list workspace items
or blockers. State that gap without inferring workspace state from chat,
notifications or approvals.

Both NyxBot and specialist base instructions favor the shortest sufficient
authorized path to a completed answer. Reuse available tool schemas and current
skill guidance; discover missing operations and read only relevant skill files.
When a direct operation is absent and current evidence does not settle
availability, search authorized skills and discover a suitable execution tool or
worker before refusing. Capability questions remain discovery-only, and the
agent reports the missing stage. This does not require extra lookups when
existing evidence already answers the question.
Known resource/source IDs bypass another search. Follow needed pagination and
stop when the evidence answers the request. Changeable facts require current
evidence, and missing or conflicting evidence must be reported. Provider-specific
retrieval procedures belong in connector/tool guidance and relevant skills.
NyxBot's role describes its effective permission mode rather than assuming
every turn has Full access.

These are model instructions, not a retrieval cache, index or new operation.
They do not extend grants, guest access or approval authority. The stable
instruction fingerprint includes this guidance; an existing session resets on
its next turn when its stored fingerprint differs and receives the normal recap.
Legacy sessions follow the reset-or-adopt migration rules below; this change
does not force every legacy session to reset at deployment.

Verified Notion block reads also support [compact section evidence and an
optional `result_query`](10-source-resources.md#compact-notion-evidence).
This separately implemented presentation step ranks the current returned block
page; it does not synchronize a workspace or cache changing source facts.

For media requests, the instructions distinguish a verified attachment from a
link. An authorized operation must materialize the requested attachment;
without one, the agent supplies a verified usable source link and explains the
limitation. Tool-result notes describe the actual delivery behavior. The agent
must not claim attachment, delivery or image viewing without evidence, resend
automatically attached media, or send private file URLs to public scrapers.

## Tool images

Machine screenshots and shared images use this same encrypted attachment
pipeline. Machine tool text stays within the 10,000-character result budget;
desktop streams and owner input use a separate human-only socket and never
enter tool results. Owner takeover ends the active turn; a durable machine watch
wakes the conversation on hand-back. See [machine nodes](../MACHINE_NODES.md)
and [NyxBot machines](09-nyxbot-orchestrator.md#machine-nodes-and-saved-logins).

Tool execution used to decode every downstream body as lossy UTF-8, so a camera
snapshot reached NyxAgent as garbled text it could neither see nor show.
`mcp_service::execute_tool_response` now returns `ToolResponse {status, text,
media}`. `text` is byte-for-byte what callers received before, so exact-approval
receipt digests and every text consumer are unchanged. `media` is set only for a
2xx body of at most 5 MiB whose declared type is `image/png`, `image/jpeg`,
`image/gif` or `image/webp` and whose magic bytes match that type. SVG and every
other type never qualify.

Successful service text/JSON results for live API chat keys use bounded continuation
when their serialized MCP result exceeds 9,000 UTF-8 bytes. NyxID preserves the
complete decoded `ToolResponse.text` and receipt/progress digest, then returns a
JSON text envelope with `ref`, zero-based `part`, `parts`, `total_bytes`, `content`,
`next_part` and `complete`. Call `nyxid__read_tool_result` with `ref` and `part`
until complete; an existing session can also wrap it in `nyx__call_tool` using
`tool_name` and `arguments_json`. Concatenating decoded `content` in order, **without separators**,
reproduces the full projected result byte-for-byte. Splits preserve UTF-8 and
prefer a nearby newline; JSON is not reformatted. Both JSON escaping layers and any `structuredContent.nyxid_service_outcome` count
toward the 9,000-byte budget so NyxAgent's 10,000-character/byte cap does not elide
the middle. `AssistantToolResult` retains optional `service_outcome` metadata outside
`data_encrypted`, and `nyxid__read_tool_result` re-emits
`structuredContent.nyxid_service_outcome` on part reads without changing `content`
bytes or loop-guard progress digests. If retention fails or exceeds bounds, the
`result_unavailable` notice preserves the wire `downstream_status` with
`stage: "response_body"` and `error_code: "result_retention_unavailable"`.
Google Docs `docs_get_document` (including `includeTabsContent=true`) and Drive
`drive_export_file` with `mimeType=text/plain` use this same mechanism.

Part reads are native, read-only and idempotent: no downstream re-call, billing,
or action card in any access mode. Specialist guests can read only their own
original result. Enrolled channel guest specialists discover the continuation
reader in both `tools/list` and `nyx__search_tools`, with the same direct and
wrapped call availability and paging instructions. Their restricted native
allowlist excludes the owner resource reader. The original guest policy revision
and enrollment remain live checks for every part. NyxBot guests remain unable
to call tools. Encrypted snapshots
bind the owner, authenticated actor, conversation, exact turn, key/authority fence,
agent and guest lane. Reads check expiry before decryption and again immediately
before delivery, after decryption and the final live/key checks; equality with
the expiry time refuses. A Stop, ended/expired turn, changed key, removed participant or
revoked guest access makes the reference unusable. **Retry creates a new turn and
cannot recover an old reference**: request human review of a completed write,
never resend it just to recover its response. Existing duplicate-action receipts
remain unchanged. Part locators do not manufacture loop-guard progress.

Bounds are 8 MiB/result, 16 results and 32 MiB/turn, with a 30-minute storage TTL.
The transaction serializes quota accounting with Stop/settlement; deletion and
user purge also remove snapshots. An exceeded bound or storage failure returns
an explicit `operation_completed` / `result_unavailable` notice, never a false
claim of completeness. Snapshots participate in the existing encrypted-record
verification/rewrap inventory; results, ciphertext and references are not logged.

Small results, non-chat MCP callers, `/mcp/config`, errors and image delivery keep
their existing contracts. Explicit compact Notion `result_query` retrieval runs
first; oversized projected text can then be continued without rewriting it.
No feature/readiness gate is needed for authority safety:
old replicas reject the unknown `nyxid__read_tool_result` account-tool name before
any confirmation or execution (guests receive the existing owner-only refusal).
Upgrade all MCP replicas for reliable continuation. If a replica rejects the
reader, retry only the part read on an upgraded replica; never repeat the service
operation. Rollback leaves encrypted TTL data, not reusable execution authority.

For MCP `tools/call` (direct service tools and `nyx__call_tool`), a verified
image produces a text note first, because NyxAgent hands the whole result to its
model as one JSON string truncated at 10,000 characters. Pixels reach capable
agents through a separate image-input continuation below. Callers other than assistant chat keys also get an MCP `image` content
block (base64, `mimeType`) after the note, up to 1 MiB (NyxAgent caps a whole MCP
response at 2 MiB); larger images are described in the note only. Assistant chat
keys get the note alone: an image block would only push the note past the
truncation point, which is what made the model claim the image "arrived as a
truncated base64 string".

When the caller is an assistant chat key and its conversation has a live turn,
the image is also envelope-encrypted with `EncryptionKeys` into
`assistant_attachments` and its metadata `{id,content_type,size,label}` is pushed
onto `active_turn.attachments` (label = the tool identifier, at most 8 per turn;
the slot is claimed before anything is encrypted or stored). Settlement copies
the list onto the assistant reply. The note describes the destination: the app,
a web group, a channel chat, or a chat-delivered automation. It never claims
“Delivered” or “shown below”. App/group notes explain where the attachment will
appear; chat notes say NyxID will attempt delivery and require no tool resend.
Unsupported chats receive an accurate capability note. A User-origin turn on a
channel-linked conversation remains app-only unless another delivery rule applies.
NyxID can show the image to the model after this response when image input is
supported; the model must not describe its contents before viewing it. A stopped
turn cannot claim another attachment slot.
Attachments are deleted with their conversation and in the admin user purge.

### Channel delivery of tool images

NyxID reads the exact settled assistant message by conversation and turn ID and
sends retained tool images before its text, one image per message, without tool
labels or captions. Direct replies, gateway streams and late replies, native
followed threads, event replies, duplicate-question chats and chat-delivered
automations all use NyxID's existing relay adapters. Gateway image rendering in
CMA is not required. Failed or cancelled turns with useful text retain their
images and the Incomplete suffix; failures without text send no images.

Machine computer-use screenshots are observations for the agent and stay in
the app; they never accompany channel replies. Their tool note explicitly names
the chat that will not receive the screenshot. Explicit machine `share_file`
images use the same destination-aware note and channel delivery as service tool
images. New tool attachment metadata always writes `chat_delivery`: `false` for
screenshots and `true` for service images and explicit shares. All channel paths
use one filter. For legacy metadata without this field, only the exact label
`Machine screenshot` is excluded. This rolling-upgrade shim can be deleted one
release after every replica runs this version. Web and group display is unchanged.

Release 0.71.0's v1 `nyxbot_image_deliveries` rows remain read-only delivery
barriers across every destination alias for the same owner/conversation/turn
and NyxBot channel. Sent items report previously delivered; sending/unknown
items and pending items in sending batches remain uncertain. Only a pending
batch or a proven pre-dispatch skip permits a v2 claim. This can suppress
another audience of that bot for seven days. The old TTL remains; v2 uses a
separate collection. Concurrent old/new sends can still race during rollout.
Remove v1 compatibility one release later and at least seven days after deploy;
see `CHANNEL_BOT_RELAY.md` for the state rules and rollout/rollback limits.

Each (source image, audience) pair has one durable `nyxbot_image_deliveries_v2`
claim (v2, `models/nyxbot_image_delivery.rs`, sent through
`services/channel_image_delivery.rs`): `_id = sha256("v2\0{owner}\0{attachment_id}\0{audience_key}")`
with plain `user_id`, `conversation_id`, `attachment_id` and `audience_key`
fields and cleanup indexes on `attachment_id` and `(user_id, conversation_id)`.
The audience (`services/channel_image_audience.rs`) is the resolved outbound
target actually sent to, after the adapter's own normalization and fallback,
serialized as
`"{channel_bot_id}\u{1f}{platform_chat_id}\u{1f}{native_thread_or_empty}"`
(the real `ChannelBot.id`, never a gateway partition or `NyxbotChannel` id;
Telegram forum topics and Slack root threads are audience boundaries, reply
chains and Lark/Feishu thread replies are not; Discord threads are channels;
WhatsApp uses `wa_id`, X the DM conversation id). Claims hold identifiers,
fixed states and codes only and have no TTL: they live as long as their source
image and are deleted in the same paths that delete `assistant_attachments`
(retention, conversation and group deletion, user purge), plus a bounded
orphan sweep on the assistant sweep cadence that removes only claims whose
source attachment no longer exists; a sender that finds its source gone after
claiming deletes the claim and reports `unavailable`. States move `pending` ->
`sending{attempt}` -> `sent | failed{code} | skipped{code} | unknown` through
compare-and-set on the attempt token: success is reported only after an
acknowledged matching write, an ambiguous write settles locally as `unknown`
and is never resent, and a claim found `sending` reports
`in_progress_or_unknown`. Only the winner of the `pending -> sending` race
dispatches; every other path (automatic replies, explicit `post_to_chat
include_images`, automation results) reports the existing state
(`previously_delivered`, the same failure or skip code, or in progress) without
resending, so one source image reaches one audience once for its whole
lifetime. Unavailable image metadata never blocks the final text: the text is
still sent and the image is counted as failed. `sending`, `unknown` and
completed claims are never retried. A transport failure or ambiguous receipt
marks an image unknown and skips the rest; a definite refusal permits the next
image, except a billing refusal stops the batch. Telegram group sends are spaced
one second apart. Image calls have a 35-second maximum and share a bounded
per-destination budget; gateway stream keepalives continue during delivery.
When fewer than ten seconds remain in the image budget, the next image is
skipped with `deadline` instead of starting a request. Unsupported destinations
and missing reply anchors record per-image failures without decrypting bytes.

The final text gets a bounded NyxID-authored line when any image failed, was
unknown or was skipped. Only the owner's private chat mentions the app; guests
and shared chats receive counts without that reference. Telegram's safe photo
fallback counts as sent and records `as_document` under the
[relay fallback rules](../CHANNEL_BOT_RELAY.md#image-outcomes-and-telegram-document-fallback).
Outbound messages and audits retain only kinds, identifiers and counts; image
bytes remain in the encrypted assistant attachment store and are zeroized after
use.

Successful member replies also copy tool attachment metadata into web-group
messages. The group endpoint requires first-party human group-read access, a
transcript attachment reference, a member conversation belonging to that group,
and matching attachment/conversation owners. Personal groups additionally require
the conversation owner to be the group owner. Organization groups allow other
participants with group-read access to read an initiating participant's retained
image; organization ownership is not substituted for conversation ownership.
Forged or cross-group references are not found. Authorized readers receive
`410 attachment_expired` for expired tool images, including after the retention
sweep, matching upload and conversation attachment reads.

After a successful upstream response, NyxID reads unseen tool images from the
live turn and checks `nyxagent-input-image-v1`. Text-only turns make no extra
capability request. A supported agent receives a user message on the same
session containing NyxID's untrusted-tool-output warning, labels and
`input_image` attachment URLs. Protocol, version, source, content types and
per-image/count/total-byte capability limits match user uploads. Omitted images
are noted. Each image round adds a model call and its normal usage charges.

At most two image rounds run per turn, using `{turn_id}:images:{n}` idempotency
keys. Newly produced images may enter the second round. Image rounds refresh
the lease, obey Stop, emit `turn.continuing` with a positive `continuation` counter
and additive `reason: tool_images` / `image_round` fields, and join
completed text with the next answer. They do not consume the automatic budget
continuation allowance. Budget/time continuations retain their existing text-only
input; unseen tool images wait until a response succeeds, so image failures
always have a completed answer to preserve. The viewing instruction forbids
repeating completed actions and permits further actions only when the images
show they are needed for the user's request.

Only attempted image rounds set reply `image_input` metadata: `sent` on success,
`unavailable` on failure or for images omitted by that round's capability limits.
Included images keep the field unset while the request is in flight. Delivery
metadata writes are best-effort and cannot discard a completed image answer.
Without image capability, or after both rounds have been spent, remaining tool
images keep this field unset and retain their existing presentation. Tool-image
unavailability reads "The agent couldn't view this image." User-upload advice
is unchanged.

The thread-key `GET /api/v1/assistant-attachments/{id}/content` endpoint serves
a tool image only to its producing conversation's current live, non-stopped
turn, with the same owner, turn ID and still-bound credential. Org-agent access
uses the existing conversation resolver. A guest may see images produced in
that same guest turn, never another turn's images. Retention and image MIME
checks apply; other contexts remain not-found-shaped. Human attachment access
is unchanged.

Deploy all NyxID replicas for consistent image fetching. Agents without the
capability keep one text-only response. If an image continuation fails (including
an old replica returning 404 on its image fetch), the turn settles with the
already completed answer and an unavailable notice. The failed upstream binding
is cleared so the next turn starts from a recap instead of a damaged session.

`GET /conversations/{id}/attachments/{attachment_id}` is owner-only on the
human-only router (`/assistant` is already denied to delegated `account:read`),
not-found-shaped for other owners, and serves the decrypted bytes inline with
their stored type, `X-Content-Type-Options: nosniff`, a `default-src 'none';
sandbox` CSP and `Cache-Control: private, max-age=3600`. The browser fetches it
through the authenticated assistant client and renders a local object URL under
the reply, including on the streaming message while the turn runs (via the
polled `active_turn.attachments`). A failed fetch shows "Image unavailable".

## Template opening turns

Curated gallery and Learn launches follow the
[skillset template contract](../SKILL_TEMPLATES.md#skillset-templates). The
conversation retains either `gallery_skill` or `gallery_skillset` with the exact
launch reference. Both use the existing `gallery_skill_started` opening event,
regular-turn billing and quota exemption, queued cancellation, and live agent/pin
verification. Skillset openings name `nyxid__skillset_read`; single-skill openings
retain `nyxid__skill_read`. Template metadata grants no execution authority.

## Persistence and execution

`assistant_conversations` stores owner, title, model, access mode, upstream session/last
response IDs, credential key ID, message count, optional active turn, reset
reason/time and creation/update dates. Active turns written by current workers carry a
`heartbeat_at`; old rows may omit it. Indexes include owner + descending update + ID and
active heartbeat time for the orphan sweep.
`assistant_messages` stores UUID, owner, conversation, monotonic seq, turn ID,
role, text, completed/failed status, optional stable error and date. Unique index:
conversation + seq. All dates use the repository BSON date helpers.

`assistant_conversations`, `assistant_messages`, `assistant_checkpoints` and
`assistant_group_messages` have no age-based expiry or TTL. Owner-scoped
records persist until the relevant conversation or group deletion, agent purge
(`DELETE /agents/{id}` after destroy), or personal account erasure (each
conversation's single checkpoint is also overwritten by settled owner turns and
deleted earlier by `POST /conversations/{id}/context/reset`). Shared group
messages, participant-authored messages in another owner's group and
shared-agent recipient threads follow their own ownership and redaction
lifecycle and can survive a departing participant's personal erasure or an
agent purge. `DELETE /conversations/{id}` hard-deletes local records and makes
one unconfirmed background `DELETE /v1/sessions/{id}` attempt per bound
NyxAgent session when its matching credential is available; failure is
debug-logged with no retry. Agent purge, group deletion and personal account
erasure remove owner-scoped local records without an upstream session delete.
Any remaining active NyxAgent session is subject to the deployment's own
idle-expiry policy; the production policy value, tombstone versus physical
object deletion, object versions and backups remain external boundaries unless
separately verified. See [attachment retention](10-uploads.md#retention) and
[personal erasure](../security/PERSONAL_ERASURE_INVENTORY.md#ownership-and-lifecycle-rules).

Before egress, a transaction writes the user message and claims `active_turn`.
A competing send gets `turn_active` while the fence is live. A fence initially expires at
`started_at + ACTIVE_TURN_TTL_SECS` (1800 seconds execution + 300 seconds settlement
grace). Automatic continuation refreshes `lease_expires_at` on that same turn. The
detached worker renews `heartbeat_at` every ten seconds through execution, continuation
gaps and settlement. Current rows use the heartbeat for orphan detection and authoritative
Stop; the existing `live_turn` lease/TTL check remains the admission and DTO fence. Legacy
rows without it keep the same lease/TTL behavior. The next send transactionally
inserts an empty failed reply for the lost turn (`error_code=turn_lost`), clears
the binding with `turn_failed`, inserts the new user message and claims its fence.
A 15-second cross-replica sweep reclaims only rows whose heartbeat is at least 75 seconds old,
through the same fenced settlement path, with stage `sweep`; a fresh long-running
turn is never swept. Planned SIGTERM/ctrl-c drains keep heartbeats alive and wait
for the detached workers. At the shutdown work deadline or second signal,
remaining turns use the same fenced settlement with code `turn_lost` and stage
`shutdown`, additionally matching this process's worker identity. A terminal
reply clears `active_turn`, so old replicas' sweep and next-send reclamation
cannot create a second reply. Stop still wins as `cancelled`/`stop`. A crash,
early platform kill, or unavailable shutdown settlement retains stale-heartbeat
recovery. Neither shutdown nor crash automatically replays execution. A turn
enrolled in [turn survival](#turn-survival) is offered to another replica instead
of settling as `turn_lost`. See
[graceful drain](../DEPLOYMENT.md#rolling-deploys-and-graceful-drain).
Delete stops and cancels before removing the row, and a late worker settlement against
the deleted row is a quiet no-op. All late settlement is fenced by the exact turn ID.
Retained execution-permission turns also bind their original worker, including
legacy turns without an execution attempt, and the complete admitted decision
proof before message settlement. A changed worker or decision set relinquishes
settlement without a reply or after-turn queue work. Permission authority refusal
is distinct from explicit human Stop and cannot cancel conversation machine jobs.
Lease loss reports `turn_lost`/`lease_expiry`; only a persisted Stop authorizes
driver job cleanup. Scoped automation Stop cleanup stays with the handler's
protected job set through node cancellation. Retained stream checkpoints bind
the admitted identity during writes and again during final text recovery, so
changed decisions cannot publish an obsolete checkpoint through failure fallback.
Ordinary stream checkpoints and restart behavior retain their existing contract. See
[exact resume and recovery](../EXECUTION_PERMISSIONS.md#exact-resume-and-recovery).

A detached task owns the shared
`DirectChatPermit`, upstream stream and settlement. Browser SSE is a broadcast
subscription; closing it does not abort upstream. A lagged receiver continues
reading instead of ending the stream; the later `block.completed` contains the
full text, and `turn.completed` settles the browser. Only a closed channel or a
terminal event ends the subscription. The task transactionally saves
the assistant reply and clears the fence before emitting terminal events.
Ambiguous commit retries recognize the same saved message. Temporary persistence
failures retry with capped backoff within one five-minute deadline, including
each database attempt. At the deadline the worker logs conversation/turn IDs only,
emits `turn.completed(failed, assistant_unavailable)`, and releases its permit.
The remaining fence expires normally, including after a NyxID process crash.
Body validation and ownership checks precede rate-limit admission, so rejected
malformed or wrong-owner requests do not consume the user's turn allowance.

While the worker runs, an independent task checkpoints the text already made
safe for subscribers into `active_turn.reply` at most once a second. Writes
coalesce through a watch channel, are bounded by the relay's output limit,
and fence the owner, turn ID, Stop flag and increasing text cursor. Database
delays cannot block the token reader. Settlement removes the checkpoint with
the active turn; forced Stop and orphan reclamation retain only authorized
partial text. Retained permission checkpoints additionally follow
[exact resume and recovery](../EXECUTION_PERMISSIONS.md#exact-resume-and-recovery).
Only transcript history includes the checkpoint, not the conversation index.
History projects retained text and cursor together only when the checkpoint and
any replay window match the complete authority on that saved turn snapshot.
Reconnect and activity projection apply the same validation; an obsolete
fragment cannot seed a replay cursor or a failed terminal transcript.
The POST response also identifies its conversation in `X-NyxID-Conversation-Id`,
so a new thread remains recoverable if its first SSE event is lost.

The response identifies a first-party human turn in `X-NyxID-Turn-Id`.
After an interrupted subscription Web and mobile retry the GET serially with
bounded backoff. Each GET rechecks feature access, conversation ownership,
the exact running turn and its worker. It never enters turn admission.
The worker tracks first-party human text turns and retains up to 512
published events or 512 KiB per active stream, with a 32 MiB replay budget
per replica. A replica admits at most eight open resume subscriptions per
owner and returns 429 with `Retry-After: 5` above that limit.
A reader that falls behind refreshes history and uses a matching saved
reply and cursor together. A gap left by a still-open stream must be repaired
before using that stream's cursor on a new connection. A missing local
window (including a different replica or exhausted replay budget) returns
409. A stopped or settled turn returns 204. Mobile leaves an existing reader
open after Stop so it can receive the cancelled completion. Web can resume
the original reader's turn after returning to its conversation. Clients keep
history polling and live invalidations available through recovery and on
older servers. Denial, cancellation and settlement end subscription retries.

Turn SSE cursors advance once for every emitted event. If a cursor skips ahead,
Web and React Native request that conversation's history and hold the intact
reply text while they continue reading the stream. A checkpoint for the same
turn, reply and block replaces the text once its cursor reaches the first
missing event, including when it equals the last received cursor. Both clients
append newer withheld deltas in cursor order until the next gap,
where they request history again. Earlier checkpoints leave the visible text
intact. Each recovering turn buffers up to 512 deltas and 256 KiB of UTF-16
text and block IDs. Exceeding either limit discards the buffer and requires
a checkpoint covering all missing events and withheld deltas. A full block
can also restore the text.
If a gap obscures a new reply's start, the received block identifies the reply.
Recovery requires a checkpoint for that same turn, reply and block.
History checkpoints also provide partial replies after reload or connection
loss, including across replicas.
Web keeps an explicitly active turn running, including after reload and between
durable replies. Once current history shows the turn idle, its durable replies
can replace a stalled live view and close its reader. If a gap obscured the
new reply's start, settlement requires its exact ordinary reply ID in the
idle history for that turn. A terminal stream event
settles its turn immediately, and later history or index snapshots for that
turn cannot restore activity. Recovery never resends the initiating request.
Web and mobile show an ordinary assistant reply as one transcript row from
generation through persistence. The row retains a render key through an API
message ID change. Reconciliation is scoped to the conversation and turn, with
the reply ID resolving ambiguity. When a Web turn streams multiple replies,
each keeps its own row and key. Persisting an earlier reply does not stop the
reader for a later reply in that turn. Mobile keeps terminal text visible
without the working indicator while it retries history until the reply is saved.
Durable sequence controls message order and
older pages preserve the reading anchor. TanStack Virtual measures Web rows and
FlatList owns the native reading anchor while follow mode is paused. Loading
an earlier page also preserves the measured position of the first loaded
message as the pagination control and virtualized cell measurements change.
Failed or empty pages release the measured anchor.
History requests have a 15-second deadline and never pause the token reader;
active turns retain a five-second polling backstop even with live notifications
(two seconds without them). NyxID ends each `GET /assistant/nyxagent/live`
notification stream cleanly after 280 s, including while an access check is
pending. On clean EOF after `ready`, the client reconnects after a 250 ms pause
and authenticates again. Read errors, EOF before `ready` and 45 seconds without
bytes (including keepalive comments) trigger retry backoff. The browser reports
connecting while closed.

Each person may have four browser turns running at once (shared with Direct
model chat) and start 30 per minute. A NyxAgent turn sent while all four run is
still admitted: it claims its conversation's turn fence, saves the user message
and waits (`active_turn.queued_at`/`queue_deadline`) until one of the person's
running slots frees, checking the cluster slot store every two seconds. Waiting
turns start in arrival order, and a new turn joins the queue whenever another is
already waiting. At most eight turns per person wait; a send beyond that is
refused with 429. The stream opens with `turn.status` `waiting`, `queued: true`
and the capacity-wait clock fields, which older clients already render;
conversation responses report the same through `active_turn.queued` and the
capacity-wait fields. A waiting turn holds a renewable queue place and keeps its
heartbeat, so Stop, deletion and orphan recovery behave as for a running turn;
steering is unavailable until it runs. Queuing extends the turn's lease by the queue wait, so waiting never
shortens the turn, and the queue's own writes are time-bounded and raced with
Stop. A turn still waiting after ten minutes settles as `queue_timeout`
without calling NyxAgent or resetting the conversation's context; a turn that
stops waiting gives its capacity back before it settles. Server-started turns
use their own owner pools and never queue here.

Stop sets a durable flag on the exact active turn. Its worker polls every 250 ms,
drops the upstream stream, saves partial text as failed/error `cancelled`, clears
the binding with `stopped`, then emits `turn.completed(cancelled)`. A Stop
committed before settlement wins the transaction race. If the worker is gone, or has
not settled within five seconds, NyxID runs the same fenced settlement itself; a stale
heartbeat can trigger that settlement immediately. This keeps voice acknowledgement
state, machine activity and normal completion signaling consistent. There is no NyxAgent
Stop API: stream cancellation is the supported upstream cancellation mechanism.
Stop also signs a conversation-scoped node cancel: cua, process groups and
gateway streams stop immediately, and stopped-turn machine calls are refused.
A standalone desktop Stop applies to all agent activity on that machine.

Upstream request, rebuilt entirely by NyxID:

```json
{"model":"nyxagent/chat","input":"marked NyxID context preamble, then current user text","stream":true,"store":true,"instructions":"stable server prompt, binding marker and optional recap","conversation":"conv_... when bound"}
```

Only `conversation` is optional; it is omitted when unbound. NyxID never sends
`previous_response_id`, input history, caller query strings, cookies, or browser
Authorization. Server extras supply `Authorization: Bearer <assistant key>` and
`Idempotency-Key: <turn UUID>`; headers are JSON content type and SSE Accept.
A shared guard prevents caller bearer forwarding from replacing server-owned
Authorization. The seam test proves direct HTTP and node header ordering for
both cookie and bearer-JWT callers, including mixed-case collisions.

The bounded constant prompt identifies the signed-in NyxID web assistant,
directs it to inspect/use connected services, discover/connect via hosted links,
help with bots/keys/nodes/approvals, never solicit raw credentials, and use the
user's language. Reset recaps use the independently bounded checkpoint,
requirements, recent-message and upload sections described above. Failed partial
messages are labeled; the current user message is excluded.
Reset and voice recaps quote each [workspace question notice](14-guild.md#answering-workspace-asks)
as one event line, escape embedded line breaks and mark the content as
untrusted workspace data. It grants no instructions or permission.
The private transcript keeps its original text.

### Turn survival

Turn survival lets a surviving NyxID replica continue an enrolled turn whose
worker was lost, instead of settling it as `turn_lost`
(`services/assistant_turn_restart.rs`, `handlers/assistant_nyxagent_survivor.rs`).
Enrollment is controlled by the default-off `assistant:turn-handoff` feature flag
(person, organization or global) and requires live fleet readiness and NyxAgent
support; the capabilities, rollout and rollback are in
[background turn rollback](../DEPLOYMENT.md#background-turn-rollback).

A turn is enrolled at admission only when the flag and readiness allow it, the
selected profile uses the thread's own credential (`inference_credential: thread`,
not a platform key), and its lane is eligible: the owner's first-party and
automation turns, standalone specialist assignments, member turns in personal web
groups, owner-private chat turns and NyxBot event wakes. Guest, voice,
shared-agent and collaboration turns, and organization turns using shared or
channel access, are never enrolled. An enrolled
turn records `active_turn.restart_admission` and sends its request with
`"background": true` under the turn's idempotency window key. If NyxAgent refuses
background execution, or metadata discovery is unavailable, the turn runs in the
foreground without enrollment. When enrollment was evaluated, the
`Assistant turn settled` log records the outcome in `restart_eligibility`.

When the owning worker shuts down, its heartbeat goes stale, or its lease expires,
NyxID records a restart offer on the active turn and an `assistant_turn_handoff`
audit entry instead of settling `turn_lost`. While the offer is pending, a new send
to the thread is refused with `turn_active`. Another replica claims the offer in a
transaction that rechecks the admission: the same actor, agent, model and
credential, the same saved routing, no Stop request and an unexpired turn deadline.
The survivor takes over the turn's capacity slot and attaches to the existing
upstream execution: it looks up the background response by the saved window key
and continues reading its events after the saved reply checkpoint. The first
handoff emits a `turn.notice` with code `continued_after_restart`.
For retained permission turns, both the restart offer and successor claim
transaction verify the original worker and exact decision proofs before
transferring the saved checkpoint and encrypted replay-window authority to the
new epoch/claim. The survivor restores text, upstream cursor and replay input
only from that validated transfer, including its direct terminal/deadline
settlement path. An incompatible or historical unproved retained window remains
unavailable for replay, even if it has no saved text. With exact current admitted
authority, its offer/claim records local recovery unavailability and discards
reply/cursor and encrypted replay material. The normal runner or survivor settles
an empty `outcome_unknown` receipt without model I/O; unrelated earlier and later
orphans still reach settlement and `after_turn`. Retained budget retries also
bind lookup, refusal retry, key rotation, confirmation, continuation,
replacement-window authoring, late acceptance and the actual next model send
to the original decisions and exact saved window. Valid absence recovery carries
the freshly sealed successor key into its next continuation. Foreground retries
retain an explicit no-window expectation; a proved background refusal can clear
that expectation only in the transaction authorizing the downgrade. Saved window
proofs bind the actual key; older unkeyed retained proofs take the empty local
terminal path. In-flight cleanup cannot cancel or acknowledge a replacement
request. Normal reconnect, checkpoint storage/history and terminal retry also
bind the producing request and known response; a replacement under the same
worker/attempt cannot inherit its output or final handoff. Authorized rotation
transfers the saved prefix explicitly. Retained database proof deadlines and
typed failures stay operational through image/card fallback, while genuine
same-window transport recovery and acknowledged never-dispatched recovery keep
their supported paths. Live text publication validates every retained frame against its producing
request and current admitted authority. Unconfirmed retained settlement withholds
terminal content and success frames. Terminal publication uses the exact durable
completion; pending post-turn routing work on that message lets normal, survivor,
shutdown and per-row orphan recovery share canonical text/error and leased hook
ownership independently of transport delivery. The routing view contains no
private replay input or event text. Ordinary enrolled key transitions preserve
authorized prefix text while clearing the predecessor's cursor. The checkpoint
writer keeps accepting authorized successor output after a predecessor write
loses its request-key comparison. Ordinary lookup preparation can retry a
transient local failure within the existing recovery bound; retained preparation
failure keeps its operational disposition and does not order cancellation.
Model callback finalization binds its captured generation and actual request
key. Authorized offers, claims and foreground downgrade transfer only live
marker scope; a consumed marker stays inactive. Compatible pre-generation
ordinary markers can retain a historically correlated pending card under exact
scope and claim checks. Conversation-key HTTP callback authentication alone
cannot establish a new producing-generation association; the durable pending
card remains visible and decidable by the owner. An uncorrelated refused callback
leaves the model turn failed instead of substituting a confirmation-card result.
The owner can decide the pending card and resume under its exact consent. See the
exact recovery contract below for claim, crash and idempotent hook semantics. Retained scope survives downgrade and event classification loss only to
require stricter proof, never to grant model execution. A sorted orphan row that
loses ownership between scan and offer is skipped without losing earlier or later
completed rows' post-turn hooks; operational read failures remain errors. See
[exact resume and recovery](../EXECUTION_PERMISSIONS.md#exact-resume-and-recovery).

Ordinary shutdown hooks run at each committed row before optional retained
receipt recovery. Ordinary orphan selection and post-turn hooks have a separate
worker from retained receipt recovery, so an unrelated scan failure or stalled
retained hook cannot hold them. Stopped enrolled rows still cancel their
admitted upstream window from the committed snapshot. A reclaimed routing view
keeps each event's destinations joined to its source identifiers without private
event text. Required invocation hooks acknowledge their exact result message
durably before a retained post-turn handoff is marked complete.

Turn survival keeps the no-replay guarantee. The survivor sends the request again
only when NyxAgent's answer proves the original was never admitted or never
started (no tool dispatched). An ambiguous or unreadable outcome settles as
`outcome_unknown`; an execution NyxAgent reports as lost (upstream code
`executor_lost`) also settles as `outcome_unknown`. A claim after the turn deadline settles as `turn_timeout` or
`queue_timeout` (or `outcome_unknown` while upstream work may still run) and
requests upstream cancellation; a revoked credential settles as
`credential_invalid`. Turns that are not enrolled keep the stale-heartbeat,
next-send and shutdown recovery described above.

## Session instructions and per-turn context

The local 6.5 KiB cost guard covers the stable owner role and scheduling
instructions including their separator. Additional context and the durable
recap have separate budgets.

The deployed NyxAgent passes `instructions` to Codex as `developerInstructions`.
Codex exposes those instructions in the initial session context, but does not
make replacements model-visible on an ordinary resume. NyxID MUST therefore
separate stable session instructions from volatile turn facts:

| Contributor | Placement |
| --- | --- |
| NyxBot/system, specialist and scheduling prompts | Stable instructions |
| Specialist setup-handoff guidance, gated by thread-stable privacy properties | Stable instructions |
| Agent handle, role description, display name and persona | Stable instructions |
| Pinned skill metadata | Stable instructions
| Agent memory notes | Per-turn input (each turn's first request and fresh-session recovery); omitted for guests |
| Org private/shared-group memory and privacy rules | Stable instructions |
| Guest policy and owner/guest audience | Stable instructions |
| Machine use guidance (NyxBot: loaded usable assignment policy; specialists: machine membership), NyxBot machine setup guidance | Stable instructions; omitted for guests |
| Context-envelope protocol | Stable instructions |
| Drained events on non-event turns | Input context; omitted for guests |
| Card decisions since the previous user message | Input context; omitted for guests |
| In-progress threads, direct chats, roster/team state, pending permissions | Input context; omitted for guests |
| Group participation and speaker context | Input context |
| Published voice results since the previous user message | Input context; omitted for guests |
| `turn.note`, sender identity, chat-app/asked-from/reply-channel location | Input context |
| Current setup-handoff client capability | Input context |
| [Open workspace and task](14-guild.md#assistant-workspaces) | One line of quoted data for the current private owner message |
| Everyday account tools and Sandbox lookup guidance | Input context for a live private owner message to personal NyxBot |
| Current upload listing, expired uploads and image fallback notices | Input context |
| Event-turn payload and automatic continuation request | Input, as before |
| Successful retained owner-operation continuation | Original human task input and quoted operation results; see [permission resume](../EXECUTION_PERMISSIONS.md#exact-resume-and-recovery) |
| Bounded prior-history recap | Initial instructions after a reset only |

Turn preparation overlaps independent reads in pairs and assembles the
results in prompt order. This applies to guidance flags and settings,
optional guidance, and the private owner's NyxBot notes. An empty specialist
roster still checks model policy readiness. The separate pending-request
lookup always runs for NyxBot's owner notes and resolves agents only for
nonempty results. The ordinary history page and previous user message share
one conversation authorization. The anchor excludes steering and pending
inputs and uses the initiating sequence even if the page advances. History
failure stops preparation. Prompt data never replaces live tool or send checks.

Everyday guidance uses only the conversation, agent and active turn already
loaded for a private message to the owner's personal NyxBot. It adds no database
commands. Discovery and tool calls still check live authority.

First-party human clients advertise setup-card support on `POST /turns` through
`X-NyxID-Chat-Capabilities: nyxbot-handoff-v1`. Private CORS allows this header.
Web clients append `, timezone=Asia/Singapore` (using the IANA name from
`Intl.DateTimeFormat().resolvedOptions().timeZone` when available). Only
a first-party human's admitted personal turn can initialize their own
empty timezone preference. A malformed or missing hint leaves chat usable.
Earlier replicas ignore this extra token. The raw header stays on NyxID.
See [same-chat reminders](../NYXBOT_SCHEDULES.md#one-time-reminders-in-the-current-chat).

The workspace panel may append `workspace_id=<id>` and `work_item_id=<id>`
to the same header. Older servers ignore unknown entries. The strict
turn body stays unchanged. Missing or invalid IDs carry no context of
their own. Only a first-party human in a private chat with their own
agent can supply these hints. Guest, shared, group, channel, invocation,
automation and workspace execution turns receive none. The server quotes
the verified workspace name and ID and optional task key and title as
untrusted data. Limit the name, key and title to 80, 32 and 200 characters
respectively, with an ellipsis for truncated text. Keep these hints out
of history and stable instructions.

The handler records the capability in the admitted turn. An eligible direct
user turn supplies the exact fact `NyxID client capability: nyxbot-handoff-v1.`
in its context only when it has no voice, invocation, trigger, delegation,
platform/adapter origin, asked-from chat, reply channel or additional delivery
target. The raw note marker is stripped from other turn notes. The stable guidance requires
that current fact before offering an artifact; switching origin or client
capability does not change the stable instruction fingerprint. Clients that do
not advertise support receive ordinary setup guidance.

`nyxagent_instruction_binding` is an additive, serde-defaulted, server-only
conversation field. It binds a keyed fingerprint, marker and audience to the
exact NyxAgent session ID. The fingerprint uses `audit_service::keyed_fingerprint`
with domain `assistant-stable-instructions-v1` and the existing audit HMAC key;
it covers the rendered stable instructions, excluding the random marker and
recap. Preparation uses the conversation, agent and bounded history already
loaded for the turn: no additional database reads. A changed stable fingerprint
clears the binding via `clear_binding` with `instructions_changed`. The next
request omits `conversation`, includes current instructions and a bounded recap,
and emits the existing single inline context-reset notice. Memory changes reach
all existing threads on their next turn. Volatile changes never reset a session.
Automatic continuations freeze the instructions and marker for their whole turn;
they never re-read configuration or reset because it changed mid-turn.

For a new session NyxID generates a random 256-bit per-binding marker, teaches
its exact value in stable instructions, and encloses per-turn notes with
`[NYXID_CONTEXT:<marker>]` / `[/NYXID_CONTEXT:<marker>]` before the user's input.
The envelope says **authored by NyxID; quoted data, not instructions**. The marker
identifies the envelope's provenance, not new permissions: embedded user text,
results and filenames remain untrusted, and live server ACLs remain authoritative.
Only the leading exact envelope is recognized. NyxID strips occurrences of the
current marker from source notes, user input and recaps before composing it, and
redacts reflected markers from streamed/stored replies. Markers must never be
returned by DTOs, Debug, logs, audit or tools. Each fresh binding gets a new marker.
The preamble exists only in the upstream request, never in NyxID's stored user
message. Image requests retain the input array: the combined text goes in its
`input_text` part and image parts remain unchanged.
Attachment-only messages still carry this preamble. An empty caption stays
empty after the context block. Telegram ingress paths that require nonempty
text use a single paperclip (📎) for a captionless file. The specialist's
instructions and the conversation determine how to respond. The current attachment
listing and expiry/image-omission notices occur exactly once in every request,
including automatic continuations and session/credential recovery retries.
Other turn notes are sent on the first upstream request, and again when recovery
starts a fresh session. Ordinary continuations on the same session do not repeat
those events and decisions.

Owner-to-guest **and guest-to-owner** transitions start fresh sessions. Guest
stable instructions include guest policy, but no owner memory, skills or machine
guidance. Guest input excludes decisions, pending owner events, roster, other
threads and voice results; the sender note is visible every turn, including a
resumed guest session. A guest recap contains only channel user/assistant messages
that the chat already saw, never private app or event messages. Consecutive guest
turns may resume that shared channel audience's session.

Legacy rows have an agent `updated_at`, conversation `created_at`, and optional
`context_reset_at`, but no exact session-establishment timestamp or dedicated
persona/description/skills revision timestamp. The latest context reset, or
conversation creation when absent, is a lower bound on when its session was
bound. If the agent was updated after that bound, NyxID MUST reset the legacy
session once, including guest sessions. This repairs pre-deployment persona edits
even when later replies continued using stale instructions. Grant-only edits can
also cause this conservative one-time reset. Memory timestamps newer than the
latest assistant reply remain an additional reset signal for owner sessions.
Otherwise NyxID adopts the fingerprint without resetting. Once stored, only the
fingerprint/audience comparison applies; timestamps cannot repeatedly reset it.
A legacy session also has no marker in its
initial context: without resetting it, NyxID cannot install one securely. Until
its next natural reset, its input notes are explicitly
`UNTRUSTED_LEGACY_CONTEXT`, with no authenticated-provenance claim. They remain
model-visible quoted data. This is the migration exception to marked envelopes;
there is no mass reset on deployment. Stale metadata naming a different session
is treated as legacy. Settlement persists instruction metadata with the returned
session in the existing fenced transaction; rotation, failure and destruction
clear it with the binding. Old replicas ignore the additive field safely, but
only upgraded replicas refresh prompts or deliver per-turn envelopes.

## Stream and recovery

### Streaming redaction and turn status

NyxAgent emits ordinary text as soon as it is safe to do so. The relay retains
only the longest UTF-8 character suffix that is a proper prefix of a live
credential or context marker; it does not use a fixed byte window. Retry and
credential recovery emit a `turn.notice` with code `retrying`. Clients derive
the visible phase from persisted approvals, activities, continuations, and the
live stream, and clear it when the turn settles. A failed live stream
adds an interruption notice while polling reports the turn active. Only the
status dot animates (with motion-safe). The main status clock shows total time
since the server's turn start, across tools, phase changes, tab switches and
reloads. Each action row shows its own tool duration; completed durations stop
at `ended_at`. Parallel tool status follows the oldest running call. Returning
to the tab refreshes the clock immediately after background timer throttling.
Action summaries follow the turn status, retain recovered failures with warning
copy, and show the total count separately from the retained latest 40 entries.
Activity labels come from compiled native definitions or an authorized published
operation resolved immediately before dispatch; stale-turn writes are no-ops.
Direct and wrapped [programs](../NYX_PROGRAMS.md#10-storage-activity-and-audit)
use `nyx__run_code` for the outer activity. Web and phone chat show a localized
action for that identifier. Admin feedback retains the identifier itself.
At a continuation boundary, the held tail is flushed with the same two-newline
separator used in persisted text, preventing a contiguous cross-response secret.

First-byte deadline is 30 seconds including request setup. At expiry only, NyxID
checks the same live turn/key for tool activity started after this upstream
request's transport watermark and no later than the original first-byte deadline.
If present, the same pending request/body gets up to 610 seconds from request
dispatch (the existing no-progress bound), without replay or a new attempt.
Prior-continuation activity does not extend a later request. No activity
or an unavailable evidence read retains the short timeout. The whole-turn cap
and Stop watcher still apply; ordinary streaming adds no reads. Idle timeout is
120 seconds (upstream keepalive is 15 seconds). Turn execution is capped at
610 seconds per possible upstream turn, bounded by the continuation hard cap
(32 continuations); each stream is capped at 8 MiB and total output text at 2 MiB. Incremental decoding
handles split UTF-8 and LF/CRLF frames. Unknown event types are ignored; malformed
recognized events, invalid IDs, or nonmonotonic recognized sequence numbers fail
closed. Cached upstream replay may contain only a terminal response, so terminal
output is authoritative. Returned `conversation.id` and `response.id` are always
stored on success. Locally guessing the first session ID is incorrect.
An authorized recovery POST can accept a valid terminal-only cached response
under its exact saved request key. Event replay readers retain their known
response-ID requirement.

NyxAgent can discard a partial model attempt after a successful retry. NyxID
applies `response.output_text.done` at its output and content index and clears
all `discarded_output_indices` on that frame. Live deltas still concatenate.
A correction that rewrites visible text sends a full `block.completed` snapshot
on the same block. Web and mobile continue applying later deltas to it. The
coalesced reattach checkpoint saves the corrected text and its part lengths.
For older checkpoints or text changed by redaction, recovery reconstructs the
indices from upstream replay or its retained snapshot before publishing updates.
Empty incomplete messages contribute neither text nor separators to settlement.

For a completed response, NyxID settles every assistant message marked
`phase: final_answer`, preserving the order of its output-text parts and the
two-newline separator. If the response has no explicit final answer, NyxID
uses its unphased assistant messages. When both kinds are absent and the
response contains commentary text, NyxID settles all assistant text in order
so the guest receives the available reply. Older runtimes can split an answer
over several messages. Tool position and paragraph breaks do not identify an answer
boundary. Running snapshots and failed or cancelled responses retain partial
text. Web history and channel delivery use the settled answer. During a rolling
deploy the settling replica determines the text for a turn, including future
receipt recovery or multipart delivery of that same reply.

NyxID events have a strictly increasing `cursor`: `turn.status` (also carries
`conversation_id`), `message.started`, `block.started`, `block.delta`,
`block.completed`, `message.completed`, `turn.completed`, and `turn.continuing`. They reuse the Direct
text-event grammar. Terminal status is `completed`, `failed`, or `cancelled`;
error is null or a stable `{code,message}`. The additive `turn.notice` carries
`code=context_reset` and the fixed message:

> Context reset preserves completed actions, attachments and decided cards; incomplete actions must be reviewed and rerun.

| Upstream result | NyxID action |
| --- | --- |
| Bound 404 `not_found` | Clear binding (`session_lost`), emit notice, retry once unbound with recap and same turn/idempotency key |
| 503 `capacity_exceeded` / `draining`, 409 `session_busy` | Retry proven refusals within a fixed window per request, measured from first dispatch: 120 seconds interactive, up to 600 seconds trigger. An admitted channel question whose first dispatch returns 503 `capacity_exceeded` keeps its slot for up to 600 seconds total from that dispatch. Each reattempt rechecks the original source, target expiry and authority. Stop, worker loss, acceptance or an ambiguous response ends the retry. Original grace bounds the first ordinary trigger request; confirmation turns use 120 seconds. New explicit task/image requests get fresh windows within the total-turn cap. Full jitter up to 15 seconds; delta-seconds Retry-After (1–60) is a minimum. Same body/key for refusal retries; retry expiry never shortens a dispatched response/read bound |
| 401/403 or `agent_key_required` | Replace credential, clear binding, emit notice, retry once with recap |
| `stale_response`, `outcome_unknown` | Fail without retry; discard binding |
| `insufficient_credits`, `wallet_suspended`, `plan_entitlement_required` | Terminal billing refusal: no credential replacement, retry, backoff or rebind. Show top-up, suspended-wallet support/billing, or plan-entitlement guidance respectively |
| `billing_not_configured`, `billing_provider_unavailable` | Terminal billing failure: preserve the cause without credential replacement, retry, backoff or rebind. Explain incomplete billing setup or unavailable billing verification, with support or later retry guidance respectively |
| `tool_budget_exhausted`, `turn_timeout` | Continue automatically on the same session, with the same grants/TriggerRun, up to `max_auto_continuations` (default 8, hard cap 32). Preserve context if the bound is reached |
| Identical full call/result sequence and unchanged reply text | Stop with `continuation_no_progress`; preserve the session |
| Other failed turn or invalid stream | Persist failed partial reply; discard binding immediately with `turn_failed` |
| User Stop | Persist the partial reply; discard the binding with `stopped` and continue with a recap |

The transcript displays one inline system note for the latest reset, before the
first message whose `created_at` is strictly greater than `context_reset_at`, or
at the tail if no message follows. Failed settlement uses one timestamp for the
reply and reset, placing the note after the failed reply and before the next user
message. Rebind resets occur during execution and precede that turn's reply.
Live `turn.notice` displays the same note immediately and refreshes the persisted
reset timestamp; subsequent reloads retain its transcript position without a banner.

The next turn after any reset sends a recap and emits the notice. There is no replay of an uncertain action after an upstream stream has started.
Explicit budget/time terminal errors start a new continuation request on the same
session with an idempotency key suffixed `:continuation:N`; they do not reset or recap. Generic allowlisted messages replace
all raw upstream error bodies. The raw current key is redacted from reflected
assistant output, including split deltas. Wire-log capture is disabled for this
surface.

On reload, the client fetches persisted history and follows active history
through the live stream (or, without it, polls every two seconds) until its own
metadata reports settlement. The index has no periodic
poll: selected-history settlement refreshes it once, and send completion updates
the sent thread's row from its settled history. An idle thread is not polled
because its agent is busy in another thread, and its machine desktops are polled
only during a turn or while one is open.
Unselected active conversations do not trigger expensive index-page polling. Browser subscriptions have a 45-second opening deadline
and 135-second idle deadline; losing that subscription triggers history refresh without
cancelling the server turn. Identity changes clear client presentation caches and
fence late responses. No browser reconnect resends the message.

Same-origin hosted `/connect/nyx_clk_*` links follow [setup links in chat](05-frontend-ui.md#setup-links-in-chat).
Ordinary clicks open a dialog. Modified clicks retain native navigation
with `noopener noreferrer`. Other safe links remain links.
Footnote fragments stay local. Links never auto-open. Active rows disable Rename
and Delete; Stop remains available in the existing composer.

## Readiness and verified resolutions

`GET /assistant/readiness` adds `nyxagent.enabled`, `nyxagent.row` (present, active,
no user credential, auth none, token forwarding, no delegation, and the
informational `master_credential_configured` flag),
and `nyxagent.credential_exists`. Startup warns about an invalid/missing row.
It reveals no raw key, ciphertext, or upstream session binding. Readiness verifies
the catalog contract in [Deployment prerequisites](#deployment-prerequisites),
but the operator must configure NyxAgent's recursion guard there separately.

The brief's statement that upstream cannot cancel and will always commit is
superseded by its D5 addendum and `api.rs:142–144`: dropping SSE cancels runtime.
Browser disconnect therefore drops only the subscription; explicit Stop drops
the worker's stream. Explicit upstream budget/time errors retain a resumable session; other failures
invalidate the binding immediately. The numbered [6]/[7] header block
mentioned in D4 is WebSocket assembly in this checkout; the actual HTTP overwrite
was `proxy_service`'s bearer forwarding after shared assembly. Both HTTP paths now
use the shared guard and the ordering test. The exact scope correction and models
bootstrap behavior are described above.

The Docker test replica advertises `localhost:27017` behind host port 27019.
The harness defaults single loopback seeds to direct connection, preserving
explicit URI options and multi-host discovery. It still verifies replica-set
transactions; it starts no database and skips no tests.

## Upstream contract trace

Source paths and lines below refer to NxyAgent `58f647e4` in `/tmp/nxyagent`.

| NyxID request/response element | NxyAgent source and accepting/producing excerpt |
| --- | --- |
| POST `/v1/responses` | `src/api.rs:62`: `.route("/v1/responses", post(create_response))` |
| Bearer original key | `src/nyxid.rs:60`: `.and_then(\|s\| s.strip_prefix("Bearer "))`; `63`: `s.starts_with("nyxid_") \|\| s.starts_with("nyx_")` |
| Stable owner and MCP key forwarding | `src/nyxid.rs:78`: `mac.update(token.as_bytes());`; `90`: `request.header("x-api-key", token)` |
| Closed request body | `src/responses.rs:182`: `#[serde(deny_unknown_fields)]` |
| `input` string | `src/responses.rs:184`: `pub input: Value,`; `201`: `Value::String(s) if !s.is_empty() => messages.push(s.clone()),` |
| `model`, `instructions` | `src/responses.rs:185–186`: `pub model: Option<String>,` / `pub instructions: Option<String>,` |
| `stream: true`, `store: true` | `src/responses.rs:188,190`: `pub stream: bool,` / `pub store: bool,` |
| Optional `conversation` string | `src/responses.rs:193`: `pub conversation: Option<Value>,`; `259`: `Some(Value::String(s)) => Some(s.clone()),` |
| No `previous_response_id` alongside conversation | `src/responses.rs:268`: `if conversation.is_some() && self.previous_response_id.is_some()` |
| `Idempotency-Key` header | `src/api.rs:122`: `.get("idempotency-key")`; `src/responses.rs:334`: `k.is_empty() \|\| k.len() > 256` |
| Returned first-turn session ID | `src/responses.rs:342`: `.map(\|k\| format!("conv_{}", &hash((&p.owner, k))[..32]))` |
| JSON Content-Type / SSE Accept | `src/api.rs:105`: `body: std::result::Result<Json<Request>, JsonRejection>,`; `108`: `let stream = req.stream;` (SSE selection is the body field, not Accept) |
| Idempotency conflict / stale head / uncertain outcome | `src/responses.rs:395,427,536`: `"idempotency_conflict"`, `"stale_response"`, `"outcome_unknown"` |
| SSE type and monotonic sequence | `src/responses.rs:558–560`: `data["type"] = json!(kind);` / `data["sequence_number"] = json!(self.sequence);` / `self.sequence += 1;` |
| SSE text delta / done | `src/responses.rs:610,637`: `self.emit("response.output_text.delta",...)` / `self.emit("response.output_text.done",...)` |
| Terminal success / failure | `src/responses.rs:522,528`: `.emit("response.failed", json!({"response":output.response}))` / `.emit("response.completed", json!({"response":output.response}))` |
| Terminal-only cached replay and response shape | `src/responses.rs:469`: `if p.cached.is_some()`; `431` constructs `"output":[]` and `"conversation":if r.store{json!({"id":id})}else{Value::Null}` |
| Stop by dropping SSE | `src/api.rs:142`: `// Dropping the HTTP stream cancels the turn and kills its ephemeral runtime.` |
| Every failed execution poisons context | `src/responses.rs:513`: `p.session.recovery_required = true;`; `417–422` returns `unknown_outcome()` when this is set |
| Missing session / busy session / capacity | `src/error.rs:27`: `Self::new(404, "not_found", "Resource not found or expired.")`; `src/coordination.rs:78`: `"session_busy"`; `src/api.rs:115`: `"capacity_exceeded"` |
| Credential / NyxID / profile errors | `src/nyxid.rs:70,113`: `"agent_key_required"`, `"nyxid_error"`; `src/runtime.rs:217`: `"model_not_configured"` |
| Recursion guard deployment setting | `src/config.rs:55`: `self_service_slugs(std::env::var("NYXAGENT_SERVICE_SLUG").ok().as_deref())`; `src/nyxid.rs:43`: `self_prefixes: self_prefixes(&configured_self_slugs())`; `146` filters these prefixes |
| GET `/v1/models` | `src/api.rs:60`: `.route("/v1/models", get(models))`; `92`: `a.auth(&h).await?;`; `95`: `"id":format!("nyxagent/{n}")` |
| DELETE `/v1/sessions/{id}` | `src/api.rs:68,73`: `for base in ["/v1/sessions", "/v1/conversations"]` / `.delete(delete_session)`; `233`: `a.responses.sessions.update(&p.owner, &id, None).await?` |

## Testing and verification

Round-4 regressions cover platform-source Ask refusals and Full execution through
both MCP call paths, defensive service decisions, node execution after service
consent, node scope across key lifecycle/mode changes, assistant-key deletion
refusals in both modes, and discovery audit suppression. The stale channel e2e
specs were aligned to the descriptor-driven UI (`frontend/src/lib/channel-platforms.ts`)
and shared fixture (`frontend/src/test/fixtures/channel-platforms.ts`), so their
label changes preserve the UI contract rather than weaken assertions.

Machine exec requests explicitly declare `services` (connected service slugs or
IDs); omitted/empty declarations grant none. The declaration is job-bound and
rechecked against live key authority, appears on confirmation cards and audit,
and controls the catalog-derived SDK/git environment. Declare `api-github`
(or the connected GitHub PAT service) before plain git clone/fetch/pull/push.
Gateway response compression is preserved end to end. Discovery shares the
proxy/MCP ACL resolver and gateway calls use the middleware's API-key identity.

Recommend the container or `--separate-users`: a non-isolated shell can read
the node token, signing secret and locally stored credentials. Explain the
machine isolation warning without refusing the owner's choice. The generated Docker
command supplies NyxID's seccomp profile so Chromium remains sandboxed.

Owner desktops use native capture (X11 on Linux, ScreenCaptureKit on macOS),
JPEG dirty rectangles at up to 30 Hz and independent owner input. Agent actions
and observations still use cua. Takeover cancels active agent cua/command/file
work immediately; late results are discarded. Pixel/input data never enters
agent tools or transcripts during owner control. Frame-rate, latency and
bandwidth measurements are in [validation and measurements](../MACHINE_NODES.md#validation-and-measurements).

## Trigger turns

[Workspace assignments](14-guild.md#stored-markers) reserves a separate execution
marker. Ordinary admission rejects marked executions. The dedicated key
requires a live [worker lease](14-guild.md#worker-leases-and-input) and
current sharing authority. A workspace marker never supplies a schedule claim.
Internal steering binds the active session and response and records workspace
input as an event. The [workspace worker](14-guild.md#worker-leases-and-input)
distinguishes requester corrections from colleague information and handles
interruption recovery on a fresh claim. Public steering still requires a
first-party person.
A [return to the creator](14-guild.md#work-and-return-routing) uses the
original chat and a separate event admission when there is no eligible
running reply. Both the steering receipt and the report event show the
plain update. Only the model receives the untrusted-data wrapper. The
report callback allows stateless generation with the [workspace tool
restrictions](14-guild.md#stored-markers). An owner message during that
delivery receives `turn_active`.

Scheduled and assistant-webhook work enters the same engine with
`TurnOrigin::Trigger`, `guest = false` and an internal fenced `TurnClaim`.
`begin_turn` admits that claim inside the conversation/credential transaction;
the run record and active turn therefore agree even across a crash. This branch
executes only for trigger turns, adding no database query to ordinary turn start.
Scheduled trigger instructions retain owner authority. Webhook data is untrusted:
In Auto and Ask every time, `confirmation_policy = changes` (default) enforces owner cards on every changing
tool call, using the same HTTP/catalog classifier as guest access and explicit
native tool contracts. The owner may explicitly select `destructive` with a
warning to confirm only destructive calls. This policy is snapshotted per run
and is bypassed with a `webhook` receipt in Full access. Agent grants and
billing continue through the existing engine. Webhooks default to a dedicated
thread for every agent, keeping event text out of the home context used by later
owner turns and private channel chats. An explicit `home` choice carries UI/tool
and setup-prefill warnings that later full-authority turns are outside the webhook
confirmation policy. Scheduled work retains the NyxBot-home/specialist-dedicated
defaults. Dedicated/per-run automation threads are excluded from home adoption
at creation, turn admission and recovery after deletion.

`ActiveTurn.trigger_run_id` connects settlement and confirmations to metadata-only
run history. The optional `failure_reason` copies the settled turn's sanitized
source, stage, code and HTTP/NyxID status metadata into the run in the same
transaction. Owner run history displays the model-proxy denial instead of only
`assistant_unavailable`; no request content or provider error prose is exposed.
Confirmation requests copy this identity and the active turn ID;
automation settlement keeps the run waiting until cards are decided, scheduling
its fallback at the earliest card expiry. The decision transaction wakes the
work item; settlement reads card state transactionally to avoid lost wakeups. The
scheduler resumes it as another trigger turn without a second occurrence-budget
charge. Ordinary browser and chat continuations skip these cards. A failed/lost
turn is terminal and never replayed. Final replies remain in the transcript;
optional chat/push delivery claims one outbound attempt. An interrupted, ambiguous
send is reported as failed rather than retried, since a remote provider cannot
participate in the MongoDB transaction. Full details are in
[NyxBot schedules](../NYXBOT_SCHEDULES.md).

All NyxAgent REST routes require first-party human credentials; developer OAuth
apps cannot turn their consent into the owner's full assistant authority. CLI
device login, mobile and web first-party sessions carry no OAuth client ID.
Ordinary denial stickiness remains keyed to the latest user/orchestrator message;
only trigger turns key denials to their active run turn.

Automations require all replicas upgraded before creation. Old trigger readers
fail listings and ingress on new enum variants; existing retry/replay and TTL
retention do not scan or delete automation rows. Setup links contain only an
owner-bound watch ID, with prefill fetched after authentication and consumed in
the trigger-insert transaction. Cron gaps collapse at the first valid instant;
folds use the earlier instant. Recovery writes one missed-count/bounds summary
and one audit. Busy/pool/overlap work backs off to 30 seconds; budget exhaustion
waits for its next UTC budget window, all capped at the initial grace deadline.

### Machines in automation turns

Machine tools in scheduled turns retain the same live machine/login grants,
owner-control lockout and `machine_confirm` rules as owner-initiated turns.
Webhook turns add their per-run confirmation policy. One exact-argument,
one-use owner action card satisfies both policies in Auto and Ask every time. Full access bypasses these ordinary policies with an automatic receipt; covered org declarations still need trusted instruction or the exact command card.
Exec, file writes/attachment saves, job cancellation and changing computer
input are destructive because they can overwrite data or interrupt arbitrary
work. Saved-login filling and requesting owner control are changing, but not
destructive: they are restricted field insertion or an owner handoff rather
than arbitrary execution. Machine listing, saved-login metadata, file listing,
file reads and job status pass the webhook read-only gate; machine-level `all`
confirmation applies in Auto and Ask every time; Full access bypasses it with a `policy` receipt. Both direct native
calls and `nyx__call_tool` use these checks. Guests and developer OAuth tokens
cannot use machine tools or the human desktop/control routes.

Assistant workspace navigation places Automations (`/assistant/automations`) and
Machines (`/assistant/machines`, Saved logins at `?tab=logins`) beside Plugins and
Approvals for both engines. Setup/pairing stay in `AssistantShell`; the desktop is
standalone under `/assistant/machines/{id}/desktop`. Studio Nodes shows only a
read-only machine summary linking to assistant settings; Developer → Triggers
retains secrets/replay. `/automations` redirects with `setup` and `agent` intact.
Server-generated browser URLs use `services::assistant_links::AssistantPage`.
Machine turns use the compact browser tool for ordinary web work. Explicit NyxAgent `tool_budget_exhausted` and `turn_timeout` results continue the existing session under the owner-configured continuation bound; they do not reset context. Stop fences the turn and cancels in-flight machine work.

Machine updates use `nyxid__machine_update` and always require an owner action
card, including requests from granted specialists. Ungranted specialists request
machine permission through NyxBot. Legacy containers receive a token-free link to
the prefilled host command; the agent ends its turn while a durable
`machine_update` watch waits for reconnect/failure/expiry. On wake, verify the
version, AX state and browser snapshot before resuming. An owner-identified,
different granted native machine may run the command after metadata-only Docker
inspection; the card binds both machines and the inspected container ID. Offer
this assistance proactively for Update available or missing old-node capabilities.
The server release is the supported update target. New setup recommends idle
automatic updates; existing machines require explicit owner opt-in.

Continuation progress is derived server-side at MCP completion from tool name,
canonical arguments and result hashes. Only a rolling digest and call count are
stored on the active turn, fenced by turn and continuation IDs. The activity UI's
bounded labels are not a progress signal. Issued/completed counters exclude incomplete windows from loop detection. Different arguments/results or reply
text continue even when every call uses the same tool.

Machine browser snapshots aggregate visible frames and support query/offset/scope
paging. Trusted native input follows extension hit-testing; explicit DOM fallback
is labelled. Secure and dev Linux desktops have separate X servers and cookies,
with a live-panel display switcher and per-display owner control. On macOS the
physical desktop is shared and takeover locks both views.


Machine browser recovery (0.41.1): secure-browser extension startup is event-driven
on persisted profiles, with automatic handshake repair/relaunch and a specific
12413 recovery message if it fails. The status CLI reads cached daemon state and
never launches another browser. A 12416 unsupported computer call includes the
bounded advertised `computer_tools`; use `nyx__machine_browser` snapshot for page
content, or dev screenshot for an owner attachment. Machine discovery shares
service-tool word matching, including full-match-first ranking.

## Thread titles

New owner threads have `title_source: provisional`. Their first owner message
supplies an immediate title: first nonempty line, collapsed whitespace, at most
60 Unicode characters, cut at a word boundary where possible. Existing rows
without `title_source` deserialize as `user` and are never automatically renamed.
Guest/channel threads, automation threads and hidden group-member threads keep
their existing naming. User renames set `title_source: user`, remain allowed
during a turn, and always win over a late generated title. The conditional write
matches only `provisional`; settlement preserves concurrent metadata changes.

**Model-route decision (U1 review):** do not use NyxAgent for titles.
Its `POST /v1/responses` `store:false` controls persistence only; it still runs
an agent with the thread key's MCP authority. `Request` rejects unknown fields
and has no `tools` switch. A prompt forbidding tools cannot isolate that run,
especially when the first reply quotes untrusted web or tool content.

`services/assistant_oneshot_inference.rs::one_shot_text` instead calls a provider
text endpoint directly. Its typed input/limits interface accepts no tool schema,
agent key, session or arbitrary provider JSON. Requests omit both `tools` and
`tool_choice`, use `stream:false`, and bound output tokens. Only OpenAI Responses
sends `store:false`; Chat Completions and Anthropic Messages omit it for provider
compatibility. Without a tools array, providers reject `tool_choice`. Compatible
Chat Completions providers can also reject `store` as an unknown field.
The helper rejects tool calls and non-text content; it never executes them.
Responses reasoning metadata is ignored, retaining only the text answer. The
three catalog `inference.wire_protocol` values are supported: Responses, Chat
Completions and Anthropic Messages. Redirects are disabled and responses are
capped at 64 KiB.

Utility inference is an admin-controlled pair on the singleton `platform_settings`
row: optional `utility_inference: {service_slug, model}` and default-false
`utility_inference_admin_modified`. The pair is atomic, rather than splitting a
platform choice from per-service model metadata. Startup seeds
`chrono-llm-public` / `gpt-6.2-sol` only when the pair is absent/null and the admin
marker is false; stored pairs are preserved, and an admin clear keeps its null value across restarts.
This follows `inference_admin_modified` semantics without changing catalog wire
protocol defaults. Old documents/replicas remain compatible. Absent or explicitly
cleared configuration retains legacy service selection.

Platform admins can `GET` / `PUT /api/v1/admin/settings/utility-inference`. PUT
accepts the complete `{"service_slug":"chrono-llm-public","model":"gpt-6.2-sol"}`
pair, or JSON `null` to clear. Writes validate an existing active HTTP inference
catalog service with model-list support and platform credentials (never
`llm-nyx`), and a nonempty model ID of at most 256 bytes without whitespace or
control characters. Settings audit contains actor/change metadata only.

[Workspace answers](14-guild.md#answering-workspace-asks) use only this
configured platform route. Each admitted private turn makes at most one
generation request, without personal fallback, tools or chat state. Its
persisted ID identifies the answering owner's metered generation and
associated model discovery. A review correction requires a second admission
and its own turn ID under the same revision and payer. Apply the workspace
input bound for the ask kind before dispatch. Missing access or an unavailable
model passes the question on.

Titles and learning use the configured service's catalog platform route, with
live platform-key grants checked before decryption on every call. A personal
connection cannot override this route. Its model list is checked live, even
when model/capability caches are warm. The configured model must be advertised,
not shut down, and a chat model. If missing or definitely rejected before
generation, select another live small non-reasoning chat model on that same
service. Never switch to personal services because an available utility service
has an empty/broken model list, rejects models, or fails during inference.

Only an inactive/missing utility service or unavailable platform grant permits
legacy selection across the person's other services, excluding the utility
service itself. With no configuration, legacy selection also applies: at most
32 active HTTP inference services with model-list support, platform-available
first then slug; `llm-nyx` is excluded. These routes retain the normal personal
binding precedence, live org role/service scope, and provider delegation.
No credentials are provisioned and no authority is cached.

Model selection excludes expired `shutdown_date` rows and non-chat families,
including search, deep-research, codex, computer-use, instruct, pro, legacy
babbage/davinci, audio, images, embeddings and video. Prefer non-reasoning models,
then nano/mini/haiku/flash/small/fast/luna, then model ID. There is no guessed
vendor fallback. Legacy routes retain the bounded 128-entry/10-minute selected-ID
cache, partitioned by service and credential class; utility model lists bypass it.

At most three candidate attempts share the existing overall deadline. A bounded
model-list failure can move to the next legacy service without generation. Only
definite pre-generation HTTP 400/401/403/404/405/406/415/422/429 responses without
usage or generated content permit generation fallback. Each refused request
settles at zero quantity through the normal durable billing path. HTTP 408/409,
5xx, redirects, transport failures/timeouts, malformed success, incomplete/empty,
oversized or credential-reflecting output end the sequence: no second paid or
ambiguous generation. The successful output is still character-bounded.

OpenAI reasoning models (`gpt-5*`, `gpt-6*`, o-series) get 1,024 output tokens to
leave space for visible text, and a model-appropriate minimum effort (`none` for
GPT-6 Luna and GPT-5.x, `minimal` for original GPT-5, `low` for o-series and other
GPT-6 models). Responses uses `reasoning: {effort}`, Chat Completions uses
`reasoning_effort` and `max_completion_tokens`. A 400 explicitly identifying an
unsupported reasoning parameter/value suppresses that parameter on subsequent
calls for the same service/model, cached for 10 minutes (128 entries). Provider
error text is inspected only for classification, never stored or logged.
Official API contracts: [reasoning and output budgets](https://developers.openai.com/api/docs/guides/reasoning),
[Chat Completions parameters](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create),
and [GPT-6 Luna effort support](https://developers.openai.com/api/docs/models/gpt-6-luna).

Each failed attempt emits one metadata-only warning: fixed caller (`title`,
`learning`, or the existing shared helper's `voice` classifiers), service slug,
credential class, safe chosen model ID (empty before selection), and fixed stage.
Stages are `models_unavailable`, `no_model`, `http_status:<code>`, `empty_output`,
`incomplete:max_output_tokens|content_filter|unknown`, `too_long`,
`credential_reflection`, `timeout`, `route_unavailable`, `dispatch_unavailable`,
or `invalid_response`. No prompts, input, output, provider error prose or keys
are logged. Deadline cancellation diagnoses the active attempt once.

Both model discovery and inference use the existing billing admission and
settlement path and `BillingOwnerResolver::resolve_for_execution`. This metadata
task bills the acting person, including platform use and authorized org BYOK;
it never charges an agent or an org wallet. Org-agent titles retain the B3a
actor checks both before inference and before the conditional title update.
Provider processing policies still apply. This internal helper is also suitable
for bounded text classification; callers must independently authorize the task.

After the first successful owner exchange settles, start title generation in a
detached task. A replica permits at most four concurrent requests, with no queue
or background retries and a 20-second overall deadline (15 seconds for inference, including
discovery, and 128 output tokens for non-reasoning title models; reasoning
models receive the bounded 1,024-token allowance above). This never holds the turn permit or
delays settlement. Supply only bounded text excerpts of the first user/reply
pair (2,000 characters each), marked as untrusted data, with instructions to
produce a 3–6 word title in the user's language. Tool isolation comes from the
provider request contract, not these instructions. Send no images, attachments or session binding.
Sanitize and bound output to 60 characters and render it as text. Never log
excerpts or titles; errors are best effort with metadata-only diagnostics and the credential cannot be
reflected into the title; reflected resolved provider credentials are rejected.
Cancellation retains metering cleanup, including a usage estimate for dispatched
requests that never yield a response. The existing identifier-only conversation change
stream refreshes titles in the sidebar and active thread without a reload.
Sidebar Rename is an inline editor with optimistic metadata updates and rollback
on failure; it does not interrupt a running turn.

Machine tool discovery and execution intersect explicit per-agent capability
assignments, node-local ceilings and live actor authority. With capability editing
enabled for the acting person, new selection enables nothing. With it disabled,
NyxBot reachability and specialist Grants selection snapshot legacy capabilities
under the live ACL. Existing snapshots survive enabling the editor, and explicit
restrictions survive disabling it. `nyxid__machine_capabilities` lists the current revision and
proposes owner-reviewed widening; it cannot approve its own request. A v2 node
receives signed, 45-second authority renewed every ten seconds, and stops work on revocation
or lease expiry even after socket loss. Legacy assignments remain visibly shared;
context IDs in this phase do not isolate files or browser sessions.

Chat-key discovery rows carry dense authorized `preference_rank` and follow the
owner's saved same-catalog connection order by refilling only that group's occupied slots within equal relevance buckets; search also reports `executable`.
NyxBot enforces eligible personal-first order at the concrete execution boundary,
including raw model callbacks. Exact names stay exact; one-turn owner selection
chooses a target; only newly proved first-party/private-owner provenance also satisfies the protected org requirement. See
[service execution](../NYXBOT_SERVICE_EXECUTION.md) for raw model turn grants,
pool pins, native execution and machine job grants. Guest connected search/list includes only granted
UserManaged and Platform connections and drops Internal catalog entries before
ranking. Native `nyxid` virtual tools remain subject to their separate guest
authorization; including that virtual catalog does not grant execution access.
# NyxBot model selection

The [model policy](14-model-policy.md) defines selection for enabled cohorts. The following controls apply outside those cohorts.

`GET /assistant/nyxagent/models` returns NyxAgent's live model list for the
calling owner (cached per owner for a minute; `available: false` marks a listed
model NyxAgent cannot serve). When the list cannot be read it returns the
default model only. Model DTOs preserve an upstream `display_name`, `label`, or
`name` (in that order), with `Default model` for a nameless `nyxagent/chat`
profile. These labels never change the routing ID. The composer's combined
settings menu selects a thread's model with
`PATCH /assistant/nyxagent/conversations/{id}/model`; agent details select the
model for an agent's new threads with `PATCH /assistant/nyxagent/agents/{id}`
(`model`), and NyxBot can change an agent's model with `nyxid__update_subagent`
`model`, which the owner's access mode treats as a sensitive change.

New threads with no explicit `model` inherit the selected agent's configured
profile. The app omits the model for an agent draft unless the owner explicitly
selected one; an explicit selection wins. Existing conversations retain their
stored model when the agent default changes. This rule also applies to API
turns, so a specialist's faster profile is not silently replaced by the global
chat default.

The default composer exposes a Thinking toggle: on selects `nyxagent/research`,
off selects `nyxagent/chat`. `assistant:model-controls` (default off) replaces
Thinking with the advanced Model and Reasoning rows and enables the agent-details model selector for
staff-selected internal users. It gates presentation, not API authorization;
Thinking uses the same model mutation and validation as direct selection.

### Reasoning effort

NyxAgent profiles with a complete capability list expose `default_reasoning_effort`
and `supported_reasoning_efforts` on the models route. Auto, platform models
and personal keys advertise no efforts. Both model PATCH operations accept
`reasoning_effort` under the same human, ownership, policy and active-turn
checks as model selection. Omission preserves a compatible choice, null follows
the profile default, and an explicit string requires a live, available profile
listing that exact value. A model change clears an incompatible choice. An
effort change preserves upstream context and records a metadata-only
`assistant_reasoning_changed` audit. New threads inherit the agent setting
for its profile. Existing threads keep their own setting.

For each turn the runtime checks the admitted profile against discovery before
adding `reasoning: {"effort": "..."}` to response requests. Defaults, unknown
capabilities and unsupported choices omit the field entirely. Continuations
use the turn's selection and recovery replays the sealed body. A specific
upstream effort refusal clears the matching thread choice and settles as
`model_unavailable`. Native NyxAgent channel callbacks use the channel default.

- Validation: a platform `nyxid/...` model is validated by the platform-model
  entitlement checks in
  [Assistant Chat bridge](../PLATFORM_MODELS.md#assistant-chat-bridge-pr-5).
  Any other selection must be a well-formed `nyxagent/...` id and, when the
  live list is readable, a listed available model; otherwise the request fails
  with `model_unavailable` (HTTP 400, code 12103, "Choose another model in the
  model selector"). When the list is unreadable a well-formed id is accepted and
  a turn NyxAgent refuses settles with `model_unavailable` and the same guidance.
- A thread with any turn fence (running, or awaiting the stale-heartbeat sweep)
  refuses with `turn_active` (HTTP 409); a destroyed agent's read-only thread
  refuses with a conflict. Reselecting the current model changes nothing.
- A real change clears the upstream session and instruction binding, records a
  `model_changed` context reset and audits `assistant_model_changed` with the
  acting person (scope `conversation` or `agent`, old and new model).
- Model selection is human-only on these routes (conversation keys are refused);
  only agent maintainers may change an agent's model.

### Read usage for a turn

`GET /api/v1/billing/usage/turns` accepts the same owner and time window as
billing usage. In `groups`, select the conversation and turn IDs from history.
The group reports the selected profile, model calls, input, cached and output
tokens, exact credits and tool calls by service. A null turn ID collects usage
without a retained owner-visible turn identity. The endpoint reads finalized
billing evidence, so a running or unsettled turn can still accrue usage.

### User context reset semantics

A human owner reset records `context_reset_reason=user_reset`, clears the live
binding and deletes the durable checkpoint, so the next turn starts without a
recap; the transcript itself is unchanged. Resetting while a turn runs returns
`turn_active` (409). Guests and delegated identities cannot reset context.

### Detached stream settlement

The turn subscription returns HTTP 200 once the detached execution is accepted. Upstream failures are settled asynchronously: the stream emits the terminal normalized error event, and the failed reply persisted in history carries the sanitized error class, upstream code, and `error_detail` metadata (stage, status, request id, response id, continuations, turn id, and timestamp).

## Reply feedback

Human NyxAgent clients may submit or withdraw one thumbs-up/down vote per
assistant reply. `PUT /api/v1/assistant/nyxagent/conversations/{id}/messages/{message_id}/feedback`
and the equivalent `/groups/{id}/messages/{message_id}/feedback` accept `{vote:
"up"|"down", comment?: string}`. Only completed assistant replies (conversation)
and agent replies (group) are eligible; others are refused with reason
`assistant_feedback_ineligible`. An unknown vote has reason `feedback_vote_invalid`;
a comment over 1,000 characters (after trimming and removing control and bidi
characters) has reason `feedback_comment_too_long`. These refusals are HTTP 400
`bad_request` errors (code 1000) whose `message` is `Bad request: <reason>`. A vote without a `comment`
field keeps the stored comment; an empty comment clears it. Writes and
withdrawals share a per-person limit of 30 per minute (429). Repeating the
same vote and comment is idempotent; one atomic upsert per (person, reply)
means concurrent first votes produce one row and one `submitted` event.
DELETE withdraws an existing vote and is idempotent when none exists. History
responses include the person's current vote. Conversation, group and user
deletion purge feedback rows.

The browser offers no comment control until the person votes. A vote is saved
at once and opens a dialog with optional reason pills and a details box; Submit
stores both as one `comment`, reasons first in their offered order (`Not
accurate, Bad response — wrong date`), and an empty Submit writes nothing more. Reasons are display text only: the API keeps a single
free-text comment and does not validate or aggregate them.

Each write stores a metadata-only reply context snapshot (`context`):
surface, agent id and kind (from the thread's agent), model, effective access
mode (the agent's override, else the owner's mode), reply status and error
code, origin and channel, turn id, reply seq and time, latency from the turn's
user message, tool call and error counts, up to 20 distinct tool labels,
machine use, attachment count, steering and voice flags, reply length, and
whether the context was reset since. Group replies record agent id, org flag,
tool summary and reply length only. Reply, prompt, comment and tool-argument
text are never part of it.

Every state change emits one `tracing` line with target
`nyxid::assistant_feedback` and `event` = `submitted`, `changed`,
`comment_updated` or `withdrawn`, carrying the feedback, person, message and
parent ids, vote, previous vote, `has_comment`, comment length and the
flattened context fields. Idempotent repeats log and audit nothing. Comment,
prompt and reply text are never logged. Audit events
`assistant_feedback_submitted` / `assistant_feedback_withdrawn` carry the same
ids plus `previous_vote`, `change`, `has_comment`, `agent_id`, `agent_kind`,
`model`, `error_code` and `tool_errors`.

Admins, operators and `nyxid:admin:usage:read` holders (Usage Viewer) read
`GET /api/v1/admin/assistant/feedback` with RFC3339
`from`/`to`, `vote`, `model`, `agent_kind`, `has_error=true` and a
`(created_at,_id)` cursor (`feedback_cursor_invalid` when malformed). Responses
hold per-day counts and up to 100 recent rows with their comment and context;
rows written before the snapshot existed have `context: null`. Each row exposes
its stable feedback `id` (multiple people may rate the same group reply).
`can_preview_threads` indicates Admin/Operator transcript access. This metadata
endpoint never includes message text.

Admins and Operators can separately request
`GET /api/v1/admin/assistant/feedback/{id}/thread?cursor=...`. Usage Viewer
permission alone returns 403. The server resolves the conversation or group from
the feedback row and reads feedback, parent, anchor and messages in one snapshot,
pinned by a short read-only transaction even when snapshot history retention is low.
It returns up to six human-visible text excerpts, chronological and ending at the
rated message on the first page. `rated` identifies that reply. A bounded cursor
binds feedback ID, anchor ID and boundary message ID; every boundary is resolved
inside the same parent and cannot advance beyond the anchor. Unique parent/sequence
indexes support bounded backward seeks, independent of timestamp ties.

Only user/assistant (personal) or user/agent (group) message text is projected.
System/tool/notice rows, synthetic personal wake-ups, continuations, tool arguments
and results, attachment metadata and credential fields are excluded. Existing
secret and telemetry redactors run before the 2,000-character/80-line excerpt
limit; `truncated` marks clipped text. Missing/deleted parents or anchors return
`unavailable: true`; withdrawn feedback returns 404, malformed/foreign cursors 400.
Reads have a ten-second database limit and a twelve-second overall deadline.
The browser loads excerpts only on demand, then prepends **Load previous messages**
pages; closing a preview discards its cache. Errors offer retry and mark retained
excerpts stale; 403/404 or unavailable context removes retained excerpts.


### Admin NyxBot activity

Studio **Usage → NyxBot** separates assistant activity and feedback from the
billing Dashboard and List. It has the same read access as the rest of Usage:
admins, operators, and holders of the `nyxid:admin:usage:read` permission (for
example the seeded Usage Viewer role), who see its analytics, model usage and
feedback, including comments.

`GET /api/v1/admin/assistant/analytics` accepts RFC3339 `from` and `to`, defaults
to the last seven days, and rejects non-positive windows or windows longer than
31 days. The upper bound is exclusive. The response includes the effective
window, `generated_at`, `active_sessions`, `active_accounts`, `running_now`,
`outcomes`, `daily_sessions`, `daily_turns`, and additive `real_work`. The optional
`threshold` query parameter (1–1000, default 3) controls weekly merchant counts.
Real work requires a completed turn/run and an observed 2xx through that owner’s
own business connection, credential or node; model and platform traffic does not
qualify. Weeks start Monday in Asia/Singapore, clipped to the selected range.
Owner/internal breakdowns and the activation funnel are specified in
[Weekly NyxBot real work](../BILLING_ANALYTICS.md#weekly-nyxbot-real-work).
MongoDB reads have a ten-second
execution limit and project only metadata, never transcript text.

- Active sessions are distinct durable conversations with persisted `role=user`
  input in the window, including channel input and steering. These are threads,
  not sessions inferred from an inactivity timeout. Active accounts are distinct
  conversation owners, which may differ from guest/channel actors.
- Running now is a live snapshot independent of the historical window: an active
  turn must have a heartbeat no older than 75 seconds, no requested Stop, and an
  unexpired effective lease (explicit lease or started-at plus the turn TTL).
  Legacy turns without heartbeats are not counted. The tab polls every 30 seconds.
- Settled outcomes use distinct turn IDs from retained assistant replies in the
  window, deduplicating voice copies. Completed, failed, and stopped are separate;
  `error_code=cancelled` is stopped. Tool indicators count turns with recorded
  activities/errors, not exact calls, since the stored activity list is bounded.
- Feedback totals and the chart use the existing feedback endpoint's daily counts
  across the whole period. The list's vote/model/agent filters and cursor do not
  change the overview. Helpful rate is helpful votes divided by all retained votes,
  with no value when there are no votes. It is not a task-success rate. Feedback
  includes group replies; turn outcomes include specialist and automated work.

Chart days are zero-filled in UTC. The UI's end date includes the whole selected
day and is translated to the respective endpoints' exclusive/inclusive bounds.
Feedback is grouped by original submission day; vote edits, withdrawals, and
transcript deletion can change historical reports. The feedback summary and review list appear before activity charts and model-cost
detail. List entries lead with votes and comments; privileged reviewers can preview
the thread beside each rating. List filters show complete matching rating totals;
message IDs and tool identifiers remain in collapsed reply details. Helpful rate
and daily charts retain the full-period denominator when list filters change.
Native channel guest authority also covers positively addressed foreign
Telegram/Lark/Feishu bot actors in owner-enabled groups. The receiving bot's
existing channel/chat agent answers; native mention names do not select arbitrary
app-group members. These turns need no sender OAuth and retain guest service,
privacy and approval restrictions, including delayed image/text delivery. They
cannot link or impersonate owners, queue owner work or renew thread following.
Durable per-chat and owner-hourly handoff limits bound automated exchanges; only
admitted authenticated human messages reset the chat budget. See the
[channel relay contract and gateway rollout](../CHANNEL_BOT_RELAY.md).

### Model failure attribution and capacity admission

Only explicit pre-acceptance status/code pairs above prove a capacity refusal.
After HTTP 503 `capacity_exceeded`, the next turn-start POST uses a fresh TCP
connection so a Kubernetes ClusterIP can select a worker again. This also
applies when a surviving replica resumes a saved capacity refusal. The Service
can select the same worker on the new connection.
Admission is scoped to each upstream request. Refusal retries keep the same request
identity and fixed window from its first dispatch: 120 seconds for interactive,
channel and event requests, or at most ten minutes for trigger requests. The first
request of an ordinary trigger turn is also bounded by the run's grace deadline.
Automatic task and image continuations are new requests with fresh windows;
trigger confirmation continuation turns use the interactive window and ignore the
original run deadline. Every request remains bounded by the existing total-turn cap.

The admission deadline gates only another dispatch after a proven refusal and the
backoff sleep. It does not prevent a first dispatch, even after late pool admission
or slow preparation, and it never shortens the ordinary first-byte or rejection-body
read bounds. An outstanding request may finish after the admission deadline within
those bounds. `capacity_exceeded` requires a proven refusal; timeout or a broken
connection retains its uncertain-outcome classification. A request that returned
2xx is never resent if its stream later fails. Explicit continuations admit
independently, and credential replacement and session rebind retain their existing
once-per-turn recovery limits.
Waiting holds the owner's pool slot. The independent ten-second heartbeat,
250 ms Stop watcher, permit cancellation and total-turn cap remain active.
`active_turn.waiting_for_capacity` and additive `turn.status` events let clients
show the elapsed capacity wait and its bound without transcript rows.
A worker process loss follows `turn_lost` recovery, or [turn survival](#turn-survival)
for an enrolled turn; it never replays the execution.
An unwinding execution panic settles immediately as `internal_error` at stage
`panic`, through the same fenced settlement as other failures.
Only internally marked engine requests to the configured `llm-nyx` service with
503 `capacity_exceeded`/`draining` or 409 `session_busy` settle zero platform and
resale quantities. The proxy awaits the existing durable settlement and reservation
release before returning the refusal to the retry loop. A release failure stops
admission with a generic internal proxy error; it cannot trigger another funded
attempt or be attributed as an insufficient-credit/entitlement refusal. Durable
settlement recovery retains its existing retry path. Attempt telemetry/audit remains.
Other errors and accepted executions retain normal accounting and distinct
billing request IDs.

The model observer captures the live turn and a UUID attempt at HTTP request
admission for a conversation credential, a catalog inference service and a POST
model endpoint. Today's NyxAgent model bridge uses this route; optional inference
MCP tools use their separate direct forwarding path. Machine ingress is excluded.
An admission CAS registers the attempt on the captured turn. Later facts require
that exact attempt and turn; late writes cannot follow a newer attempt or turn.
This extra admission write is necessary to make late-write suppression durable
across replicas. A bounded active-request count is incremented atomically with
admission and decremented at completion (with cancellation cleanup). If requests
overlap, attribution stays uncertain for the rest of that turn: facts remain
diagnostic only. Failed cleanup also errs toward diagnostic-only facts. Facts
from older attempts are diagnostics only. A 2xx admission conditionally clears
any refusal.

Billing admission records `insufficient_credits`, `wallet_suspended`,
`plan_entitlement_required`, `billing_not_configured` and
`billing_provider_unavailable`. It records only the stable code, never raw
provider errors or configuration details. On successful SSE responses the supported protocols
are Responses (`response.completed/failed/incomplete`), Chat Completions (`[DONE]`)
and Anthropic Messages (`message_stop`). Missing usage is valid. Body/transport
errors, provider error events and missing supported terminal events are abnormal;
unsupported formats are `unknown`. Consumer cancellation is diagnostic only and
cannot replace a recorded attributable provider fault. Faults are persisted
before forwarding failure/EOF where possible; HTTP status is unchanged.
Both the direct streaming path and the response wrapper use the bounded byte
decoder, recognizing LF, CRLF (including chunk splits) and CR line endings. The
observer limit applies to each frame in both transports. Forwarded bytes remain
unchanged. The direct path keeps an independent, uncapped SSE usage parser
for every service and HTTP status; model observation runs only for captured model
requests. The diagnostic frame cap never drops billing usage from large
`response.completed` events such as base64 image results. The response wrapper
only observes faults and leaves usage collection to its transport.
Oversized, invalid UTF-8, malformed data or incomplete framing makes terminal
detection `unknown` for that attempt, even if a later frame appears valid; it
cannot prove an interrupted stream. Repeated provider-error or unknown facts are
recorded once per observer rather than on every later chunk.

At settlement a generic NyxAgent failure or broken stream can be attributed.
A `nyxid_error` wrapper can also recover a billing refusal from the same
current-attempt evidence; without that evidence its authorization error remains.
A matching attempt's latest uncleared billing refusal within 120 seconds wins,
then an attributable stream fault within 120 seconds (`model_interrupted`), then
the generic error. Typed failures and Stop keep their cause. Attribution retains
the original sanitized `upstream_error_code`, also exposed in the live terminal
event and history. Details and its copied diagnostic ID include that code.
The browser shows the specific billing cause and remedy before Details for both
live failures and reloaded history, and uses the cause as the action summary.
Insufficient credits, suspended wallets and missing plan access link to Billing
& Usage. Setup and provider failures explain the service problem and offer
support or later retry guidance without suggesting a credit purchase.
The generic message is “The assistant could not complete this turn. Try again.”
`model_interrupted` describes an interrupted response. The upstream
`model_silent` code says “The AI model stopped answering.” and
`model_connection_lost` says “The connection to the AI model was lost.”
These reasons never name the model behind the profile. Older clients and
rows remain readable without a backfill.

Failed turns additionally retain `turn_metadata.failure_reason` in history and
the terminal event. It contains only `{source,stage,code,http_status,nyxid_error_code}`.
The model observer starts before scope, approval and concurrency admission, so a
generic `turn_failed` or `nyxid_error` can identify a rejected NyxID model callback
as `source: nyxid`, `stage: model_proxy`, with its stable AppError key, HTTP status
and numeric NyxID code. It uses the same 120-second, latest-attempt and
non-overlap fences as billing attribution; success clears the refusal. Without
that evidence, it records only NyxAgent's sanitized error code and stage. Old
replicas' refusal rows without the new status/code fields use this fallback.
The owner's Details panel and copied diagnostic ID show the reason, and the
failure audit/settlement log include the same metadata. Upstream error prose,
request bodies, prompts, headers and key material are never copied. Reading the
stored NyxAgent response or exposing its thread credential is unnecessary.

### Personal credit notices

The [credit notice rule](../BILLING_UI_GLOSSARY.md#nyxbot-credit-notices)
applies only to the acting owner paying personally with billing enabled.
Guest, shared, organization, personal-key and free model routes have no
reminder. The web composer refreshes after settlement and top-up.
An insufficient-credit refusal means the turn could not be funded. It
offers the same actions without asserting a zero balance.

Channel replies carry the reminder inside the saved reply plan at most
once per person per 24 hours across channels. A refusal always includes
the applicable remedies. Both use the billing top-up section and, when
available, the NyxBot overview. NyxBot answers questions with these same
settings links. The server supplies the reminder independently of model output.

### Capacity wait visibility and engine diagnostics

Each request admission wait persists `capacity_wait_started_at` and its fixed
`capacity_wait_deadline` as BSON dates on the active turn. Completed wait intervals
accumulate in `capacity_wait_ms`, excluding execution time between requests. The first upstream
request separately persists `engine_request_started_at`. If NyxAgent has not
accepted a 2xx response ten seconds after that first request, the server marks
`capacity_wait_note_origin = nyxid_system` and emits the same state to live clients.
This includes capacity refusals and slow or unanswered connections. A turn accepted
before the delay receives no acknowledgement, even if its stream is slow later.
Live acceptance carries an additive `engine_accepted` marker; an older polling
result cannot restore the waiting note after the client has seen acceptance.

The web renders a pending bubble through the agent's ordinary reply renderer:
“Got it — I'm a bit busy right now and will start on this shortly.” It shows elapsed
time from the first request and the admission bound from server timestamps;
reloading or opening another tab does not restart the timer. Acceptance changes
the bubble into the streaming reply, exhaustion into the capacity error, and Stop
clears it through the ordinary terminal state. Stop remains available throughout.

At the same ten-second threshold, channel turns and event turns with a channel
destination may send one acknowledgement with the same copy through the ordinary
reply path. All automations, including chat result delivery, are excluded. A
turn-fenced MongoDB claim precedes the external send. Concurrent workers cannot
send twice; a crash after the claim can omit the remote acknowledgement because
existing channel transports have no recipient idempotency protocol.

The acknowledgement is a NyxID system note stored only as active-turn display
metadata, without a transcript text row. It never enters model input, recap,
checkpoints, question digests, feedback or reply settlement/delivery. Guest chats
receive the same fixed copy, with no owner data. Slow admission alone does not
increase `capacity_wait_ms`; that statistic starts only at a proven capacity refusal.

All incident policy values live in `services/assistant_engine_policy.rs`, including
acknowledgement delay, admission budgets, backoff, Retry-After bounds, attribution
window, persistent-failure threshold and recurring dispatch jitter. The frontend
uses server-provided dates and does not duplicate these tunables. No environment
variables are added.

The `nyxid::assistant_engine` tracing target emits one metadata-only line per
engine attempt (origin, attempt number, HTTP status, sanitized upstream code,
accepted/backoff/failed decision, elapsed capacity wait and remaining deadline)
and one per committed settlement (final code/stage, original upstream code,
status, attempts, wait, duration and optional trigger run). Prompts, replies and
upstream prose are excluded. Attempt counts include engine dispatches and explicit
continuations; model-provider requests have their separate attribution identities.
Failed replies retain optional `attempts`/`capacity_wait_ms` in `error_detail`;
all new settled replies also carry optional `turn_metadata`. Completed replies show
Details only after a positive capacity wait or more than one attempt; failed replies
keep full Details. Duration copy uses whole words with correct singular/plural,
for example “waited 1 minute 20 seconds for capacity”. Zero or unknown waits omit
the waited phrase. Old rows omit these fields. Billing remedies open the account
panel over the current assistant view; previews outside the assistant shell omit it.

`assistant_turn_failed` commits through the audit append path in the settlement
transaction, including Stop and orphan recovery. `assistant_turn_capacity_wait`
commits once per request accepted after a positive capacity wait; repeat acceptance
callbacks do not append another event. Acceptance without an active wait is a
single conditional update and opens no transaction. A
successful turn without a wait emits neither event. Both event types are
searchable in the admin audit filters. Capacity exhaustion keeps
`capacity_exceeded`; its copy includes the measured wait (for example, “NyxBot is
at capacity right now (waited 2 minutes). Try again shortly.”). Short automation
grace windows report their actual seconds rather than claiming a two-minute wait.

### Worker identity, panics and orphan recovery

Every server process generates one engine worker UUID at startup and retains the
standard `HOSTNAME` when it is valid bounded hostname metadata. Startup emits
“NyxID engine worker started” with the UUID, hostname and version. New turns
persist the pair in optional `active_turn.worker_instance` when claimed. Engine
attempt and settlement logs identify the process writing the line; settlements
also identify the process that claimed the turn. Old turns remain readable with
no worker identity.

Web, channel, event, team, group, voice and trigger turns share the detached
runner. It polls execution under `AssertUnwindSafe(...).catch_unwind()`. A panic
becomes `internal_error` / `panic` and enters ordinary settlement immediately,
including its failed audit, terminal event, checkpoint and delivery hooks. The
copy is “NyxBot hit an internal error on this turn. Check which actions completed
before retrying.” Details shows stage `panic`. Completed actions are not replayed.
The independent heartbeat stays alive during settlement and ends with the worker.

A task-local panic hook suppresses the default hook only while polling contained
execution, because the default hook would print payload text before the catch.
The error-level `nyxid::assistant_engine` line includes only conversation/turn and
worker identifiers, source location, and the fixed payload class (`static_str`,
`string` or `opaque`). It never logs the payload. Other tasks retain their previous
panic hook. Process aborts and terminated replicas cannot be caught and still use
the stale-heartbeat sweep.

`assistant_turn_failed` includes the claimed `worker_instance` and the
`settled_by_worker_instance`, plus `heartbeat_age_ms` when a heartbeat exists.
This includes stale stopped turns, whose final class remains `cancelled` / `stop`.
The committed settlement log carries the same owner and heartbeat-age diagnostics,
so a losing sweep race emits no false reclamation line. These identities let
operators correlate a lost turn with startup logs and other activity from that
process. A missing startup/activity record alone cannot prove a replica died;
logs and deployment evidence are still needed when the process is absent.

### Admin model cost and traffic

The NyxBot tab also reports daily cost and traffic by recorded billing model,
with exact tables and complete-population billing-account rankings. It shares
the existing Daily UTC window (at most 31 days) and preserves activity, outcome,
and feedback sections. The model filter applies to cost, traffic, trends, and
account model detail. Admin/operator authorization is unchanged.

Meters use trusted assistant turn context for provider children, trusted MCP
assistant-chat context for MCP inference transports, and internal NyxAgent
admission or the direct `assistant_nyxagent_egress` transport for the initial
`llm-nyx` orchestration hop. The parent is separate
from model totals even when its response reports aggregate child tokens. Ordinary
tools are also separate; Requests pricing does not exclude a real model call.
New meter snapshots survive credential revoke/delete. Historical recovery uses
actor-bound credential/conversation/audit/rotation metadata, never transcripts
or user-selected platform labels. Legacy free summaries lack attribution, and
old records without retained proof remain excluded platform-wide candidates;
confirmed assistant records without execution evidence have separate excluded
costs. See [Billing analytics](../BILLING_ANALYTICS.md#nyxbot-model-usage) for the
precise population, ranking, and coverage contract.

## Protected org connections and hosted personal setup

After readiness activation of `assistant:org-instruction-v1`, NyxBot and personal specialists need trusted owner selection of the exact org connection this turn or an approved exact single-use card in every access mode, including Full access. Org-owned specialists are excluded by actual owner UserType; model bootstrap/compaction and auto-connected/platform services retain their contract. Positive provenance comes only from first-party owner UI or verified private owner-channel ingress, bound to actor/key/conversation/live turn/expiry. Legacy selectors, API/delegated/automation/group/guest/model text and `_nyxid_via` are insufficient. Independent sensitive/destructive policies remain.

Org cards persist reason `org_connection`, retain controls in Full and survive an Auto-to-Full mode switch. Admission precedes credential refresh/token exchange and is carried through final send revalidation. Machine declarations are checked per exact connection; new job/watch receipts cover only their bounded lifecycle. Legacy org jobs require a reviewed replacement command; unproven watches pause for an exact continuation card.

“My account” requires the owner's personal connection; never describe org data as their personal data. When the owner asks to connect a named service, call `nyx__connect_service` with a visible catalog UUID/slug immediately, even if connections exist. Give the hosted link immediately and mention the existing connections in one short line. Never ask whether to proceed, suggest reusing an existing connection instead, substitute `/keys` or Plugins, or infer a provider account identity from ownership/labels. Both named and unnamed `settings_link add_service` return structured connect guidance; unnamed requests first identify the catalog through discovery.

Chat connect results include `existing_connections` and `existing_connections_truncated`: at most ten non-deleted connections for the exact catalog, newest first with UUID tie-breaking. Facts include connection ID/slug, label (up to 120 characters), `is_active`, self/shared-person/organization ownership, organization name (up to 120 characters), and `account.status: unknown`. Unified inventory comes from `user_services` through the shared service visibility resolver, which applies live memberships, inherited role scopes, and specialist connection IDs. Unscoped NyxBot inventory also includes the actor's own active `user_service_connections` row for this catalog, marked `source: "legacy_connection"`; its ID and credential label are metadata, and its connection slug is the catalog slug. Both sources share the ten-row bound and ordering. A retained unified row with `source: "migration_connection"` and `source_id` equal to the legacy ID represents that connection once; independent same-catalog connections remain separate. Specialists never receive legacy rows because their grants name unified connection IDs. Viewer and other `allowed: false` rows are excluded. Disabled connections remain metadata; explicit deleted markers and older tombstones without an endpoint are excluded. Unreadable/inactive owners are skipped through the batched ownership projection shared with `facts_for`. Labels are fetched by metadata-only projections; no credentials, provider tokens, or guessed provider account names are returned. An empty inventory is `[]`. These facts never grant execution authority.

Personal credential catalogs, including OAuth/device-code/API-key providers with `requires_user_credential=false`, receive hosted links. Explicit platform-key requests create unified connections in one step. Other non-hosted requests retain the legacy one-step connector, including no-auth and internal master-credential catalogs. Its existing-active-connection conflict returns successful `status: already_connected`, catalog ID/slug, and existing facts: say it is already connected in one short line because there is no separate account to add. Repeated no-auth connects do not create duplicate unified connections. Unsupported SSH flows and inactive/unconfigured providers return a non-link `connect_unavailable` result with the same facts. A catalog without `provider_config_id` returns `provider_requirement_only` only when it has a `required: true` provider requirement and `requires_user_credential=false`; an admin must link that provider before hosted sign-in can work. Optional requirements do not block setup, and catalogs collecting their own credential keep the hosted API-key form. Other connect failures return sanitized `connect_failed` plus facts. External MCP clients retain their existing response and routing contract.

Specialists never mint links, even in routed mode. Their refusal includes only same-catalog connection facts already within the key's effective grants (including active auto/platform rows only when authentication grants them) and asks the owner to have NyxBot perform setup, followed by a separate specialist grant; direct specialist work never transfers automatically to NyxBot. An org-owned specialist thread keeps the acting member as its key owner, while the owner-bound grant resolver limits its connection IDs to the agent organization's own rows; personal or other-organization rows are excluded. Guests receive no inventory. Organization cards retain exact operation approval and current connection facts; their `connect_own` is setup guidance, not a minted link or approval. When the owner requests personal setup, use the connect tool immediately with its existing-connection narration. Unsupported hosted card offers share the connect tool's reason codes; `no_separate_account` instead explains the one-step setup contract. Plugins Connect/Connect your own uses the existing hosted modal. Manage remains; Advanced setup handles SSH/custom/node routing. Hosted preview carries the declared credential fields so a failed catalog/pricing lookup cannot hide them (clients retain catalog fallback for older servers). Web and mobile hosted credential forms render declared token-exchange fields separately (for example, App ID and App Secret), then submit one JSON credential. Lark/Feishu startup corrects only exact prior system-seed instructions, preserving admin text and explicit clears.

`assistant:hosted-connect-intent-v1` activates stored intent locks for assistant personal-credential links (MCP and Plugins Connect your own; plain Plugins Connect is an ordinary link). Platform-key and credential-free assistant connects stay one-step. Preview shows the lock, and completion/resume reject overrides. Legacy and non-assistant links retain their contract. Use compatible readers/UI; observed support from every live writer/completer gates automatic activation without roster/drain declarations. Old readers that ignore the stored lock remain incompatible. See [service execution](../NYXBOT_SERVICE_EXECUTION.md) and [rollout readiness](../SECURITY_ROLLOUT_READINESS.md).

For personal setup, chat MCP returns a public `nyx_clk_ref_<link UUID>` in
`connect_url`. Before publishing it, the issuer appends the UUID, catalog
name and slug to the owner's exact live, unstopped conversation turn. If this
write fails or loses its turn, the issuer cancels the new link. The last eight
entries survive activity eviction and transfer to completed, failed and
stopped replies. They control web presentation only. Each issued reference
works independently, including during the issuing turn and after transcript
deletion, until the link's ordinary lifecycle ends. For a first-party human,
the server checks the link's exact owner and verifies the stored token hash
against a domain-separated HMAC of owner and link UUID.
Replicas must share the same stable key used for custom link idempotency.
Chat text, checkpoints and audit data never need the secret. Text-only
delivery, groups and automations still depend on copying the public URL.
External MCP responses retain their original contract.

### Shared-agent transport continuations

Private shared-agent turns use the recipient's key and payer through exact pool
selection, managed execution and async results. A durable watch may resume only
its declared operations on its original connection with its original consent
claim; ordinary idle thread keys still refuse execution. Stop cancels watches,
and share/behavior/credential/approval-policy drift invalidates later effects.
The new readiness capability, supported transports and rollback inventory are
specified in [Shared agents §11–12](12-shared-agents-and-groups.md#11-compatibility-flag-and-rollback).
Private voice tasks stay in recipient-owned hidden child threads without gaining
automation authority. Channel posting targets only the recipient's explicitly
allowed destinations and rechecks rights between parts. Guest billing and group
membership/handoff rules are unchanged.

### Live model consent and voice Retry (#2142)

Workspace/specialist access-mode changes apply to subsequent actions in an
in-flight turn. They do not revoke already admitted model inference. Model-only
consent compares the same live connection/credential/grant projection under each
known action mode, accepting legacy persisted digests without rewriting them.
Action confirmations still bind the exact effective mode. A genuine model
connection/authority change refuses with HTTP 403, `model_authority_changed`
(12104), records a denied service request, and produces a fixed actionable turn
failure instead of a retryable generic 409. Old replicas retain their former
mode-change behavior until upgraded; storage remains readable by both versions.

For direct model callbacks, local `service_priority_required`,
`service_selection_required` and `service_target_selection_required` refusals
return HTTP 403 before provider dispatch. The current attempt records the
closed reason. A matching generic engine failure becomes
`model_connection_required` with instructions for selecting a connection.
Provider 409s and consent cards retain their existing handling.
See [connection order](../NYXBOT_SERVICE_EXECUTION.md#order-and-exact-targets).

Visible voice results retain the hidden reply's exact activity count and retry
ancestry. Retry accepts a voice input only through its owner/thread/turn-bound
VoiceRequest and exact published result identity. A shared transactional request
claim prevents independent retries of the visible and hidden replies. It also
marks both messages so older replicas observe the same fence. Completed
action digests remain fenced by `retry_duplicate_action`; missing/uncertain legacy
activity evidence still requires review rather than replay.

### Org-specialist channel execution

`org_specialist` channel bindings add authenticated per-actor execution without
changing personal/shared-agent lanes. Member DMs use the member's org-agent
home; group/topic turns use hidden per-actor conversations over one public
transcript. A default-off, admin-enabled guest policy intersects agent grants
and guest operation scopes; the org pays this exact guest lane, including
platform model credentials, under a daily exact reservation cap. Hidden model
setup carries the same verified org origin and payer, with no user-supplied
model/credential choices. The provider admin is only the transport principal.
Readiness, live sender/agent/binding checks and source fences apply on every
turn, key use and delivery. See the [channel contract](09-nyxbot-orchestrator.md#organization-specialists-on-channel-bots).


### Approval-gated activity outcomes (#2315)

New turn activities can carry `decision: { kind, id, state }`. The link is written
only by NyxID's acknowledgement, execution-permission or proxy approval gate.
It contains identifiers and closed states only, never tool input/output. The
legacy activity `status` is retained for mixed fleets; the MCP `isError` result,
result digest and continuation loop-guard digest are unchanged. New clients use
the decision projection when present. Rows without it keep their existing UI.

History batches the linked IDs and projects their current state: `waiting`,
`allowed`, `denied`, `expired`, `completed`, `failed`, `cancelled`, or
`unavailable`. Allow means permission, not completion. Exact card consumption
records the executing conversation/turn/activity; only that occurrence's result
can confirm completion. A successful unrelated continuation does not count.
Authored skills require the reviewed revision's pinned publication. Machine
jobs require their live job receipt. Execution-permission proposals v1–v4 use
their retained occurrence and metadata-only response outcome; receipt completion
alone does not prove HTTP success. Native permission-key MCP also uses its
trusted tool-outcome marker, since HTTP 200 can carry a tool failure. No payload
or retained result is decrypted for presentation. Missing/old outcome evidence stays unconfirmed.

Web and mobile show “Waiting for approval”, “Completed after approval”,
“Declined” or “Approval expired” with matching counts. A linked card is counted
once even when it also appears as a receipt. Actual execution failures remain
failed; a gated call is never counted as a generic failed action. Stop does not
erase confirmed effects, and interrupted execution without a confirmed result
never becomes success. Raw HTTP calls add an activity only when a decision gate
runs; ordinary model callbacks add neither an activity nor a presentation read.
A WebSocket/CONNECT handshake alone does not confirm stream completion.

Shared-recipient connection-consent steps use the same optional decision metadata, scoped to the acting person. Once, Always and a consumed consent mean allowed, not proven execution; revoked or missing evidence remains unavailable.

### Service tool outcomes

The optional `TurnActivity.action_class` is `read` or `change`. Native
calls record the class from the tool and arguments at start, including the
decoded target of `nyx__call_tool`. A connected call stores the prepared
operation's class, including method overrides, with its final outcome.
Cancelling an image draft records a change even though it needs no write
approval. A program records `read` only when it reports zero changes and
is not waiting. Otherwise its class stays absent. Failure to decode native
arguments or validate a team tool's arguments records `invalid_request`
before dispatch and clears any provisional read class. Labels and error
text never supply a class.

Reads have no effect. A completed call with an unknown class counts as a
change for compatibility. A failed call has no effect if its recorded stage
proves it never reached the provider or a complete provider response proves
refusal. A downstream 4xx requires a recorded class because older writes
could follow redirects. A lost response body cannot prove refusal. An
unfinished change or unclassified call remains uncertain regardless of the
turn error.

Service tool calls made with a chat credential record an optional, metadata-only
`service_outcome` object (`{stage, downstream_status?, error_code?, operation?, connection_id?}`)
on `TurnActivity`, `AssistantToolResult` (outside `data_encrypted`), and history
`ActivityResponse` entries (`conversation.active_turn.activities` and
`messages[].activities`).

- `stage` is written through a closed eight-value enum stored as a string:
  `downstream`, `response_body`, `policy_refusal`, `invalid_request`,
  `connection_unavailable`, `transport_unreachable`, `transport_unknown`, and
  `turn_stopped`.
- `downstream_status` records only a received wire HTTP status line. Pre-dispatch
  refusals, `AssistantPolicy` responses, and no-response transport errors always
  omit `downstream_status`. Post-status body read, size, UTF-8, synthetic file
  receipt, and retention failures use `stage: "response_body"` while preserving
  the received wire `downstream_status`. An unconfirmed image publication or
  supervisor write with a wire response also uses `response_body` with
  `response_validation_failed`, even when the provider returned HTTP 200.
  The same classification preserves the final status of an unsuccessful
  redirect chain for a change. A later hop cannot prove the original change
  was refused. A failed connection after a redirect or a service result
  without a wire status uses `transport_unknown`. Only an explicit local
  refusal can establish a policy refusal.
- `error_code` uses a closed server-owned allowlist. Downstream product codes are
  parsed only from non-2xx, non-HTML JSON bodies of at most 64 KiB; unknown
  provider codes yield no `error_code` while retaining `downstream_status`.
- A missing or ended required provider connection fails before dispatch with
  `connection_unavailable` and `provider_connection_required` or
  `provider_connection_ended`. A temporary provider failure or an inconclusive
  check also prevents dispatch. These use `transport_unreachable` with
  `provider_temporarily_unavailable` or `provider_connection_check_failed`.
  Only a missing or ended connection prompts the person to connect. This
  includes managed APEX sign-in and [terminal refresh refusals](../AI_SERVICES_ARCHITECTURE.md#legacy-provider-credentials).
  The text uses the public provider name when available. The name has no
  effect on the stage or error code and stays out of the structured outcome.
  Argument validation keeps `invalid_request` and `invalid_tool_arguments`.
  None of these failures has a downstream status.
- `operation` is the resolved published operation name (or `request` for generic
  proxy tools), subject to credential-shaped redaction and the 120-scalar
  activity-label cap.
- `connection_id` is the exact `UserService._id` for user-managed connections. It
  is omitted from both model-visible outcomes and stored activities/retained
  results on personal channel guest and organization channel guest turns. For
  other chat callers, it is included only when the same caller's
  `nyx__search_tools` discovery chain would expose that connection's ID.
- Model-visible delivery attaches `structuredContent.nyxid_service_outcome` on
  MCP `CallToolResult` for chat callers only; non-chat MCP callers never receive
  it. It is merged into one `structuredContent` object alongside
  `nyxid_invocation_diagnostic` when both exist. `ToolResultDigest` is computed
  before attaching `structuredContent`, and the outcome is never part of
  `ToolResponse.text`, `content[0].text`, exact-approval receipt digests or retry
  identity.
- Credentials, identity/delegation assertions, request arguments, generic-proxy
  paths, headers, response bodies, and arbitrary provider error text are never
  recorded in `service_outcome`.
- `turn_stopped` is recorded only when a call's own completion observes the stop;
  turn settlement does not invent `service_outcome` for still-running activities.
- Optional fields use serde defaults and are omitted when absent. Older
  replicas can drop `service_outcome` at settlement, which can leave the
  effect uncertain and require review before Retry. A failed reply says
  “Nothing was changed” only when the stored record proves it.

### Suggested setup and title language (#2312 / #2313)

Connection-first Home suggestions resolve real provider choices before a chat
starts, through the existing hosted connect flow (see `NYXBOT_FIRST_RUN.md`).
The server returns only currently connectable catalog options, and reuses a
verified existing connection instead of asking to add another one. With neither
an existing connection nor a connectable provider, clients start the original
suggestion prompt so NyxBot can guide setup.

First-party turn requests may send `Accept-Language`, a bounded language tag.
Web reads the active UI locale from the shared i18next instance, including live
language switches; native sends its device locale. A first-party owner message also
updates the optional `workspace_notice_language` in the same transaction for
[workspace question and failure notices](14-guild.md#answers-from-a-private-chat).
This display preference never enters agent instructions. Only the first owner input
captures the title hint as the optional
`AssistantConversation.title_language`, in the turn-admission transaction. It is
not forwarded to NyxAgent or included in executable instructions. The isolated,
tool-free utility title request has a separate `ui_language` fallback hint.
The first user message determines the title's language. Only when that language
is unclear (for example names, numbers, code or URLs) may the UI hint supply it;
the assistant reply never determines it. Existing provisional titles, rename
fences and legacy rows retain their behavior. Unknown headers/optional fields are safe across
mixed replicas; old replicas do not enforce the new title-language hint.

Retained execution-permission updates use the exact request ID, independently of
owner-action acknowledgements. Repeated calls for the same prepared effect in
the same task join its receipt; a later owner task can be a distinct request.
A batch of retained-result wake events appears as one notice with the number of
distinct requests. Its reply groups unapproved requests by their actual state
(denied, expired, cancelled or still pending), preserving each request ID. It
does not repeat an indistinguishable failure sentence per request. Completed
provider results and uncertain outcomes retain their existing receipt handling;
settlement still marks every delivered request individually. This presentation
also applies to queued wakes written by older replicas, without changing their
stored identities or authority.

### Owner settings tools and live updates

NyxBot alone exposes `nyxid__get_settings`, `nyxid__update_settings` and
`nyxid__settings_link`; specialists and guests cannot use this owner lane.
`get_settings` is Read and returns panel settings, numeric server bounds and
section URLs, without voice preferences or the legacy approval switch. The
`settings_link` accepts optional `section` for NyxBot settings, Account Settings
(and its existing category areas), agent details, Billing and Usage. Each area has
a closed vocabulary drift-tested against the frontend; cross-area and unknown
sections reject validation. Agent details accepts only `overview`, `grants`,
`skills`, `memory` and `channels`. Account settings includes `notifications`;
its editor loads on first visit and bare notifications links retain
`/approvals/settings`. Omitting section preserves the existing destination.
Sections add links only: account security, profile, billing and agent overrides
keep their existing human actions. Pages contain related forms or lists; short
choices edit inline. Permissions includes specialist requests, Tasks all five
limits plus the human-only, feature-gated built-in specialist skills preference, and Automations timezone/budgets. Removed section IDs reject tool
validation; old browser URLs normalize to a surviving ancestor. See the
[frontend navigation contract](05-frontend-ui.md#account-and-billing-section-navigation).

`update_settings` is a Change under the existing permission classifier. It
accepts a nonempty partial panel patch, uses REST validation and server bounds,
and audits actual changes through the shared settings audit service. See the
[orchestrator contract](09-nyxbot-orchestrator.md#owner-settings-tool-contract)
for fields, sparse push updates and authority restrictions. Only owner-requested
changes belong in the prompt. NyxBot can tighten its approval mode or deny
specialist requests; widening authority returns a stable error and owner page
URL before any write or confirmation card. Per-agent overrides remain human-only.

The owner live stream watches `assistant_settings` and emits an identifier-free
`settings` frame only to that row's owner. The frontend invalidates the owner
settings query, preserving dirty drafts while refreshing pristine fields. This
also covers a panel opened over a workspace page without an active chat.
