# Ownership transfers

Owners can transfer their own non-Tool custom catalog services, supported channel bots and [eligible personal connections](#connections).
Personal owners can also offer [specialists](#specialists) from Agent details
and [automations](#automations) from Automations.
Tool definitions require a live platform Admin using a first-party human session,
even when the caller created or owns the Tool. Tools Managers and Agent Keys
cannot transfer Tools. This rule applies to capability checks, preview, commit,
and receipt replay; a revoked Admin cannot replay a Tool transfer.
For organization assets, active organization admins with unrestricted management
access can transfer them. Platform admins retain cross-owner transfer access and
the **Admin → Ownership transfers** inventory.

The **Ownership transfer** card lives on channel bot detail pages, the existing
**Advanced** tab of a connected service, and admin catalog service detail pages.
Agent Keys with `write` or `admin` scope can use the same API
under their owner's authority. Keys must be active, unexpired, general-purpose,
and have `allow_all_services=true`: the existing limited service allowlist names
connected `UserService` rows, not catalog definitions or channel bots. Proxy-only
keys, scheduled-invocation keys, and keys limited to connected services cannot
transfer these assets. A platform admin's Agent Key does not inherit cross-owner
platform authority.

Every transfer requires acceptance, including transfers requested by a platform administrator, an Agent Key or a person who administers both sides. A person accepts for their own account. An active organization administrator accepts for the organization. The recipient uses a first-party human session.

The service kind transfers definitions managed under Admin → Services.
The connection kind transfers one reviewed personal bundle. Nodes, agent
identities and external provider accounts stay with their owners.
For eligible X bots, the bot's dedicated OAuth credential moves with the bot as
described below.

## Review and commit

1. Open **Channel Bots → bot** (`/channel-bots/{id}`), or **AI Services → service
   → Advanced** (`/keys/{id}`). Admin catalog service detail pages also contain
   the card. Choose **Transfer ownership** to open the review dialog in place.
   The server determines whether the actor has transfer authority over the bot
   or catalog definition, independently of connected-service access.
2. Select **Person** or **Organization** as the destination type, then choose
   the destination account in the searchable owner dropdown. Search, results,
   and pagination are part of the same picker. Personal connection destinations
   use the [connection privacy rules](#connections). Inactive accounts and the current
   owner cannot be selected. Owners see themselves, their organizations, and
   members of the owning organization. An exact account ID can find
   another destination without exposing the full platform directory. Platform
   admins retain global destination search.
3. Review the authoritative current owner, destination, effects, and blockers.
4. Confirm to issue a transfer request. The resource stays with its current owner. The recipient opens **Organizations → Incoming ownership transfers**, reviews the resource, owners and routes to retire, and chooses **Accept transfer** or confirms **Decline** within 24 hours. The sender can confirm **Withdraw** on the resource or under **Organizations → Sent**. Each pending offer shows the recipient ID and expiry.
5. Acceptance rechecks the preview version, sender authority, recipient authority, dependencies and capacity. Claim, resource mutation, route retirement, receipt and chained audit commit in one transaction.

Accept, decline and withdraw compete for the same pending, unexpired invitation.
Only one decision commits. Expiry closes an undecided offer at its deadline,
independent of TTL cleanup. Decline, withdrawal and expiry leave ownership and
the source intact. Proposals hold no slug, capacity, credential lease or relink
state. Those checks and writes belong to acceptance. A new offer needs a fresh
request UUID. No kind flag gates listing, decline or withdrawal, even when
acceptance is disabled. Closing requires [fleet support](#asset-api).

Decline and withdrawal each append one chained event per owner in the decision
transaction. Events identify the owner, actor, acting key ID when applicable,
invitation, kind, resource ID and outcome. After commit the existing best-effort
Telegram and push delivery path informs the active proposer of a decline
even if the previous owner is inactive.
For an organization source, it informs live administrators and the proposer
if still a member. A platform-authorized proposal also informs the current
asset owner. Withdrawal informs the recipient. Organization owners and
recipients use live administrators. Each active person receives one notice.
Notices contain only the outcome and invitation ID. The request waits up to
three seconds for delivery to all targets. Failure or timeout leaves the
decision intact and replay sends no further notice.

A stale preview returns 409 and requires another review. MongoDB transactions
commit the resource change, route retirement, and an `ownership_transfers` receipt
together. The request UUID is the receipt ID. Receipts bind the acting user and
Agent Key identity (if present). Retrying the same request with that identity returns
the committed result; reusing its UUID with different inputs is rejected.
Non-Tool receipts remain replayable by the original authorized actor after the
resource is inactive or deleted. Tool receipts retain their human/live-Admin gate;
if a live resource has changed kind, the replay also checks its current kind. The UI
retains this UUID after an uncertain network or server failure.

Standalone bot and catalog previews bind the complete stored resource, the destination, and
the number of routes to retire. For X OAuth transfers it also binds the backing
credential authority and its dependency state. A routine bot update, such as webhook
activation, reconnection or route creation, can therefore
make a preview stale even when ownership has not changed. Review the refreshed
preview before confirming again. This conservative review check is separate
from the ownership generation used to fence channel delivery.

The chained audit event retains the name `admin_ownership_transferred` for
compatibility. It includes the actor and Agent Key identity when applicable,
transfer ID, resource kind and ID, both owners, and retired-route count. The transaction records the accepting user ID. The sender can replay a completed request using its original UUID. Pre-consent receipts retain their original audit retry behavior.

## Asset API

The asset routes accept human sessions and eligible Agent Keys:

- `GET /api/v1/ownership/{kind}/{id}/authorization` — current transfer capability.
- `GET /api/v1/ownership/{kind}/{id}/destinations?user_type=person&search=...&offset=0` — compact destination search, 20 results per page.
- `POST /api/v1/ownership/{kind}/{id}/preview` — body `{ "new_owner_user_id": "UUID" }`.
- `POST /api/v1/ownership/{kind}/{id}/transfer` — body `{ "new_owner_user_id": "UUID", "expected_version": "preview version", "request_id": "UUID v4" }`.

A proposal returns 202 with `pending: true`. `GET /api/v1/ownership/incoming` lists live proposals for the recipient, and `POST /api/v1/ownership/incoming/{invitation_id}/accept` performs the transfer. The server-generated invitation ID binds the action to this particular proposal. Upgrade or drain all replicas serving transfer writes before enforcing recipient acceptance on the original route and its admin alias. Older readers do not treat proposals as completed transfer receipts.

- `GET /api/v1/ownership/outgoing` lists live sent offers ordered by expiry then invitation ID. The response contains `items` and a nullable `next_cursor`. Pass that value as `cursor` for the next page. `limit` defaults to 25 and accepts 1 through 100. Optional `resource_kind` and `resource_id` filter the list. Items include the invitation ID, resource kind, ID and name, both owner IDs and expiry. Recipient identity is limited to the ID.
- `POST /api/v1/ownership/incoming/{invitation_id}/decline` requires the same first-party human recipient authority as acceptance. A blocked review still permits decline.
- `POST /api/v1/ownership/outgoing/{invitation_id}/withdraw` uses the same sender authority as Sent. For ordinary offers, a first-party human can withdraw their personal offers, including ones made with their keys. An unrestricted active source organization Admin can withdraw an ordinary organization offer. Eligible Agent Keys see and withdraw only offers made by the same key under its owner's current asset authority.

Platform-authorized offers require a live first-party platform Admin with
the required MFA. For a non-Tool offer the original proposing person also
retains access after demotion or before step-up, even for another owner's
asset. Source ownership or organization administration alone grants no
access to another person's platform offer. Tools require platform authority.
If an ordinary service becomes a Tool, Sent omits its ordinary offers and
withdrawal returns 404. Withdrawal returns `mfa_step_up_required` when only
step-up is missing. Connection decisions require a first-party session ID.
Automation decisions validate the live acting session. Neither an old sender
session nor a fresh resource preview is required.

The two closing actions take no body. HTTP 200 returns `invitation_id` and
`outcome` (`declined` or `withdrawn`). The same authorized person or exact key
can replay the same decision while the invitation is retained. An invisible
or removed invitation returns 404. A competing action or another authorized
actor receives 409 naming the outcome. A visible expired offer returns 410
(`ownership_transfer_expired`). Accept keeps its existing expiry and receipt
rules. Initial lookup hides expired invitations with 404. A closed invitation
or a missed pending claim after lookup returns 409. Only the accepting user
can replay acceptance. Another authorized destination administrator receives
409 indicating that another administrator accepted the transfer.

Both closing POSTs require automatic [serving readiness](SECURITY_ROLLOUT_READINESS.md#feature-configuration-and-execution)
for `ownership:offer-closure-v1` and return 503 `security_readiness_unavailable`
while unready. This capability places no gate on listing or acceptance.
Rollback to a reader that ignores `closed` allows acceptance of closed
invitations until their original deadlines. Stop closing traffic, drain
admitted decisions and retain compatible acceptance writers until all closed
offers expire (up to 24 hours) before such a downgrade. Loss of readiness
blocks further decisions on upgraded replicas but cannot protect earlier
decisions on an older writer.

`kind` is `service`, `channel_bot`, `connection`, `specialist` or `automation`. The existing `/admin/ownership` inventory
and preview/transfer aliases remain for compatibility; the admin inventory is
still platform-admin-only. Delegated tokens and service accounts cannot commit
transfers. All routes retain the same dependency blockers and atomic commit.

For connections, specialists and automations, the authorization probe ignores platform
access and returns HTTP 200 with `can_transfer: false` when the owner's flag
is disabled or fleet readiness is lost. The recipient's incoming card shows
the sender's display name and email. Verify who supplied the credentials or
specialist instructions and memory before accepting.

## Handovers

**Hand over** in Agent details and Organizations groups personal specialists,
their granted app connections, assistant automations and linked channel bots.
The owner can add standalone connections and automations. Only first-party
sessions qualify. The [combined gate](SECURITY_ROLLOUT_READINESS.md#handovers)
and each included kind's gate apply. A handover contains at most 96 selected
items, counting shared resources once. Account limits still apply.

Under `/api/v1/handovers`, GET `/authorization` checks availability and GET
`/inventory` lists the sender's choices. POST `/preview` accepts
`new_owner_user_id`, `specialists` (ID to include-memory boolean),
`connections`, `automations` and `exclude` (dependency slots).
POST the preview ID, version and request UUID to the collection to offer.
A change to any of these inputs invalidates the server-held revision (409)
and requires a fresh preview and offer.

- Sender, destination and its type, sender membership, selected dependencies,
  exclusions, memory choices and resulting actions.
- Specialist profile, instructions, memory (even when omitted), model,
  skills, grants and restrictions, and [linked bot authority](#specialists).
  For an excluded bot only the assignment identity, owner, active state,
  matching ownership generation and eligibility to unlink matter. Its
  credentials, routing configuration and activity do not affect consent.
- Connection, endpoint, app credential, catalog and dependency versions
  under [Connections](#connections), including the original slug.
- Selected automation identity, label, status, source, connection, schedule,
  overlap, verification and delivery configuration under [Automations](#automations).

The sender's offering session must stay live and unrevoked until acceptance.
Signing out of that session voids the offer. Routine X token refresh, new
conversations, route counts and settled automation progress leave consent
valid. Review displays pending work and disables acceptance during credential
refresh, channel polling, automation runs and pending deliveries. A busy lease
or unfinished work at acceptance returns 409. Retry the same invitation when
the work finishes. Drafts stay out of Incoming and Sent. One invitation follows
the [shared decisions](#asset-api), including expiry and replay.

Incoming and Sent use offer-time counts by kind and a required-action
indicator for the recipient, excluding exact eligible destination-owned grants. Listing performs no handover credential inspection. Expanding
a row calls GET `/handovers/{direction}/{invitation_id}` with `incoming` or
`outgoing` and checks current authority and source versions. Only the
recipient reviews destination permissions and aggregate specialist and bot
capacity. Limit blockers appear once for the whole handover. Each staged write rechecks limits inside the transaction. Automations
require a person. Exact grants to connections already owned by the destination
survive when the recipient can use them. A later individual automation transfer
can use the specialist mapping from this receipt. Dropped grants confer no
access. Excluded bots disconnect from the specialist and stay with the sender.
Platform bots and incomplete assignments require unlinking even when excluded.
Excluded automations stay with their owner. The recipient checklist omits
excluded bots and uses opaque slots for missing connections. The receipt
groups required actions by original slug and identifies affected slots.
Reconnect excluded credentials including OAuth, choose missing agents,
rotate and reconfigure webhooks, and verify transferred bots in their
usual settings. The checklist records requirements at acceptance.

The transaction verifies the entire graph before staging any item. It claims
the invitation, fences sessions and erasure, applies [connection](#connections)
slug checks, maps grants to fresh connection IDs with restrictions intact,
moves [specialists](#specialists) and selected bots, then stages paused
[automations](#automations) using the new IDs. The receipt and metadata-only
audit intents for both owners and all gateway releases caused by moving or
disconnecting linked bots commit with the items. These include queued,
settled and review-required releases, including provisional setup attempts.
The [security effect relay](SECURITY.md#admin-action-audit-logging) appends
each stable event once, including after a crash. The transaction does not
write the audit chain. Relay order between these events is unspecified. A crash before commit leaves ownership
intact. Temporary leases expire and cancelled turns can stay stopped.
After commit, replay reads the receipt and retries pending links under
the [channel recovery rules](chat/09-nyxbot-orchestrator.md#organization-specialists-on-channel-bots).
Unresolved links stay paused. GET `/receipts` lists the accepting person's
handovers subject to continuing destination authority.

With the recipient's combined flag and [serving readiness](SECURITY_ROLLOUT_READINESS.md#handovers),
the checklist shows live setup progress. Open the transferred automation to
choose an agent or rotate its webhook, or open the bot to verify it. The
original checklist stays in the receipt. For a missing catalog connection,
review the exact operation and guest restrictions and automation associations.
Confirm **Connect** for hosted setup or **Use existing** for a visible active
connection owned by the destination. An organization requires a live Admin
with management access. The accepting person alone can confirm.

Acceptance snapshots the dropped restrictions, original slug, catalog,
provider and required OAuth scopes. A receipt without this evidence cannot
authorize a grant. Completion rechecks consent, ownership, authority, scope
coverage, credential identity and epoch. One transaction installs all
reviewed grants and associations, consumes the slot and bound link and queues
one destination audit intent. Retries never replace existing grants. The
review reports retained grants, including any potentially broader policy.
New grants use the shared maintenance, guest policy and thread authority
path. A default guest grant uses the ordinary Add checks. A non-default
guest level or nonempty guest operation list requires organization specialist
channel authority on an organization grant. Review and confirmation check
that authority before hosted setup. Installation fences it again and keeps
the reviewed restrictions intact. Platform-bound and automatically provisioned connections cannot be
selected. Destroyed specialists and deleted automations drop out of the
install and require renewed consent. A change of ownership blocks it.

Only an active destination-owned service at the installed ID resolves a
slot. Losing that service reopens the slot with a different review version.
If the previous connection was deleted, installation discards any remaining
grant for that ID. A new grant uses only the slot's recorded operation and
guest restrictions. Other connections keep their own grants.
A dependent automation stays paused until its exact mapping is installed.
A bot requires verification completed after acceptance. Receipt history
checks the gate once per page and batches lookups by resource type.

## Administrative takeover

In **Organizations → Members → Former members**, a current Admin can
start a handover for a person who left or was removed. The organization
must be live. The source must have a revoked membership in that organization,
with no active membership, and must be different from the administrator.
The server binds the organization's ID, membership ID and exact revocation
time to the review. Rejoining cancels a pending offer. Leaving again requires
a new review. A deactivated account can be a source. Erased accounts and
accounts with pending erasure cannot participate.

The inventory covers everything the former member owns personally across
organizations and private work. It includes specialists with their memory
notes, eligible grants and policies, schedules, assistant webhooks, app
connections and channel bots. A specialist always includes its memory.
Personal NyxBot stays with the former member. Personal OAuth credentials
stay with their owner and the recipient uses the [reconnect checklist](#handovers).
Selected [connections](#connections) use the exhaustive dedicated app
credential classification, dependency revision, exact slug, identity
checks and fresh service, endpoint and credential IDs. An ineligible
connection stays at the source and creates a reconnect action. A catalog
slot with sufficient evidence uses the normal D2b installation flow.
Busy work or a changed revision blocks the move. The Admin's offering
session supplies the sender fence. Source ownership and credential
provenance still refer to the former member.

Eligible selected [channel bots](#channel-bots) retain their registrations and
eligible credentials under the new owner. Acceptance advances ownership
generation, retires routes and queues gateway releases for linked bots.
A linked personal specialist and its selected bot move together. An
excluded bot disconnects and remains at the source. A bot selected on
its own retires its old personal assignment without moving the agent.
The checklist requires verification after acceptance. The takeover never
moves a personal OAuth grant. A bot with an OAuth credential reference,
an X account, a Messenger page token or an Instagram user grant stays with
its owner. The recipient
gets a new-bot setup action. This applies to both standalone bots and
specialist links. The linked specialist disconnects on acceptance. An
incomplete personal assignment also disconnects when its specialist moves.
The standalone review marks an incomplete assignment ineligible and gives
the reason. Neither case prevents moving the remaining items.
Incoming identifies the takeover and warns that the former owner may
still have provider access. Rotate each credential at the provider after
acceptance and before use. Notices and audit counts include moved apps
and bots, with each shared resource counted once. Counts describe the
proposed moves on offer or cancellation and the actual moves on acceptance.
Reconnect and new-bot actions are excluded.
The combined 96-item limit, busy checks, version checks, recipient limits
and atomic publication rules apply.

The initiating Admin uses a live first-party human session. Keys, service
accounts, delegated, relay and OAuth client tokens cannot initiate a takeover.
The Admin proposes on behalf of the former member. The recipient must be a
current active Member or Admin of the same organization, including the
initiating Admin. Even that Admin must separately review and accept in
Incoming. The review names the Admin and identifies the source as a former
member. The former member has read-only ownership history.

The organization scopes discovery and initiation under
`/api/v1/orgs/{org_id}/departed-members`. GET lists former members.
Under `/{member_id}/handovers`, GET `/inventory` and GET `/recipients`
return paginated choices, POST `/preview` expands the selection and POST
to the collection offers the reviewed version. Recipient decisions and
receipt reads use the shared ownership and handover routes. The initiating
Admin can list, inspect and withdraw pending offers in Sent while they
remain an active Admin of the organization. The former member cannot
exercise these controls. Preview aborts the authority checks before
persisting its hidden draft, leaving authority and session revisions intact.

Offer and acceptance each check the initiating Admin's live authority,
offering session, [rollout gates](SECURITY_ROLLOUT_READINESS.md#handovers),
recipient eligibility and source departure. Both transactions fence the
memberships and erasure admission for all three people. Acceptance also
fences the accepting session and claims the pending invitation. Losing a
race with another decision or a source change cannot partially move assets.
Overlapping combined offers cannot coexist while either is an administrative
offer. The Admin can withdraw and the recipient can decline. Both actions
and rejoining cancel a pending offer. Natural expiry follows the shared
24-hour deadline. Expiry alone generates no cancellation event.

Each offer, acceptance or cancellation records a notice in the former
member's history, including for a deactivated account. Notices identify
the organization, Admin, recipient, outcome and counts by kind. Delivery
uses the ownership notification channels. The same transaction enqueues
`handover_takeover_offered`, `handover_takeover_accepted` or
`handover_takeover_cancelled` through `security_effect_intents` once per
distinct organization and party trail. Audit metadata contains only the
Admin, organization, source and recipient IDs, offer ID, revision, counts
and outcome. Neither notices nor audit contain item names, instructions,
memory contents, secrets, webhook URLs or messages. Replaying a committed
request creates no further events or notices.
Read-only history is available after the audit relay appends the source
event. Telegram and push delivery are best effort. A worker claims each
queued notice once before attempting delivery. The queue follows the
invitation's retention. History resolves current names by ID.

## Connections

The **Advanced** tab offers connection transfer to the active personal owner
in a first-party session. Admin status confers no additional access. The
destination is another active person or an active organization the sender
belongs to. A person accepts for themselves or an active admin accepts for
their organization. The sender's session and organization membership must
remain valid at acceptance. The [readiness gate](SECURITY_ROLLOUT_READINESS.md#feature-configuration-and-execution)
and default-off `connections:ownership-transfer` flag apply to the sender.
The authorization probe ignores platform roles and returns HTTP 200 with
`can_transfer: false` when the flag is off or serving readiness is unavailable.
Preview, proposal and first acceptance still require both gates.

A personal recipient is selected by exact account ID. The picker and preview
show only that ID. Neither preview nor proposal checks the recipient's
namespace. Only the verified recipient sees a slug conflict during acceptance.
The sender may retain access to the credential, provider logs and messages.
Accept only from a trusted sender and rotate the credential at the provider
after accepting, before using it. Pending invitations expire after 24 hours.

Only a direct, user-created, dedicated credential on an active public system
catalog route qualifies. The catalog, live API-key provider, endpoint and
effective authentication must agree. The following list is exhaustive.

| Credential | Catalog evidence and additional checks |
| --- | --- |
| Application API key | `llm-openai` with a service-account key. Ordinary user or project keys have insufficient ownership evidence. |
| Telegram bot | Dedicated `api-telegram-bot` with path authentication and a positive numeric bot ID. |
| Discord bot | Dedicated `api-discord-bot` with `bot_bearer` injection into Authorization and a three-part token whose first segment decodes to a canonical positive numeric ID. These local checks cannot establish whether Discord issued the token to a bot or a person. |
| App ID and secret | `api-lark-bot` or `api-feishu-bot` with the tenant token exchange and exactly the two app fields. |

Unknown provenance, custom destinations, provider tokens, authorization or
refresh state, OAuth clients, platform bindings, node routes, pools and shared
backing rows block transfer. Reconnect platform keys and personal OAuth
accounts independently. Remove custom headers, frame injections, identity
forwarding and delegation before review. The preview gives examples of affected source
agent grants and model routes of every kind, agent bindings, triggers,
restricted API keys, shared-agent consents, service-account key-read grants
and execution permissions by opaque ID. Expiry dates are informational.
The version binds identities and decision or revocation state, so time passing
alone does not invalidate review. The list is illustrative. Key policies,
durable operation grants, external machine grants, OAuth consents and refresh
tokens, and service approval configurations can also reference the old ID.
Acceptance removes the source connection from live specialist grants in
the transfer transaction. A combined handover first remaps the grants of
moving specialists and retires their source copies. Other references stay
on the source. Fresh IDs prevent them from granting access to the destination.
Broad access rules at the destination can already
allow use of the new connection by slug.

Preview and proposal check the sender's active channel bots only. After
recipient authorization, acceptance checks active bots across owners and
returns a generic conflict on a matching platform identity. This includes
both Telegram registration modes, Discord bot IDs and Lark or Feishu app IDs.

Acceptance rechecks the version and dependencies and checks the exact slug in one
transaction. The destination's live or disabled connections, pool slugs
and executable inherited organization connections reserve their names.
An inactive row without a deletion marker reserves a name only while its
endpoint still exists under that owner. The unique slug index covers active rows.
A conflict blocks the move. The destination receives fresh
service, endpoint and credential UUIDs, unchanged slug and labels, a
context-bound credential and a new history. Source deletion leaves a
[tombstone](AI_SERVICES_ARCHITECTURE.md#delete-leaves-a-tombstone).
Already dispatched work may finish. Provider-side copies remain valid until
rotated. Chained events identify the proposing and accepting people separately
and carry the transfer and resource identifiers and both owners. The proposer
event includes the original IP address, user agent and keyed session fingerprint.
The recipient event includes the accepting request's IP address and user agent.
System attribution on the source journal keeps the accepting person's identity
out of the sender's archived history.
The same accepting person can retry the invitation while it remains available
and they retain recipient authority. This receipt read is independent of the
sender's current status, feature flag and fleet readiness. A retry does not
repeat the move or audit.

## Specialists

Only the live personal owner of a live specialist can offer it, using a
first-party human session. No key or administrative override qualifies. The
destination is another active person or an active organization the giver
belongs to. A person accepts for themselves and a live organization Admin
accepts for the organization. The [rollout gate](SECURITY_ROLLOUT_READINESS.md#specialist-transfers)
applies throughout review and acceptance.

Preview and proposal take an optional `include_memory` boolean (default true).
Consent binds the destination ID and type, the giver's organization membership
when applicable, the memory choice and source contents, profile, skill pins,
grant identities and restrictions, channel assignments, transport, policy
revision and linked bot identity, owner, generation, configuration and access.
For X, consent binds the dedicated credential ID, owner, type, source and
provenance, provider identity and availability, scopes, status, connection
handle and dependent references. Token bytes, refresh leases, timestamps,
diagnostics, polling progress, conversation routes, execution activity, guest
model notices and destination inventory do not version the offer. A live
poll or refresh blocks transfer until it finishes. Acceptance retires the
current routes and records their count inside the transaction.

For an individual specialist transfer the transaction chains the transfer
audits for both owners and queues gateway release audit intents. The relay
appends those release events after the transfer audits.

The giver sees only source facts. Transferable
connection rows say `recipient` until recipient review. The sender receives no
target lists, skill visibility, model fallback, name or capacity checks.

The recipient reviews the offered profile and instructions as untrusted
content. Each inbox read and acceptance checks the actual accepting person,
including the Admin for an organization, against the destination's current
permissions, skills, model and channel flags. Each unavailable or changed
offer stays in the inbox with a blocker. A changed source requires a new
offer and hides the unreviewed contents. A destination change such as
connecting a service or publishing a pin allows another review of the same
invitation. External pin checks run before the write transaction and apply
only to the verified offer. The 24-hour expiry and giver rollout gate apply to new
acceptances. A completed specialist invitation remains replayable by its original
accepting human with the same mapping digest even after invitation deletion or
flag disablement. Organization replay requires current Admin access.

Acceptance takes `grant_mappings`, an object from offered connection ID to
destination connection ID. Omitted mappings drop access. Unknown, reused or
incompatible choices fail. The transaction rechecks the offered version,
matches selected active connection ownership, catalog, slug, endpoint and
binding, recomputes keep, map or drop after filtering by Admin access, and checks name and capacity after writing the destination user.
This serializes publication with ordinary creation and other acceptances.

The new specialist gets a fresh ID, exact name, display name, description,
specialty, persona, voice instructions, avatar and channel notice preference.
Model selection is checked for the new owner and falls back to the default
when unavailable. Exact skill pins and dependencies require destination
visibility. Unverifiable pins block acceptance until published or removed.
Only the count of embedded memory notes appears in review. Exclusion leaves
the destination memory empty. Private notes, shares, consents, approvals,
requests, machines, logins, keys and conversation history stay behind.

Keep an exact eligible destination connection or authorized platform grant.
Map to an active destination connection for the same catalog service or the
same custom slug. Keep operation restrictions, guest levels and guest operation
restrictions only on retained grants. Reset policy revisions and exclude
account read. Existing execution ACLs and billing apply under the destination.
No wallet, ledger or historical usage moves.

Every linked bot must move under the [bot rules](#channel-bots) or be unlinked
first. A missing bot, a bot owned by someone else (including an organization),
an incomplete assignment or an unsupported transfer blocks the offer.
Sender verification, private routes and chat history stay behind. See
[channel bindings](chat/09-nyxbot-orchestrator.md#organization-specialists-on-channel-bots).

Acceptance acquires the specialist and required credential leases and rechecks
source and consent before requesting upstream turn cancellation
before key revocation. Cancellation is best effort and can take effect even
if a later write fails. The preliminary claim is aborted before cancellation.
A decline or withdrawal that wins before the final transactional claim leaves
ownership intact but cannot restart cancelled turns. The transaction destroys the source, clears its chat
overrides and stops follows on other bots, retires old channel keys and routes,
and stages the new assignments. Source threads remain readable until purged.
The receipt pairs the source and new IDs under the transfer ID. Chained
metadata-only events attribute each side to its human actor with that request's
IP and user agent. The destination owner ID identifies the organization when
an Admin accepts.

## Automations

A personal owner offers one schedule or webhook with assistant delivery from
**Automations**. Both people use live first-party sessions. The sender selects
another active person by exact account ID. Administrators have no override.
Preview blocks organizations because they lack an execution principal, funding
lane and delivery policy. Recreate Developer triggers without assistant
delivery under the new owner. The [rollout gate](SECURITY_ROLLOUT_READINESS.md#automation-transfers)
applies to the sender throughout review and first acceptance.
The [shared closing actions](#asset-api) remain available with the automation
flag off. Decline and withdrawal leave the source, schedule and ingress intact.

The 24-hour offer binds the source ID and owner, label, enabled state,
source, schedule and bounds, overlap, assistant target, delivery including
instruction and policies, verification mode and settings, connection ID and
slug, and destination. Completed work, run counters, thread pointers, due
times and failure diagnostics do not invalidate review. The delivery agent ID
binds the target. Filling in its derived owner on first use keeps consent valid.
Acceptance carries
the latest committed progress. A change to enabled state requires new consent
even for an automatic pause. Review
shows the sender's instruction as untrusted text and the automation settings.
A changed source hides the instruction and requires a new offer. Only the
recipient sees destination matches. Acceptance checks them again. The new
automation arrives paused for [review](NYXBOT_SCHEDULES.md#transferred-automations).

- NyxBot maps to the recipient's NyxBot. A specialist requires a completed
  specialist receipt from this sender to this person and a live personal
  agent matching the destination ID. Otherwise the recipient must pick an
  agent. An empty agent ID indicates an unresolved target.
- Resolve `user_service_id` by exact slug against active personal connections
  including platform access checks. Clear unmatched IDs and prompt for
  reconnection. A missing source slug leaves the optional association empty
  and prompts the recipient to review the instruction for required services.
  Free text never selects a mapping.
- Preserve schedule thread and confirmation policies and thread or notification delivery. Resolve Home
  under the recipient and create fresh dedicated and per-run threads. Reset
  chat delivery to thread and require a delivery choice. Setup watches,
  conversation IDs, push endpoints and channel references never move.
- Webhooks keep dedicated and per-run threads. Home resets to a dedicated
  thread and `destructive` confirmation resets to `changes`. Review,
  receipt and paused setup list each changed policy in `reset_policies`.
  The recipient can opt back in through the normal editor warnings.
- Webhooks receive a new ID and fresh verification material. Review and receipt
  indicate external sender reconfiguration. Rotate to obtain usable setup
  details. Receipts and audits omit instructions, bodies, URLs and secrets.

Preview and acceptance return 409 with a retry hint for unfinished runs,
pending deliveries, non-schedule work or a claimed schedule. Acceptance
claims consent, fences both owners against erasure, checks authority and
capacity, deletes the old trigger and future job, creates a fresh disabled
trigger and records the ID pair, receipt and both actors' chained audits
in one transaction. Admission writes the active source and schedule claims
write the exact job. Stale workers lose those fences. The original accepting
person can replay the invitation receipt. Only that person's response includes
`destination_automation_id`. Sender replay by request UUID omits the new
ingress ID. Disabling the flag blocks pending acceptance until re-enabled
within the offer lifetime. Completed receipt reads remain available.

No leases, continuations, notices, retries, history or images move. The
recipient sees no source runs. Original records follow sender retention.
Usage and holds remain with their original principal. Future execution uses
the recipient's budgets, turn pool and billing.

## Catalog services

`DownstreamService.owner_user_id` is the current owner after transfer. Absent or
null values fall back to `created_by` for compatibility. `created_by` remains the
original creator. Private-catalog checks use current ownership; eligible members
of the destination organization can discover its transferred private entries.
Existing independently authorized connections retain their catalog access.

Organization discovery through an explicit `owner_user_id` is additive. Legacy
private entries without that field retain their existing discovery rules; the
creator fallback does not newly expose those entries to the creator organization's
members. Readable organization memberships, including viewers, can discover a
transferred private entry without gaining permission to execute it.

Transferred catalog services remain managed by NyxID platform admins. Assignment
to a person or organization does not grant that recipient permission to edit
shared destinations, endpoints, credentials, anonymous rules, or other shared
catalog configuration. This prevents an ownership reassignment from handing over
control of traffic belonging to other consumers. Platform-protected curation
grants retain their existing platform-issued authority.

This admin-only management rule also applies after transferring a definition back
to its original creator. A transfer keeps `owner_user_id` explicit; it does not
restore the legacy creator-edit permission.

IDs, slugs, endpoints, provider requirements, existing user connections,
credentials, visibility, platform-key grants, prices, approvals, billing history,
and execution configuration are preserved. The current owner's org deletion
checks follow `owner_user_id`; deleting the creator's organization must not
remove a transferred definition.

The first version blocks seeded platform entries, retired platform services,
SSH backing catalog records, and services linked to OIDC clients. Those cases
require infrastructure or OAuth-client handover beyond catalog reassignment.
Blockers appear in the preview and are enforced again on commit.

## Channel bots

Embedded-credential Telegram, Discord, Lark, Feishu, Slack, WhatsApp, Messenger
and Instagram bots can be transferred. The encrypted bot credentials and webhook configuration stay on
the same bot; only its owner changes. This does not revoke token copies or change
the account's ownership at the external platform. Rotate credentials at the
provider when a handover requires that separation.

For Messenger and Instagram, transfer retires delivery authority and records
`reconnect_required`. For a managed inbox, the destination selects Reconnect
and completes fresh Facebook or Instagram consent. For a manual installation,
the destination can instead supply a validated replacement token and explicitly
confirm exclusive routing (`verification_token=exclusive`) together in the
existing credential update. This keeps the public bot ID, establishes a fresh
event cutoff, and preserves any operator hold. Verify refuses the transferred grant until one of
these reauthorization paths succeeds. An unheld managed reconnect verifies the
inbox immediately; a held inbox stays suspended and requires explicit Resume.
Customer access stays closed during handover; review its assignment and exposure.
Retired routes and historical records retain their original owners. A recipient's
personal-account erasure preserves that former-owner history; independently
verified provider deletion retains its captured grant scope.

Every existing route, including disabled routes, is permanently retired by
setting `retired_by_transfer`. Its owner, assigned agent, conversation identifiers,
and historical message metadata are retained. Retired routes cannot be
reactivated through the conversation API, even after a later transfer back to
the original owner. Reply authorization rejects inactive/retired conversations.
The destination creates fresh routes with destination-owned agent keys. Inbound
resolution matches both bot and owner and checks the live bot before callbacks;
outbound delivery checks the current bot before provider work.
An ownership generation detects transfers away and back without treating routine
webhook status or polling updates as ownership changes.
Route creation and ownership transfer serialize on the bot document in MongoDB
transactions, so a concurrent request cannot leave a new previous-owner route
active after the move.

Previously dispatched external requests may finish. The operation does not undo
messages already delivered to an agent or provider, copy downstream conversation
content, or transfer historical message/attachment access. There is no durable
message queue for the interval before the destination configures its routes;
messages without a route follow the existing channel's ingress behavior.

A live ownership check can stop an inbound webhook batch partway through a
handover. Earlier messages remain stored, and the platform may retry the batch
against the bot's current owner and routes. Existing adapter-specific deduplication
and no-route handling still apply; there is no exactly-once delivery guarantee
across a handover.

X bots created through managed OAuth onboarding can also be transferred. The
transfer atomically reassigns the bot and its exact `UserApiKey` row when that
credential is active, belongs to the bot's current owner, uses the platform
OAuth application, has `source: "channel_onboarding"`, and is dedicated to that
bot. The encrypted access and refresh tokens stay on the same row; the transfer
does not duplicate credentials or copy a refresh token to another connection.
Required OAuth scopes follow the bot's selected X events, including public
posting permission when mentions or replies are enabled. Event selections stay
with the bot.
The internal OAuth callback handle changes so a stale authorization callback
cannot overwrite the transferred connection. The bot's credential-row ID stays
the same.

The preview reports specific blockers for shared credentials, pending or invalid
connections, mismatched ownership or provider configuration, and OAuth work in
progress. References from other bots, including inactive bots, connected
services, and agent credential bindings prevent the credential from moving.
Commit rechecks these dependencies transactionally. A running channel poll or
OAuth refresh must finish before the transfer can proceed. Destination limits
use the same transactional capacity fence as bot registration.

Managed Telegram (`telegram-new`), Aurinko email, and other unsupported adapters
remain blocked. Aurinko has separate owner-bound mailbox subscription, batch,
receipt, and send records; transferring its credential alone is insufficient.
These adapters require their own registration or subscription handover.

## API

The admin aliases require a live NyxID platform admin. `kind` is `service` or
`channel_bot`. They are included in the generated OpenAPI document.

| Method | Path | Purpose |
| --- | --- | --- |
| GET | `/api/v1/admin/ownership/{kind}` | List up to 50 active resources; optional `owner_user_id`, `search`, and `offset`. Follow `next_offset`. |
| POST | `/api/v1/admin/ownership/{kind}/{id}/preview` | Read-only preview with destination, effects, blockers, and version. |
| POST | `/api/v1/admin/ownership/{kind}/{id}/transfer` | Propose a reviewed transfer or replay its committed receipt. |

Preview body:

```json
{"new_owner_user_id":"<destination UUID>"}
```

Transfer body:

```json
{
  "new_owner_user_id":"<same destination UUID>",
  "expected_version":"<version returned by preview>",
  "request_id":"<fresh UUID v4; reuse for retries>"
}
```

Unknown request fields are rejected. Same-owner, blocked, and stale transfers
never partially move a resource. No force/bypass option exists.

## Deployment and verification

Transactions require the existing MongoDB replica-set deployment. Upgrade all
API replicas before performing the first transfer: old binaries do not
understand catalog owner overrides or retired channel routes.

Regression coverage exercises live admin revocation, org-admin/operator denial,
transaction conflicts, invalid/inactive destinations, idempotent retries,
preserved catalog configuration and connections, source-access removal,
destination-org discovery and revocation, bot route retirement and transfer-back,
dependency blockers, response redaction, audit delivery, and UI confirmation,
cancellation, conflict recovery, and uncertain-response retry behavior.
Additional transaction tests cover concurrent registration at the destination's
bot limit, route creation during transfer, and organization-deletion cleanup.
X regressions cover organization-to-person handover, destination token refresh,
source-owner denial, stale callback rejection, shared and inactive consumers,
pending authorization and refresh leases, stale-owner reference creation, and
receipt replay without repeating the credential handover.
