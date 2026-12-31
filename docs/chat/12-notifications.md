# NyxBot Notifications

Notifications is the acting person's durable feed for work that happens outside
the conversation they are watching. It appears behind the default-off
`assistant:notifications` flag in the NyxAgent assistant on web and mobile.
The mobile approvals **Activity** screen keeps its existing purpose.

## Audience and kinds

Each row belongs to a person, never a guest or an organization. An organization
specialist's private work belongs to the acting member. An organization channel
route belongs to its linking administrator. Source access is checked again when
reading previews or sending push; leaving a group or losing organization access
must not expose the retained source through the feed.

| Kind | Authoritative source | Identity |
| --- | --- | --- |
| `automation_result` | A trigger run completes, including result delivery | One row per run |
| `automation_problem` | A run fails, an actionable admission wait expires, result delivery fails or becomes unknown, or a trigger auto-pauses | One row per run or existing pause notice |
| `needs_decision` | An assistant acknowledgement or [personal workspace request](14-guild.md#answering-workspace-asks) is pending | One row per card or recipient and ask |
| `agent_update` | Background agent/event replies, specialist reports and public group replies settle, or a private [workspace notice](14-guild.md#waiting-for-an-agent) arrives for a limit, funding, publication confirmation or an action needing review | One unread coalesced row per visible source |
| `chat_update` | A channel bot's reply settles in a private chat, group or topic | One unread row per channel conversation |
| `group_mention` | A collaboration message mentions the person | One unread row per group |

An ordinary user-origin web turn produces no notification. A failed background
turn still produces an update, using the saved failure notice for its preview.
Hidden member execution threads route through their visible group transcript;
they do not produce a second private-thread update. Automation turns use the run
notification rather than a second generic agent update. Technical overlap skips,
missed historical windows and the owner's explicit cancellation do not produce
an actionable problem. Reason codes come from the existing run and delivery
states; notifications introduce no replacement failure taxonomy.

An open workspace question, review, routing request or decision uses
`needs_decision` with source `workspace_ask`. Its source ID is the workspace.
The ask and optional item identify the answer controls on
`/assistant/workspaces?workspace=…&ask=…`. Item requests also carry `item`.
Clients advertise `workspace-asks-v1` in `X-NyxID-Chat-Capabilities` for
list, summary and mark-all. Explicit IDs work for push taps. The digest
tool receives no delegated workspace content. Seeing a request leaves it
pending. A closed or inaccessible ask disappears from the feed.

The assistant notice queue (`assistant_service_execution`) holds these
rows separately from older readers. A newer revision replaces the previous
receipt for that recipient and ask as one unread row. Its deterministic ID
includes the revision, so an older visibility check or read cannot close it.
Reading or closing a revision prevents rediscovery of that same revision.
The queue stores no title or preview.
Open asks have no card deadline. The worker renews their retention while
they remain open. List, summary, push and chat recheck the current
recipient and source. List and summary check up to eight previews at a
time. Each batch gets a fresh delegated credential and stops before it
expires. A temporary failure keeps the open row in place and preserves
its unread count. It exposes only the stored references and generic
labels, with no question text. The activity window does not limit ask counts.

A workspace limit uses `agent_update` with reason `workspace_limit`.
Its source is the fixed event in the agent owner's private NyxBot conversation.
The notification panel and transcript localize the same fixed message.

For `agent_update`, `chat_update` and `group_mention`, a new event increments
`count`, replaces only the latest source identifiers, and advances `updated_at`
on the existing unread row. Reading that row closes its coalescing window. The
next event creates a new row. When different coalesced kinds share a source,
they increment the same row and its kind follows the latest activity. The
source key contains the canonical visible destination, without the kind. A saved
conversation uses `conversation:<id>` for both channel and background activity,
so owner DMs and later events on the home thread share one unread row. Its
latest kind and full source references replace the previous activity. Unlink
removes a merged row only when its latest activity references that channel;
a later non-channel event clears those references and survives unlink. A unique
partial index on `(user_id, source_key)`
for `coalesced: true, unread: true` enforces the window across replicas; updates
and increments happen in the source transaction. Run and card rows use UUID v5
identities derived from the source identity, so recovery cannot duplicate them.
Pause rows reuse the scheduler's pause notice identity.

A specialist guest call stopped by the connection owner's approval policy produces
an `agent_update` with reason `guest_approval_required` and source type
`agent_grants`. Its link opens Grants. The specialist owner, or each current
admin of its active organization, receives the update if their notification
flag is enabled. List, summary and push preparation recheck the agent, service
grant and current owner or admin access. Refusals share a ten-minute notification
window per agent and service. Grants shows the latest refusal even during that
window or when the feed is disabled.

Clients that understand this source send `X-NyxID-Chat-Capabilities: agent-grants-v1`
on list, summary and mark-all requests. Without that token, the server excludes
Grants rows before pagination, unread counts and bulk read updates. A push tap
can still acknowledge its exact notification id. Push uses the existing
`agent_update` kind and agent details link.

The signal on the agent holds the service name, method, declared path template,
policy reason and timestamps. An operation without a matching declared route
displays “Unlisted route”. Feed rows use `assistant_guest_approval_notifications`
with the existing read, coalescing, push and 30-day retention rules. Older
replicas ignore this collection and the additive agent field during rollout.

## Stored data and retention

`assistant_notifications` stores UUID string ids, the audience, kind, source
identifiers, count, stable outcome/reason codes, timestamps, read/resolution
state and push state. It stores no message body, title, summary, preview, device
token or credential. Date fields use BSON dates, including optional dates.

`source.type` is closed to `conversation`, `group`, `channel_chat`,
`collaboration_group`, `trigger` and `agent_grants`. `source.id` identifies the visible source.
A personal channel chat uses its assistant conversation id, with a separate
`channel_id` for the NyxBot channel connection and `thread_id` for its provider
chat. Organization channel sources use that public provider chat's thread id.
Member activity retains the acting member's private `conversation_id`; guest
activity carries no private conversation id and links the route's administrator
to the agent's Channels page. Its preview comes from the sanitized public
transcript. `conversation_id` is also carried on automation sources that have a
saved run thread, so opening the thread can mark all related activity seen.
Optional message, turn, run, card, group, agent and API-key references support
batched preview reads, card resolution and exact-source cleanup.

Personal NyxBot chats through a shared platform entry are also `chat_update`
sources. Their server-authored platform origin distinguishes external chat input
from a web continuation of the saved conversation. They use the conversation id
and a personal binding reference rather than an ordinary NyxBot channel id.
Revoking that personal binding removes its notifications; the saved conversation
remains available for web continuation. An exact old turn may still save its reply
after unlink, but it cannot recreate a notification for the revoked binding.

List previews are computed after checking live source visibility. Each referenced
collection is loaded in one batch. Present sources that are temporarily unavailable
or no longer authorized are hidden without deleting their rows; a repaired channel
can make its retained rows visible again. Previews strip markdown, collapse whitespace
into a single line and contain at most 200 Unicode characters. Titles and links
come from the current authorized source. Missing or deleted sources are purged;
clients never render a broken source entry. Logs and audits never include these
previews.

The TTL index on `expires_at` removes rows 30 days after their last update.
A pending decision's retention extends through its card expiry. Deciding,
expiring or superseding a card resolves its notification, including key
replacement, agent destruction, automation retirement and collaboration
invalidation paths. Reading a decision marks it seen without resolving it.

Source deletion also removes rows in the existing cleanup paths: conversations,
personal/organization/collaboration groups, hidden member threads, agent
destruction and purge, channel retirement and thread deletion, trigger deletion,
and personal erasure. A channel producer writes only its provider chat's
`nyxbot_threads` row, then projection-reads the live channel and stamps the
notification with its `notification_epoch`; its recorded `binding_id` is
informational. Exact-chat removal deletes that same thread row, forcing
concurrent settlement to retry. Channel retirement and org-specialist relinking
increment the epoch in the existing channel write, in the same transaction that
purges that channel's notification rows. Personal relinking, provider binding
changes, setup attempts and relay/gateway transport moves preserve the epoch
and unread notifications. Retirement adds no notification writes to retained
threads.

A settlement racing retirement can commit its old snapshot. List and push
preparation purge a row whose epoch differs from the current channel; summary
excludes it using the same joined field. Default epoch zero preserves unstamped
rows on legacy channels. A status-only failure with an unchanged epoch hides
rows until repair. Channel-bound card creation makes one projection read to
obtain the stamp.

All four ordinary new-chat paths retain their original atomic upserts: inbound
recording, fallback conversation reservations, gateway conversation PUT and
custom-event threads add no transaction or shared channel write, including when
notifications are off. Independent chats never write the channel to fence
notification settlement. Run producers similarly fence their own run. Trigger
deletion fences only pending, started and waiting runs before purging: terminal
runs cannot re-enter `finish_update`, and the pause producer already writes its
trigger in the same transaction. Retained terminal history adds no fence writes.
Notification cleanup uses the source reference rather than assuming the source
owner and recipient are the same person. Exact-chat deletion purges that chat's
rows; provider detachment preserves durable chat/card history and unread
notifications.

## HTTP contract

All routes are below `/api/v1/assistant/nyxagent/notifications`. They require a
first-party human session or first-party human JWT, the NyxAgent engine flag and
`assistant:notifications`. API keys, conversation keys, delegated tokens,
OAuth-client tokens, relay tokens and service-account tokens are rejected. With
the notification flag off the routes return the same 404-shaped refusal as other
gated assistant routes. Requests always act for the authenticated person.

| Method and suffix | Behavior |
| --- | --- |
| `GET /` | Cursor-paged newest-first list |
| `GET /summary` | Bell counts and source unread markers |
| `POST /read` | Idempotently mark ids, a source or a fenced snapshot seen |

List query parameters are `cursor`, `limit` (1–50), `unread_only` (default false),
`pending_only` (default false) and `kind` (comma-separated subset of the six kinds).
`unread_only` includes only unseen activity and still-pending decisions; resolved
or timed-out cards are excluded. The same visibility checks apply to the summary.
The **Needs you** filter sends `kind=needs_decision&pending_only=true`, which
includes seen pending cards and workspace requests. **All** retains resolved
cards as history. Workspace requests disappear on closure. Ordering is
descending `updated_at`, then `_id`.

With `workspace-asks-v1`, a live workspace request has `source.type`
of `workspace_ask`, the workspace in `source.id`, `source.ask_id` and
optional `source.work_item_id`. Its reason is `workspace_question`,
`workspace_review`, `workspace_routing`, `workspace_decision` or
`workspace_detail` for a decision with free text. A temporary failure
uses `workspace_unavailable` and “Workspace details unavailable”. Optional
`source.sender_fallback` and `source.title_fallback` identify generic
workspace labels for localization. The accessible row name includes
the question or localized request preview.

Each item also includes a live `actor` identity (`agent`, `automation`, `person`,
or `system`), the channel `platform` when present, and up to three live agent
`participants` for a crew. These use the existing batched lookups after source
ACL checks; missing or destroyed agents use the system identity. `outcome` and
`reason` are stable codes for client-owned action wording. The summary's
`by_kind` contains unread row counts for all six kinds, using the same visibility
filter as the total. Workspace counts require the same live joins as previews. Clients tolerate these additive fields
being absent during rollout. Rows reuse the sidebar's agent and stacked crew
avatars, with a small kind badge. Web keeps mark-all in the feed footer;
mobile places it in the header's Notification options menu.

The list response is:

```json
{
  "items": [{
    "id": "uuid",
    "kind": "agent_update",
    "count": 3,
    "source": {
      "type": "conversation",
      "id": "nyxa-thread",
      "label": "Research",
      "conversation_id": "nyxa-thread",
      "group_id": null,
      "channel_id": null,
      "trigger_id": null,
      "agent_id": "uuid"
    },
    "actor": {
      "type": "agent",
      "id": "uuid",
      "name": "researcher",
      "display_name": "Researcher",
      "kind": "specialist"
    },
    "platform": null,
    "participants": [],
    "outcome": null,
    "reason": null,
    "title": "Research",
    "preview": "The report is ready.",
    "url": "https://nyx.example/assistant?c=nyxa-thread",
    "read": false,
    "resolved": false,
    "created_at": "2026-11-10T08:00:00Z",
    "updated_at": "2026-11-10T08:05:00Z"
  }],
  "next_cursor": null,
  "as_of": "2026-11-10T08:06:00Z"
}
```

`as_of` is the server's list-start fence, not a client timestamp. All response
datetimes are RFC3339 UTC strings ending in `Z`. Links are canonical
`AssistantPage` URLs: saved conversations, visible groups, exact review cards or
Automations when a run has no remaining thread.

Summary checks the newest 1,000 unread activity candidates across the
client's supported feeds, ordered by descending `updated_at` and then `_id`.
It checks all unread, unresolved decisions with a future expiry separately.
Only visible rows contribute to any count. When `unread_count_truncated` is
true, older activity was outside the window. The total, activity counts by
kind and source counts are lower bounds. Omitted rows might no longer be
visible. The decision count is exact even then. An absent flag means false.

The response includes the following fields.

```json
{
  "unread_count": 4,
  "unread_count_truncated": false,
  "needs_decision_count": 1,
  "by_kind": {
    "automation_result": 1,
    "automation_problem": 0,
    "needs_decision": 1,
    "agent_update": 2,
    "chat_update": 0,
    "group_mention": 0
  },
  "by_source": [{
    "source_type": "conversation",
    "id": "nyxa-thread",
    "conversation_id": "nyxa-thread",
    "unread": 4
  }],
  "by_source_truncated": false
}
```

Counts include unseen, unresolved activity. A seen pending card or request remains visible
under **Needs you**, but stops contributing to the badge. Source entries are
bounded to 200. Either omitted sources or an activity cutoff sets
`by_source_truncated` so clients can conservatively refresh or mark the
open source when its entry was omitted. Channel and automation entries carry
`conversation_id` so clients can place their sidebar markers.

Read accepts exactly one selector:

```json
{"ids":["uuid"]}
```

```json
{"source":{"type":"conversation","id":"nyxa-thread"}}
```

```json
{"all":true,"before":"2026-11-10T08:06:00Z"}
```

At most 100 ids may be supplied. A conversation selector also matches channel
and automation rows referencing that conversation. A group selector matches
both personal and collaboration notifications referencing that group. Mark-all affects only rows
whose `updated_at` is at or before the supplied server fence. Activity arriving
after the viewed snapshot remains unread. These operations never decide a card.
Explicit mark-all appends the metadata-only `assistant_notifications_read` audit
with count and scope type. Automatic source reads and individual reads create no
per-row audit noise.

## Web and mobile behavior

A bell in the assistant shell opens Notifications. The badge shows exact counts
through **99** for a complete summary, then **99+**. For a partial summary
show a trailing **+** on positive activity totals, including filter counts
and accessible bell labels. Keep the same badge cap and the exact **Needs you**
count. The single count pill uses the warning tone while decisions are pending.
When unread is zero it shows the pending-decision count. Filters are **All**, **Needs you**,
**Automations** and **Chats**. Rows show their kind, current source title, bounded
preview, age, unread state and a count chip when activity coalesced. The panel
supports cursor pagination, empty/error states and mark-all with the viewed
`as_of` fence. Web labels the action **Mark all notifications as read**; mobile
offers **Mark all as read** under Notification options. Both enable it from the
global summary on every filter if it reports unread rows or omitted activity.
They clear all kinds through the same server fence. Opening a row navigates
to its canonical source and marks it seen.
An empty page can still have a cursor when all its sources are hidden. Both clients
keep pagination available until that cursor is exhausted, bound automatic traversal
to five empty pages and prevent repeated cursors from causing automatic loops.

On web the panel is URL-driven at `/assistant?panel=notifications`, preserving
Back behavior. Each unread row shows a localized **Unread** badge beside its
age, including single updates and automation results. The badge follows the
row's `read` field and disappears when the row is marked read. The row button's
accessible name includes the unread state once. For coalesced rows, the count
chip remains visible and supplies a separate accessible description.
Opening a visible thread marks its matching notification rows
seen after a debounce; hidden tabs do not auto-read. Sidebar dots derive from
the summary. Collaboration groups keep their existing transcript unread/mention
badge and skip a duplicate notification dot.
When the bounded summary omits the open source, clients issue one conservative
read per source opening. Exact source observations can re-arm the debounce for
later activity without an unbounded read-and-refetch loop.

Mobile provides a separate Notifications screen with a `FlatList`, pull to
refresh, cursor pagination and the same filters. It refreshes on focus, app
foreground, push receipt and notification live frames. Push taps use the existing
canonical assistant-link router and mark the supplied `notification_id` seen.
On mobile, automation result and problem rows with both `source.trigger_id`
and `source.run_id` open the exact run before following any thread link.
Older rows and pause notices without a run keep their original destinations.
Workspace ask rows and push taps open the exact answer page in the browser
on the configured frontend. The app accepts only the three typed identifiers.
Approvals Activity remains separate.

iOS filters show text labels without counts. Android filters show counts as
described in the [native workspace routes](../../mobile/docs/NATIVE_WORKSPACE_ROUTES.md).
Search matches titles, previews,
agents, participants, source labels and platform names within the selected filter.
Search filters the fetched pages locally; when no match is visible it follows
up to five distinct cursors, then offers **Search older notifications**. That
action also remains available below matching results while older pages exist.
An empty search result is final only after the server's cursor is exhausted.
Searching and opening Notification options do not mark rows read. The mark-all
menu action retains the global `as_of` fence and is disabled while offline,
pending, or when a complete summary shows nothing unread. On Android the **Notification options**
button itself is disabled whenever **Mark all as read** is unavailable.

The existing owner live stream emits identifiers only:

```json
{"type":"notification","id":"uuid"}
```

Creation, coalescing and read/resolution changes invalidate list and summary.
`resync` also invalidates them. The MongoDB stream projection excludes content
before events enter application memory. Old clients safely ignore unknown frames.

## Optional push

NyxBot settings adds `notifications.push` with six boolean fields matching the
kind names. All default false; the in-app feed is on whenever the feature flag
is on. Existing users receive no new push until they opt in. Preferences are
additive to `GET`/`PUT /api/v1/assistant/nyxagent/settings` and old stored settings
deserialize with the defaults.

At row creation, a kind without push consent is stored as
`skipped: preference_off` and never enters the delivery queue. Producers resolve
preferences through a bounded cache of at most 4,096 people per process. A settings
PUT immediately refreshes this process's entry; other replicas converge within
30 seconds. The worker still reads current settings before sending. Enabling push
does not replay an existing skipped row.

Push is queued only when an opted-in notification row is first created, never
when a coalesced count increases. `push.kind` snapshots that first event's kind, so a
later mention or agent reply cannot change which preference authorizes its push.
Push consent and payload kind use that original kind. Source access, labels and
preview follow the latest activity, so merging chat and event replies cannot
invent or omit a channel visibility check. Group mentions retain their original
mention title using the current group label.
The worker rechecks preferences, visibility, the account
push switch (`push_enabled`), at least one registered device and the existing
FCM/APNs configuration. It permits at most one push per person/source
in ten minutes and at most thirty pushes per person/hour, across replicas.

The row's durable send barrier is:

```text
pending → sending → sent | failed | unknown | retrying
retrying → sending            (once retry_at is due)
pending | retrying → skipped | failed   (decided before any send)
```

`skipped` records a deliberate non-send (for example `preference_off` at row
creation, `already_seen`, `source_rate` or `hourly_limit`); `failed` at claim
means the retry budget is exhausted.

A dedicated notification task runs every 15 seconds, including decision-expiry
resolution. It does not run inline with the shared assistant sweep, so provider
latency cannot delay watches, connect-link resumes, or execution recovery. A
45-second database lease admits one worker across replicas before it reads the
oldest due rows within each of the local and workspace queues. Each queue
gets up to half of the 64 places plus unused places from the other. Acquisition recreates the singleton if it is missing, even
when startup initialization was skipped or a restore omitted it. Row claims
retain their separate attempt-token fences. At the fixed 15-second cadence, the
64-row batch caps selection at about four opted-in pushes per second across the
platform; four concurrent calls and the 20-second budget can lower throughput
when providers are slow. Preference-off traffic never consumes that capacity.

A sweep checks flags and preferences, then prepares one local batch per
person and a separate batch for each of that person's workspaces. Local
batches enter first. Up to four batches prepare concurrently. Each workspace
has its own ten-second deadline and checks up to four previews at a time
under the same membership check. Each ready preview proceeds immediately
under the usual per-source limit. Only unfinished or temporarily unavailable
previews enter the bounded retry window. The worker polls at most four delivery futures at once,
including multiple sources for one person. The transport budget is 20 seconds
for the whole sweep, with each provider call bounded to ten seconds and the
remaining sweep time. Rows not started by the deadline stay pending; claims
returned before a call release their reservations. A 30-second hard worker
deadline bounds database/preparation stalls as well. An interrupted in-flight
claim or provider call remains ambiguous and follows the existing `unknown`
recovery rule; it is never replayed automatically. After success, error or the hard timeout, the worker explicitly releases its
lease under its own token, with a separate five-second cleanup allowance. A
replica can acquire immediately after cleanup; a successor's token cannot be
cleared. A crashed worker's lease expires without removing the row-level barrier. Each row takes its sending claim immediately
before its own provider call, which has a ten-second timeout; unsent rows do not
wait in `sending` behind other deliveries. During its first two minutes, a row
that changes after preparation returns atomically to its prior pending or retry
state, with its reservations released and no attempt consumed, for preparation
in the next sweep. After that grace period, a busy source uses its batch-prepared
preview even if another update arrived meanwhile. The push represents activity
at preparation, when access was checked; the feed continues to show the latest
activity. This bounds delay without adding individual preview lookups. A lookup
failure leaves unclaimed rows due, and one person's failure does not strand
another person's rows. A source that is absent or inaccessible during preparation
skips this push; restoring access does not replay an earlier notification's push.

A claim left in `sending` for ten minutes becomes `unknown` and is never resent.
A conclusive receipt may be settled without sending again. Only an explicit
retryable refusal permits a bounded
retry under the same rules as [automation notification delivery](../NYXBOT_SCHEDULES.md#notification-result-delivery).
Retries wait at least sixty seconds, permit at most three attempts and stop
thirty minutes after the first attempt. The claim transaction checks the current
retry deadline and attempt budget before it can authorize another send.
No provider prose or preview enters delivery diagnostics.

The body uses the current source's title and at most 200 preview characters.
Data includes `type` and `kind` (both the push kind), `notification_id`,
canonical `deeplink`, and `conversation_id` when the row's source records one.
Automation result and problem pushes also include `trigger_id` and `run_id`
when both are known.
An automation whose own destination is `deliver_to: notification` suppresses the feed's push,
including its problem result; the run still appears in the feed. Existing pause
notice push must likewise retain only one external delivery.

The independent `workspace_ask_chat` setting on NyxBot settings defaults
to true. It controls [private workspace messages](14-guild.md#answering-workspace-asks).
Each chat group gets one attempt. A confirmed non-send returns each
question to its own schedule without using the ten-minute allowance.
A sent or uncertain part ends the group. Exhausting the twelve chat
tries leaves the bell entry available while the request is open.
A push edit preserves this switch. A chat edit preserves push consent.
Only a ready fleet exposes this field in the personal settings response, so
clients do not send an unknown setting to an older server during rollout.
Telegram notification bots and channel bots are not destinations for feed pushes.
Owners who want a report in a channel chat select automation `deliver_to: chat`.

## NyxBot digests

`nyxid__list_notifications` is a read-only native NyxBot tool. When the owner asks
what they missed, or an automation asks for a digest, NyxBot calls it. It is
available only with the notification flag on, in the owner's NyxBot threads,
including trigger turns for scheduled digests. Specialists, guests, collaboration
execution threads and external plugin clients cannot use it. When the tool
is unavailable, NyxBot reports that it cannot read notifications here.
It does not infer an empty feed or offer a settings link.

Arguments are optional RFC3339 `since`, a `kinds` subset, `unread_only` (default
true) and `limit` (1–50). Results use the same authorized, bounded metadata,
previews and canonical links as the human API. It never marks notifications seen.
`since` filters the latest update time. A coalesced row's count covers its whole
unread window, whose beginning is returned as `created_at`; a digest must not
describe that count as the number of activities inside the requested time range.
The stable NyxBot instructions include this digest guidance. Their fingerprint
changes once on upgrade, causing the normal upstream session refresh.
MCP annotations declare `readOnlyHint: true`, `destructiveHint: false` and
`openWorldHint: false`; the native action classifier treats it as `read`.

## Rollout and operations

Upgrade every API replica and scheduler worker before enabling
`assistant:notifications`; settings requests reject unknown fields on old
servers. The flag defaults off and resolves for the acting person, including
organization overrides. Existing notifications are not backfilled.

Human handlers reuse the feature snapshot returned by the engine gate. Ordinary
turn admission snapshots the notification decision on `ActiveTurn`; settlement,
turn-loss recovery and cards for that person reuse the known decision. Group and
trigger turns defer this snapshot because their public reply and terminal
producers own the feed update. If either raises a card, or a card targets a
different person, card creation resolves that person's cached flag at that point.
Other producers use a bounded process cache with a 30-second lifetime. Flag
changes therefore converge on those producers within that window; admitted turns
retain their snapshot until settlement. The cache contains rollout decisions,
never source content or organization authorization grants. Live visibility is
checked independently of that cache.

The local summary uses one aggregate. A capable client also gets live
workspace counts. Each feed reads one extra activity candidate
to detect overflow before source checks. Automation rows verify the run's
owner and trigger before grouping, since runs expire independently. Repeated
runs share the trigger access check. Decisions retain their individual card
and source checks. The activity window does not restrict list pagination
or the fenced mark-all update.

Notification writes participate in the source transaction when one exists.
Database-only transaction retries preserve source settlement and notification
creation together. Post-commit delivery consumes durable row state, so a process
crash cannot require replaying a task merely to send its notification.
