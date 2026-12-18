# Owner-initiated automation handover (proposal)

Proposed design for #3471. Nothing here is implemented yet. Two related operations
already exist: [bot re-registration](../CHANNEL_BOT_RELAY.md#re-registering-a-bot)
and the [membership exit preview](../ORG_MODEL.md). Neither transfers personal data.

## Offer and consent

Only a first-party human session acting as the personal owner can select and
offer resources. No organization role gives access to that person's inventory.
The giver chooses one organization and either another active human member of it
or the organization User itself. The named member accepts or declines a personal
offer. A live administrator of the destination organization accepts or declines
on its behalf. Recheck both accounts, membership incarnations, organization
status, administrator role where applicable and first-party sessions on each
human action. No API keys, agent sessions, delegated OAuth or bearer invitation
links. Leaving, losing eligibility, erasure or a changed join generation
invalidates consent even after rejoining.

Preview expands typed dependencies and reports selectable items, blocked
edges, memory choices, destination capacity, slug conflicts and the
reauthorization checklist. Show the giver conflicts only for selected slugs,
without revealing recipient inventory. The recipient sees only the offered
manifest, consequences, memory inclusion and required actions. Treat instructions
and skills as untrusted. Require review before execution and never display
credential material. Hash canonical IDs, revisions, owner generations,
dependencies, choices and recipient into a server-held preview revision.

Offering a reviewed revision creates a pending offer with an absolute database
expiry (proposed 72 hours). It grants no access and does not pause the source.
The giver can withdraw. Decline, withdrawal and expiry are terminal. Acceptance
uses a compare-and-set on pending, unexpired revision and records the accepting
actor. Conflicting decisions have one winner. Replays by the same authorized
actor return the durable outcome. A stale manifest requires fresh preview,
offer and acceptance. Check expiry at commit independent of TTL cleanup.
Notify both parties on decisions without disclosing private content.

## Transfer unit and model boundaries

Use a server-side old-to-new ID map. Create destination resources under fresh
IDs and retire the corresponding source resources atomically. Keep historical
IDs scoped to the original owner. Never allow a stale reference to resolve
under a new principal. Read the models in `nyxid-core/src/models` together with
the referenced execution contracts.

| Resource | Included and excluded state |
| --- | --- |
| `assistant_agents` | Only live personal `kind=specialist`. Preserve name, display name, description, specialty, persona, voice instructions, authorized avatar, model choice and channel preferences. Revalidate the exact owner model route. Set destination `user_id`, record provenance separately, initialize new policy revisions and conservative access. Exclude NyxBot, destroyed agents, home conversation ID, private chats, files, checkpoints, learning runs, per-person notes, shares, approvals, pending requests, consents, guest exposure, machine nodes, saved logins, and all agent keys. Rebuild organization ACLs under [organization governance](../ORG_AGENTS.md) with no implicit grant to the giver. |
| Memory and skills | Include only the specialist's embedded `memory` notes unless excluded per specialist. Exclusion leaves no note or derived summary at the destination. Preserve pinned `skills` and dependency source, ID, version and SHA-256, authorized skillsets, metadata and system overrides. Verify destination visibility, immutable content, preload bounds and dependencies. A private source library cannot become shared merely by referencing a pin. Block until explicitly authorized publication or removal. No automatic upgrade. |
| Grants | Map `grants.service_ids`, connection operation scopes and model connection IDs through exact accepted mappings. Preserve or narrow operation restrictions and reset revisions. Revalidate platform catalog grants against live ACLs. Never copy account read, guest authority, approval grants, binding overrides, session keys, agent API keys or membership scopes. Reissue only the effective intersection of requested permissions and destination authority. Checklist every unmapped grant. Flag any retained source dependents that lose access. |
| `triggers` | Preserve authorized label, source, verification mode, schedule, timezone, bounds, overlap, confirmation policy, instruction, enabled state, occurrence count, next due time and pause reason. Map `user_service_id`, assistant target, target-owner eligibility and delivery destination explicitly. Rotate ingress, verification and delivery secrets, issue fresh callback credentials and confirm destination control before enabling. No reuse of setup watches, personal push endpoints, thread IDs, home, old webhooks or conversation targets. Keep unresolved delivery paused. |
| `trigger_work`, `trigger_runs`, `trigger_deliveries` | Rebuild only future schedule work from the fenced schedule state. Never reassign run leases, coordinator continuations, notice work, webhook bodies or retries. Show retained historical metadata through a bounded sanitized projection with scheduled time, start/end, outcome, duration and missed count. Apply the same projection to embedded last run. Exclude raw reasons, instructions, evidence, messages, destination IDs, images and turn references. Original records keep original owner and retention. See [schedules](../NYXBOT_SCHEDULES.md). |
| `channel_bots`, `nyxbot_channels` | Preserve verified platform identity, label, eligible app credentials and selected link configuration. Remap bot owner, linking actor, agent and authorized chat routing explicitly. Re-encrypt every secret with destination context. Rotate webhook, signing, route and agent keys. Retire prior links through [gateway retirement](../CHANNEL_EVENT_GATEWAY.md#nyxbot-gateway-retirement-and-recovery), including provisional setups. Recreate bindings and prove destination sender identity before activation. Exclude sender allowlists, link codes, guest defaults, chat history, threads, follow state and pending credentials. Block platform-managed, OAuth-backed and subscription-specific adapters until their separate lifecycle is supported. |
| `user_services`, `user_endpoints` | Move a complete eligible bundle, preserving exact slug, labels, validated endpoint URL, catalog link, routing and non-secret settings. Map endpoint and key IDs. Validate destination egress, headers, identity forwarding and delegation. Exclude personal defaults, node routes, pools, hosted setup, historical attribution and OAuth callbacks. Reject shared backing rows unless all references are accounted for. Clone independently safe endpoint metadata only. Record fresh destination authorship through the [service history contract](../AI_SERVICES_ARCHITECTURE.md). |
| `user_api_keys` | Only explicitly classified app API keys, bot tokens and app ID/secret credentials with app ownership evidence. A generic key type or a BYO OAuth client does not establish app ownership. Reject unknown provenance, shared key bindings or refresh in progress. Rewrap authorized material using destination field context, reset epochs and observations, revoke source execution. Never move user OAuth access or refresh tokens, provider-token rows, authorization state, personal OAuth clients or retained fallback secrets. Reevaluate platform bindings without copying master keys. |

## Names and reconnection

[Individual connection transfer](../ADMIN_OWNERSHIP_TRANSFERS.md#connections)
covers the eligible bundle and lists affected references. Mapping those
references and hosted reconnection belong to the multi-resource offer.

Reserve the exact slug in the destination namespace, including effective
resolution and any pending reconnect. Keep both key and endpoint labels.
A conflict blocks acceptance. The giver may exclude that connection and
request an explicit binding to the recipient's same-slug compatible connection,
or remove the dependent selection. The recipient confirms each binding after
scope review. Otherwise resolve the collision before a fresh preview. Never
overwrite, suffix, silently fall back or rewrite free text. Check destination
uniqueness again in the write transaction.

Group the checklist by original slug with affected specialists and required
operations. Include excluded connections and all personal OAuth grants.
**Connect** opens first-party hosted setup for that destination with an
expiring, single-use return handle bound to offer, actor, owner and slot.
On completion verify current ownership, provider, exact slug, credential epoch,
scope and recipient consent before installing the mapped grant. An organization
requires a supported organization credential. Block execution of affected
dependencies until resolved. Retries resume at that item without duplicating
a grant or silently inheriting broader permissions.

## Atomicity and recovery

1. Acceptance reserves a bounded manifest and destination capacity. Acquire
   durable, ordered ownership fences on every resource and reference writer,
   including membership, credential rotation, erasure and registration.
   Reject oversized offers before freezing. Never split a specialist and its
   dependencies into independent commits.
2. Stop admission. Drain or cancel turns, external calls, pollers, refreshes,
   watches, schedules, retries, claims and leases. Check owner generation on
   every renewal, dispatch, callback, result and settlement. Resolve uncertain
   external effects under the source principal before proceeding. Old events
   cannot create new destination work. No replay of an elapsed occurrence.
3. Stage encrypted resources and sanitized history invisibly. One MongoDB
   transaction verifies all fences, live authority, expiry, capacity and
   revisions, retires old references and grants, publishes the entire graph,
   records exact cleanup obligations, checklist, audit intents and acceptance
   receipt. On abort the source retains ownership. Recovery uses the receipt
   and exact generation to finish or unwind a freeze after a crash.
4. External providers cannot join MongoDB transactions. Use idempotent
   activation work with exact binding and generation proofs. Keep incomplete
   destinations paused and visibly pending, retry safe actions and quarantine
   ambiguous outcomes. Never recreate the source after a committed move.

## Billing, privacy and audit

Settle admitted work and outstanding holds on the original principal.
Historical usage, grants, journals, invoices and ledger entries never move.
New execution charges the new owner. Requote and reserve under that owner
before activation. No wallet, credit or subscription transfer.

Organization ownership alone cannot implement this guarantee. Organization
specialist platform usage normally charges the acting person and schedules
require a person, personal threads and live member authority. An organization
has no NyxBot. Organization automation requires a dedicated execution principal,
organization funding lane, approvals, caps and delivery policy before rollout.
The guest wallet exception cannot authorize it. Likewise generic API keys
cannot prove app ownership without additional provenance.

Register offers, reservations, work, receipts, mappings and history projections
in the personal data registry before use. Define indexed giver, recipient,
actor and owner selectors, export projections, erasure phases and expiry in
the [inventory](../security/PERSONAL_ERASURE_INVENTORY.md) and
[export contract](../ACCOUNT_DATA_EXPORT.md). Erasure fences acceptance and
cancels pending work. Keep each party's export limited to its own resources
and redacted receipt. After commit, source erasure cannot delete destination
resources and recipient erasure cannot expose or remove source history.
Minimize retained cross-references and redact shared attribution.

Chain metadata-only audit intents for offer, decision, expiry, freeze,
commit, recovery, reconnect and activation under both owners. Include actor,
offer ID, revision, resource counts and outcome. Exclude labels, prompts,
memory, tokens, webhook URLs, messages and raw provider errors.

## Proposed API and UI

Under `/api/v1/handovers`, POST `/preview` accepts organization, recipient,
typed selections, memory exclusions and conflict decisions. POST the revision
to the collection to offer. GET the collection or `/{id}` for authorized
inbox, outbox, progress and checklist. POST `/{id}/accept`, `/decline` or
`/withdraw` with revision and idempotency key. POST
`/{id}/items/{slot}/connect` starts reconnection. Use 404 for invisible
offers, 409 for stale or conflicting state and 410 for visible expiry.

The giver opens **Hand over** from personal automation settings, selects
items and destination, reviews dependencies and sends. The recipient reviews
scope, billing and memory, then accepts or declines. Both see progress and
the recipient gets one action per missing connection. Membership removal
links to the organization-side impact warning without granting private access.

## Rollout and sizing

Deploy additive schemas, owner indexes and readers first. Require fleet
readiness from every API, worker, scheduler, callback and gateway writer
before enabling any freeze. Gate organization execution separately. A
disabled flag stops new offers while recovery continues. Drain freezes and
retain compatible readers before rollback. Exercise concurrent acceptance,
revocation, ABA, erasure, credential refresh, crash recovery and mixed fleets.

| Proposed PR | Engineering days including tests |
| --- | ---: |
| Manifest, preview, consent, registry and audit | 5–8 |
| Ownership fences, drain, publication and recovery | 8–12 |
| App provenance, bundles, slug reservations and reconnect | 7–10 |
| Specialists, skills, memory and grant mapping | 5–8 |
| Triggers, schedules and sanitized history | 6–9 |
| Bot and gateway relinking by supported adapter | 7–12 |
| Organization execution, approvals and billing | 10–15 |
| Web flows, readiness drills and staged enablement | 6–9 |
