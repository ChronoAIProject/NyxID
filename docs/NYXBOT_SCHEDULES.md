# NyxBot schedules and triggers: agents that act on their own

Status: implemented contract. The original request and S1–S8 decisions are retained
below; implementation details, test coverage and measurements follow them.

## What the user asked for

> can we also add scheduler so nyxbot can be trigger to do something, so nyxbot
> as usual should be able to help user to set this and can set for specialise
> agent or nyxbot itself, and we have triggers in nyxid not sure if we can use
> that with scheduler, basically nyxbot which is the nyx assistant whole system
> will be a competitor to muse/grok bot and dots etc with all this feature in
> place, we need to ensure the performance as well

NyxBot and its specialists can be set to act by themselves on a schedule (e.g.
"every weekday at 8:00 summarise my inbox and send it to me on Telegram",
"every Friday run the test suite on my machine and report failures", "remind me
in 2 hours"), or when an external event arrives on a webhook ("when GitHub
calls, have the coder specialist triage the issue"). The owner sets these up by
asking NyxBot, or on the web. This builds on NyxID **Triggers** rather than
adding a parallel system.

Nothing here may break existing triggers (webhook ingress, webhook, device agent
and notification deliveries, redelivery, rotation), NyxBot, specialists, channel
bots or billing.

## Existing pieces to build on (read first)

- **Triggers:** `nyxid-core/src/models/trigger.rs`,
  `backend/src/services/trigger_service.rs`, `backend/src/handlers/` trigger
  routes, `AGENTS.md` Critical Rule 14 "Connection Webhooks and Triggers". Today a trigger is an
  inbound webhook (token or HMAC verified) delivered to a webhook URL, a device
  agent conversation, or a notification.
- **NyxBot event turns:**
  - `assistant_team_service` / `handlers::assistant_team`: `pending_events`,
    `AgentEvent`, the owner turn pool, and the guards `EVENT_TURNS_PER_HOUR` (20)
    and `MAX_EVENT_STREAK` (3 consecutive event turns per NyxBot thread without
    a user message);
  - `nyxbot_watches` and the live change stream (`services/assistant_live.rs`);
  - `reply_channel` and `nyxid__post_to_chat` for delivering to chat apps;
  - docs `docs/chat/08-nyxagent-engine.md` and
    `docs/chat/09-nyxbot-orchestrator.md`.
- **Exactly-once periodic work:** billing credit schedules
  (`services/billing/schedules*`): UUID v5 identity per `{schedule, period}`,
  claimed periods, leases as derived progress, and catch-up that mints only the
  current window.

## Decisions

### S1. One trigger model: a source and a delivery

A trigger gains a **source**, next to its existing delivery:

| Source | Meaning |
|---|---|
| `webhook` (existing, the default for existing rows) | An inbound HTTP event at `/webhooks/triggers/{id}`, verified as today |
| `schedule` (new) | Fires on a schedule (S2); no ingress URL and no inbound secret |

And a new **delivery**:

| Delivery | Meaning |
|---|---|
| `assistant` (new) | Wake a NyxBot agent (NyxBot or a specialist) with the trigger's instruction, plus the event payload for webhook triggers |

- **Existing deliveries** (webhook, device agent, notification) keep working
  and may be combined with a `schedule` source where that makes sense. A
  scheduled notification is a plain reminder, delivered as a notification.
- **Compatibility.** Existing trigger documents deserialize unchanged: an
  absent source means `webhook`. Model changes are additive and serde-defaulted.
  Replicas that predate this must not misread new rows. Choose representations
  so an old replica ignores schedule triggers, fails closed, or cannot reach
  them; document which.

### S2. Schedules

- **Kinds:**
  - `cron`: a 5-field cron expression with an IANA timezone;
  - `every`: an interval (minutes, hours or days) with an anchor;
  - `at`: a one-off time.
- **Options:** an optional start, end and maximum number of runs; paused or
  active.
- **Validation.** Specs are validated server-side (the timezone exists, cron
  parses, and the minimum interval is 5 minutes by default, owner-configurable
  upward only), and DST is handled correctly: no duplicate or skipped
  wall-clock runs beyond the documented cron semantics. Every create or update
  response includes the next three run times in the owner's timezone, so NyxBot
  can confirm them in plain words.
- **Limits.** At most 100 schedules per owner. A disabled or deleted target
  agent pauses the schedule, with a visible reason.
- **Missed runs.** If NyxID was down or the target was busy past the window,
  run the missed occurrence once when it recovers, but only within a grace
  window (default: the smaller of the interval and 1 hour). Otherwise skip it
  and record the skip. Never a burst of catch-up runs.

### S3. Running a trigger for an agent

- **Target.** A NyxBot agent (NyxBot or a live specialist) and a
  **thread** policy:
  - `home`: the agent's home thread (default for scheduled NyxBot work);
  - `dedicated`: one thread per trigger, titled after the trigger; the default
    for specialists and for every webhook-sourced assistant delivery;
  - `new`: a new thread per run, for independent runs; old run threads stay
    listable, and retention follows existing conversation rules.
  Webhook `home` is an explicit owner choice with UI and tool warnings: untrusted
  event text persists into later full-authority owner turns, including private
  channel chats. The webhook run's confirmation policy does not protect those
  later turns. One source-aware helper resolves defaults for ingress and scheduler
  thread selection. Dedicated/per-run automation threads are excluded from home
  adoption at creation, turn admission and recovery after home deletion. The
  private setup prefill carries the owner's thread choice.
- **Instruction.** A stored instruction text (≤ 8 KB), written as if the owner
  had asked. The turn is told it was started by trigger `<label>` at `<time>`,
  and for webhooks it gets the event payload (bounded, untrusted, marked as
  such, never treated as instructions).
- **Authority.** Runs act with the owner's identity, billing and the target
  agent's normal authority: NyxBot's full access, or the specialist's grants,
  machines and saved logins. It is exactly as if the owner had sent the message
  now; there is no guest mode for triggers.
- **Confirmations.** Scheduled runs retain normal owner confirmations. Webhook
  assistant runs default to `confirmation_policy = changes`, requiring an owner
  action card for every changing call. HTTP semantics, NyxID markers and catalog
  contracts share the guest classifier; there are no tool-name word lists.
  The owner may explicitly choose `destructive` after a warning, permitting
  ordinary changes without a card. The native editor shows both the home-thread
  and confirmation-policy warnings when both choices apply. The run waits for the owner and notifies them;
  Auto and Ask every time enforce this policy; Full access bypasses it with an automatic receipt whose reason is `webhook`.
- **Delivery of results.** Optional `deliver_to`:
  - a chat of one of the owner's channel bots (by chat ID from
    `nyxid__list_channel_chats`, only chats the owner may post to);
  - a push notification;
  - the web thread only (default).

  The run's final reply is delivered there, reusing
  `reply_channel`/`post_to_chat` mechanics.
- **Guards.**
  - Scheduled and webhook runs are **not** counted against `MAX_EVENT_STREAK`,
    otherwise a daily schedule would stop after three days.
  - They have their own per-owner budget (default 30 runs/hour and 300/day,
    owner-configurable within bounds) and a per-trigger overlap policy: `skip`
    (default) if the previous run of that trigger is still active, or `queue`
    one.
  - They use the owner turn pool as today; when it is full, a run waits its
    grace window, then is recorded as skipped.
  - Budget exhaustion pauses runs, not the triggers, and tells the owner once.
- **Webhook triggers to agents** reuse existing verification, rate limiting,
  dedup claims and payload limits. Event payloads are never persisted beyond
  what the turn transcript naturally stores (existing ADR-013 rules).

#### Scheduled workspace reports

Schedule NyxBot or the personal specialist that coordinates the workspace.
Use NyxBot's home thread or choose a new thread for each report.
For chat delivery, select your own private chat with an active personal
bot. For example, run this instruction every Friday afternoon.

> Summarize this week's work in the Design workspace. Start with anything
> that needs my attention. Explain what the team finished, what's in
> progress and what will change next. Use plain language and omit task IDs.
> Tell me if you couldn't check part of the report.

The schedule has [read-only access to workspace reports](chat/14-guild.md#work-and-return-routing).
To answer a question or change work, send a separate private message.

#### Context across scheduled runs

Use `new` for a recurring report that reads its sources afresh, such as a daily
inbox digest. Each occurrence gets its own conversation, transcript, checkpoint
and live session. Its first request contains the current instructions, agent
memory notes and this run's input. It contains no previous run's recap.
A retry or continuation of that same occurrence keeps its assigned thread.

Use `dedicated` when the next run needs to build on the last one. While the
session binding is valid, NyxID sends the saved conversation ID and the new
input. NyxAgent resumes the session with earlier exchanges already in context.
The transcript grows, and the input used for inference can grow with it. NyxID
sets no schedule-specific compaction threshold or periodic reset. NyxAgent
manages compaction within the live session.

A lost session, changed stable instructions (including the specialist's role),
model or credential change, Stop, or a failure that discards the session starts
a fresh session on the same thread. NyxID supplies current instructions and a
bounded recap of that thread. For the owner this includes the latest checkpoint
(goal, action outcomes and output excerpt), earlier owner requests, recent
messages and attachment references. The checkpoint and recap together use at
most 16 KiB. Current agent memory notes accompany the first request of each
owner turn and fresh-session recovery. Editing memory alone keeps an established
instruction binding. **Reset context** on an idle thread clears the live session
and checkpoint. The next run skips the recap. Its transcript and agent memory
notes remain available. [Working context and recovery](chat/08-nyxagent-engine.md#turn-diagnostics-and-context-continuity)

Open **Working context** in the conversation to see how many characters NyxID
has contributed to the current session through the last settled turn. The count
includes initial instructions (and any recovery recap) once and the text inputs
sent on accepted requests. It excludes image data, generated replies, internal
tool results and the effects of upstream compaction. Billing uses measured
tokens. An unbound session shows zero. A session whose earlier inputs were
never counted shows an unavailable length.

### Notification result delivery

`deliver_to: {"type":"notification"}` selects **mobile push (FCM/APNs)**.
It does not send through the account's linked Telegram notification bot. To
receive reports in Telegram, select an authorized `chat` destination with posting
allowed. Generic trigger/reminder `delivery.type=notification` retains its
separate Telegram-plus-push behavior. The editor and NyxBot tool description make
this distinction explicit.

The full result stays in the selected thread, including dedicated threads. Push
contains a 200-character preview, `trigger_id`, `run_id`, `conversation_id`,
and the canonical `AssistantPage::Conversation` URL as `deeplink`. The mobile
app opens the identified run and offers a link to its thread. Earlier clients
can still follow the conversation link. A provider acceptance
on one registered device satisfies this destination; it is not a device read
receipt. Configured devices receive the notification; an uncertain response ends
that attempt. Partial acceptance never authorizes a batch retry.

Run history and schedule-tool readback expose `execution_outcome` independently
of `notification_delivery` (`state`, fixed `reason`/actionable `message`, attempt
count, optional HTTP status and retry time). A completed task with failed or
unknown delivery has overall run outcome `failed`. Final delivery failures also
commit one durable event beside the saved report, with an Automations link and
recovery instructions. The automation list's primary last-run summary and history
heading show task execution and mobile push separately, such as **Task completed ·
Push disabled**. Provider acceptance is labelled **Push accepted**, not a device
delivery receipt. Rows without execution metadata retain their overall outcome.
Fixed delivery reasons and recovery messages are localized in the web UI.

Selecting Mobile push in the editor checks the owner's push switch and registered
devices and shows an actionable warning with a Notification settings link when
setup is incomplete. Notification settings opens the Assistant account settings
panel at `panel=settings&panelTab=notifications`, preserving the open automation
editor and its unsaved draft. Loading or failed readiness reads are visible. This check is
advisory: saving preserves the selected destination and never enables push or
registers a device. Delivery still rechecks live configuration before sending.
Availability failures distinguish missing setup, disabled push, no devices and
missing server provider configuration. Invalid device tokens and provider
rejections have separate remedies. No provider prose, report content, device
identifiers or credentials enter run metadata or delivery diagnostics.

Push settlement uses the versioned result lease (360 seconds), a sending barrier
before outbound I/O, and an acceptance/refusal receipt before finalization. A
live claim stays pending. An expired `sending` claim becomes `unknown`, never
resent; a stored acceptance is finalized without another send. Only explicit
HTTP 429/503 refusals permit retry, at least 60 seconds apart and honoring
`Retry-After`, at most three attempts within 30 minutes. Preferences and device
configuration are reread each time. Retries read the original reply and never
execute the task again. A transport error, timeout or uncertain crash does not
authorize retry. Expiry/exhaustion is a visible actionable failure. Delivery waits
retain ordinary overlap behavior; they do not clear live executions.

When Skip suppresses an occurrence, run history can include `blocking_run_id`
for the run that occupied the same automation at the overlap check. In
Automations, open that run to see its current status and any available
thread or Cancel action. A legacy skip can have no recorded blocking run.

Fields are additive and old unclaimed rows can use this settlement. Legacy
claimed sends remain non-replayable and receive an uncertainty notice on new
workers. Old workers retain the `result_claimed` guard, preventing duplicate
sends, but can still terminate a new notification lease as interrupted; upgrade
and drain all scheduler workers to obtain the new retry/status guarantees.
There is no automatic replay or backfill of terminal historical failures.

### Notifications feed and scheduled digests

The default-off `assistant:notifications` flag adds a separate per-person
[Notifications feed](chat/12-notifications.md). A terminal run contributes one
result or actionable problem row, using the saved run and delivery states;
auto-pause notices retain their existing identities. Feed push preferences
start off for every kind. A run already delivering to `notification` suppresses
the feed's push so the owner receives one result push. The feed sends only
through FCM/APNs; Telegram and channel bots remain automation `chat`
destinations.

An owner can schedule NyxBot to prepare a morning digest using the read-only
`nyxid__list_notifications` tool. NyxBot trigger turns may call it with a time
window, kinds, unread-only selector and at most 50 results. Tool reads do not
mark entries seen. Upgrade all API replicas and scheduler workers before
enabling the flag; old servers reject the additive notification settings.

### S4. Exactly-once runs, safe across replicas

- **The worker.** A leased, fenced scheduler worker per replica claims due
  occurrences with an indexed query on the next due time, never a scan.
- **Run identity.** Each occurrence's identity is a UUID v5 of
  `{trigger_id}:{scheduled_at_ms}`; the run record's unique `_id` makes a run
  happen at most once across replicas and restarts.
- **Next run.** Computed and stored atomically with the claim.
- **Recovery.**
  - A replica dying mid-claim leaves a lease that expires.
  - A run that started a turn is not started again. The turn's own
    `turn_lost` recovery applies.
- **Run history.** Every run is recorded with scheduled time, started, outcome
  (started, completed, failed, skipped with reason), thread ID and duration. It
  is metadata only, bounded per trigger and TTL-expired (e.g. 90 days). In the
  web workspace, Open thread carries the run ID and loads earlier messages until
  it finds that run or reaches the beginning of the retained history. A streaming
  failure with only a generic upstream reason explains that the reply was
  interrupted and directs the owner to the thread for diagnostic details.

### Export a week of completed work

`nyxid billing work-export --from 2026-11-16T00:00:00Z` writes a JSON array
to standard output. An optional `--to` sets an earlier exclusive end. The
default end is seven days after the start. The first-party account owner reads
`GET /api/v1/billing/work-export?from=…&to=…` with the same window.

Each row has a terminal date, specialist agent ID when known, source
(`chat` or `schedule`), work ID and success flag. The export deduplicates
settled turn copies, omits automation child turns and counts a scheduled run
once at completion. Skipped and failed runs have `success: false`. A stored
execution outcome takes precedence over later notification delivery. Only
retained metadata is available. The endpoint returns 500 rows per page in
source and ID order. When `has_more` is true, pass the last row's `source` and
`id` as `after_source` and `after_id`. The CLI reads every page. Message text,
instructions, tool arguments and delivery content stay out of the export.

### S5. NyxBot sets it up (a breeze)

- **Tools (NyxBot-only team tools):**
  - `nyxid__create_schedule`: target agent, thread policy, instruction,
    schedule (NyxBot turns the owner's words into cron, interval or at, with the
    owner's timezone from settings or the browser), optional `deliver_to`,
    overlap and limits. It returns the next runs, for NyxBot to read back in
    plain words ("every weekday at 8:00 Singapore time, starting tomorrow").
  - `nyxid__list_schedules`, `nyxid__update_schedule` (including pause and
    resume) and `nyxid__delete_schedule`. Listing and updating also expose
    assistant webhook automations and their confirmation policy. The list returns
    full records newest first, 20 per page by default (1–50). Use `enabled` or
    `agent_id` to filter. If a page has a `ref`, concatenate its `content` with
    each part from `nyxid__read_tool_result(ref, part=next_part)` in the same
    turn. Pass the assembled page's `next_cursor` as `cursor` with the same
    filters until `next_cursor` is null.
  - **Update confirmation review and staleness binding.** When
    `nyxid__update_schedule` requires an owner confirmation card, the server
    validates the requested change against the live automation first and attaches
    a structured `automation_update` review snapshot to the card
    (`changed_fields`, `unchanged_fields`, `current` and `proposed` authored
    states including the full proposed instruction, plus an internal
    `base_state_digest` over the automation's authored fields, status and
    `updated_at` millisecond timestamp, and any newly selected target
    `proposed_agent_id`). The card's bounded `summary` stays metadata-only
    (`Change a scheduled automation: id <id>`) so instruction text never reaches
    push notifications, notification feeds, channel reply notices, group lists,
    voice readback/classifiers, audit logs, account exports or debug logs. Only
    the authenticated owner conversation API projects `automation_update` (with
    a live `stale` indicator, omitting internal binding fields) for the web
    confirmation card. Approving a stale card fails with `409 Conflict` (denial
    remains allowed); retrying execution after the automation changes or is
    removed, or after a newly targeted specialist is destroyed, expires the card
    as stale and refuses with `acknowledgement_stale` without consuming or
    applying the change. Existing `arguments_digest`, one-time consumption,
    access-mode, webhook-floor, specialist and guest rules remain unchanged, and
    the field is additive for mixed-version replicas.
  - `nyxid__run_schedule_now` runs an automation once to test it. It refuses
    [same-chat reminders](#one-time-reminders-in-the-current-chat).
- **Webhook triggers to agents.** Creating one needs its inbound secret shown
  exactly once. Secrets never pass through chat, so NyxBot hands out a
  prefilled Automations page link (`nyxid__settings_link` area `automations`,
  extended with a server-stored, owner-authenticated setup watch). There the owner sees the URL and secret
  once. The page is watched, so NyxBot is told when the trigger exists and can
  explain how to connect it (e.g. the GitHub webhook settings).
- **Timezone.** NyxBot and specialists share the person's saved IANA
  timezone. An admitted first-party web turn in the owner's personal chat
  fills an empty preference from the [browser](chat/08-nyxagent-engine.md#session-instructions-and-per-turn-context)
  before the first reply. A display fallback, a guest or a later device
  cannot replace a preference. Channels and older clients can use the same
  saved timezone. For other scheduled work NyxBot asks if it is unknown.
- **Instructions.** NyxBot's instructions explain schedules and triggers
  briefly: when to offer them, confirming times, and preferring `deliver_to`
  for things the owner wants pushed. NyxBot manages general automations.
  Specialists can set a one-time reminder in the current chat.
- **Guests.** Guests can never create, see or change triggers (`nyxid__`
  tools are refused for guests today; keep it so).

#### One-time reminders in the current chat

In a direct owner turn, `nyxid__reminder` takes frozen `text` (1–8,192 UTF-8
bytes) and either `in_minutes` or `at`. Call it once per reminder, up to
five distinct reminders per owner message. Use `cancel_id` to cancel or
`reschedule_id` with a new time to move one. A single message can cancel
or move several by exact ID. An ID refers only to a reminder from
this agent in this chat for the acting person. Use `latest` for the most recent
pending one. A retry of `latest` cannot select a different target for the
same action from the same input. NyxBot can also use `nyxid__create_schedule` with `reminder:true`,
a label, the literal message in `instruction` and an `at` schedule (optional
`max_runs: 1`). Neither form accepts a destination, a different agent,
recurrence or later tool use.
These are ordinary changes under the effective access mode. Confirm only
after saving and include the returned time and zone. A receipt confirms
scheduling. Run history reports delivery separately.

Both tools accept elapsed `in_minutes` without a zone, measured from the
original request even after approval. For a clock time or a calendar day
use a local `at` (`YYYY-MM-DDTHH:MM`, optionally with seconds). An explicit
RFC3339 offset selects an instant. A city named for this reminder can supply
a one-off IANA `timezone`. Neither changes the preference. NyxBot places
these time fields inside `schedule` with `kind: "at"`.

Without a supplied or saved zone a local time creates no reminder or card.
Ask “Which city are you in?” and retry with the local time and the answer's
IANA name in top-level `owner_timezone`. Both tools can fill an empty setting
for the acting person in the reminder transaction. Neither reminder path
can replace a saved zone. A specialist has no general settings access.
Ambiguous or nonexistent local times need an explicit offset. Confirm the
returned local date and time with the city or zone. With only an explicit
offset, the receipt preserves it. For elapsed time alone, UTC can label
the receipt without becoming a default for calendar requests.
The instant must be in the future and at most one calendar year away.
The schedule belongs to the owner or to the member using an organization
specialist in their own conversation. Personal groups require the original
first-party owner post. The group input keeps its source post ID so a later
approval still refers to that post, even when several agents answer.
Channel reminders bind the verified human turn's
chat and topic, including in a group. Posting must be allowed. Guest, shared,
delegated, automated and workspace turns cannot authorize reminders.

Automations lists these one-offs and supports pause, resume, history and
deletion. A reminder cannot run manually, transfer ownership, change audience
or become an executable task. The original input, literal text and resolved
instant identify a reminder. Each distinct ID stays on the input even after
deletion. Repeating a pending creation returns its receipt without using
another slot. A deleted reminder stays deleted. Multiple responders to the
same personal group post share its reference time and five slots. The
ordinary occurrence claim, grace window, schedule limit and owner budget
apply. Admission and the assistant message commit together. A personal group
also receives a group message without dispatching mentions. Channel results
use the saved text, live posting checks, result lease and per-part journal.
An uncertain send stays uncertain. No model turn runs at delivery.

### S6. Web

- **Automations page.** One page lists every trigger (scheduled and webhook)
  with target, next run, last run outcome, and pause/resume, edit, run now and
  delete. The existing Triggers page becomes or links to it.
- **Create/edit form.** Source (schedule or webhook), schedule builder
  (presets plus a cron field with a human-readable preview and next runs),
  target agent and thread policy, instruction, delivery, and limits.
- **Run history per trigger,** linking to the thread of each run.
- **Agent pages** show that agent's schedules.
- **Owner-only.** Human routes for creating, editing and deleting from the web;
  agent keys keep today's trigger API rules (`AGENTS.md` Critical Rule 14).

### S7. Performance (applies to everything here, and is measured)

The user: "we need to ensure the performance as well". This PR must show, not
assume, that schedules and triggers do not slow NyxID or NyxBot down:

- **Scheduler cost.**
  - The due-occurrence claim uses a covering index. Record the explain plan in
    a test or the doc.
  - With 10,000 active schedules, a scheduler tick costs O(due) queries, not
    O(schedules).
  - Idle ticks are one cheap indexed query.
  - Measure and report.
- **No hot-path regressions.** Proxy, MCP `tools/list`/`tools/call`, turn start
  and channel inbound paths gain no extra database round trips for owners
  without triggers. For owners with triggers, list the added queries and keep
  them indexed.
- **Turn start.** A due run starts its turn within 5 s of dispatch eligibility
  under normal load. Automatic recurring eligibility includes the bounded
  deterministic offset described below; Run now and confirmation continuations
  have no offset. Measure both scheduled-to-start and eligible-to-start latency
  with a fake NyxAgent.
- **Benchmarks.** Add repeatable timing tests or benchmarks for the claim
  query at 10k schedules, next-run computation, and the Automations list API
  at 100 schedules. Report the numbers in the final report and in this
  document.

### S8. Audit, errors, docs

- **Audit.** Metadata-only audit for trigger create/update/delete, pause and
  resume, and each run's outcome. No instruction text or payloads in audit or
  logs.
- **Errors.** Reuse the trigger error block (11600–11606). Register new codes
  and any new reserved block in the [backend error registry](../nyxid-core/src/errors/mod.rs).
- **Docs.** Update `AGENTS.md` (Triggers rule, NyxAgent paragraph, key routes),
  `docs/chat/09-nyxbot-orchestrator.md`, and this document.

## Acceptance

- **Scheduled task.** In the app and in a linked chat app, "every weekday at
  8am summarise my GitHub notifications and send it to me on Telegram"
  creates a schedule. NyxBot reads back the next runs, the run happens at 8:00
  in the owner's timezone, the summary arrives in the Telegram chat, and the
  run appears in history.
- **Specialists.** The same works for a specialist target, with its grants
  only.
- **Webhook triggers.** A webhook trigger to a specialist wakes it with the
  payload and runs the instruction.
- **Reliability.** A daily schedule runs every day, unaffected by
  `MAX_EVENT_STREAK`. Missed runs follow the grace policy. Two replicas never
  run an occurrence twice.
- **Controls.** Pause, resume, edit, run now and delete work from chat and web.
- **Performance.** The numbers are reported.
- **Tests.** Every decision has tests:
  - cron, interval and one-off computation, including DST transitions;
  - validation and limits;
  - exactly-once claims across concurrent workers;
  - lease expiry;
  - missed-run grace;
  - overlap policy;
  - budgets;
  - authority (NyxBot, specialist grants, no guests);
  - `deliver_to` chat and notification;
  - webhook-to-agent;
  - compatibility with existing trigger rows;
  - the old-replica representation;
  - frontend forms and preview;
  - the benchmarks.
- **Existing tests.** The existing trigger, NyxBot, channel and billing suites
  stay green. Run `cargo fmt`, `clippy -D warnings` (Rust 1.100.1), the CLI
  tests if touched, and the frontend lint, tests and build.

## Implementation and operations

The API extends `/api/v1/triggers`; there is no parallel scheduler API. Create
accepts `source`, `schedule`, `overlap` and the tagged `assistant` delivery. Patch
changes authored configuration, status and limits without replacing runtime
progress. Source is immutable. `POST /triggers/preview` returns a description and
next three times; create/patch also return `next_runs`, `next_run_at`, the last
terminal run and any pause reason. `POST /triggers/{id}/run` admits an immediate
test occurrence without moving the schedule. `GET /triggers/{id}/runs` returns
100 metadata rows per page and a `(before, before_id)` cursor, preserving ties.
`GET /triggers/{id}/runs/{run_id}` reads the selected run directly across pages.
The web UI exposes older pages and thread links. Human web management and
NyxBot-only tools share trigger validation and persistence.

Examples of schedule specifications:

```json
{"kind":"cron","expression":"0 8 * * 1-5","timezone":"Asia/Singapore"}
{"kind":"every","amount":5,"unit":"minutes","anchor":"2026-10-01T00:00:00Z"}
{"kind":"at","at":"2026-10-01T12:00:00+08:00"}
```

Optional fields on each specification are `start`, `end`, `max_runs`, and
`grace_seconds`. API instants require RFC3339 offsets; storage uses UTC BSON dates.
Start/end are inclusive. Missing cron wall times fire at the first valid instant
after a DST gap. Several missing times and a real match there collapse into one
occurrence. A repeated wall time uses its earlier instant; intervals measure elapsed UTC time.
The minimum interval is 5–1,440 minutes in owner settings. Explicit grace is
1–86,400 seconds; default grace uses the underlying cadence even at the final
occurrence. A one-off defaults to one hour. `max_runs` (1–1,000,000) counts selected
scheduled occurrence attempts, including a selected occurrence that eventually
skips or fails; coalesced older missed times and manual test runs do not consume
that limit. Editing or resuming preserves this counter. Raising the maximum can
allow more occurrences. A completed one-off has no next time.

There are at most 100 schedule records per owner, including paused/completed
ones. Creation serializes on the owner's limit document inside a transaction.
Destroying the target, disabling its assistant engine, or deactivating its owner
pauses future work with a reason. A database/transient lookup error defers work
instead of disabling the trigger. Owner timezone is an additive NyxBot setting;
`owner_timezone` on create_schedule saves an explicitly supplied answer when
NyxBot asks. Web settings default the field from the browser.

On the web, confirming automation preferences sends only changed fields in
one atomic `PUT /assistant/nyxagent/settings`. The Automations page reports a
successful save and closes the editor. A failed save leaves the draft open for
retry. When NyxBot settings saves several sections together, the review names
the successful and failed sections separately. Only failed drafts need a retry.

On iOS and Android, Settings → Automation preferences shows the owner timezone,
minimum interval, and hourly and daily run budgets for NyxAgent accounts. A
save sends the changed fields to the first-party owner settings endpoint.
Dirty preference edits require confirmation before leaving the settings sheet;
pending saves block dismissal. A successful save releases those guards before
returning to Settings, while a failed save retains the draft.
The confirmed timezone also updates the same account's cached default for native
automation creation. Existing schedules and explicitly edited drafts retain
their own timezone.
The timezone input suggests the device timezone when the owner has no saved
timezone. Existing cron schedules keep their stored timezone. The same screen
links to Studio Triggers for webhook secrets. Automations with an outbound
Webhook destination offer Webhook deliveries from their native details. This
history shows recorded HTTP delivery attempts and supports explicit replay of
retained events for users with write access. See the [Triggers API](API.md#inbound-triggers).
The list retains one denormalized last-outcome snapshot on each trigger so it
needs no per-row history queries; that status snapshot lasts until a later run
or trigger deletion. The paged run-history collection itself has the 90-day TTL.

Each replica ticks once per second and processes up to 16 jobs concurrently.
One MongoDB aggregation selects up to 100 ordinary jobs by `at` and up to 32
group-task jobs by `group_task_at` and up to 32 reminder jobs by
`reminder_at`. Earlier workers cannot discover the latter. Reminder text
and the sender binding live in an additive trigger field. The stored assistant
delivery has no executable target or instruction, so an older manual dispatcher
cannot run the reminder as a prompt. The owner response projects the sender
and text into the usual assistant fields. Use upgraded replicas for reminder
controls during rollout. Each queue selects its oldest due jobs first,
with `_id` breaking ties. Workers predating group tasks discover only jobs with
`at`. A CAS moves the job 30 seconds forward and assigns a random fence. Schedule
advancement, the UUID-v5 occurrence row and its work item commit together. Turn
admission validates the current fence, authored trigger revision, owner, overlap
and run budget inside `begin_turn`'s existing transaction. Run and conversation
writes cannot be separated by a crash. There is no replay after admission; the
existing turn TTL and transcript determine completion versus `turn_lost`.
Pre-admission skips and automatic pauses are fenced too.

Recovery selects only the newest missed occurrence for possible execution and
records earlier times as one `missed_window` summary with count, first and last
missed instants, and one `trigger_occurrences_missed` audit event. It never launches a
catch-up burst. Metadata history retains at most 1,000 rows per trigger and has
a 90-day TTL index. Webhook occurrences additionally use the existing fenced
webhook dedup claim and a stable UUID derived from trigger/event ID. Their run,
transcript event and work item are committed together; no payload is stored in
work, run or audit collections. Setup watches store the owner-authored prefill,
never webhook payloads.

The default owner budget is 30 initial run admissions per UTC hour and 300 per
UTC day, configurable to 1–300/hour and 1–3,000/day. Only admitted runs consume
budget. Busy threads, full pools and queued overlap back off from one to 30
seconds, capped at the grace deadline. Exhausted budgets wait for the next UTC
hour/day window, also capped at that deadline. Expiry records a visible skip. Budget notices are deduplicated per exhausted owner/hour or owner/day
window; daily exhaustion does not repeat its notice at each hourly reset. `skip` admits no additional
outstanding work; `queue` keeps one successor, ordered by scheduled time and ID.
Waiting confirmations count as active for overlap. Confirmation continuation
uses the same run and does not debit the occurrence budget again. Waiting work
is due at its earliest pending card expiry, not every second. Deciding a card
wakes the work row in the same transaction; settlement rereads card state inside
its transaction so a simultaneous decision cannot lose a wakeup.
Changing away from assistant delivery while a run awaits confirmation ends that
run with `target_changed` after the pending decision is resolved.

Run outcomes are `pending`, `started`, `waiting`, `completed`, `failed`, or
`skipped`. Run records hold identifiers, timing, confirmation IDs, destination
metadata and outcome only. Additive `failure_reason` retains the latest settled
turn's closed failure metadata (source, stage, code, HTTP status and NyxID error
code); the owner history UI displays it when present and falls back to `reason`
for old runs. It is written with turn settlement, including recovery, and never
contains prompts, payloads or upstream error prose. The complete answer lives in
the assistant transcript.
`deliver_to` is `{"type":"thread"}`, `{"type":"notification"}` (push only), or
`{"type":"chat","chat_id":"..."}`. Chat access is checked both at configuration
and delivery, through the existing post-to-chat path. Replies longer than one
platform message are split under the shared 64-part rule in
[Full saved reply delivery](TELEGRAM_NEW.md#full-saved-reply-delivery). Push has a concise preview and thread ID.
A run whose saved `deliver_to` targets a chat receives that platform’s one-message
length guidance in turn-only context, including confirmation continuations and
specialist reports. Telegram prefers one 4,096-character message; an explicit
request for long or complete output permits multiple parts. The delivery planner
splits longer replies under the same 64-part rule. Thread-only runs receive no channel
length guidance. `list_channel_chats` supplies the same per-destination guidance
for explicit `post_to_chat` calls.

Successful `deliver_to: {"type":"chat"}` results send retained tool images,
one per message, before the result text. Images use the same prepared target and
live agent, org, bot and `allow_posts` checks. The text consumes one initiate
limiter token for the logical result; its at most eight images consume none.
Image claims are created inside the result attempt. New claims retain a
MongoDB-time preparation lease before the first upload, so a survivor can finish
that attachment independently of the text claim, using the original run, source,
destination and delivery expiry. Recovery rechecks current posting authority and
never resends an ambiguous upload or repeats result text. A partial image failure appends a count to the text; only an
owner-private chat mentions the automation's thread in the NyxID app. Failed
runs and confirmation notices send text only. Thread results retain their web
attachments; notification delivery remains text-only.

A run that spans several turns (the initial turn plus confirmation-resumed or
async-result continuations, identified by the turn's `trigger_run_id`) keeps
`TriggerRun.image_refs` (`RunImageRef { conversation_id, turn_id, attachment }`
trusted metadata snapshots, `chat_tool_image` only, deduplicated by attachment
id, bounded to 16; `services/trigger_run_images.rs`), appended from the fenced
settlement snapshot in each run turn's settlement transaction. When full, the oldest ref whose delivery claim for the
run's configured audience is terminal (`sent`, `failed`, `skipped`, `unknown`)
is evicted; if none is, the newest ref is not added and the run records
`image_refs_truncated += 1`. Chat delivery verifies each ref's run membership
and source tuple, loads bytes per tuple with the existing loader, attempts
first sends only for refs whose claim is absent or `pending` (newest first, up
to 8, through the shared compare-and-set claim), reports existing claim states
without consuming that budget, and appends "N additional images were omitted
from this delivery. Check the automation's thread in the app; older images may
have expired." when truncated or over budget. A ref whose metadata or source
is unavailable never blocks the result text: the text is still delivered and
the image is counted as failed. The single result-attempt claim and the
error/Stop semantics are unchanged. Screenshots and images of an unrelated
owner turn in the same home thread never enter a run.

During the upgrade from 0.71.0, automation image delivery also honors v1
claims for each reference's original conversation/turn and NyxBot channel,
across all destination aliases. Previously sent or uncertain v1 items do not
consume the eight-image first-send budget. The conservative guard may suppress
a second audience of that bot until the old seven-day TTL expires. V2 claims
use `nyxbot_image_deliveries_v2`; old rows and their TTL remain intact. Concurrent
old/new replicas can still race during rollout. Remove the v1 read path and
collection/index one release later, at least seven days after deployment;
see `CHANNEL_BOT_RELAY.md` for the full compatibility contract.

Chat results keep the existing leased result claim and per-part text journal.
Text preparation keeps a part pending under an exact MongoDB-time lease; the
provider boundary transaction checks both the current result claim and the part
attempt before changing it to sending. The existing trigger worker can recover
an expired preparation, revalidate the destination, and send only the unsent
suffix. It never replays the admitted turn or an accepted part. The parent lease,
retry deadlines and expiry decisions use MongoDB time. A send attempt is bounded
to five minutes and can make no further effect after its database deadline.

A replica lost after a possible provider effect remains uncertain. Legacy claimed
results without recovery evidence report `result_delivery_interrupted`; a
receipt-less text part fails delivery without resending it. No operator action is
needed for this additive change during an ordinary rolling update. An older
multipart-capable replica may claim a pending preparation with its own attempt,
which fences the newer worker; rollback preserves those states and receipts but
loses recovery for preparation started by the old binary.
Schedule-to-webhook delivery retains the existing signed delivery record and
optional encrypted replay envelope. Plain notification/device deliveries use
their existing transport paths.

Rolling compatibility fails closed: absent source still means webhook; new
schedule rows use the unknown-to-old-replicas `verification.mode = schedule`,
and assistant delivery is also a new enum variant. Old replicas cannot deliver
these rows: the entire owner listing and direct row loads (including assistant
webhook ingress) fail deserialization with an internal error. This is request
failure, not a safe per-row omission or a 404. Trigger-origin
assistant state also requires the new binary. Upgrade every replica before
creating these automations. No old trigger polling/retry sweep scans these
rows: outbound retries run only for a webhook record already admitted by that
replica, and manual replay first loads its trigger and fails before mutation.
Retention is a MongoDB TTL index on `trigger_deliveries`, not a trigger deletion
sweep. Old replicas neither crash-loop nor delete automation rows. New replicas
read legacy and automation rows together. Existing webhook-only rows retain their wire and
storage contracts, secrets, HMAC verification, rotation and replay behavior.

Webhook assistant deliveries have `confirmation_policy`: `changes` (default)
requires an owner action card for every changing call; `destructive` permits
other changes and requires explicit owner selection with a warning. Service
classification shares guest access's HTTP method and catalog contract rules,
including NyxID markers; names and payload instructions never authorize changes.
Stateless model callbacks use the existing closed inference body contract even
when the catalog has no endpoint rows; the raw webhook gate recognizes thinking
before applying its write floor. Ordinary service writes and stateful, hosted or
unknown model effects still require the existing authority/card path. Fresh
per-run and dedicated threads use the same conversation-key provisioning and
model selection as other threads, without widening grants or changing billing.
Native tools use their closed effect inventory. Policy is snapshotted at run
admission and persists across confirmation continuations. Scheduled turns retain
normal owner authority. Full access bypasses webhook confirmation with an auto-allowed receipt. Auto
and Ask every time retain the snapshotted policy. NyxBot tools expose and explain this choice.

Automation REST operations (including previews, setup prefills, runs and list
filtering) and timezone/budget settings use the shared first-party human check.
All `/assistant/nyxagent/*` routes reject developer OAuth client access tokens,
alongside API-key, delegated, relay and service-account credentials. Web sessions,
CLI device login and mobile first-party access tokens have no OAuth client ID.

Webhook setup links are `/assistant/automations?setup=<watch-id>`. The owner-authenticated
`GET /triggers/setup/{id}` returns label, instruction, agent and policy only for
an owned, pending, unexpired, unused watch. Creation validates and consumes the
watch in the trigger-insert transaction, so concurrent submissions cannot reuse
it. No instruction or label enters the URL. The Triggers developer page remains
available for inbound secrets and replay.

### Transferred automations

[Ownership transfer](ADMIN_OWNERSHIP_TRANSFERS.md#automations) preserves
label, source, verification mode, instruction, overlap,
schedule including timezone and bounds, occurrence count and next due cursor.
The new automation is disabled with `pause_reason=ownership_transferred`.
The `transfer_setup` response records whether it was on and outstanding
setup. Schedules keep their policies. Webhooks keep per-run and dedicated
threads. Home resets to a dedicated thread and destructive-only confirmation
resets to approval for every changing action. Each reset appears in
`reset_policies` until activation. The recipient can choose another setting
through the editor and its warnings. The paused automation has no scheduled job. Only a human owner can edit or enable it
during review. Choose a live personal agent if missing, save a destination
for cleared chat delivery, reconnect missing services and rotate webhook
verification before enabling. Resume rechecks the owner's settings and
computes future work from the schedule and retained count without catch-up.
The transfer note clears on successful activation.
For combined handovers with a reconnect slot, activation requires the
checklist install and checks the saved service ID for current destination
ownership and active status. Renaming the service preserves the association.
A missing or inactive connection reopens the slot for a fresh review.
Only a confirmed install can reassociate a still-paused automation.

## Performance measurements

Repeat with Rust 1.98.1 and the `nyxidrs` replica-set MongoDB at port 27019:

```sh
NYXID_TEST_DATABASE_URL="mongodb://127.0.0.1:27019/?replicaSet=nyxidrs" \
  RUSTUP_TOOLCHAIN=1.98.1 cargo test -p nyxid --bin nyxid-server \
  --config profile.test.incremental=false --config profile.test.debug=1 -- \
  trigger_schedule --test-threads=1 --nocapture
```

Recorded on 2026-10-15 on the local macOS development machine, unoptimized test
build with reduced debug information and incremental compilation disabled. The
scheduler and compute module filters ran sequentially from one compiled executable. Timings
are observations, not a production capacity guarantee. The fixture inserts
10,000 active schedule documents and their derived work, with 100 belonging to
the list-request owner. Database round trips and BSON work are included. The
list measurement calls the API handler and includes response JSON encoding;
it excludes HTTP socket/TLS and authentication middleware overhead:

| Measurement | Result | Sample |
| --- | ---: | --- |
| Covered due discovery, 10,000 schedules / 1 due | 0.439 ms/query | 100 queries |
| Fenced CAS claim, 10,000 schedules | 4.037 ms/claim | 100 claims |
| Idle tick, 10,000 schedules / 0 due | 0.649 ms/tick | 100 ticks |
| Automations list API, 100 interval schedules + previews + JSON encoding | 6.047 ms/request | 20 requests |
| Next cron occurrence, weekday 08:00 Singapore | 70.748 µs/op | 10,000 computations |
| Scheduled time → committed turn admission | 287 ms | fake NyxAgent; two concurrent replica ticks |
| Confirmation decision → completed continuation | 177.912 ms | persisted owner decision, scheduler tick, fake NyxAgent |
| Three-day outage, five-minute cadence | 85.262 ms | 864 missed occurrences; one execution, one summary, one summary audit |

Historical record (2026-10-15 run): 27 scheduler tests passed in 64.28 seconds
and five cron-computation tests in 0.73 seconds. The scheduler suite includes admission-deadline and failure-notification regressions
in addition to these measurements.

The explain test runs the discovery pipeline with one job due in each queue.
The ordinary branch uses `trigger_work_due {at:1,_id:1}`, the group-task
branch uses `trigger_group_task_due {group_task_at:1,_id:1}` and the reminder
branch uses `trigger_reminder_due {reminder_at:1,_id:1}`. Each branch
examines one index key and zero documents. Discovery never scans trigger
records. The mutating CAS fetches the selected job by `_id`; a write itself
cannot be a covered read. Idle ticks issue exactly one query. Active work costs
a bounded set of queries/transaction writes per due occurrence, independent of
idle schedules. Downtime adds one summary insert and one audit, regardless of
missed count. History checks a projected per-trigger counter; only excess history
opens a bounded trim transaction with one delete operation.

Proxy and channel inbound gain no scheduler lookup. Ordinary MCP calls gain no
scheduler lookup; a trigger chat key adds one indexed run lookup to recover the
snapshotted webhook policy. Discovery advertises the optional action-card ID;
execution strips it before preparing a downstream request. Ordinary `begin_turn` only tests an in-memory optional claim; ordinary settlement
only tests `active_turn.trigger_run_id`. Thus owners without triggers gain zero
database round trips on these paths. For a trigger turn, additional reads/writes
are by job/run/trigger/owner `_id`, the trigger overlap index, existing agent/thread
indexes, and owner settings/budget `_id`. Listing adds one owner-settings lookup
and computes previews locally; history uses `{trigger_id,scheduled_at,_id}`.
The existing metadata-only assistant change stream adds watched trigger inserts;
it does not create another stream or ingress query.

## Acceptance coverage

| Decision / acceptance | Tests |
| --- | --- |
| S1 legacy documents and old replicas | `models::trigger::compatibility_tests::old_documents_default_to_webhook_and_old_replicas_fail_closed`; existing trigger service/ingress/history tests |
| S2 cron, every, at, DST, limits and grace | `trigger_schedule::compute::tests` including spring gap, fall fold, sparse date cadence, final-interval grace and validation; `schedule_tools_controls_limits_and_owner_timezone` races creation at the 100-record limit |
| S3 normal NyxBot/specialist authority, guests, thread policies | `schedule_fake_agent_latency_authority_and_event_streak`; `schedule_specialist_authority_threads_and_guest_refusal`; existing agent credential/grant suites |
| S3 confirmations and destinations | `schedule_confirmation_waits_and_resumes_without_another_budget` also covers changed delivery while waiting; `schedule_result_delivers_to_telegram_and_push_with_live_acl` uses local TLS with actual Telegram/FCM serializers and verifies one budget notice per exhausted hour/day; frontend continuation tests cover scheduler-owned cards |
| S3 budgets, overlap and pool | `schedule_missed_grace_overlap_and_budgets`; `schedule_queue_one_busy_grace_and_edit_fence`; `schedule_full_owner_pool_waits_and_expires_without_charging_budget` |
| S4 exactly-once admission / recovery | concurrent replica latency test; `schedule_lease_expiry_and_duplicate_claim_are_fenced`; `schedule_long_downtime_records_skips_without_a_catchup_burst`; `schedule_started_turn_is_never_replayed_and_audit_is_metadata_only`; revision-fence and queue tests |
| S5 chat controls and webhook setup | `schedule_tools_controls_limits_and_owner_timezone`; `schedule_webhook_prefill_watch_and_human_api_boundary`; `schedule_webhook_to_specialist_is_atomic_deduplicated_and_untrusted`; team-tool authority tests |
| S5 same-chat reminders | `trigger_reminder_tests.rs` and the group reminder tests in `trigger_group_task_proposal_tests.rs` |
| S6 forms and previews | `frontend/src/pages/automations.test.tsx` covers create, preview, webhook prefill/one-time secrets, edit, pause/resume, run now, deletion, history paging/thread links, invalid preferences and late-loaded owner timezones without overwriting edits; `schemas/automations.test.ts`; existing Triggers, NyxBot settings/details and confirmation tests |
| S7 measurements | `schedule_benchmark_10000_covering_discovery_and_100_list`, `next_run_timing_benchmark`, concurrent fake-NyxAgent latency test |
| S8 audit/privacy/compatibility | metadata assertions in webhook/watch/authority tests, existing trigger audit and redaction tests, full regression suites |

### Assistant workspace placement

Automations lives at `/assistant/automations` in the assistant Workspace sidebar,
next to Machines, Plugins and Approvals, for both assistant engines. Agent details
link here with `?agent=…`; webhook setup links use `?setup=…`. The previous
`/automations` page redirects here preserving both parameters. Studio's Developer
→ Triggers remains for webhook secrets and replay and links to the assistant for
automation management. Browser links share `services::assistant_links`; API
endpoints and webhook confirmation policies are unchanged.

## Capacity, terminal failures and dispatch spreading

Automatic recurring occurrences have a stable SHA-256 dispatch offset based on
the trigger ID. The offset is at most min(45 seconds, grace / 4, time to next
occurrence / 4), and zero when grace is below 120 seconds. It changes only the
work record's dispatch eligibility. `scheduled_at`, UUID-v5 occurrence identity,
grace deadline, overlap rules and missed-run summaries use the original instant.
It is applied after cron timezone/DST resolution. A delayed scheduler dispatches
immediately if eligibility has passed, subject to the original grace deadline.
Run now, one-off schedules, webhooks and confirmation continuations have no offset.

Once admitted, the first request of an ordinary trigger turn retries explicit
NyxAgent capacity refusals until the run deadline, capped at ten minutes from its
first dispatch. Automatic task and image continuations get a fresh ten-minute
request window, within the total-turn cap. A human confirmation continuation turn
uses the interactive 120-second window and ignores the original run deadline.
Retry deadlines gate only refusal retries and sleeps: a first dispatch is always
allowed and every dispatched request keeps its normal response/body-read bounds. This wait holds the
owner's pool slot and keeps the existing turn heartbeat and Stop watcher active.
Accepted executions are never automatically replayed after an interrupted stream
or worker crash.

Terminal `insufficient_credits`, `wallet_suspended` and
`plan_entitlement_required` pause immediately. The remedy is respectively top up,
contact support/review billing, or check plan entitlement. `credential_invalid`,
`model_unavailable` and `model_not_configured` pause after three consecutive
identical terminal results. Any other terminal result or success resets the
streak, including confirmation expiry while Waiting, `turn_lost`, and
`thread_deleted`. The common terminal finalizers apply this transition in the
same transaction as the run outcome, with run deduplication and the admitted
trigger generation fence; recovery paths cannot leave an older streak intact.
Scheduler and async-operation cancellation pass the configured frontend URL
through these finalizers, so pause notices always retain absolute remedy and
Resume links, including a pausing reason finalized through a fallback path.
Edits and Resume reset the streak; Resume clears the pause reason and
opens future occurrences without replaying missed history. Transient capacity,
interrupted/unknown streams, `turn_lost` and `outcome_unknown` do not pause.

Settlement deduplicates by run ID and fences against the trigger's authored
`updated_at` generation captured at initial admission. Confirmation continuations
retain that generation. An old completion cannot pause an edited or resumed
trigger. Legacy started runs without that snapshot do not change failure streaks.
The transaction commits the streak, pause, stable owner-thread event and
`pause_notice` work identity together. The event includes the remedy, Billing &
Usage and Automations links, and Resume instructions. Management shows readable
pause copy.

External notifications use the existing Telegram/FCM/APNS transports, which have
no shared recipient idempotency protocol. A durable send barrier claims one
external attempt; an ambiguous send is never replayed. A crash after that barrier
may omit the external notification, while the committed owner-thread notice and
pause reason remain available. This bounds duplicates without claiming exactly
once remote delivery. If the original thread has been deleted, the pause reason
and notification work remain durable.

Run history shows both the scheduled occurrence and the actual turn start, so
recurring dispatch spreading is visible. Additive `attempts` and
`capacity_wait_ms` accumulate at settlement across the run's turns, including
confirmation continuations and orphan recovery; a positive wait is
shown as “waited 1 minute 5 seconds for capacity”, with singular/plural formatting
and no waited phrase for zero/unknown waits. The per-request admission windows
follow the grace, continuation and total-turn bounds described above. Automations never send pending acknowledgements,
including automations with chat result delivery. Interactive acknowledgements use
the shared ten-second admission delay; policy constants live in
`services/assistant_engine_policy.rs`. Exhaustion
reports the measured wait. A missing wait field on older runs is not a zero-wait
claim.

## Coordinator completion v2

`AUTOMATION_CONTINUATION_V2_ENABLED=false` preserves legacy completion. With it
on, first assistant admission uses `automation:coordinator-completion-v2` serving
readiness. After activation is recorded, advisory roster/drain conditions retain
v2 enrollment. Hard serving-readiness loss falls back to legacy admission. Started runs and confirmation waits admitted by legacy code
finish using legacy behavior. No trigger protocol stamp or data migration exists.

The coordinator is the thread selected by the delivery: NyxBot's home for a home
delivery; the trigger's dedicated NyxBot or specialist thread for a dedicated
webhook; or the new thread for a per-run delivery. Run now uses the same delivery
policy. A specialist receiving a webhook can therefore be the coordinator. Group
members and directly assigned specialists are child work; their replies do not
complete the run by themselves.

V2 tracks accepted direct assignments, group dispatches and members' @mention
handoffs until their results are durably delivered. It resumes the coordinator
with those results automatically. Failed/stopped/deleted children produce failure
results. Group handoffs also obey `max_group_handoffs` and the hourly group limit.
Capacity/limit refusals are visible tool errors or group result notices, never
silently accepted work. Child confirmation and asynchronous work retain the same
logical work identity. Webhook children inherit the run's confirmation floor
(`changes` or `destructive`), a stricter v2-only rule, without inheriting the
coordinator's credentials, grants or execution permissions. Automation work stays
outside execution-permission coverage, including child and continuation turns.

Initial admission debits the owner's occurrence budgets once (30/hour and
300/day by default). Neither coordinator nor confirmation continuations debit or
defer on those budgets. Each v2 run has at most 32 delegated dispatches and 32
coordinator continuations, normal model billing, and a fixed one-hour hard
deadline (`COORDINATOR_DEADLINE_SECONDS`) starting at initial admission. History
shows the waiting deadline and the terminal `coordinator_timeout` reason. Result
publication wakes the run; a 60–300 second backstop recovers missed callbacks
without replaying an admitted child. Admission uses a separate 120-second lease, checked transactionally with its
claim fence. Its future runs through driver spawn without a wall-clock timeout,
so a committed turn cannot be orphaned by dropping admission. Child confirmation
and async fences write the child's thread; only registration, settlement and
coordinator continuation admission contend on the run row. New indexes on
existing collections are partial indexes covering enrolled work only.

Direct assignments retain the acting person's live org/shared-agent authority
and the target's own grants. Personal groups accept available owned, org and
shared specialists, resolving recipients by mentions, then the group's saved
selection, then its lead. Organization-group posting remains unavailable to
NyxBot, as on the legacy path; collaboration groups keep their separate routing.

On a thread that has hosted v2 work, Stop cancels ordinary watches and machine
jobs, including background work from earlier turns, while preserving work bound
to other live runs. Machine jobs retain an optional run ID for this lifecycle
selection. Scoped machine cancellation uses exact job/turn cancellation; older
nodes receive individual job cancellations rather than a conversation-wide
cancellation that could stop another run.

Stop targets the captured active turn; an idle Stop does not select a waiting
run. Use Cancel on a waiting run in Automations history, or the first-party human
`POST /api/v1/triggers/{id}/runs/{run_id}/cancel` route. Cancel is owner-scoped,
idempotent after termination, and fences descendants and queued results.

Deploy compatible binaries and enable the option on participating replicas.
Capability activation converges after observed support settles for 90 seconds;
no readiness roster, unique instance names or drain assertion is required. `GET /api/v1/admin/automation-continuations/readiness` is a
metadata-only admin/operator diagnostic for admission readiness and indexed drain
blockers. Disabling prevents new enrollment while existing v2 runs and their
children continue draining. Before downgrading, disable everywhere, drain or
cancel enrolled runs, and require no nonterminal runs, bound queued events,
active children, pending receipts, group followers, cards or async watches in the
diagnostic. Observation cannot discover writers predating the observation protocol. A disabled option alone does not make a downgrade safe.

### One-time deadline for a personal group task

The owner opens **Group tasks** in a personal group, chooses **Create group
task**, assigns the work to owned specialists, chooses a different group member
to review it, and supplies the deliverables, completion criteria and deadline.
NyxBot can review when it belongs to the group. The owner's NyxBot coordinates
the deadline check. The group UI displays dates in the task's recorded time
zone. A date in an ordinary chat message schedules nothing.

The owner can also explicitly request a reviewed deadline task in the personal
group chat. A live owned group agent answers through the normal message routing
and uses `nyxid__propose_group_task` when the request supplies the complete
deliverables, completion criteria, named assignees, a different reviewer and an
unambiguous deadline with its IANA timezone. The agent resolves current owned
group member IDs and asks narrowly in chat for genuinely missing or ambiguous
details; it never guesses people, permissions or ambiguous wall-clock times.
The model's ordinary reply cannot create an executable proposal.

The typed proposal is persisted on the original first-party owner message and
shown directly in the same transcript with all assignee/reviewer names, the
complete deliverables and criteria, and the absolute deadline in its zone.
**Approve and start** and **Dismiss** are immediately visible. The proposal's
UUID is derived from the owner, group and source message; all responders and
retries share that identity. Its contract is immutable: equal proposals return
the stored one, and changed input conflicts. Admission captures the exact
first-party human message supplied to that agent turn. Shared/org agents,
other groups, agent posts, service keys, events and arbitrary transcript text
cannot supply this authority. Current turn/key/role/group membership checks run
again when the native tool writes the proposal. A plain date or timer mention
does not enroll work.

Only the authenticated first-party human owner can decide through
`POST /api/v1/assistant/nyxagent/groups/{id}/task-proposals/{source}/decision`,
with the exact `proposal_id`, `intent_digest` and `action` (`approve` or
`dismiss`). Approval revalidates the personal group, live owned agents, their
current group membership, distinct roles and future deadline, then commits the
decision, task, announcement and scheduler jobs together using the same task
creation transaction as the form. Retries and concurrent decisions cannot
create a second task. The turn that proposed it may have settled; no active
model is needed to approve or start the scheduled work. Before approval and
after dismissal there is no task, deadline job or task-assignment turn. A
dismissed proposal cannot be approved later. A stale proposal remains visible
but approval fails without effects; the owner can dismiss it and request a new
proposal. Proposals survive reload and inherit the source transcript's group
deletion and account erasure. Audits contain IDs and decision status only.

The task ID links the original group announcement, individual deliveries,
review and deadline. Each assignee has an explicit receipt slot. A regular
reply leaves that slot open even if the reply says the work is complete.
Submitting the last required receipt schedules the independent reviewer, with
the receipts in assignment order. Review is bound to this set and this turn.
Approval records a group-visible integrated result or its exact group receipt reference. The reviewer's
turn receives the complete delivery texts as untrusted group context. A change request routes the
reviewer's feedback to the assignees for one further round. A further change
request leaves the task stalled for the owner. None of these handoffs requires
an `@mention`.

Task creation and scheduler work commit together. The deadline can fall beyond
the one-hour coordinator continuation window. A deadline job checks this one
task when due. While the task is open it can admit one turn in the owner's
NyxBot thread, consuming one Automation occurrence from the owner's budget.
The coordinator receives the deadline, receipt IDs, outstanding assignees and
approval state. Group-authored content stays in the group. The first claim of
an overdue deadline starts a 15-minute window for busy-thread or pool retries.
That window survives worker replacement. The stored outcome distinguishes
admission, an exhausted budget and an unavailable coordinator. A completed or cancelled task has no pending deadline
wake. Editing the deadline replaces the pending job and fences workers that
claimed the old date. A worker restart preserves pending work; the transaction
that admits a turn consumes its job so another worker cannot repeat it.
Reviews and rework use the owner's per-request and hourly group handoff
limits. A task supports up to seven assignees, one independent reviewer and
one revision round. Each admitted turn uses normal model billing. A personal
group can have up to 12 open tasks. Closed tasks remain available for 90 days.
Owners can close a task manually. The visible outcome distinguishes owner
completion from approval of the submitted work. Task-specific handoffs and the deadline check
operate with `AUTOMATION_CONTINUATION_V2_ENABLED=false`.

The first-party human API is `/api/v1/assistant/nyxagent/groups/{id}/tasks`.
`POST` takes a client-generated UUID `request_id`, `assignee_agent_ids`,
`reviewer_agent_id`, `deliverables`, `completion_criteria`, `due_at` (an
absolute timestamp) and `timezone` (an IANA name). Retrying the same contract
with the same request ID returns its task; reusing it with different input
returns a conflict. `GET` lists open tasks and recent history. On
`/{task_id}`, `GET` returns the current state and message references, and
`PATCH` changes the deadline or applies one owner action, `cancel` or
`complete`. The receipt tool requires the exact admitted agent turn, key,
role and group. Task creation, transitions, handoffs and wake outcomes have
metadata-only audit events. Group deletion removes the task and queued work.

Receipt calls are immutable within their initiating turn. An exact retry returns
the committed group message ID, including after approval closes the task or a
change request clears its working bindings. Changing the action, text or ordered
delivery IDs conflicts; a later turn cannot reuse the earlier turn's receipt.
Every retry requires the same live, unstopped bound agent turn in the owner's
account and its credential, the agent's current group membership and its exact
role. A completed receipt creates
one group message, transition and transition audit. Its task-local replay
metadata contains IDs and a request digest only; it shares the task's deletion
and expiry and is excluded from public task responses and account export.
The native receipt tool is discoverable through MCP list and search only for
the bound assignment/review turn or that still-live turn's committed retry.
Direct calls and `nyx__call_tool` apply the same receipt authority checks.

### Verify a scheduled group run

1. Use an admin or operator session to read
   `GET /api/v1/admin/automation-continuations/readiness`. Check `configured`,
   `readiness.serving_ready`, and any `readiness.serving_blockers`. This
   describes current readiness for new admissions.
2. Use the automation owner's session to read
   `GET /api/v1/triggers/{id}/runs`. Identify the run by `id` and
   `scheduled_at`. A populated `coordinator_deadline` identifies an enrolled
   run even after readiness or configuration changes. While the run awaits
   tracked group results, expect `outcome: waiting`, `wait_kind: coordinator`,
   `reason: coordinator_pending`, and an empty `finished_at`.
3. Follow the same run to its terminal `outcome`, `reason`, and
   `finished_at`. For Thread delivery, open its `thread_id` to read the
   coordinator's retained result. Correlate the run ID with
   `trigger_run_waiting` and `trigger_run_outcome` audit metadata. Check
   any business evidence required by the workflow in the retained reply
   and its source, such as publication IDs and reply-chain readback.
