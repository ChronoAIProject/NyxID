# Owner-initiated automation handover

[Combined offers](../ADMIN_OWNERSHIP_TRANSFERS.md#handovers) support personal
specialists, eligible app connections, channel bots and assistant automations.
The remaining work covers hosted reconnection, broader provenance, history
projection, additional adapters and organization automation execution.

## Offer and consent

Only a first-party human session acting as the personal owner can select and
offer resources. No organization role gives access to that person's inventory.
The destination and recipient checks follow the [kind rules](../ADMIN_OWNERSHIP_TRANSFERS.md).
An organization requires a live membership for the sender and a live Admin
for acceptance. Automations require a personal destination.

The server holds the preview revision and expands typed dependencies. Only
the recipient can check destination names, capacity and access. The recipient
reviews the manifest and required actions, treating instructions and skills
as untrusted content.

Offering a reviewed revision uses the [ownership consent contract](../ADMIN_OWNERSHIP_TRANSFERS.md#review-and-commit)
and its [decision API](../ADMIN_OWNERSHIP_TRANSFERS.md#asset-api). The 24-hour
offer grants no access and does not pause the source. The giver can withdraw
and the recipient can decline even when the kind is disabled. Each decision
requires the pending, unexpired revision. Conflicting decisions have one winner.
Replays by the same authorized actor return the durable outcome. A stale
manifest requires fresh preview, offer and acceptance. Decline, withdrawal and
expiry are terminal and leave no reservation or relink work. The deciding
party receives the result and the other party receives a metadata-only notice.

## Transfer unit and model boundaries

Connections, specialists and automations receive fresh IDs in one transaction.
Channel bots retain their IDs and advance their ownership generations.
Historical references stay with the sender.

| Resource | Included and excluded state |
| --- | --- |
| `assistant_agents` | Specialist profile, memory choice, eligible grants and linked bots follow the [ownership manifest](../ADMIN_OWNERSHIP_TRANSFERS.md#specialists). |
| Memory and skills | Only reviewed notes and destination-visible pins accompany the specialist. |
| Grants | Keep or map eligible grants with their operation and guest restrictions. Drop unselected mappings and personal authority. |
| `triggers` | [Personal automation transfers](../ADMIN_OWNERSHIP_TRANSFERS.md#automations) preserve configuration and occurrence progress, replace webhook credentials and require human review while paused. A later step verifies destination control before enabling. |
| `trigger_work`, `trigger_runs`, `trigger_deliveries` | Drain admitted work. Only future schedule work is rebuilt on resume. History and images remain with the sender under existing retention. The recipient sees no source history or last run. A later step provides a bounded sanitized projection for history and the embedded last run with scheduled time, start and end, outcome, duration and missed count. It excludes raw reasons, instructions, evidence, messages, destination IDs, images and turn references. See [schedules](../NYXBOT_SCHEDULES.md#transferred-automations). |
| `channel_bots`, `nyxbot_channels` | Use [bot ownership transfer](../ADMIN_OWNERSHIP_TRANSFERS.md#channel-bots) and fresh assignments. |
| `user_services`, `user_endpoints` | Move a complete eligible bundle, preserving exact slug, labels, validated endpoint URL, catalog link, routing and non-secret settings. Map endpoint and key IDs. Validate destination egress, headers, identity forwarding and delegation. Exclude personal defaults, node routes, pools, hosted setup, historical attribution and OAuth callbacks. Reject shared backing rows unless all references are accounted for. Clone independently safe endpoint metadata only. Record fresh destination authorship through the [service history contract](../AI_SERVICES_ARCHITECTURE.md). |
| `user_api_keys` | Only explicitly classified app API keys, bot tokens and app ID/secret credentials with app ownership evidence. A generic key type or a BYO OAuth client does not establish app ownership. Reject unknown provenance, shared key bindings or refresh in progress. Rewrap authorized material using destination field context, reset epochs and observations, revoke source execution. Never move user OAuth access or refresh tokens, provider-token rows, authorization state, personal OAuth clients or retained fallback secrets. Reevaluate platform bindings without copying master keys. |

## Names and reconnection

The combined offer maps moved connections and records a read-only checklist
grouped by original slug. Missing mappings drop access. Hosted reconnection
and binding to existing recipient connections remain separate work.

The proposed reconnect flow reserves the exact slug in the destination namespace, including effective
resolution and any pending reconnect. Keep both key and endpoint labels.
A conflict blocks acceptance. The giver may exclude that connection and
request an explicit binding to the recipient's same-slug compatible connection,
or remove the dependent selection. The recipient confirms each binding after
scope review. Otherwise resolve the collision before a fresh preview. Never
overwrite, suffix, silently fall back or rewrite free text. Check destination
uniqueness again in the write transaction.

In that proposal, **Connect** opens first-party hosted setup for that destination with an
expiring, single-use return handle bound to offer, actor, owner and slot.
On completion verify current ownership, provider, exact slug, credential epoch,
scope and recipient consent before installing the mapped grant. An organization
requires a supported organization credential. Block execution of affected
dependencies until resolved. Retries resume at that item without duplicating
a grant or silently inheriting broader permissions.

## Atomicity and recovery

[Handover publication](../ADMIN_OWNERSHIP_TRANSFERS.md#handovers) uses
the existing per-kind leases, drain checks, ownership fences and transactional
capacity checks. Unfinished automation work blocks acceptance. Already
dispatched provider calls may finish. The receipt resolves uncertain outcomes.
Channel activation uses the existing generation-checked worker. Broader
external drain and sanitized history projection remain outside this scope.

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

## API and UI

The [Hand over dialog and API](../ADMIN_OWNERSHIP_TRANSFERS.md#handovers)
use the shared ownership inbox and Sent list. One-click connection setup and
the membership exit warning remain separate work.

## Rollout and sizing

Deploy additive schemas, owner indexes and readers first. Require fleet
readiness from every API, worker, scheduler, callback and gateway writer
before enabling any freeze. Gate organization execution separately. A
disabled flag stops new offers while recovery continues. Drain freezes and
retain compatible readers before rollback. Exercise concurrent acceptance,
revocation, ABA, erasure, credential refresh, crash recovery and mixed fleets.

The [serving capability](../SECURITY_ROLLOUT_READINESS.md#handovers) gates
combined offers. The destination's specialist and bot limits apply to the
whole selection. The default eight-specialist limit blocks ten specialists
even at an empty destination. With capacity for ten additional specialists,
53 automations leave 33 slots for connections and bots under the item cap.
Splitting offers does not increase destination capacity.
