# Organization specialist agents

## Ownership and roles

`AssistantAgent.user_id` is the polymorphic owner (person or organization User),
matching nodes and services. Existing agents remain personal. Organizations MUST
NOT have a NyxBot. No separate organization ownership field is added to agents.
Authorization MUST use `org_service::resolve_owner_access` and live organization
and membership state. An active Admin or Member with proxy rights is eligible
for a specialist’s maintainer list, user list or both. A Viewer can inspect
profile metadata. Service scopes still constrain resource grants and execution.

An active member can [transfer a personal specialist](ADMIN_OWNERSHIP_TRANSFERS.md#specialists)
to the organization. The accepting Admin initially holds the explicit user and
maintainer seats. No additional seat goes to the giver. Organization billing,
member enforcement, limits and memory visibility apply.

### Specialist limits

Organization-owned specialists use `max_live_subagents` on the organization's
`assistant_settings` row (`_id` = organization user ID), default 8, range 0–32.
NyxBot settings → Tasks & specialists → Organization agents lists active Admin
and Member organizations with specialist caps. The page displays the
server-provided platform maximum. Editable caps are labelled Maximum live
specialists, with an Edit action that focuses the numeric field. Admins edit the
cap; Members
see it read-only; Viewers are excluded. Lowering the cap keeps existing specialists and refuses creation
until the live count is below it. Concurrent-turn pools remain keyed on the acting
person and use that person's `max_concurrent_subagent_turns`. Organization deletion
removes its settings row. A new row retains every other preference at its default.

`GET /api/v1/assistant/nyxagent/settings/organizations` batches organization and
settings reads and aggregates live counts. `PUT .../organizations/{org_id}` accepts
only `{max_live_subagents}` for an organization UUID. Both endpoints require a
first-party human, the engine and `assistant:org-agents`. Missing or inactive
organizations, non-members and Viewers receive 404; Members receive 403 on PUT;
invalid caps receive the personal settings validator's 400. The targeted live
authority reads, cap write and changed-value audit commit in one transaction.
`assistant_org_settings_updated` records the person as actor with `org_id`,
`max_live_subagents` and the exact stored `previous_max_live_subagents` (8 when
there is no row). Unchanged caps produce no audit.

Creation refusals identify personal or organization ownership and use wording
that applies to every numeric cap. NyxBot's `limit_reached` result includes
`limit`, `live`, `scope`, `can_change_limit`, `settings_url` and, for organizations,
`organization: {id,name}`. It directs the person to reuse or destroy a specialist
or open settings; Members ask an organization Admin. The canonical deep link is
`/assistant?panel=nyxbot&panelTab=tasks/organizations`, also returned by
`nyxid__settings_link` area `organization_agent_limits`. The web panel focuses the
Organization agents heading when it renders. The group loads independently of
personal preferences. Creation dialogs show capacity and offer a settings action
at the cap; Members are told to ask an organization Admin. Organization capacity
refetches when the section or creation dialog mounts and on window focus. Opening
creation also refreshes personal capacity; a failed creation refreshes both.
Refreshed organization caps update pristine settings fields and preserve dirty
drafts. Dialog and panel behavior follows the
[grouped form rules](../DESIGN.md#grouped-lists-assistant-forms).
Workspace search exposes the same destination.

## Member access and governance

Each organization specialist has two independent lists. Maintainers can change
its profile, grants, skills, shared memory and other configuration. Users can
chat with it and use it through supported crews, delegations, automations and
member channels. On either list, `null` inherits all eligible members, including
future members. An empty list grants that capability to nobody. An explicit
list accepts up to 128 distinct eligible person IDs from the owning organization.
Existing specialists inherit both lists until an Admin changes them.

Any live Admin of the owning organization can inspect the lists using a first-party
human session or access token. When authoring is available, that Admin can also
replace the lists, even if both are empty or exclude the Admin. Admins can add
themselves. Each change records the actor, organization, specialist, new revision,
change counts and explicit self-adds in the security audit. Governance is available
through the API and CLI. NyxBot has no tool or approval card for editing these lists.

A save must supply the revision the Admin read. Concurrent saves from the same
revision can commit one change. Saving equivalent sets, including a different
ordering, preserves the revision and produces no audit event. A narrowing advances
the affected capability’s internal revision. Removing one person, or changing
inheritance to an explicit list, can therefore invalidate older work even for
people who retain access. A new permitted turn provisions its credential automatically.
Widening a list preserves its capability revision. Removing and re-adding a
person cannot revive work admitted before the removal.

Departure or demotion to Viewer prunes explicit selections transactionally.
Rejoining or regaining Member status requires a fresh selection on a restricted
list. Under inheritance, promotion restores eligibility for new work. A demotion
from Admin or Member to Viewer advances the person's membership eligibility
revision in the same transaction as the role change. Removal, self-leave,
account disable and personal erasure also advance it. Promotion and saving the
same role preserve it. A rejoin retains the counter and receives a new join
timestamp.

Delayed work records the acting member's eligibility revision alongside the
specialist's use or maintenance revision. Both must still match at execution.
An allowed new turn obtains a fresh thread key after a change. Earlier keys,
queued events, confirmations, group assignments and resumptions stay refused.
A missing revision reads as zero on both memberships and work. This requires
no backfill. During rollout an older replica can demote a member without
advancing the counter, and older execution readers ignore the counter. Full
enforcement starts once all writers and readers are upgraded. Rollback needs
no data change.

Genuine non-member guests use the specialist’s existing channel guest policy.
A verified org member excluded from the user list is refused on the member
lane. Guest exposure cannot turn that member’s request into an org-paid guest turn.

## Actor, threads and execution

[Workspaces](chat/14-guild.md#organization-execution) uses a separate
organization execution path. Only an admitted job on an active share can
authorize a hidden thread or tool-free answer. The specialist’s organization
owns the session, key and charges. Member access, personal history and
ordinary organization chat keep their existing actor and payer rules.
The organization’s `max_concurrent_subagent_turns` sets work concurrency.
The specialist headcount setting `max_live_subagents` remains independent.

In direct chat the organization owns the specialist. The acting person owns each conversation,
credential, approval and action card. There is no shared organization home thread.
Home-thread lookup and every history query MUST include the acting person.
Organization membership MUST NOT confer access to another person's transcript,
attachments, queued events, session binding or cards. Shared organization group
transcripts use the separate explicit participant ACL below; they confer no
access to another person's private or hidden thread.

Thread keys retain the acting person's identity and carry an organization-owner
binding, checked against live membership on every authentication, including
machine gateway jobs. Authentication MUST resolve this access once and reuse its
actor/owner-bound snapshot for service and node authority, chat lookup and final
execution checks within that request. An admitted request may finish with its
snapshot; a new request MUST resolve live access again. Snapshots MUST NOT be
persisted or shared across requests. Effective authority is the intersection of agent grants,
B1 scopes and the person's live organization resource access. Grant and scope
changes update every member's thread keys transactionally. Credential resolution
MUST NOT fall back to a member's personal resources or another organization.
The assistant engine/model transport retains its existing narrowly bounded
exception. Ordinary service execution and platform-key billing use the existing
`BillingOwnerResolver::resolve_for_execution`; platform usage bills the person.

Organization agents may receive only their organization's services, connections
and machine nodes, and catalog/platform services using existing organization
bindings. Personal resources and saved logins MUST be refused. Maintenance must
not grant resources the maintaining person cannot access. Account-wide personal
management access and guest/channel sharing are not organization-agent grants.

MCP discovery and execution use the same organization-bound connection scope.
The live member ACL is applied before slug collision resolution, so a personal
connection or a connection from another organization cannot shadow an
organization connection. `nyx__list_connected_services`, `nyx__search_tools`,
`tools/list`, `/api/v1/mcp/config`, `nyx__call_tool` and direct `tools/call`
dispatch preserve the selected `UserService.id`. On REST slug routes, a
granted bound-organization connection, including a model/inference connection,
owns its slug over a same-slug personal connection. Without that grant, the
existing cascade and the documented implicit model-transport exception are
unchanged. Granted rows report `chat_access: granted`; other live organization
rows may report `acknowledgement_required` and are handled by the existing
service gate rather than becoming an `Unknown tool`. A new request rechecks the
same live ACL.

## Management, skills and memory

Personal NyxBot tools accept an explicit `org` selector (ID, slug or unambiguous
name). They resolve ownership and recheck the maintaining person's authority;
specialists cannot maintain other agents or self-escalate. Widening operation
scopes and adding/re-pinning skills retain one-use cards decided by the requesting
maintainer, bound to the exact agent and change. Destruction retains confirmation.
Ornn search and pinning use the managing person's own visibility.
[Organization work in Workspaces](AGENT_SKILLS.md#organization-specialists-in-workspaces)
can use reviewed public pins without a member identity. In direct chat,
attached previews and runtime reads keep the acting person as Ornn's signed principal,
but use only the owning organization's accessible Ornn connection. Ornn decides
content visibility for that person, including creator and direct-user access;
NyxID does not require an additional org grant. Ornn's private org grants receive
a purpose-limited, live-checked membership callback;
no member's personal connection or general account token is borrowed. See
[Agent skills](AGENT_SKILLS.md#storage-and-authority). Preview success is specific
to the testing person; runtime additionally enforces the key, turn and policy.

The acting person's personal NyxBot may discover and delegate to an organization
specialist that person can use when `assistant:org-agents` is enabled for that
person. Disabling this discovery/admission gate never disables existing thread
enforcement. Its roster and turn instructions show only live
Admin/Member memberships with `can_proxy()`, using `org-slug/agent-name` labels;
Viewers and inactive memberships are omitted. `nyxid__message_subagent` accepts
the qualified label or agent ID. Bare names prefer personal specialists and are
accepted for an organization agent only when the usable match is unambiguous.
The delegated conversation remains private to the acting person, carries the
organization owner binding, uses only the organization's grants/skills/memory,
and reports back to the assigning NyxBot. Membership is checked again at
admission and on every execution. If an organization agent lacks a grant and the
acting person maintains it, the existing orchestrator card flow remains available:
that person's NyxBot or the person may decide the card, subject to the existing
resource ACLs and one-use owner confirmations. Otherwise refuse with
`organization_grant_required` and ask an organization maintainer to change the
agent's grants. The same maintainer check applies to skill, operation-scope,
machine and account permission requests. Decisions, including legacy cards,
MUST recheck live maintainer authority inside the decision transaction; a personal
NyxBot never confers organization authority of its own. Requests reuse the
authentication snapshot when present, and granted calls add no maintainer reads.
The specialist’s maintainer list applies inside the eligible Admin and Member roles. Ordinary
action confirmations remain decided by the acting person; they do not confer
new grants or permit personal account access for an organization agent.

Agent memory is shared organization data. Direct reads, counts, edits and
deletions require maintenance. Users receive this memory in the model context
and can ask the specialist about what it knows.
Turn instructions MUST identify this shared memory and prohibit storing a
member's private content in it. Shared memory is never populated automatically
from another member's transcript. Viewers receive profile metadata without memory
or private thread data. The policy-change audit records identifiers, revisions and bounded change facts.
Prompts, memory, skill bodies and credentials stay out of that record.

The Assistant agent list separates Personal and organization ownership. Its + menu
offers Organization agent and Organization crew beside the personal choices to an
Admin or Member of an organization while `assistant:org-agents` is on. Detail
shows ownership, the maintaining roles, and the caller's read-only/use state.

## Rollout

Creation is gated by the default-off `assistant:org-agents` feature flag, evaluated
for the managing person. Deploy every auth, proxy, MCP and worker replica before
enabling it. Old replicas do not understand the live organization binding on
person-owned thread keys and could retain authority after membership removal.
Enforcement is always enabled independently of this creation gate. Disable the
flag before rollback, drain organization-agent turns and revoke their thread keys
before running old binaries. Personal agents remain backward compatible.

Access-list authoring has its own default-off flag,
`assistant:org-agent-access-lists-v1`. Disabling it leaves every saved
restriction in effect. Roll back to a release that enforces those restrictions.
See [security rollout readiness](SECURITY_ROLLOUT_READINESS.md#organization-specialist-access-lists).

## Organization group chats

`AssistantGroup.user_id` is the polymorphic owner. Organization groups store an
explicit, unique `participant_user_ids` list (at most 16 people, including the
creator at creation) and `created_by_user_id`. Personal groups ignore these
defaulted fields and retain their existing behavior. Organization groups contain
1–8 live specialist agents owned by that same organization; NyxBot, personal and
other-organization agents MUST be refused. Creation requires the existing
`assistant:org-agents` flag and live `can_proxy()` membership.

Every group read, post, attachment read, card decision, live subscription/delivery
and queued-work admission MUST require both explicit participation and live
active `can_proxy()` organization access. Resolve owner access once per request
and share only that request's snapshot. Non-participants and ineligible members
receive not-found-shaped errors. The creator and participating organization
Admins may manage the name, agents, lead and participant list or delete the group.
REST and NyxBot deletion require this management authority before loading or
cancelling member execution threads, async work or machine work.
Every added person MUST have active Admin/Member access. Leaving or removing a
participant MUST transactionally delete that person's hidden threads, keys,
credentials, cards and pending requests with the participant-list update. Refuse
while that person's turn is live. Shared messages and their uploads retain their
normal retention policy. A live creator or participating Admin MUST remain;
otherwise refuse the change and ask the manager to delete the group. The last
participant's departure cascades through group deletion. Deletion removes the
transcript, attachments, and every participant's hidden member threads and keys.

Each human message records its author and shows that person's display name.
Every message chain retains its triggering person, including agent hand-offs and
their bounded budget. Hidden execution threads are unique per (group, agent,
triggering person), created through `create_thread_for` with that person as actor.
Their keys, grants/scopes, live organization checks and person billing retain the
B3a contract. Transcript cursors belong to each hidden thread. Turn instructions
identify the shared group, triggering person and participants by display name,
and prohibit copying private member content into shared agent memory.

Cards belong to the triggering person. Participants may see the card and whom it
awaits; only that person may decide it, with a not-found-shaped refusal otherwise.
Plain-text/channel approval shortcuts MUST NOT apply. Proxy/exact-service cards
also bind the group, hidden thread, person and request chain; notifications go
only to that person, and these cards appear in the group's ACL-protected view.
Existing organization approval policies still apply: an Admin-only service
policy also requires the triggering person to be an authorized Admin. Uploads retain the acting
person's ownership for retention and sweep, while group attachment reads require
the live group ACL. Only agents handling the upload's turn receive its content.
Ineligible participants' queued work is dropped on admission with an
identifier-only notice; it MUST NOT acquire another participant's authority.

Live events carry identifiers only and are routed to currently eligible explicit
participants, never the organization user ID. Both subscription and every
delivery decision recheck eligibility; unrelated personal paths incur no new
database reads. The change-stream loop MUST NOT await organization lookups:
enqueue group identifiers to one bounded worker, coalesce each group over 250 ms,
and resolve eligibility once per batch. Overflow may drop identifiers; polling
and the 15-second sweep remain the backstop. Every organization message,
including system notices, stores a server-only routing marker independent of
its author. Pending-card reads batch acknowledgements over the hidden thread IDs.
Responses project owner, participant display names and caller
role through dedicated DTOs. Audit records actor, owner, group and change kind,
never message, upload, memory or credential content.

Existing group routes and management tools accept the B3a organization selector
(ID, slug or unambiguous name). Personal NyxBot may manage authorized groups but
MUST NOT post into or follow organization groups. Channel links now have a
separate default-off `nyxbot:org-specialist-channels` contract: only live admins
link same-org bots and specialists, verified members use their own org-member
lanes, and guests use bounded org-wallet authority. New bindings enable guests,
including private chats, with disclosure before confirmation; missing billing
refuses guest execution without changing that choice. Admins change bot settings;
Members read them without private-chat/history data. Existing amount and bot-detail
responses stay compatible; clients tolerate future absent amounts. This does not
publish the agent as a shared agent or admit guests to org groups. See
[the channel contract](chat/09-nyxbot-orchestrator.md#organization-specialists-on-channel-bots).
The channel contract also defines the [admin guest transcript read](chat/09-nyxbot-orchestrator.md#guest-settings-and-binding-recovery).
Outside that enabled path, incompatible links retain
`organization_agent_channel_unsupported`. Personal bots still cannot target org
specialists. From their own chat, members may delegate to an org specialist via
`nyxid__message_subagent`; that path's authority and billing remain unchanged.
Keep `assistant:org-agents` off while deploying, including when upgrading from
B3a, then enable it only after every auth/proxy/MCP/worker replica is upgraded.
Old group routes fail closed through actor/owner equality, but B3a binaries do
not understand a group key's participation binding. Rollback MUST first disable
creation, stop/drain group turns and revoke their thread credentials/keys before
restarting older replicas. Disabling creation alone does not revoke existing
keys. Older member-thread history/card readers also lack the participation
check: keep those routes on upgraded replicas while group data remains, or
securely archive/remove the org-group hidden threads, messages and cards before
rollback. Key revocation alone does not protect those reads. Existing
organization groups otherwise require upgraded replicas.

### Authored skills

NyxBot skill authoring retains L1 PR-2's person-only Ornn publication boundary.
An org maintainer can attach existing approved Ornn skills, but drafting for
publication on an org agent refuses `owner_binding_unavailable` before any
external mutation. It never publishes to the maintainer's personal account as a
fallback. Existing org learning proposals, review and pinning rules are unchanged.
