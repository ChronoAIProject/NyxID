# NYX skill template

Off by default behind the per-person feature flag `assistant:skill-runs` (#2331).

The NYX skill template gives every skill a short, plain-language outline that
an agent can show to a person before doing the work, and that becomes the
person's live checklist while the work runs. The outline is written by the
skill's author and lives in the skill's own `SKILL.md`, so no Ornn format
change is needed.

## Format

After the YAML frontmatter, `SKILL.md` has these level-2 sections, in this order:

| Section | Required | Content |
| --- | --- | --- |
| `## Overview` | Yes | 2–3 short plain paragraphs: what the person ends up with, who it suits and who it doesn't, what it needs and what it changes. |
| `## Approach` | Yes | Numbered steps, one per line: `N. **Title.** One or two plain sentences.` |
| `## Needs and produces` | No | One `Needs:` line and one `Produces:` line. |
| `## Details` | No | Everything an agent needs to do the work. Any later sections are details too. |

A step may continue on indented lines. An indented line made only of tags is a
tag line, with tags separated by `·`:

- `Uses: <dependency>`: this step follows the named dependency's guidance.
- `Asks you`: this step needs the person's input.

Tags are display hints only. They never change approvals: action cards and the
access mode still decide what needs confirmation.

```markdown
## Overview
Give me a topic and a repository. I research the topic on the web, summarise
what I find with sources, and open one GitHub issue with that summary.

It suits turning a question into a tracked task. It is not for long reports
or for editing existing issues.

You need Firecrawl and GitHub connected. The only change is one new issue.

## Approach
1. **Agree the question.** I restate the topic and the repository so we aim at the same thing.
   Asks you
2. **Research it.** I search the web and read the most relevant pages.
   Uses: firecrawl-via-nyxid
3. **Draft the issue.** I write a title and a short body with sources, and show it to you.
   Asks you
4. **Open the issue.** I create it in the repository and send you the link.
   Uses: github-via-nyxid

## Needs and produces
Needs: Firecrawl, GitHub (write to issues).
Produces: one GitHub issue link.
```

Skills live in Ornn, not in this repository; published examples are listed
under [Capability skills and skillsets](#capability-skills-and-skillsets).

## Limits

Recommended (NyxBot's drafts get warnings, never refusals, when they miss these):

- 3–7 steps.
- Overview and Approach together under 2,000 characters.
- No tables or code in the Overview; put them under Details.
- Include Needs and produces.

Hard limits (enforced when reading). They count Unicode characters, not bytes:

| Field | Limit |
| --- | --- |
| Overview | 1,200 |
| Steps | 1–10 |
| Step title | 80 |
| Step text | 300 |
| `Needs` / `Produces` | 200 each |

The reader returns **no outline**, never a cut-down one, when a required section
is missing; a section appears twice or out of order; a heading is malformed; the
Approach contains anything other than numbered steps, continuation lines indented
one to six columns, and tag lines (a code fence at any indentation, or a line
deep enough to be an indented code block, refuses the outline); a line uses tag
syntax but is not a
valid tag line (for example two `Uses` tags, or a tag mixed with prose); a hard
limit is exceeded; or a `Uses` tag does not resolve (below). Headings inside
code fences don't count: a fence closes only with the same character, a run at
least as long as the opening one and nothing else on the line, and an
unterminated fence runs to the end. A skill without an outline keeps working as
an ordinary skill.

## Combining skills

1. Every skill, large or small, has its own Overview and Approach, so it makes
   sense on its own.
2. `Uses` must identify exactly one declared dependency, by name or GUID. Ornn
   declares dependencies in frontmatter `metadata.depends-on` as a YAML list
   of `<name-or-GUID>@<major.minor>` or `<name>@<dist-tag>` strings. NyxID
   parses the frontmatter as YAML, so only the `depends-on` key of the
   top-level `metadata` mapping counts; the same text inside another key, a
   quoted or block scalar or a nested mapping never does. Frontmatter that
   doesn't parse strictly (a repeated key; an alias, anchor or merge key; a
   `depends-on` that isn't a list of strings) declares nothing, so every
   `Uses` tag fails closed.
3. NyxID resolves each declared dependency to an exact GUID, version and
   SHA-256 when the skill is previewed and pinned (at most 16 resolved
   dependencies per skill; Ornn itself allows 50 declared). A `Uses` tag matches
   a pin in that verified closure; it is never re-resolved by name at run time,
   so a dist-tag that moves later changes nothing until an explicit re-pin. If a
   `Uses` tag matches no pin, more than one pin, or a pin the frontmatter does
   not declare, the skill has no outline.
4. Combining means following the smaller skill's guidance inside the same run,
   with the same agent, authority and approvals. It never hands work to another
   agent or adds grants.
5. The parent step says in plain words what it passes to the smaller skill and
   what it expects back, matching the smaller skill's Needs and Produces. The
   parent step is done when that work is done; if it fails or is skipped, the
   parent step fails or is skipped too.
6. Display is one level deep: the parent's steps are shown, and a smaller
   skill's own steps are read when that step starts. Nested reads stay inside the
   set pinned with the original skill.

## How NyxID uses it

Everything below requires `assistant:skill-runs` for the acting person and
applies to owner turns only; guests never see outlines. With the flag off,
NyxBot's instructions, tool list and tool results are unchanged.

- **Reading.** `skill_read` accepts `section: "outline"` for an attached skill or
  one of its pinned dependencies. The result is a page of the rendered outline,
  marked `untrusted_guidance`, within the usual tool-response budget; long
  outlines continue with `next_offset`, echoing the page's
  `outline_fingerprint`. If a dependency was re-pinned between pages, the
  answer is `outline_changed` and the read restarts at `0`, never a page of a
  different outline. A skill without an outline returns
  `outline_available: false`.
- **Previewing.** `preview_agent_skill` adds an `outline` page for the verified
  root package, so NyxBot can explain a skill before it is attached. When the
  preview and the outline don't both fit one tool result, `outline` says so
  instead of carrying content; when even that notice can't fit, the result is
  the plain preview, exactly as with the flag off. Calling again with
  `outline_offset` returns an outline-only page (start at `0`). Pages after the
  first must echo the `outline_fingerprint` of the page they continue, and a
  deferred first page should echo the preview's fingerprint: if a dependency
  tag moved between calls, the answer is `outline_changed` instead of an
  outline for different pins. Offset `0` without a fingerprint is an
  intentional fresh read; refresh the full preview to see its resolved pins.
- **Showing it in the app.** The app's catalog preview
  (`GET /assistant/nyxagent/skills/catalog?skill=&version=`) adds two fields:
  `outline`, the parsed outline as structured steps (`null` when the skill has
  none), and `author`, who published it in Ornn. A system skill or a skill
  published by a NyxID service account belongs to the platform; otherwise the
  publishing account is shown as an organization or a person, and an account
  NyxID doesn't know gets no author. The Find skills version view shows them as
  a skill card. Flag off, the route returns exactly today's preview.
- **Explaining.** NyxBot's instructions ask it to read the outline before
  multi-step or changing work a skill covers, explain it in plain words, and ask
  whether to go ahead. Agreeing is not an approval. Where the turn can show a
  [skill card](#skill-cards), the agent proposes the card instead of restating
  the outline.
- **Drafting.** When `assistant:agent-learning` is also on, NyxBot drafts follow
  the template, and `draft_agent_skill` results may include `outline_warnings`
  with fixed codes (`missing_overview`, `missing_approach`, `step_count`,
  `outline_length`, `overview_table_or_code`, `missing_needs_produces`,
  `uses_unresolved`, ...). Warnings are reported after the draft is created and
  never refuse it; existing validation keeps its refusals. NyxBot is told not to
  draft or publish again because of them. Drafts can't declare dependencies yet, so combined skills
  are written and published by maintainers through the existing Ornn flow.

Outline text is untrusted reference data, like every other skill read: a
matching hash proves which package it came from, not that its text is safe. It
never grants permissions, approves actions or changes the access mode. Nothing
is stored on the agent; the outline is read from the hash-verified package each
time, and no audit or log entry contains outline text.

## Capability skills and skillsets

Write reusable skills at three levels, none of them tied to a business:

- **Capability skills** do one thing with one provider through NyxID, such as
  `sms-send-twilio` or `records-notion`. Each states its success signal.
- **Behaviour and workflow skills** describe how to act or a procedure, such as
  `caller-details-readback` or `booking-with-availability`, without naming a
  provider.
- **Skillsets** (Ornn) bundle the members for one use case. Their master prompt
  follows this template: the Overview says which use case the skillset is for,
  and each Approach step's `Uses` names a member.

Business facts live in a separate facts pack. Reference examples are published
in Ornn by the **NyxBot Skills** platform account rather than kept in this
repository: capability skills such as `sms-send-twilio`, `records-notion` and
`voice-agent-telnyx`, behaviour and workflow skills such as
`caller-details-readback` and `booking-with-availability`, and the
`phone-front-desk-sg` skillset. Agents pin individual skills; a skillset is
not pinned as one skill.


## Skill cards

A skill card shows one exact skill pin with its author's own outline (the
Overview, the numbered steps with their `Uses` and `Asks you` tags, Needs and
Produces), a one-line reason from the agent, and the buttons **Start** (or
**Add & start**) and **Not now**. Cards and runs only display work. They never
approve, skip or consume an action card, add grants or change the access mode:
every action in a run still goes through the normal confirmations.

- **Proposing.** `nyxid__propose_skill` takes `skill`, an optional `version`,
  up to two `alternatives` and a `reason` (one plain line, at most 200
  characters). NyxBot may propose an attached skill or an Ornn GUID with the
  exact version it previewed; a specialist proposes only its own attached
  skills. A skill without an outline, a disabled pin or a different version
  than the attached one is refused with a fixed code and no card. A new
  proposal replaces the thread's open and stale cards. After **Not now**, the
  same skill is proposed again in that thread only when the owner's own
  message names it.
- **Card states.** `open`, `starting` (Start queued behind a running turn),
  `attaching` (Add & start waiting for the attachment), `started`,
  `dismissed`, `replaced` and `stale`. A stale card or an in-flight card that
  could not finish carries a fixed `outcome` code (for example `pin_changed`,
  `pin_removed`, `pin_disabled`, `unreadable`, `access_lost`,
  `outline_changed`, `attach_declined`, `attach_expired`, `turn_failed`). A
  stale card offers **Refresh**, which asks the agent for a refreshed
  suggestion; it never swaps versions itself.
- **One skill at a time.** A thread has at most one open run and one card in
  flight. While another skill starts or runs, a card shows `start_blocked`
  (`run_open` or `start_in_progress`) instead of Start.

## Starting a skill

Every start path runs the same check first: the card's exact pins are still
attached and enabled (or, for Add & start, still exactly what the card shows),
readable with matching hashes, and still produce the outline the card shows.
A definite mismatch or a denial of the person's access makes the card stale; a
transient Ornn failure changes nothing.

- **Start** (button). The card moves to `starting` and a queued owner action
  starts the run in the thread's next turn; an idle thread is woken at once.
- **Start by reply.** The owner's own latest message (in the app or the
  owner's private bot chat) picks a card when it names the skill (its Ornn
  name, ignoring case and separators, or its GUID) or, when the card is the
  only one shown since the owner's previous message and no action card was
  raised or decided since, is a plain yes or `start`, `start it`, `run it`,
  `开始`, `开始吧` or `启动`. A reply ending in a four-digit action-card code
  never picks a skill card. The agent then calls `nyxid__start_skill` with
  that card; NyxID repeats the match itself and refuses any other card. Skill
  text, tool results and NyxID notices never count as the owner's choice.
- **Add & start** (NyxBot only, for a skill not attached yet). NyxBot is told
  to call `set_agent_skills` with exactly the agent's current pins plus the
  card's pin, enabled. That goes through the existing skill attachment flow:
  an owner card in Auto and Ask every time, an automatic receipt in Full
  access. The run starts by itself once that exact pin is attached; a
  declined, expired or different attachment closes the card with a fixed code.

Buttons send an `idempotency_key` (a UUID) and the card's or run's
`revision` they showed when pressed. The card or run that accepts a Start,
Add & start, Refresh, Resume or Retry keeps a receipt of it (the key, the
kind of action and the original outcome; the newest eight per card or run).
The server answers a stored receipt first: pressing again with the same key
returns that original outcome and changes nothing, whatever happened since:
after the action was admitted, after a Stop, after an attach failure that
put the card back to open, or after later presses with other keys. A key
already used for another kind of action is refused (`409`). A key the record
has no receipt for (a new press, or a key whose receipt was evicted by eight
later accepted actions) acts only when its `revision` is the record's
current one; otherwise the answer is the fixed outcome `changed` (200,
nothing moved, nothing queued), which clients show as "This changed. Check
the latest state and try again." There is no other fallback.

## Runs and steps

A run is the started card's checklist: one step per outline step, starting
with the first step running.

- **Run states.** `running`, `waiting`, `paused`, `done`, `failed`,
  `cancelled`.
- **Step states.** `to_do`, `running`, `waiting`, `paused`, `done`,
  `skipped`, `failed`, `cancelled`. An ended step carries an `outcome` with a
  fixed `code` (`declined`, `expired`, `turn_failed`, `turn_lost`, `stopped`,
  `agent_unavailable`, `reported_failed`, `pin_changed`, `pin_removed`,
  `pin_disabled`) and, where there is one, a server `reason` code such as
  `approval_wait_timed_out`.
- **Agent updates.** `nyxid__skill_step` sets one step to `running`, `done`,
  `skipped`, `failed` or `waiting` (the agent asked the owner a question),
  with an optional plain `detail` line of at most 80 characters. Steps go in
  order, one at a time. Only the live turn the run is bound to, of the agent
  that owns it, in the same thread, may update it. A tick records what the
  agent reported, never proof that an action succeeded. Detail-only updates
  become visible at most once per run every two seconds; a later one inside
  the window is held and shown when the window ends.
- **Thread marker.** Every write that ends a run clears the thread's
  open-run marker in the same transaction. Resume and Retry reuse the run's
  ID and set the marker again, so no later, separate clear can remove the
  next attempt's marker. Older replicas drop the markers when they rewrite
  a conversation; the maintenance sweep restores the marker in a
  transaction that re-reads the run and the conversation, sets it only
  while that run is still open and the conversation names no other open
  run, and never replaces a valid marker (a run started meanwhile writes
  the same conversation, so the repair retries against it).
- **Binding.** An eligible owner turn (the owner's message in the app or the
  private bot chat, or a NyxID event) admitted with the flag on and the fleet
  ready becomes the only turn that may update the thread's open run. Turns
  from automations, voice tasks, invocations, NyxBot-assigned work, groups
  and guests never bind.
- **Revisions.** Every visible change raises the card's or run's `revision`
  by one. Clients keep the highest revision; for an equal revision they take
  the newer observation unless it is identical (derived fields such as
  `actions`, `stale` and `start_blocked` can change without a new revision).

## Waits

What the server sees wins over what the agent reports. When the bound turn
raises an action card, a proxy approval or a hosted connect link, the step
holds as `waiting` with `wait: {kind, id}` (`acknowledgement`, `approval`,
`connect_link`, or `question` for a question the agent asked). While a server
wait holds the step, the agent can change only its detail.

- Using the owner's allow continues the step. A decision never starts a turn
  by itself: the action card's own continuation (or the owner's next message)
  carries the work on.
- A declined card or approval fails the step (`declined`); an expired one
  fails it (`expired`). A proxy approval still pending when its turn ends
  fails the step with reason `approval_wait_timed_out`.
- A connect link is re-read at least every minute until it completes or ends.

Clients point from a waiting step to its action card or approval.

## When a turn ends

When the run's bound turn settles:

- a step still running becomes `paused` (the run is `paused`), so the owner
  can Resume;
- a failed turn fails its running step (`turn_failed`); a lost turn fails it
  with `turn_lost`;
- stopping the thread's turn cancels the run (`stopped`) and drops any queued
  Resume or Retry;
- waits are reconciled first, so a decided card or approval is reflected
  before the step changes.

Destroying an agent cancels its open runs (`agent_unavailable`). A run whose
exact pin is changed, removed or disabled ends as cancelled with that code,
and an ended run reports the same codes as `stale`, so Resume and Retry are
not offered.

## Stop, Resume and Retry

- **Stop** cancels the run and its running, waiting and paused steps and
  drops a queued Resume or Retry. It works with the flag off and without
  fleet readiness. When the run is bound to a turn:
  - The one durable fact is the stop flag on the exact bound turn, set in
    the transaction that cancels the run (fenced on the turn's ID, so a turn
    that settled and was replaced meanwhile is never flagged).
  - After the commit, the same transport cancellation the chat Stop runs
    runs, keyed to that exact turn, best effort: its execution-permission
    task and forced settlement while it still holds the conversation, and
    the async watches, pending generated files and machine work it issued
    (its stored node list, or the one it settled with).
  - There is no `turn_stop` record, no sweep for it and no index. A repeated
    Stop on an ended run reruns the exact-turn cancellation when that turn
    is still the conversation's active turn with its stop flag set;
    otherwise it answers `already_ended`.
  - If the process dies after the commit, the flagged turn ends as
    `cancelled` through the existing paths (its worker sees the flag, or the
    forced or orphan settlement records it) and its own cleanup cancels its
    machine work.

  This is at least what the chat Stop guarantees in each case. After a crash
  following the commit, both leave only the flag on the turn; the chat
  Stop's flag is its own single write. If a replacement turn was admitted
  before the cancellation, the run's Stop never flags it or touches its work,
  while the legacy chat Stop cancels every watch and machine job in the
  conversation. A repeated Stop cancels the bound turn again while it is
  still stopping. Once that turn has ended, a repeated run Stop does nothing
  (`already_ended`); a repeated chat Stop would cancel every remaining watch
  in the conversation, so it stays the owner's way to clear watches left by
  a crash.
- **Nothing resumes by itself.** Every path that cancels a run (its Stop,
  the chat's Stop of the turn it is bound to, its agent destroyed, its pin
  gone when the next turn is admitted) also retires the run's own
  continuation in the cancelling transaction: the watches of the hosted
  connect links its unfinished steps were waiting for, and any wake already
  queued for them (or being admitted with that turn). Finishing such a link
  later still connects the service for the owner but wakes nothing; a link
  completion racing the cancellation either has its wake dropped or finds its
  watch retired. Other watches, notifications and action cards are
  untouched. A link handed out by a turn bound to an open run gets its watch
  marked in the watch's own insert (`skill_run_wait`, from the turn's
  markers already in memory: no extra read, no second write); the step's
  wait is recorded afterwards through the same gate, so no unmarked watch
  can carry a run's wait. On the legacy wake path (before
  `assistant:durable-wakes-v1` readiness) a marked watch settles and queues
  its wake in one transaction, under an ID the Stop can drop; a marked watch
  no step waits on is published the same way and wakes the thread as
  before. Unmarked watches (threads without a bound run, rows written
  before this change) keep their previous publication byte for byte.
- **Resume** continues a paused or stopped run at its first unfinished step;
  **Retry** does the same for a failed run. Both recheck the exact pins and
  the person's access the way Start does (a mismatch answers `stale` with a
  `reason`), count a new attempt, and queue an owner action for the thread's
  next turn. Done steps stay done.
- **Duplicate fence.** An unticked step is not proof that nothing happened.
  The turn that carries a Resume or Retry refuses, with
  `retry_duplicate_action`, a tool call identical to one that completed under
  the unfinished work (from the first unfinished step's start). Definite
  failures may be repeated; calls whose outcome is unknown are listed in the
  turn input so the agent checks the result or asks the owner first. The
  run's own bookkeeping and skill reads are never fenced.

## Where cards and runs appear

Only in the owner's own private thread with their own personal agent (NyxBot
or a personal specialist): the app thread and the owner's private bot chats,
which continue it. Groups, collaboration groups, shared and organization
agents, other people's chats, automations, voice threads and platform manager
threads get neither, and guests never see or start them. Only the owner reads
a thread's cards and runs.

In the app, cards appear under the reply that proposed them and the checklist
under the turn that started it; later changes reach older cards and runs on
the latest history page. A message that carried a skill action shows a short
translated line instead of its stored sentence.

## The owner's private bot chat

A chat app cannot show a card. When the turn answers in the owner's private
bot chat, `nyxid__propose_skill` returns the card as `chat_text` (the skill's
name and version, the reason, its own Overview, numbered steps, Needs,
Produces, the alternatives and how to start it), and the agent ends its reply
with that text, unshortened. The owner starts it by reply. When the agent's
progress-reply setting is on, a step that starts sends one `Step N of M:
<title>` line to that chat, once per step per turn and never for detail
updates; native gateway sources skip it like other progress. Pressing a
button in the app moves later answers back to the app.

## Limits and retention

| Item | Limit |
| --- | --- |
| Cards per proposal | 1 main + 2 alternatives |
| Reason | 200 characters |
| Step detail | 80 characters, visible at most once per run every 2 seconds |
| Cards per thread | 50; closed cards are evicted first (replaced, then stale, started, dismissed); open and in-flight cards are kept |
| Runs per thread | 50; the oldest ended runs are evicted first |
| Open runs per thread | 1 |
| Turns remembered per run | 20 (newest kept) |
| Waits remembered per step | 4 |

Cards and runs have no time-based expiry. They are deleted with their
conversation, with group cleanup, and in personal erasure (both are
registered in `personal_data_registry` with exact `user_id` ownership and
local-inventory erasure). The person's account export includes them in its
`assistant` section: a card's status, reason and outline copy, and a run's
state and its steps' titles, states and details.

## Privacy and audit

Skill text (names, overviews, step titles, step text, details) is untrusted
plain text: clients render it without markup, the model sees it quoted, and
it is never treated as instructions or permission. Audit records are
metadata only (identifiers, states, fixed codes and counts, never skill text
or details): `assistant_skill_card_proposed`, `assistant_skill_card_dismissed`,
`assistant_skill_run_started`, `assistant_skill_step_changed`,
`assistant_skill_run_completed`, `assistant_skill_run_failed` and
`assistant_skill_run_cancelled`.

## Rollout and rollback

`assistant:skill-runs` is off by default for everyone. New skill work (new
cards, Start, Refresh, Resume, Retry and the three tools) also needs the
`assistant:skill-runs-v1` readiness capability; see
[security rollout readiness](SECURITY_ROLLOUT_READINESS.md).

1. Upgrade every API replica and worker. Readiness activates automatically
   once every live replica has reported support for 90 seconds; until then
   the routes answer 503 `security_readiness_unavailable` and the tools are
   not listed.
2. Release the web app (it ships with the backend) and a mobile build that
   reads `skill_cards`, `skill_runs` and `skill_actions`. Older mobile builds
   ignore them and show the stored action sentence.
3. Pilot with a personal override for `assistant:skill-runs`.

Cost: with the flag off, no thread issues a skill-run command. With the
flag on, a thread that is not the owner's own eligible thread (groups,
automations, shared and organization agents, guests and the rest) issues
exactly the commands it issues with the flag off, not even a readiness read.
Only in the owner's own eligible thread, and only with the flag on, a turn
adds two fleet-readiness reports: one when the turn is prepared (the
guidance is part of the thread's stable instructions) and one when its
tools are listed. Cards and runs are read only once the thread has skill
activity. The test
`flag_on_turns_add_readiness_reads_only_in_the_owners_eligible_thread`
pins these reads.

The acceptance flow needs template-format skills published in Ornn:
`research-to-github-issue` and its two dependencies. Publishing them happens
outside this repository.

Flag off restores the previous behavior on the next tool listing and turn:
instructions, tool list and tool results are as before, and no new card,
start or run is created. Existing cards and runs still show in history
without Start, Refresh, Resume or Retry; **Not now** and **Stop** keep
working. Changing the flag changes the stable instructions, so an existing
conversation's upstream context resets once.

To roll back a binary: turn the flag off, Stop or wait out every open run,
let queued skill actions drain, then roll back. Old binaries ignore the new
field `receipts` and never select a `retired` watch;
a run left bound to a turn an old binary settled is ended as `turn_lost`
once a current binary sees it.
