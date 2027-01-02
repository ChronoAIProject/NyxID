# CMA session status cards

Active CMA sessions appear automatically **only in the NyxID conversation that
originated the verified CMA receipt**. A CMA glyph and live activity dot in that
conversation's header identify current CMA work. Unrelated chats and account
inventory never establish attribution.

Each compact card leads with the CMA glyph and actual task title, followed by
one line labelled **Agent:** for the overall agent status and its stream connection.
One **Submission details** disclosure contains the **Request status** section
and metadata for all submitted requests. It starts collapsed. Each request is
tracked separately, so a
newer queued request can appear alongside an older request still running. A
tight shared list shows the three newest
public actions; **Show all N actions** expands the bounded 30-action history.
The **View execution** clipboard-list icon, source chat, supplied CMA link, pin, and minimise
controls share the header. Execution access remains available while minimised.
Each icon has a state-aware tooltip available on hover and keyboard focus.
The compact action list and Session details use spacing without internal
horizontal dividers.
Motion identifies the latest reported running action while the agent is working
or starting. Other action markers and the request rows stay static, preserving
their reported statuses. Queued requests use a clock. The overall agent status
provides the single busy indicator when the card is minimised or no running
action has been reported. Reduced-motion preferences disable the spin.
The solid **Pinned** control, filled pin icon, and unpin tooltip identify global
monitoring. **Pin CMA session** makes that card
available in other chats and on every other page. Assistant pages reuse the
shared preview column; other pages use a bounded floating stack. **Unpin CMA
session** immediately restores source-only visibility. Pins and minimise
preferences are account-bound, survive reload and navigation, and are cleared
on logout or account changes. Preferences contain only connection/session IDs
and booleans, never titles, task data, events, or credentials. Version-2 minimise
preferences migrate; obsolete version-1 inventory pins are discarded.

**Open source chat** links to the server-recorded conversation and specialist,
including NyxBot's agent identity. **View in CMA** is available only when CMA
supplies a valid `callback_url`. Both the operation receipt and live session card
use the same browser-link validation: absolute HTTP(S), a hostname, no userinfo,
control characters, whitespace, backslashes, query, fragment, or cloud metadata
endpoint. Valid supplied HTTP(S) scheme, host, port, and path are preserved
verbatim, including their original casing. External
links use `target="_blank" rel="noopener noreferrer"`; NyxID never derives a CMA
UI URL or fetches the callback.
For preview cards, a callback supplied by the current agent-detail response takes
precedence over the receipt's stored link. Omission retains the receipt link;
explicit null, invalid, or non-string detail values hide it.

One account-bound provider above the router owns discovery and streams. Rendering
a header indicator, docking a card, pinning, or changing routes cannot create a
second stream. Removing a visible session, unpinning away from its source, or
changing accounts aborts its observer and pending requests. Refreshing receipt
objects does not restart a live stream.
Pinning an already visible, authorized session immediately carries that exact
account/connection/agent observation into the pin query while its receipt refresh
is pending. Same-document navigation keeps the card and stream running through
a slow refresh. This does not promote an unseen pin or another account's data;
a confirmed withdrawn receipt removes it. Each changed pin selection refreshes
immediately, including when that selection has an older empty cache entry or prior error.
The promotion survives retryable outages and is consumed by the first
authoritative refresh result. Successful withdrawal or
an authorization denial clears it permanently until a fresh visible source is
explicitly pinned again; an old successful pin cache cannot revive work after
unpin/repin.

On desktop CMA joins the existing preview-card stack. Machine and CMA cards
share one scrolling column, its saved width, and its resize divider. Each CMA
card aligns left within its container, fills the available width up to 500px,
and uses the machine card's surface, spacing, and shadow with rounded corners;
it does not create another column. Below the `lg` breakpoint, cards use
the machine's inline border and surface and sit above chat in a scrolling area
whose height shrinks when the keyboard opens; the
conversation and composer remain available. **Minimise** retains the title,
task status, stream connection, and latest action. **Maximise** restores the
action list. Streaming continues in both states, and connection errors and
reconnect remain available.
The header stays outside the card's internal scrolling body. Status, recovery
messages, Reconnect, and activity share that body, so touch scrolling and keyboard
focus can reach recovery even at a short keyboard viewport or while minimised.
The **Session details** button expands labelled connection and session-ID
fields and a detailed last-activity timestamp. Its chevron follows the expanded state, and opening the disclosure
scrolls those fields into view within the card without scrolling the chat.

## Verified origin and ownership

The compiled CMA async-operation adapter supplies authenticated receipts through
the existing MCP admission/dispatch path. Admission captures the exact default
personal connection identity. After successful submission or an authenticated
status observation establishes the CMA agent ID, NyxID records an
`assistant_cma_session_origins` row with the owner, service/connection, remote
agent, original conversation, turn, specialist, and validated callback. Creation
and response operations require an observed agent ID; their request arguments
cannot supply one. Agent-input receipts bind the successfully called resource.
The earliest verified invocation retains its origin when later turns or chats
reuse the same remote session, including when observations arrive out of order.
Attribution outlives the async watch's retention and is removed with the source
conversation or personal-account erasure. Persistence uses the existing DB-only
transaction runner, the personal erasure admission fence, and a write to the
same source conversation row that deletion removes. Held observations cannot
recreate a deleted source or write after erasure acceptance. Current-turn guest
state does not revoke a previously owner-admitted invocation.
Origin writes and the post-submission metadata read are optional, bounded, and
isolated from provider execution/delivery. A later authenticated observation can
repair a failed write; no metadata failure redispatches the provider request.
Diagnostics are static and throttled, without provider bodies or credential data.

Only the exact personal default connection is supported by this observer.
Shared-agent, group, guest, scheduled-invocation, organization-owned,
node-routed (including catalog node bindings), platform-key, target-specific,
and agent-credential-override paths
remain outside automatic session discovery. Thread operation receipts use the
assets preview area and follow the dedicated card layout, minimise control and
metadata disclosure independently of automatic session discovery. Unconfirmed
submissions show recorded status without a live stream, actions or pin.
Matching live cards retain per-request status, notices and metadata together
inside one **Submission details** disclosure. Request rows have no nested
disclosures. **Session details** continues to hold shared agent information.
Their single header execution icon opens a panel focused on the newest pending
verified request, or
the newest verified request if none is pending. It uses the verified local Agent
reference, never the remote session ID. Request rows and unmatched submission
history initially show three items; older items are revealed three at a time.
Live sessions precede submission history in the shared assets area.
Legacy receipts without the new server identity remain
unattributed; no migration guesses their origin. Unrelated sessions created
outside NyxID do not appear automatically.

The read-only `GET /api/v1/assistant/nyxagent/cma-sessions` projection accepts a
`conversation`, up to 50 comma-separated `pins` (`<connection UUID>:<agt_id>`),
and an optional `after` cursor. These are selectors, never authority. Each
50-row page is owner-filtered and rechecks private-history access, active personal
connection ownership, destination, credential identity/epoch, and routing
configuration (credential binding, stored headers, identity propagation, auth,
token exchange, and node configuration); binding lookups are reused within the
request. Labels and lazy OAuth refresh do not change identity. It returns only
minimal link metadata, with no credential or operation-result material. A
changed credential/destination cannot inherit an earlier attribution. A missing
or inaccessible source is excluded even for a persisted pin.

`discover=true` returns at most 50 eligible personal connections per page,
with their real endpoint labels and slugs. Connection discovery uses indexed
owner/service/source existence checks, never walks historical agents, and has
bounded database deadlines. `agents` intersects up to 50 exact connection/agent
candidates with the source/pin scope. The browser requests CMA's supported
single-status filters (`starting`, `working`, `waiting_approval`, `paused`)
separately, follows advancing active-inventory cursors, and joins each page to
these receipts **before** applying the 50-card limit. Terminal history and
unattributed active inventory cannot consume card slots. Pins use a separate
exact receipt query, ahead of the final limit, independent of inventory order
or inventory outages. Inventory is only a candidate source, never origin evidence.

Discovery polls every 15 seconds with a 30-second outer request deadline and a
25-second collection budget. It follows at most 100 connection pages and 100
pages per active status/connection, rejecting repeated cursors. Candidate pages
are joined before counting toward the 50-card limit. At most three connections
are probed concurrently, with a ten-second deadline per source connection.
A collection deadline returns completed peer observations and preserves known
denials, rather than discarding the entire poll. Ephemeral account/source-scoped
scheduling resumes at the next unvisited eligible connection/page on the next
poll; slow early connections cannot permanently starve later connections.
Previous source observations have their exact receipts refreshed independently
of the current inventory position. No historical terminal inventory is scanned.
A denied or unsupported connection clears only its own observations; healthy
connections continue updating. Retryable route/inventory failures retain prior
observations for that same
source/account/connection and newly completed candidates already joined to valid
receipts. A later denial clears all results from its connection, including
earlier pages; a successful complete inventory withdraws absent work. Pin route failures
are isolated using independently refreshed exact pin receipts. Their route budget
is shared across all selected connections within the collection budget, including
time spent reading receipts, so later pins also get a probe. Pins do not depend
on active inventory succeeding. Caller cancellation and account changes abort
the collection; backend session 401 handling remains authoritative.
There is no source discovery without a selected source conversation, and no pin
query without pins. Up to 100 authorized source/pin candidates receive detail checks: active
candidates every five seconds and confirmed inactive pins every 15 seconds.
The final 50-card limit follows active-detail filtering, so inactive pins cannot
consume source-card slots. Only rendered cards own streams. Confirmed idle/terminal detail, withdrawn receipt authorization,
and 401/403/404 detail responses remove cards and cancel their observers.
Retryable network, timeout, 429, and 5xx refresh failures retain the last valid
observation for the same account and scope. No placeholder data crosses account
or source query keys. Pins alone never authorize observation.

## Connection contract

The underlying event protocol was previously verified against CMA commit
[`80ab60e1e66bbd47fe4612ac6be5a7bf802e19a6`](https://github.com/ChronoAIProject/cma/tree/80ab60e1e66bbd47fe4612ac6be5a7bf802e19a6),
particularly `docs/API_Agent_Events_V2.md`, `docs/API_REST.md`,
`api/crates/layer1-public/src/agent_v2/{head,shapes,stream}.rs`, and
`api/crates/layer2-core/src/sandbox/agent_io/event.rs`.

Rechecked against CMA commit
[`9b2994c2d08cbcd618435a16891c54c76bec66bc`](https://github.com/ChronoAIProject/cma/tree/9b2994c2d08cbcd618435a16891c54c76bec66bc)
on 2026-11-04. The current public event vocabulary still supplies the status,
turn, tool-title/status, approval, authentication, and title-change fields used
by the card. Read-only calls through the connected CMA tool gateway also
successfully returned a real Agent list, a v2 event head, and a finite v2 SSE
replay (`follow=false`). That replay contained 50 durable events, including
`status_changed`, `turn_started`, and `turn_completed`. The sampled session had
no tool events, so tool-summary fields were verified against current source,
not observed in that live sample.

An earlier read-only browser integration check mounted the card component
against the deployed NyxID REST proxy using the existing CLI credential on the
local test server. It discovered three real active sessions, received successful
detail/head/follow responses, displayed live stream connections, and exercised
minimise/maximise and session details. The harness rejected non-GET requests.
That check verified the earlier component and deployed proxy together; it did
not test web login/cookie authentication or start a new task to exercise live
tool updates. It preceded server-origin receipts and pins. The current changes
are covered by local server and browser fixtures, without a new live CMA task.

The local preview's website-review title and action descriptions are authored
sample fixtures. In the actual observer, task labels are deterministic mappings
of returned CMA statuses/events and action descriptions come from CMA's
`tool_started.title` / `tool_updated.title`, with a generic fallback when an
update has no known title. No NyxID model generates progress descriptions.
Connecting/Live/Reconnecting/Disconnected describe the local stream connection.

Connections come only from verified receipts for the compiled catalog `cma`
adapter. The exact connection's proxied OpenAPI document must advertise these
GET routes:

| Operation | Canonical CMA route |
| --- | --- |
| Read session | `/api/v1/agents/{id}` |
| Capture event head | `/api/v2/agents/{agent_id}/events/head` |
| Follow recorded events | `/api/v2/agents/{agent_id}/events?after_cursor=…&follow=true` |

The route resolver also recognizes the CMA agents-list path in the configured
spec; source discovery calls it with one supported active status per request. When no OpenAPI document is
configured (404/501), it uses canonical routes. A configured document omitting
required routes is unsupported. Detail and event-head reads verify remote
identity. Requests use the existing authenticated REST proxy, current credential
resolution, access checks, and metering.

Agent list, detail, event-head and stream reads use
`/api/v1/proxy/s/{connection_slug}/{path}?_nyxid_via={connection_id}` with any
CMA query parameters alongside the selector. The slug and connection UUID come
from current source discovery or the exact authorized receipt for a pin or
historical request. The proxy resolves the selected active connection and
strips `_nyxid_via` before forwarding. A withdrawn connection drops out of
receipt discovery. If the same connection is re-enabled and still matches the
recorded authority, discovery can select it again. A replacement UUID cannot
inherit observation from a matching CMA Agent ID.

Configure the CMA service's base URL to the CMA API origin when its OpenAPI
paths include `/api/v1` and `/api/v2`. NyxID appends the advertised path to the
configured base URL. A base URL ending in `/api/v1` would duplicate that prefix
and cannot reach the sibling v2 API. An API origin with a shared deployment
prefix works when the advertised paths are relative to that prefix. All requests
use the discovered NyxID connection.

## Observation and recovery

The observer is independent of NyxBot's active turn and MCP tool-call lifecycle.
Discovery, observation, and reconnect issue GET requests only. They do not start
a CMA task, resend a prompt, or change how results enter the conversation.

On subscription, the browser captures the v2 event head and reads session detail.
If a turn is active, it follows from that turn's start cursor to reconstruct
current activity. Otherwise it starts at the captured head, avoiding old work.
For each durable `cma.agent.event`, it validates the agent ID, incarnation,
sequence, and agreement between the SSE ID and durable cursor. It applies the
event before advancing the reconnect cursor. Duplicate events are ignored;
unknown and withheld (`kind: null`) events still advance the cursor. A partial
frame never advances it.

The card projects public tool titles, tool status, turn outcomes, approval or
sign-in waits, pause, stop, deletion, and title changes. Messages, model text,
reasoning deltas, tool arguments, results, and approval details are not rendered.
Finishing a turn does not mark an unfinished tool as successful; its outcome
becomes unknown. An approval decision alone does not imply resumed work; the
card waits for a subsequent status or turn event. History and live gaps produce
a notice.

Transport state is displayed independently as Connecting, Live, Reconnecting,
or Disconnected. A lost connection retains the last observed task state.
Transient network failures, 429s, and 5xx responses retry the GET follow from
the last applied cursor with a 1–30 second backoff. Initial reads/headers have a
30-second deadline; an idle stream has a 90-second deadline. Authorization
failures, a missing session, incarnation conflicts, and malformed or foreign
events stop automatic observation and expose an explicit reconnect action.
A downstream 401 does not sign the person out of NyxID. Account identity is
checked before requests and before applying responses; removing inactive
sessions, leaving an unpinned source, and account changes abort the subscription.
Pinned subscriptions continue across routes.
Discovery requests also have a 30-second deadline. Route discovery is cached for
five minutes per account and connection.

A successful provisioning receipt identifies the Agent. During registration,
the personal watch checks that Agent's initial task under the existing leased
observer authority. A watch without evidence of an initial task keeps the
provisioning receipt. A mounted history card without a recorded task outcome
reauthorizes the exact owner, source conversation, connection and
Agent, then reads that Agent directly. A live card for the same verified source
uses its existing Agent detail read for the request row. CMA exposes
`bootstrap.operation_id` only during early startup. When supplied, it must match
the recorded lifecycle operation ID. For `first_message.purpose: task`, the
first-message state determines pending, completed or failed status.
`recovery_required` and unfinished tasks on a `failed`, `stopped` or `deleted`
Agent show **Needs attention**. A durable completed or failed task result takes
precedence over the Agent status. Setup, missing task evidence and lineage
mismatches retain the recorded receipt status.

When the watch observes a first task, history includes its bounded `first_task`
status. A pending task keeps the original watch open. An Agent waiting for
approval during that task produces a separate nonterminal notice. The watch
uses the existing authorized transcript GET only for a terminal first message.
The transcript must name the same Agent and contain the exact positive
`first_message.turn_sequence`. Only a completed turn's last assistant message
can supply the answer. A failed task with an interrupted turn is cancelled.
The first terminal observation starts a 60-second grace period for a missing
or unfinished turn or a completed turn with no assistant message. The existing
poll schedule and watch deadline apply. After that period missing output
returns `result_unavailable` and an unconfirmed interruption stays a failure.
A conflicting transcript or oversized answer fails immediately. A completed task
that asks a question passes that question to the user like any other answer.
The [watch result rules](09-nyxbot-orchestrator.md) govern encryption, size,
expiry and delivery. After timeout an explicit request uses the original
lifecycle ID, its Agent and that same transcript turn under live permissions.

For receipts without a recorded task outcome, pending initial tasks and
retryable read failures poll every 15 seconds in a mounted history card. A terminal result, **Needs attention**, missing task
evidence or definitive denial stops that polling. A withdrawn receipt or
definitive denial renders the recorded receipt status. Remounting, including
after reload, checks current authorization and reads CMA's durable evidence
again. These browser reads leave watch state unchanged.
[CMA `agent_openapi_shapes.rs`](https://github.com/ChronoAIProject/cma/blob/7fc711bd427338d85ad1bc645522808af26a66de/api/crates/layer1-public/src/rest/agent_openapi_shapes.rs)
[CMA `lifecycle_bootstrap.rs`](https://github.com/ChronoAIProject/cma/blob/7fc711bd427338d85ad1bc645522808af26a66de/api/crates/layer2-core/src/sandbox/lifecycle_bootstrap.rs#L54-L66)
[CMA `first_message.rs`](https://github.com/ChronoAIProject/cma/blob/7fc711bd427338d85ad1bc645522808af26a66de/api/crates/layer2-core/src/sandbox/first_message.rs)

Cards provide status and action summaries; desktop control and CMA approval
actions remain separate capabilities.

## Implementation and checks

- `backend/src/services/cma_session_origin.rs` and its model: immutable source
  receipts, personal connection identity, bounded owner-authorized projection.
- `backend/src/handlers/cma_sessions.rs`: additive minimal projection DTOs.
- `frontend/src/components/assistant/cma-session-provider.tsx`: one observer
  lifetime across routes, shared with cards and the source-session indicator.
  Route children stay mounted across sign-in, account replacement and logout;
  only the account-scoped observer resets. Observations publish before paint.
- `frontend/src/components/assistant/cma-session-card.tsx`: responsive cards,
  pin/minimise controls, source and external navigation, global floating stack.
- `frontend/src/hooks/use-cma-session.ts`, `frontend/src/lib/assistant/cma-session-api.ts`,
  and `frontend/src/lib/assistant/cma-session-events.ts`: scoped polling, proxy
  requests, recovery, SSE projection.
- `frontend/src/stores/cma-session-store.ts`: bounded account preferences/reset.
- Regression tests cover server receipt ownership and original source retention,
  absent attribution, guest/group exclusion, connection changes, scoped/pinned
  projection, source deletion, source/other-page visibility, reload and unpin,
  specialist deep links, supplied callback validation, account reset, stream
  cancellation, app-login return URLs (including password-MFA to app login),
  and existing replay/cursor behavior.
- `frontend/e2e/cma-session.spec.ts` exercises the real UI against HTTP fixtures,
  including the shared machine/CMA column, mobile keyboard/layout, disclosure
  controls, cross-page pins, slow pin refresh without stream restart, and
  clickable/keyboard-reachable recovery at short viewport heights. A historical
  receipt fixture covers terminal recovery after reload and a withdrawn connection.
  Multi-connection
  API regressions distinguish denial from transient route/list failures and
  receipt withdrawal. These fixtures establish no live CMA connection.
- `frontend/e2e/login-redirect.spec.ts` checks app approval and password-MFA to
  app login against HTTP fixtures, preserving the absolute `return_to` and its
  assistant conversation query through profile restoration.

## Catalog domain changes and auto-connected services

NyxID-owned, auto-provisioned HTTP connections follow the current catalog target
at proxy resolution. Reconciliation also updates the stored endpoint and inherited
OpenAPI URL, keeping connection and endpoint IDs unchanged. This applies to all
catalog services, including CMA and cmaeg; it does not rewrite explicit/custom,
user-credential, gateway-provider or node destinations. Reconciliation runs during
normal auto-provisioning (key listing, login and device approval), catalog URL/spec
updates, and startup. Matching proxy snapshots add no database reads. Reconciliation
batches connection, endpoint and catalog reads, and starts transactions only for
mismatches; consistent pages perform no writes. Per-owner repair failures are
logged without failing listing/login/approval. Admin updates return without waiting
for repair: catalog updates and startup schedule bounded background passes with a
five-minute limit. Live resolution already follows the catalog while repair runs.
Repairs emit only identifier/changed-field audit metadata.

NyxBot's cmaeg transport already resolves its target directly from the catalog;
ordinary cmaeg proxy connections now follow catalog moves too. No user needs to
delete or reconnect an auto-connected service.

CMA still checks that the resolved connection targets the current catalog
deployment at admission and immediately before sending. A mismatched explicit
connection returns the existing `cma_configuration_required` conflict with the
connection ID to inspect. Repair does not change credentials, key epochs, resource
IDs, idempotency keys or retained creation fingerprints. A retained creation bound
to the catalog **before** a domain move remains fenced against replay to the new
deployment. Preserve that request and reconcile its outcome; do not create another
request identity to bypass the fence. Endpoint-only repair under an unchanged
catalog leaves valid retained creations recoverable.

During a rolling upgrade, repaired rows work on old replicas too: old provisioning
skips existing connections and does not revert their URLs. Until reconciliation
visits a row, an old replica can still return the original conflict. The existing
CMA safety check remains enforced throughout rollout.

### Creation request encryption and writer cutover

CMA sandbox/agent creation does not require `CONTEXTUAL_RECORD_WRITES=true`.
Retained requests use the shared encrypted-field writer: legacy envelope encryption
with the default setting off, contextual encryption with it on. The existing
optional `request_context_version` on both creation and sandbox rows selects the
reader: absent/null means legacy and `3` means contextual. Unknown or mismatched
formats fail closed; readers never guess from ciphertext or retry another format.
Existing contextual rows remain readable with writes off. No plaintext request is
stored, and IDs, generations, idempotency keys and deployment fingerprints retain
their existing meaning. Same-key pending retries preserve the saved ciphertext;
only a proven-not-created retry replaces it and its marker together.

During a mixed deployment, an old replica refuses a new legacy-format sandbox
replay before any send: its marker check returns `cma_creation_recovery_unavailable`,
and its contextual decoder cannot decrypt legacy ciphertext. This leaves the
retained row and occupied slot intact for an upgraded replica. Receipt-only
reconciliation remains valid; it clears recovery material only on the existing
authoritative terminal evidence. Rolling back restores the creation/replay outage,
not a plaintext fallback or automatic deletion. Account purge still deletes both
owner-scoped record collections, while chat/watch cleanup does not discard an
unresolved creation.

This release does not enable writer cutover or disable legacy reads. The CMA
creation collections (`assistant_cma_sandboxes`, `assistant_cma_creations`) are in
the operator rewrap inventory with a dedicated CMA request adapter (see
[the encrypted field inventory](../security/ENCRYPTED_FIELD_INVENTORY.md)); retain
legacy reads until legacy pending requests have completed/been purged or the rewrap
has converted them. An inventory pass alone does not establish that these CMA rows
have been converted.

### Admin inspection of held account slots

Use a first-party human platform-admin session; this procedure does not require
the owner's optional CMA-management feature. Do not make a new creation attempt
or edit MongoDB to investigate a held reservation.

1. Find `cma_sandbox_slot_occupied` in the audit log. Its metadata identifies the
   owner, reservation, catalog service and holding class. New refusals keep the
   original HTTP 409/code 1004/message bytes. The owner receives the local
   reservation ID, holding class, creation time, release condition, `reason`
   (`cma_sandbox_account_slot_occupied`), and an actionable per-holding `hint` in
   `details`. A separate transactional TTL claim
   bounds these audits to one per owner/reservation/hour across upgraded replicas.
   A process-local cache suppresses looping clients before database work; the
   diagnostic never writes a reservation or creation document.
2. List `GET /api/v1/admin/cma-sandbox-reservations`, optionally with `owner_id`,
   admission `states`, and the returned `next_cursor` as `after`. Pages are at
   most 100. Rows include legacy slot holders and their matching creation facts,
   three revision/generation fences and known remote identities. No request
   bytes, ciphertext, idempotency keys or request hashes are exposed.
3. `POST .../{id}/inspect` uses only exact owner-authenticated CMA GETs for saved
   identities. It cannot replay, create, pause, delete or retire anything. Local
   writes are an admin-attributed audit only. No owner state, observation time,
   recovery cooldown or revision changes, including on failed reads. `exists` reports
   the ID and state; `proven_absent` cites durable `confirmed_not_created` evidence;
   `unknown` gives a closed reason. The exact historical refusal subtype is not
   retained in legacy rows and is therefore not claimed. `owner_retry_will_recover`
   means the original dispatched Sandbox creation is still inside the 23-hour
   window: the owner's next allocating create or original-request retry attempts
   recovery automatically. No admin replay is needed, and an unavailable CMA
   still leaves the slot held.
4. If the row already has its live NyxID sandbox, the refusal is correct: create
   Agents in that sandbox's workspace, or the owner retires it using the existing
   owner route. The admin resolver will not free a live associated slot.
5. For an unassociated row, `POST .../{id}/resolve` with `action: "associate"`,
   the exact `remote_sandbox_id`, and the inspection's `generation`, `revision`
   and `creation_revision` freshly checks CMA ownership/existence and binds it.
   A saved Sandbox receipt or exact operation/Agent lineage must tie that resource
   to this creation. Ownership alone is insufficient; `cma_creation_provenance_required`
   refuses an arbitrary same-owner sandbox. For `action: "release"`, those
   same fences and already durable non-creation proof are required; no evidence
   text from the caller is trusted. The existing no-resource transition clears
   recovery material atomically. Stale state requires another inspection; the
   personal-owner erasure fence applies to every resolution state change.

6. For a receipt-less direct Sandbox creation still holding a slot at least 23
   hours after its recorded first dispatch, use
   `POST .../{id}/release-empty-inventory`. Send the three inspected fences and
   a short audit reason, such as a support case reference. CMA must return the
   owner's complete sandbox inventory at the original catalog deployment. Every
   sandbox in any state other than `retired` must have a current NyxID link for
   that owner and service. An unknown live sandbox, incomplete page sequence or
   failed read keeps the slot held. Agent lifecycle creates normally use the
   permanent ledger and stay on the receipt-recovery path.

   After complete data loss, a platform administrator can include
   `cma_data_cleared_at` (RFC 3339). The administrator attests that at that
   moment CMA's servers were stopped, all open requests had ended and all
   CMA records were gone. NyxID cannot verify this statement. Creation
   through the proxy has no overall deadline. Wait at least 24 hours after
   the attested time before requesting release.

   This option applies to uncovered requests for a new Sandbox, including
   requests that also create an Agent. The slot must be in `creation_unknown`
   or `creation_in_progress` with no known Sandbox or Agent. The request must
   have been first sent at least 24 hours before the attested time. If no
   send time was recorded, the journal must have been created at least 24
   hours before it (`created_at`). The same margin applies to the reservation's
   `updated_at`, which advances on dispatch, replay and receipt storage.
   Any `last_observed` must predate the loss.

   Without a saved operation, the journal's `updated_at` must also be at
   least 24 hours before the loss. With an operation, NyxID ignores the
   journal's `updated_at`. The worker advances that timestamp,
   `recovery_checked_at` and both revisions before reading CMA, even when
   the read fails.

   NyxID checks the same active catalog service without comparing its current
   execution fingerprint to the one saved before the loss. If either record
   has an operation ID, NyxID first reads that exact lifecycle operation as
   the owner. The IDs must agree. Only HTTP 404 with a complete JSON problem
   whose `type` ends in `/problems/agent-lifecycle-operation-not-found` and
   whose `code` is `not_found` allows the inventory check to proceed. A missing
   route, a missing Sandbox or any returned operation keeps the slot held.
   The transaction clears the saved operation and audits
   the loss time and, when applicable, `"operation": "not_found"`.

   The release relies on present capacity. The inventory cannot establish
   whether the original create succeeded. The release transaction checks both
   revisions and the generation, clears both recovery envelopes, releases the
   slot, and records the admin's reason and inventory counts in the audit chain.

Inspection writes only `admin_cma_sandbox_reservation_inspected` under the admin
actor; resolution couples `admin_cma_sandbox_reservation_resolved` to its state
change transaction. The direct GET boundary uses owner authorization but bypasses
proxy metering, billing, service-request activity and owner proxy rate limiting.
Refused `/resolve` attempts also produce a best-effort metadata-only audit.
These operations do not change owner admission/replay/recovery behavior.

An unknown creation with no remote receipt may remain unresolvable through GETs.
The generic CMA command cache lasts 24 hours; NyxID bounds replay to 23 hours and
admin inspection never replays. A 404, list omission, timeout, failed lifecycle or
expired cache proves no absence. CMA would need an owner-authenticated lookup of
the exact creation identity (owner, deployment, operation, original idempotency
identity and request fingerprint) returning either the durable operation/resource
receipt or authoritative never-created/no-pending-work evidence. Such negative
evidence must fence late or concurrent admission under the same identity; an
expired cache lookup alone is insufficient. For rows outside the inventory-release
criteria, the slot stays occupied pending a receipt or authoritative absence evidence. See [API](../API.md#admin-cma-sandbox-reservations).

The read contract was checked against CMA commit
`259c26cf5be0837f0f8ee4d400380e7608fb0301`: `api/crates/layer1-public/src/rest/idempotency.rs`
(retention and durable-ledger distinction), `agents.rs` (lifecycle reads by ID),
and `sandboxes.rs` (Sandbox detail/list and mutation routes).

### Owner approval for CMA creation

When the CMA catalog service has [caller bindings](../OIDC.md#caller-binding-settings)
enabled and the owner has a live grant covering all services for that app,
creation follows the ordinary action policy and uses CMA's existing sign-in.
A named grant covering all five permissions and all connections required by
the current quota also follows ordinary policy. A continuation of an approved
card must still consume the exact action. With app consent available on every
serving replica, a private NyxBot turn missing the required access
requires a creation card even in Full access. Check the running user turn,
owner, conversation and credential before issuing the card. A background task, schedule, webhook, guest or shared
thread cannot offer this grant. Bind the card to the deployment, connection,
method, path and body digest, including the requested parent. Use the same
[quota and connection checks](14-guild.md#personal-cma-agents) as the form.
If a required connection is unavailable, NyxBot or the card names it
using the current quota and directs the owner to Services. The owner can
refresh the review after connecting the service.
The owner can [approve in the browser](../API.md#cma-creation-consent) after
the originating turn ends. The single-use action and explicit consent commit
together. An ordinary reply, voice decision or automatic approval cannot
authorize these permissions.

### Sandbox creation refusals

On an initial creation attempt, HTTP 409 with `code` or `error` equal to
`consent_required` and no resource or operation ID releases any reserved
place. This also applies to covered requests before admission. A lost reply
on an earlier send still requires recovery. In chat, show the owner the
NyxID review link built from the registered app and current CMA quota.
After approval repeat the original request with the same body, parent and
key. Reacquire a released place before sending. A confirmed refusal has
no operation to watch and produces no separate failure notification.
Do not use URLs or service names from the refusal.

A slot-allocating proxy request requires a JSON media type. The server checks the
effective Content-Type, including configured defaults, before reserving or
replaying. Both `application/json` and `application/*+json` accept parameters.
A local 415 identifies the header to correct.

For a direct Sandbox create, CMA caches the typed media-type refusal, JSON data
error and owner Sandbox limit under the owner, key and exact body. An exact
replay within the 23-hour window can settle those outcomes. A request-body read
error, authentication failure or route rate limit can also precede CMA's key
lookup. Those responses release only a single original dispatch. Agent lifecycle
body extraction also precedes its ledger. Ambiguous responses keep the original
creation material and slot. Each newly recognized refusal that releases a slot
writes `cma_sandbox_creation_refused` with the owner, local reservation and HTTP
status in the settlement transaction. For the workspace agent creation form,
the journal remembers the recognized CMA problem codes already audited for
this submission key. Reacquiring and releasing the place for the same code
does not repeat the event. A different code produces its own event even
when the HTTP status is the same. This includes the form's legacy 409
`sandbox_credential_setup_required` and 422 `connection_required` as separate
kinds. Proxy requests retain their existing audit behavior.

For a new Sandbox without a covered key, the first `POST /api/v1/agents`
of a submission releases the place on HTTP 422 with numeric `status` 422,
`type` equal to `https://spec.chrono-ai.fun/cma/1.0/problems/agent-manager-connection-required`,
`code` equal to `connection_required` and `services` exactly
`["cma-credentials"]`. Each of `id`, `operation_id`, `agent_id` and
`sandbox_id` must be absent or null. This proves only that attempt was
refused. A replay after a lost reply cannot release that reservation on a
422. A retry after release uses the original key and bytes and must reacquire
the place. For the workspace form, the release transaction records a
credential refusal as proof for this generation only when the job had no
earlier uncertain send. Reacquiring clears that proof. The audit history
spans generations and cannot establish absence.

CMA's authentication layer can mark a pre-handler store failure on a
slot-allocating `POST /api/v1/agents` or `POST /api/v1/sandboxes`.
NyxID checks the response from the verified destination for that POST. It
requires exactly one `CMA-Create-Attempt: not-admitted-v1` header and HTTP
503. The complete JSON body must have unique keys, numeric `status` 503,
`type` equal to `https://spec.chrono-ai.fun/cma/1.0/problems/store-failed`,
and `code` equal to `store_failed`. Each of `id`, `operation_id`, `agent_id`
and `sandbox_id` must be absent or null.

This evidence covers only the physical POST that received it. Settlement
requires a previously undispatched pending creation that is now unknown,
exactly one revision later, with no receipt on the creation or reservation.
A lost first response followed by a marked refusal leaves the slot held for
recovery. CMA omits the marker by default
(`CHRONO_CREATE_REFUSAL_EVIDENCE_ENABLED=false`). Older NyxID replicas keep
the marked response unknown as well.

### Sandbox trust confirmation and stranded requests

CMA's exact `409 trust_confirmation_required` problem for `POST /api/v1/sandboxes`
is proof that no sandbox was admitted. NyxID releases that creation's account slot
and clears its encrypted request in the same transaction, with the existing
receipt and generation fences. The response and `commands_digest` reach the
caller unchanged. A problem with a resource/operation identifier, wrong type,
status or code is not that proof. Workspace trust refusals never free the existing
parent sandbox, and lifecycle Agent worker failures remain uncertain.

CMA records this refusal in its idempotency cache. Repeating the original bytes
and key returns the same refusal; **adding confirmation requires a new
Idempotency-Key**. Review the indicated commands, then submit `trust_confirmed:true`
and the exact `commands_digest` using a fresh key. A changed-body retry under the
old key returns `cma_creation_authority_changed` with this instruction. NyxID does
not silently replace upstream keys. This contract was checked against CMA commit
[`68f26f17fd18a701958a27ea5b2b933227fa2fbf`](https://github.com/ChronoAIProject/cma/tree/68f26f17fd18a701958a27ea5b2b933227fa2fbf),
`api/crates/layer1-public/src/rest/{idempotency,instances,sandboxes}.rs` and
`api/crates/layer2-core/src/sandbox/service_creation.rs`.

An affected account needs no deletion or reconnection. A new slot-allocating CMA
creation first re-observes its one occupied unknown sandbox request, using the
retained original bytes and key through the existing guarded replay. An explicit
recovery does the same. Automatic proxy-admission recovery does not require the
optional NyxBot CMA sandbox-management feature. Explicit management recovery still
requires that feature at entry and immediately before replay, plus the existing
first-party-human handler check. A proven refusal settles recovery as complete and permits
the new creation; a real receipt preserves the original sandbox and its slot.
Ambiguous replies, changed authority, unavailable dependencies or identifier-bearing
problems never release capacity. No pending, never-dispatched request or unknown
lifecycle Agent request is automatically resent.

All original owner, catalog deployment, request, parent generation and erasure
fences apply. Generic sandbox replay is limited to 23 hours from first dispatch,
inside CMA's 24-hour idempotency retention. Explicit recovery outside that window
returns `cma_creation_replay_expired` without sending. During automatic recovery,
lookup or replay failures after finding the occupied slot instead return
`cma_sandbox_account_slot_occupied`, explaining that the earlier creation is not
confirmed absent and can be rechecked later. The new request is not dispatched.
The initial slot lookup's database errors and the incoming request's own validation
and authorization errors retain their usual responses. For older uncertain direct
Sandbox requests, see [Admin inspection of held account slots](#admin-inspection-of-held-account-slots).
A rolling old replica may still leave a refusal unknown; an upgraded replica can
recover it within that window. No schema or writer-cutover change is required.


## Automatic reservation reconciliation

A dedicated NyxID worker observes held NyxID-created reservations without owner
activity or the optional management feature. It walks at most 16 rows per page
using the `source, occupies_account_slot, _id` index, a renewable cluster lease
and durable cursor. Pages run on a 30-second tick; a completed pass rests five
minutes. Each row has a 15-second budget, and failures do not stop later rows.
No ordinary proxy, MCP or turn request gains a read. The worker only
reads: exact owner-authorized GETs, and for a covered creation the outcome lookup
of CMA (a POST that changes nothing). None of them uses proxy metering, billing
or the request rate. That lookup needs the same CMA service and address. A changed
identity policy does not stop it (`docs/ENV.md#cma-covered-creation-evidence`).

Saved lifecycle/Agent/sandbox receipts use the existing deployment and identity
checks to complete association and creation journaling. Confirmed journals and
ordinary associated sandboxes cause no remote read. A retiring bound sandbox
settles only when CMA returns `retired` for that exact identity. Generation,
parent version, creation revision and erasure fences guard the local transaction;
retirement releases the slot and clears recovery material without deleting any
remote object. Admins may perform the same exact observation with
`confirm_retirement`; inspect itself stays audit-only. A 404, list omission,
failed operation, timeout or elapsed time never frees a slot.

System-attributed `cma_sandbox_reservation_recovered` records settlement (atomic
with retirement; best effort after the existing multistep receipt recovery).
`cma_sandbox_reservation_recovery_deferred` reports fixed reason codes at most
once per reservation/generation/reason per hour via an existing coordination
claim. Neither event retains provider bodies, request material or credentials.
The worker uses the existing persisted states across replica versions. Repeated
observation and races with owner recovery are safe under the existing fences.

`operation_without_resource` is not a terminal non-creation result. CMA may
have a sandbox internally while exposing no Agent in the public operation.
Queued/running operations keep being observed. For `waiting_for_connection`,
the owner completes the connection and CMA retries the same operation. A failed
operation with no public resource stays held pending authoritative evidence.
The inspector reports these distinctions and guidance. Checked against CMA
`71dfed36f8806dcc68ba4ca1d73d6688e5935c9e`,
`api/crates/cma/src/store/agent_lifecycle_writes.rs` (`record_sandbox`, `fail`,
`resume_connection`) and `agent_lifecycle_operations.rs` (`view`). The missing
creation identity/absence contract is tracked in ChronoAIProject/cma#2354.

Operation status alone never releases these rows. After complete CMA data
loss, the [admin inventory check](#admin-inspection-of-held-account-slots)
can release an eligible uncovered slot if CMA no longer has the operation.

The [workspace form](14-guild.md#personal-cma-agents) sends the sealed named
agent request without an initial message. It either omits both parent fields
for a new Sandbox or sends only the selected CMA `workspace_id`. The same
dispatch registry and Sandbox journal apply. Recover covered unknowns by the
existing outcome lookup. For a direct parent an active, uncancelled worker
can replay the identical bytes and step key after a lost reply. POST 202 pins
the operation ID. A stored POST 200 requires `ready`, while a lifecycle GET
requires `succeeded` for that exact operation. A failed receipt cannot supply
a grant target. Poll at increasing intervals up to 60 seconds. Credential
waits keep the same operation and never extend the form's permission.

Use [CMA_CREATION_OUTCOME_EPOCH](../ENV.md) for new Sandbox requests so that
failure can trigger immediate outcome lookup. Failure and cancellation both
withdraw an undispatched reservation. A covered cancellation asks CMA to
cancel and reconcile. Without coverage, the exact first POST /agents 429
problem of type `resource-limit-reached` with code `sandbox_limit_reached`
and no IDs proves refusal before admission. The same first-dispatch rule
applies to the [credential refusal](#sandbox-creation-refusals). A throttle,
a later refusal after a lost reply or a failed lifecycle cannot prove
that no Sandbox exists. Hold the place until confirmed and report
`cma_sandbox_slot_held` on the job and choice.
A confirmed Sandbox instead uses `cma_sandbox_account_slot_occupied`.

With caller bindings and key renewal enabled, a job without recorded approval
offers two ways forward, even when only the CMA sign-in has expired.
The Sandboxes page, chat card and workspace form show
[Allow](../API.md#cma-creation-consent) above **Sign in to CMA**.
The setup requirement has `kind: "cma_consent"`, `sandbox_id`, `generation` and
an optional `login_url`.
The review checks the held reservation, creation journal, operation and
deployment, then uses the current quota list. For an unrestricted grant,
[Allow only these](../OIDC.md#app-consent-inside-nyxid) replaces access to
all services with the displayed list. Approval grants access only.
Show the required connections, five permissions, duration and replacement
effects before approval. Below the approval, keep the verified **Sign in
to CMA** link. For an unrestricted grant, add “Or sign in to CMA again and
keep access to all services.” Signing in preserves the NyxID grant.

If the owner approved named services and CMA has not yet accepted the
creation request, signing in lets creation continue as long as the required
services are unchanged and the grant still covers them. If the list changes
or the owner withdraws permission before CMA accepts that request, the
owner must review the current list again.

In two other cases, signing in alone is enough.

- If CMA has already accepted the creation request, NyxID keeps polling
  the same operation.
- If the creation form returns `consent_required` for an owner with access
  to all services and the job has no earlier approval stamp for named
  services, NyxID can retry the same request without replacing the grant.

NyxBot sends one notice for the wait. Polling and timeout rules stay in force.

Once the workspace job records approval, the form and the corresponding
Sandbox both hide the sign-in link. NyxID matches the owner, creation step
key and Sandbox generation. A review can still be offered without a link.
If that review is no longer available (409), show ordinary progress.
If the request fails because of a network error, rate limit or server error,
offer **Refresh** to load the review again.
If the caller service or renewal is disabled, the approved job keeps polling
and the Sandbox omits `setup_requirement`. As on the creation card, approval
[asks the app to pick up access](../OIDC.md#receiving-access-after-approval)
in the same request. The browser receives no delivery URL.

Without recorded approval and with caller bindings off, when the exact Agent creation operation reports `waiting_for_connection`
and `connection.services` includes `cma-credentials`, the held, still-creating
Sandbox includes `setup_requirement: { "kind": "cma_credentials", "login_url": "https://cma.example/auth/login" }`
in the owner list, detail and pending `recover_creation` result (`sandbox`).
NyxID derives the link from the matching configured deployment, including its
base path, using the same rule as `sandbox_credential_setup_required`.
The creation journal retains only a flag from the latest exact observation.
Existing bounded recovery reads refresh it. Other services and later states
omit the field, as do older replicas and deployments that no longer match.
The Sandboxes page, `nyxid__list_cma_resources` and the original chat explain
that work continues automatically after one sign-in. CMA schedules a fresh
connection check after 30 seconds and its lifecycle worker picks up due waits
([wait](https://github.com/ChronoAIProject/cma/blob/7a7377b38a0b0aa67224cef79afb45a60faf7631/api/crates/cma/src/store/agent_lifecycle_writes.rs#L445-L450),
[discovery](https://github.com/ChronoAIProject/cma/blob/7a7377b38a0b0aa67224cef79afb45a60faf7631/api/crates/cma/src/agent_lifecycle_worker.rs#L166-L173)).
**Recover creation** explicitly rechecks an unresolved receipt or covered
creation outcome. Only an eligible uncertain creation without a saved receipt
can require guarded replay. The wait grants no cancellation or release authority.

A waiting provisioning watch uses the same occupied reservation and exact
operation, service and deployment to project `setup_requirement` in chat history.
NyxBot queues a single nonterminal wake with the submitting chat's delivery
binding. A later observation that clears the requirement withdraws the pending
notice. Stop and final delivery also remove it. No provider-supplied URL can
select a sign-in destination.

The two-hour watch and four-hour result expiry stay in force. After timeout,
the link remains available while the reservation journal still records the
wait. The timeout reply directs the person to open it, sign in and ask NyxBot
for the result in that chat. The same history projection reports
`setup_progress` as `pending` while confirming creation after the wait and
`created` once the journal confirms the Agent. This projection does not reopen
the watch or send a late completion.

## Refusal reference

NyxID's own CMA refusals use the standard error envelope
`{"error":"...","error_code":...,"message":"..."}`. Most reasons have no
dedicated numeric code: over HTTP the reason is carried only in `message`, after
a prefix fixed by the error kind. Responses that CMA itself returns and NyxID
forwards (for example `409 trust_confirmation_required`) reach the caller
unchanged and are not listed here.

| Kind | HTTP | `error_code` | `error` | HTTP `message` |
| --- | --- | --- | --- | --- |
| Bad request | 400 | 1000 | `bad_request` | `Bad request: <reason>` |
| Validation | 400 | 1008 | `validation_error` | `Validation error: <reason>` |
| Forbidden | 403 | 1002 | `forbidden` | `Forbidden: <reason>` |
| Not found | 404 | 1003 | `not_found` | `Not found: <reason>` |
| Conflict | 409 | 1004 | `conflict` | `Conflict: <reason>` |

Native `nyxid__` CMA tools return error tool results with the same `error` and
`error_code`. Their `message` is the reason without a prefix (at most 300
characters) for Validation and Forbidden, `Resource not found.` for Not found,
`The resource changed. Inspect it and request a new acknowledgement.` for
Conflict, and `The account operation could not be completed. Review it in the
NyxID UI.` for Bad request.

For [Agent service access](../API.md#nyxbot-cma-sandbox-management-scope),
a stale snapshot, missing request, failed request or conflicting decision
returns the tool error `cma_access_request_changed`. List again before
deciding. A matching answer returns the current state without another POST.
`connecting` and `applying` still require follow-up. Choosing a GitHub
connection requires direct action in CMA.

The HTTP message `Conflict: cma_sandbox_account_slot_occupied` is byte-pinned:
slot diagnostics never change its status, code or message, and `details`
carries `reservation_id`, `holding`, `created_at`, `release_condition`,
`reason` (`cma_sandbox_account_slot_occupied`), and an actionable per-holding
`hint`. The reasons below are exact current text; `{login_url}` is the only
variable part.

### Proxy creation and Responses v2 journey

Read-only CMA proxy requests (`GET`, `HEAD`, `OPTIONS` under
`/api/v1/proxy/s/cma/...`) forward CMA's response directly without requiring a
NyxID creation record. The entire `/api/v1/guild-shares` path family is
reserved for [personal CMA links](14-guild.md#personal-cma-agents). Ordinary
proxy and MCP admission reject even reads of that family. Workspace chat
tools use scoped native agent inventory and prepare an encrypted request.
Only an interactive owner decision can read or write the share or grant.

Mutating and creation routes targeting an existing parent (`POST /api/v1/agents`
with `sandbox_id` or `workspace_id`, `POST /api/v1/workspaces/{id}/agents`,
`POST /api/v2/responses`, `POST /api/v2/agents/{id}/responses`, and Sandbox or
Agent lifecycle/file/input/control commands) accept either a NyxID-created
Sandbox record (`assistant_cma_sandboxes` with `source = "nyxbot"`) or a linked
personal CMA Sandbox verified live on the active catalog CMA deployment:

- **Tracked NyxID Sandbox or linked personal CMA Sandbox:** NyxID verifies
  personal ownership on every request (never caching ownership across requests),
  forwards the exact request body and `Idempotency-Key`, and streams `POST`
  Responses v2 `text/event-stream` replies untouched. Tracked mutations require
  a stable `Idempotency-Key` header. `stream` validation is left to CMA, so
  `stream: false` on an eligible Agent returns CMA's HTTP 422 `stream_required`
  response. Linked personal CMA Sandboxes occupy no NyxID creation slot
  (`occupies_account_slot: false`), appear with `created_via: "cma"` in
  `nyxid__list_cma_resources` and the Sandboxes page, and allow NyxBot Agent
  registration, execution views, Desktop access, and
  `nyxid__cma_save_attachment`.
- **Missing, unauthorized, foreign, shared, organization, or unverified
  resource:** NyxID conceals existence and refuses before dispatch with HTTP 404
  `not_found` (`error_code: 1003`, `Not found: Sandbox not found`).
- **Parentless creation when the account slot is held:** `POST /api/v1/sandboxes`
  or parentless `POST /api/v1/agents` returns HTTP 409 `conflict`
  (`error_code: 1004`, `Conflict: cma_sandbox_account_slot_occupied`) with
  `details.hint` explaining whether to pass the existing NyxID Sandbox's
  `sandbox_id`/`workspace_id`, wait for retirement, or retry with the original
  `Idempotency-Key`. Linked personal CMA Sandboxes never occupy this slot.

**CMA gateway outcomes** (any CMA read or command):

| Kind | Reason | When |
| --- | --- | --- |
| Conflict | `cma_observation_unavailable` | CMA timed out, was unavailable, answered 401/403, or returned an invalid or oversized (over 2 MiB) response. |
| Conflict | `cma_configuration_required` | The owner's resolved CMA catalog service, base URL or execution fingerprint no longer matches, or the identity assertion cannot be attached. |
| Conflict | `cma_inventory_incomplete` | CMA's resource inventory is incomplete. |
| Conflict | `CMA resource state changed; refresh before retrying` | CMA answered 409 with any other code. |
| Conflict | `sandbox_credential_setup_required: Sign in once at {login_url}; keep the original creation request for recovery` | CMA answered `409 sandbox_credential_setup_required`; `{login_url}` is the CMA deployment's `/auth/login` URL. |
| Conflict | `desktop_unavailable`, `desktop_busy`, `desktop_runtime_unavailable` | CMA refused the desktop outside the descriptor read; the descriptor read instead returns `available: false` with the same `reason`. |
| Not found | `CMA resource not found` | CMA answered 404. |
| Forbidden | `CMA resource access denied` | CMA reported a different owner, or the native route is not permitted. |
| Validation | `Invalid CMA request` | Invalid identifier, cursor or `Idempotency-Key` (1–200 visible ASCII characters with no spaces, excluding `"` and `\`). |
| Validation | `Direct proxy destination is not permitted` | The CMA destination fails the proxy destination policy. |

**Proxy admission and creation** (catalog CMA requests from MCP or chat keys):

| Kind | Reason | When |
| --- | --- | --- |
| Bad request | `Invalid CMA execution request` | Malformed managed request, for example both a Sandbox and a Workspace parent, a query on a change, or a creation reply over 2 MiB. |
| Bad request | `Omit machine_included when selecting an existing parent` | Agent creation names a parent and `machine_included`. |
| Bad request | `CMA changes require a stable Idempotency-Key` | A tracked change other than a file write has no `Idempotency-Key`. |
| Validation | `Invalid CMA creation request` | The creation body is not a bounded JSON object or contains credential-shaped keys. |
| Forbidden | `cma_operation_not_supported: use the published personal Agent and Sandbox operations` | The operation is not a published personal Agent or Sandbox operation. |
| Conflict | `cma_sandbox_account_slot_occupied` | The account's one NyxID-created Sandbox allocation is held (byte-pinned message; `details` includes `reservation_id`, `holding`, `created_at`, `release_condition`, `reason`, and `hint`). |
| Conflict | `cma_sandbox_account_slot_occupied: the earlier creation is not confirmed absent; retry later to recheck its original request; do not delete or reconnect` | Automatic recovery of the held allocation could not prove the earlier creation absent; the new request is not dispatched. |
| Conflict | `cma_nyxid_sandbox_required` | The selected parent is not this account's NyxID-created Sandbox. |
| Conflict | `cma_sandbox_retiring: new Agents and tasks are closed` | The parent Sandbox is retiring. |
| Conflict | `cma_creation_authority_changed` | A retried creation's owner, catalog deployment, request or parent changed. |
| Conflict | `cma_creation_authority_changed: the original request was confirmed not created; submit the corrected request with a new Idempotency-Key (CMA binds the original key to its original body)` | A changed body reuses the key of a Sandbox creation confirmed not created. |
| Conflict | `cma_creation_already_completed: query the original resource` | The original creation is confirmed. |
| Conflict | `cma_creation_observation_pending: query the original resource` | The original creation already has a resource identity. |
| Conflict | `cma_creation_replay_expired: retain the original request and confirm its result without resubmitting` | Replay is outside the 23-hour window from first dispatch. |
| Conflict | `cma_creation_result_unknown` | A dispatched creation's result cannot be confirmed (30-second read limit, undecodable success body, or no saved remote ID). |
| Conflict | `cma_creation_idempotency_conflict` | The same key was used with a different service or request. |
| Conflict | `cma_retirement_idempotency_conflict` | A retirement sent through the CMA proxy uses a different `Idempotency-Key` from the one recorded for the Sandbox's pending retirement. The management route does not refuse this case: it retries a pending retirement with the recorded key. |

**Management routes and Agent reads**:

| Kind | Reason | When |
| --- | --- | --- |
| Not found | `CMA Sandbox access is not enabled` | `assistant:cma-sandboxes` is off for the owner. |
| Forbidden | `A personal account is required` | The owner is not an active person. |
| Not found | `Sandbox not found` | No matching NyxID-created or personally owned linked CMA Sandbox exists, or the target resource is missing, inaccessible, foreign, shared, organization-owned, or unverified. |
| Conflict | `This Sandbox was created at CMA; manage it there` | A tracked-only management mutation (`PATCH /sandboxes/{id}`, `POST /sandboxes/{id}/commands`, or `DELETE /sandboxes/{id}`) targeted a live personal linked CMA Sandbox. |
| Not found | `CMA Agent not found`, `CMA Agent parent not found` | No owned Agent or parent reference matches. |
| Validation | `One Idempotency-Key is required` | A `pause` or `revive` command, or a retirement, has no, or more than one, `Idempotency-Key` (`recover_creation` takes none). |
| Validation | `Sandbox label must contain 1–120 bytes without control characters` | After trimming, a rename's label is empty, longer than 120 bytes, or contains a control character. |
| Conflict | `cma_retirement_recovery_unavailable` | A retirement is pending without a recorded `Idempotency-Key`, so neither the management route nor the CMA proxy can retry it. |
| Conflict | `cma_sandbox_retired` | A `pause` or `revive`, or a retirement of a Sandbox not yet marked retired, targets a Sandbox that no longer occupies the account slot. Retiring an already-retired Sandbox instead returns HTTP 200 with `pending: false`; `recover_creation` uses a separate path. |
| Conflict | `cma_sandbox_retiring` | `pause` or `revive` is sent while the Sandbox's retirement is pending. |
| Conflict | `cma_creation_recovery_unavailable` | No retained creation record or request material exists for recovery. |
| Validation | `Invalid CMA event cursor` | Stream cursor and `Last-Event-ID` differ, repeat, or are invalid. |
| Conflict | `cma_sandbox_generation_changed` | The request's generation is stale. |
| Conflict | `cma_deployment_changed` | The CMA catalog service changed since the reference was created. |
| Conflict | `cma_agent_parent_unavailable`, `cma_agent_registration_changed` | The Agent's parent or registration cannot be bound. |
| Conflict | `cma_agent_observation_stale` | CMA reports an older Agent revision than NyxID last observed. |
| Forbidden | `CMA Agent identity changed`, `CMA Agent owner mismatch`, `CMA Agent authority changed`, `CMA Response identity changed` | Live CMA identity no longer matches the stored reference. |
| Forbidden | `CMA desktop is unavailable` | A desktop stream was requested for an Agent without an available desktop. |
| Forbidden | `A current human session is required`, `Human session ended`, `Human session verification changed`, `CMA observation authority unavailable` | Stream revalidation of the human session or Agent authority failed. |
| Forbidden | `Desktop authentication or origin refused` | The desktop WebSocket lacks a verified session or allowed origin. |

**Native tools**:

| Kind | Reason | When |
| --- | --- | --- |
| Forbidden | `CMA requires this owner's enabled feature and current CMA grant` | The chat is not eligible for CMA tools. |
| Validation | `Invalid CMA tool arguments` | Arguments are missing or malformed. |
| Validation | `Use an attachment of at most 32 MiB from this conversation` | `nyxid__cma_save_attachment` names an upload over 32 MiB or from another conversation. An upload outside the current chat's scope is refused earlier as not found. |
| Conflict | `cma_resource_page_too_large` | A `nyxid__list_cma_resources` page exceeds 64 KiB. |

**Admin reservation routes and operator migration**:

| Kind | Reason | When |
| --- | --- | --- |
| Not found | `CMA reservation not found` | No reservation matches. |
| Validation | `Invalid reservation cursor or owner`, `Invalid reservation states`, `remote_sandbox_id is required` | Invalid list filters, or `associate` without `remote_sandbox_id`. |
| Conflict | `CMA reservation changed; inspect it again before resolving` | Generation, revision or creation revision fences changed. |
| Conflict | `Account erasure is in progress for this owner; inspection is unavailable` | The owner's account erasure has been accepted. |
| Conflict | `cma_sandbox_live: this account already has its NyxID sandbox; create agents in its workspace or ask the owner to retire it` | The row is bound to a live Sandbox. |
| Conflict | `cma_sandbox_retirement_proof_required: CMA has not confirmed retirement of this exact sandbox` | `confirm_retirement` without CMA `retired` for that identity. |
| Conflict | `cma_creation_absence_proof_required: CMA has not provided authoritative proof that this creation was never made` | A release lacks durable `confirmed_not_created` evidence. |
| Conflict | `cma_creation_record_missing: no exact creation evidence is available; the reservation cannot be resolved` | No creation record exists. |
| Conflict | `cma_creation_provenance_required: no saved receipt or CMA lineage ties a sandbox to this creation; ownership alone cannot establish NyxID creation provenance` | `associate` without receipt or lineage. |
| Conflict | `cma_sandbox_retired: a retired resource cannot resolve an uncertain creation` | `associate` names a retired Sandbox. |
| Conflict | `Contextual writer cutover is required before migration` | The operator rewrap walk reached CMA request rows before contextual writes were enabled. |
