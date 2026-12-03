# NYX skill template

Single-skill outlines use the per-person feature flag `assistant:skill-runs`.
[Skillset templates](#skillset-templates) use fleet readiness and work independently
of that flag.

The NYX skill template gives every skill a short, plain-language outline that
NyxBot can show to a person before doing the work, and later track while the
work runs. The outline is written by the skill's author and lives in the skill's
own `SKILL.md`, so no Ornn format change is needed.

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
  whether to go ahead. Agreeing is not an approval.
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

Ordinary file and dependency reads use the separate
[source fingerprint contract](AGENT_SKILLS.md#packages-and-disclosure), including
when outlines are disabled. Carry the root file listing's `source_fingerprint`
across files and dependencies; `outline_fingerprint` binds only rendered outline
pages and cannot establish complete package coverage.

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
`phone-front-desk-sg` skillset. NyxBot supports native
[attached skillsets](AGENT_SKILLS.md#attached-skillsets): the master prompt and
members retain their own exact identities.

## Curated catalog

`assistant_skill_template_catalog` is the sole runtime source for Learn and
landing templates. One UUID document per unique slug retains revision-CAS live
fields and an optional staged revision. Slugs match
`^[a-z0-9][a-z0-9-]{1,63}$`; there are at most 64 entries. The collection is
platform data with retained shared curator attribution, registered in the
[personal erasure inventory](security/PERSONAL_ERASURE_INVENTORY.md).

### Bindings, projection and review

A source binding is either a skill GUID, name, literal version and archive
SHA-256, or a skillset GUID, name, literal version, canonical digest, instruction
SHA-256 and exact direct member IDs. It carries no latest tag, fixture identity
or legacy substitute. A staged rebind never changes what people can launch
until publish commits it. Retired entries that were published keep their last
live binding and review while pending edits use the staged revision; retirement
continues until explicit publish. Existing threads retain their own launch references.

The verified anonymous Ornn projection is the only stored copy of source facts:
origin, source digest, name, full description, mapped publisher kind, parsed
outline, Needs/Produces, members, compatibility, available version and per-field
hashes. Descriptions are validated up to Ornn's 1,536-character bound, stored and
hashed in full, and clamped only by card CSS. Parsing limits are enforced without
truncation. The projection records schema version, reader lane, verification and
fetch times. Admin previews show authored source facts beside every locale's
card promises and their field differences.

Curators own category, featured placement, rank and task titles. The English
summary defaults to the source description, and inputs/output default to the
source Needs/Produces. Skillset bindings forbid English summary, inputs and
output overrides; a staged skill-to-skillset rebind clears them. A skill with no
outline needs reviewed inputs and output. Other skill overrides require a
missing source field or an explicit bounded `override_reason`, retained in review
and audit. Chinese translations describe the English/source text actually shown.

Reviews bind source digest, unhashed source metadata hash, English text/category/
featured hash and each locale's own text hash separately. The server supplies
the authenticated admin identity and review time; seed data never attests a
review. Changes to a reviewed part need explicit re-attestation of that part.
A stale translation is omitted from the card view and falls back to English,
with a locale drift signal for curators. Rank alone does not invalidate review.
A parser schema change with unchanged source digest and raw source metadata
re-derives display hashes without fabricating a new human suitability decision.

Source metadata is constructed through an explicit field allowlist. Raw Ornn
bodies, error bodies, `createdBy*`, sharing/grant fields and security findings
are never logged, audited, persisted or echoed. Anonymous detail reads can carry
author emails, which are discarded. Person publishers retain kind only, without
a name or identifier; absent usable author metadata yields `unknown`. Publishing
person or unknown publishers requires explicit suitability attestation. Only
platform, service-account and organization publishers may retain a display label.
Person/public responses exclude curator IDs, suitability notes and source origin.

### Anonymous reconciliation

All catalog authoring and reconciliation source reads use the anonymous,
credential-free [public catalog reader](AGENT_SKILLS.md#public-template-catalog-reader).
No human identity is replayed by a worker. Ornn determines public visibility;
every root and transitive dependency must positively satisfy it. Skillset reach
requires `memberVisibilityState: all-public`, plus `isPrivate: false` on every
closure member. A missing, restricted, unreadable or private member cannot pass.
Root and dependency GUID/version echoes, pinned archive/master hashes, complete
closure and package safety are verified. Sets require a valid NYX outline;
single skills may have no outline. Closure verification covers up to 64 members,
with four concurrent reads and a 20-second per-entry deadline.

Compatibility combines Ornn `metadata.runtimes[].runtime` and
`metadata.tools[].tool` with the hash-verified package frontmatter. Any runtime
outside the closed supported-runtime allowlist, an `aevatar_*` tool, unparseable
present runtime/tool metadata or a deprecated source blocks both listing and
publishing. Generic tool hints such as filesystem, shell and web-search are
curator advisories. Missing/null/empty declarations introduce no runtime.
A missing dependency read is never treated as verified.

The stored mechanical state is `never`, `verified`, `failed` or `unavailable`,
with a stable reason; editorial state records unreviewed/current/needs-review
parts. Definite removal/non-public reach purges the projection and hides the
entry. An integrity mismatch retains the projection for diagnosis and marks it
failed. Transient transport/5xx/timeouts and HTTP 408/429 retain the last verified
projection and state, update attempts/error metadata and let freshness age. Available newer
versions are curator signals, never automatic repins. Source name, description,
outline, members, publisher, compatibility and localization drift are recorded
separately. A person's own overview/Start error only makes reconciliation due;
per-person routing cannot downgrade the global catalog directly.

Curator writes and source previews reconcile synchronously. Admin Reconcile now
handles one slug or all. The shutdown-aware worker uses the renewable
`assistant:skill-template-catalog:reconcile` cluster lease. Its first pass starts
about 30 seconds after boot; full passes run every six hours and due-entry
passes every five minutes, without an environment switch. Pages contain 32 rows,
ordered by due time and ID, with at most four active verifications. Writes check
the observed curator revision and live lease before updating projection/status;
they never overwrite binding, text or review and never bump binding revision.
Lease loss stops at an entry boundary. A curator revision mismatch skips that
entry and continues the sweep. Duplicate outcomes change only timestamps
and attempt counters. An active Ornn origin change makes every entry due.

### Listing and launch fence

One card builder and one eligibility rule serve public and person lists. A
listable entry is published, has a source and projection from the active Ornn
origin, is mechanically verified within seven days (with at most five minutes of
future clock skew), has current editorial parts and no blocking compatibility
issue. Draft/never/null-projection/failed/
unavailable/needs-review/retired/expired entries are neither listed nor available
for first-launch overview/Start. These checks happen before owner Ornn reads.
A cached projection grants no authority; owner overview/Start still verify live
visibility and exact pinned content.

`GET /api/v1/assistant/nyxagent/skill-templates` requires a first-party human and
an enabled engine, and returns current localized cards with binding revision.
`GET /api/v1/public/skill-templates` returns only public card metadata. Its IP
limit and configured-origin CORS use no credentials or wildcard. It returns
`Cache-Control: public, max-age=60`, without stale-while-revalidate; an already
cached public card may remain visible for at most 60 seconds after restriction.

The landing prerender contains a neutral placeholder and no catalog cards. After
hydration it fetches the reduced public catalog without credentials, with a
10-second deadline including the response body. Empty, failed and timed-out reads
hide the section. `VITE_WEBSITE_TEMPLATE_APP_ORIGIN` and
`VITE_WEBSITE_TEMPLATE_API_ORIGIN` in the public release configuration supply its
welcome-link and API origins. Both must be exact HTTPS origins; loopback HTTP
origins are accepted for local verification. Leaving both unset hides the section;
setting just one is invalid. The configured public-site origin must also be in
`CORS_ALLOWED_ORIGINS` on the backend. A separate API origin must also be allowed
by the public frontend’s `NYXID_BROWSER_CONNECT_ORIGINS` CSP configuration.
The handoff forwards only the selected slug
and a bounded invitation code; it carries no account state across origins.

Cards are fresh below 24 hours and stale from 24 hours through seven days. Older
entries are hidden without purging their last verified projection. Lists sort
by featured placement, category, rank and slug. Publish permits at most one live
featured entry. Empty lists have an explicit empty state. Database failures
return 503 with Retry; no compiled or frontend card fallback exists. Unrelated
NyxBot functionality remains available.

Overview returns the live `binding_revision`; Start sends
`observed_binding_revision`. First Start re-reads listability, revision and exact
source inside the existing atomic attachment/thread/opening transaction. A
first launch writes one opaque internal `_launch_fence` on that catalog row to
serialize with publish and reconcile. The field is absent from response and
audit DTOs; it changes no curator/binding revision or attribution timestamp.
Publish, reconcile and Start retry transient transaction/write conflicts through
the existing bounded transaction runner and return a typed conflict on exhaustion.
A changed source or launch promise returns 409 `template_catalog_changed` and
writes nothing, so the client refreshes the overview. Publishing source/digest/
metadata or launch-relevant title/localized promise changes bumps binding
revision. Its baseline is the last live reviewed digest/meta, even when
reconciliation has replaced or purged the display projection. Rank, category,
featured placement, reconcile timestamps and freshness
do not. Catalog curator revision still fences every curator write.

A persisted deterministic setup is checked first, before catalog eligibility,
revision or Ornn reads. Replay returns its original launch without a write,
requeue or new turn, including after cancellation or catalog retirement.
`observed_binding_revision` is required for a first launch and may be omitted for
an existing setup replay; a missing or stale first-launch observation returns
`template_catalog_changed` rather than silently adopting the current binding.
Conversation-bound overview loads the owned thread first and uses its frozen
pin; optional current catalog text falls back to the saved reference name. A
retired or removed catalog row cannot invalidate a saved run or disable its
opening-pin mismatch checks. Learn bindings never become default/system skills
and never change inheritance, personal overrides or service-account permissions.

### Curator operations

First-party human admins manage `/api/v1/admin/assistant/skill-templates`:

- `GET` lists live/staged entries, status and drift.
- `GET /{slug}/source-preview?kind=&id=&version=` shows source and locale promises
  for review, with version choices and per-field differences.
- `PUT /{slug}` creates/updates a draft, stages a published entry or retires it,
  using `expected_revision`; explicit review parts attest current server-computed
  hashes. Request DTOs are closed with a 64 KiB body limit.
- `POST /{slug}/publish` atomically promotes a verified, reviewed, compatible
  draft/staged binding from the active Ornn origin and enforces featured uniqueness.
- `POST /reconcile` handles one slug or all.

`nyxid admin assistant skill-templates` provides list, show, preview, set,
publish, retire and reconcile beside system-skills. The admin Learn catalog page
provides the same operations. Skillset bind expectation guards accept the
approved instruction hash, exact direct members and member versions; a mismatch
refuses the write. They permit controlled publication-pending local tests without
publishing Ornn content. Audit events contain operation metadata and hashes only.

## Skillset templates

The [curated catalog](#curated-catalog) stores typed skill and skillset bindings
in MongoDB. Skillset bindings retain a real skillset GUID, literal version,
digest, instruction SHA-256 and direct member GUIDs. Slugs are stable UI keys;
they never substitute for source identities. Existing `gallery_skill` threads
verify against their own frozen single-skill pins, independent of the catalog.
No legacy single-skill pin is carried inside a skillset catalog binding.

A skillset is a real Ornn skillset with a versioned author-written master prompt
and at least two direct member skills. NyxID reads its detail and closure using
the authenticated person's own Ornn visibility. Detail GUID/version must echo
the request, and detail and closure instructions must match exactly. Instructions
contain 1–8,000 Unicode characters. Every closure item has a GUID, literal version
and lowercase 64-hex `skillHash`; conflicting duplicate GUIDs and closures above
64 items are refused. Direct members are the unique depth-zero items.

The digest is lowercase SHA-256 over compact UTF-8 JSON of this array:

```text
["nyxid:ornn-skillset:v1", skillset_id, version, instructions_sha256,
 sorted_direct_member_ids, sorted_closure_tuples]
```

Each closure tuple is `[skill_id, version, sha256]`, sorted lexicographically.
The instruction hash covers the exact master bytes. Names and descriptions do
not affect this identity. Any catalog pin mismatch refuses with
`pinned_version_mismatch`; there is no latest-version substitution.

`GET /api/v1/assistant/nyxagent/skill-templates/{slug}/overview` is a human-only,
engine-enabled read with a server deadline. It returns the template identity,
mapped publisher (never an email or a person-publisher label), full instructions, structured `outline`,
`details`, all direct `members`, `transitive_count`, and `attachment`
(`not_attached`, `attached`, `different_pin` or `capacity_full`). It downloads no
archives. Optional descriptions enrich at most 16 direct members, with four
concurrent reads and a four-second sub-budget. Missing descriptions never refuse
the verified overview.

`Uses:` resolves against direct member names or GUIDs. The single-skill outline
limits apply unchanged; all content after Needs and produces, including Details
and later sections, is retained. If parsing fails the screen displays the complete
verified instructions as safe plain text. Author prose is never replaced by a
static template or generated starter.

The optional `setup=<32 lowercase hex>` query reads the authenticated owner's
deterministic launch. `launch` includes its conversation ID and `queued`,
`running`, `settled`, `cancelled` or `unavailable` state. Cancellation comes from
the launch marker or the stopped opening reply matched to its event turn ID;
a later stopped turn does not cancel the launch. Active work takes precedence.
`conversation=<id>` binds the overview to that owner's persisted launch pin, including when the catalog
changes. A `gallery_skill` thread returns `kind: "skill"` with its original pin;
a `gallery_skillset` thread returns its original skillset identity. A missing or
unverifiable launch never silently opens as usable work.

A missing conversation and another person's conversation return the same
`skill_not_bound` refusal, without disclosing whether that conversation exists.

`POST …/{slug}/start {setup_id, observed_binding_revision}` verifies detail, closure, digest and every
closure archive under one 20-second server deadline, with four archive reads at
most in flight. It uses the ordinary bounded ZIP verifier. One transaction
attaches the exact skillset (or reuses the identical attachment), creates one
private personal NyxBot thread and queues one `gallery_skill_started` opening
event. The event uses regular turn capacity and billing and is exempt from the
autonomous event quota. The same account, slug and setup ID always recover the
same thread, including after a lost response, concurrent Start or cancellation.

Conflicts return HTTP 409 with fixed `details.reason`: `skillset_different_pin`,
`skillset_capacity_full`, `skills_revision_conflict` or `template_catalog_changed`.
The catalog revision fence is described below. The screen offers Skills
management or a fresh read as appropriate. Readiness refusal uses the existing
503 `security_readiness_unavailable`, a retryable temporary-unavailability state.
Overview reads have a 25-second client budget and Start has a 35-second client
budget, allowing the 20-second server deadline to return a typed refusal. Both
have staged loading labels, Cancel and Retry.
Cancel stops waiting; it cannot claim to undo a dispatched mutation. After Cancel
or a timeout during Start, the screen reads `overview?setup=…` to report whether
that launch finished or remains pending.

The thread retains a collapsible, launch-bound overview above its transcript.
It reads Ornn on first expansion and retains that loaded reader on later
collapse/reopen. Its workflow status is derived from queued events, live activities
and settled messages: queued, working, waiting for your reply, cancelled or failed with a
reason. This is workflow progress; it does not create a single-skill run card for
the skillset. The opening note tells NyxBot to read `nyxid__skillset_read`, ask for
missing inputs and deliver in the transcript. Reload restores the same thread,
inputs and output. Start and master text grant no permissions, consume no action
approval and change no access mode. See [attached skillsets](AGENT_SKILLS.md#attached-skillsets)
for runtime authority and management, and [rollout readiness](SECURITY_ROLLOUT_READINESS.md#skillset-template-readers-and-writers)
for deployment requirements.

## Rollout

Catalog startup seeding inserts the seven stable slugs only when absent and
writes `assistant_migrations/skill-template-catalog-v1` after all rows exist.
Every seed is draft/never/unreviewed with no projection. Slots 1–4 have their
real current single-skill pins; slots 5–7 have no source and the reason
`unsuitable_legacy_source`. Stub pins are not stored. The seed preserves titles,
category/rank/featured placement and existing reviewed-needed locale text; the
unbound slots retain titles/category only. Repeated or interrupted seeding
converges without overwriting curator data. No external Ornn read blocks boot.

Deploy and drain old API/workers until
`assistant:skill-template-catalog-v1` is serving-ready before curator writes.
During the mixed fleet, old replicas show the compiled cards while new replicas
show only eligible DB entries, initially none. After readiness, a human admin
reconciles, reviews and publishes suitable entries through the admin CLI/API;
Learn is empty until that step. The three unsuitable slots remain unbound until
real native skillsets are available. Changing the Ornn origin requires Reconcile
now before publishing from the new origin. The global collection retains shared
curator attribution and never stores person-publisher names.

A planned skillset rebind is staged with no source until that set exists in
Ornn. Bind its real GUID/revision using the approved instruction/member guards,
review the source and every locale, then publish. Catalog operations do not
publish, change visibility or transfer ownership in Ornn. Default/system skills
and saved legacy launches are independent. Final verification uses the exact
candidate server, owned database, frontend and browser over real transports;
fixture Ornn and stand-in model evidence is labelled separately from live Ornn
and staging model acceptance.


Single-skill cards and live runs follow the [rollout and rollback contract](#rollout-and-rollback).

## Skill cards

A skill card shows one exact skill pin with its author's own outline (the
Overview, the numbered steps with their `Uses` and `Asks you` tags, Needs and
Produces), a one-line reason from the agent, and the buttons **Start** (or
**Add & start**) and **Not now**. Cards and runs only display work. They never
approve, skip or consume an action card, add grants or change the access mode:
every action in a run still goes through the normal confirmations.

A card and its run bind exactly one skill pin and its pinned dependency closure.
The checklist shows only that skill's Approach steps. A `Uses` dependency's
progress appears as the parent step's detail line; nested member steps are not
displayed. Dependency reads stay inside the closure pinned with that skill.
Native [skillset templates](#skillset-templates) retain their separate master,
member identities and launch-bound workflow progress.

- **Proposing.** `nyxid__propose_skill` takes `skill`, an optional `version`,
  up to two `alternatives` and a `reason` (one plain line, at most 200
  characters). NyxBot may propose an attached skill or an Ornn GUID with the
  exact version it previewed; a specialist proposes its own attached skills
  and its enabled inherited built-in skills at their effective pins. A skill without an outline, a disabled pin or a different version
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
the latest state and try again." There is no other fallback. Clients retain
the original `{key, revision}` pair after a network failure. A legitimate new press can answer `changed`
when a visible write lands between the client read and the press. The answer
carries the latest record; after checking it, a second press works.

## Runs and steps

A run binds the started card's single exact skill pin and its dependency closure.
Its checklist has one step per Approach step of that skill, starting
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
  transaction that re-reads the run and the conversation, writes an internal
  run version (without a visible revision bump) to contend with terminal
  transitions, sets it only while that run is still open and the conversation names no other open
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
  Runs also have an internal `version`, defaulting to zero on old documents
  and advanced by every write, including binding, unbinding, held details,
  progress claims, wait checks and publication/marker fences. Document
  replacements compare this version so a stale snapshot cannot undo an
  invisible write. It is never returned to clients or included in account
  exports. Invisible races retry from fresh reads, or on the next sweep
  tick; they do not cause a keyed owner action to answer `changed`.

## Waits

What the server sees wins over what the agent reports. When the bound turn
raises an action card, an execution-permission proposal, a proxy approval or
a hosted connect link, the step
holds as `waiting` with `wait: {kind, id}` (`acknowledgement`, `approval`,
`connect_link`, or `question` for a question the agent asked). While a server
wait holds the step, the agent can change only its detail.

- Using the owner's allow continues the step. A decision never starts a turn
  by itself: the card or execution proposal's own continuation (or the
  owner's next message) carries the work on. A denied or expired proposal adds no
  explaining turn, including during background delivery repair.
- A declined card or approval fails the step (`declined`); an expired one
  fails it (`expired`), retaining its server failure code as the reason. A
  synchronous proxy approval still pending when its turn ends fails the step
  with reason `approval_wait_timed_out`. A retained execution proposal stays
  waiting across that turn ending; its exact approved continuation makes
  the step run again.
- A connect link is re-read at least every minute until it completes or ends.

Action cards and approval rows retain their originating `skill_run_id` even
when Stop clears the thread marker or Resume/Retry clears a step's waits.
Denial and expiry use that ownership to suppress explanatory delivery without
changing a cancelled run or a newer attempt. Machine async approval readback
retains the `denied` receipt for its signed caller.

Wait registration and execution-side removal use DB-only transactions, joining
an existing gate transaction when supplied. Concurrent run writes retry from a
fresh read. A bookkeeping failure is warned with only the run ID and wait kind;
an already returned link, raised card or executed call keeps its own outcome.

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
  fleet readiness. The run cancellation, the exact bound turn's stop flag
  and, for an enrolled turn, its execution-task revocation commit together:
  root cancellation and epoch, descendant stop flags, pending proposals,
  acknowledgements and queued task events. A replaced turn is never flagged.
  After commit, best effort and keyed to that turn, Stop first runs machine
  cleanup before requesting settlement, which can immediately end a recovery-enrolled
  turn. Retained owner-continuation turns use the
  [retained Stop and settlement fences](EXECUTION_PERMISSIONS.md#exact-resume-and-recovery)
  and exact-turn machine cleanup. For an ordinary turn, machine cleanup requires
  its durable Stop flag and original worker fence before conversation-wide
  Cancel can include background jobs from earlier turns; after settlement or
  replacement it cancels only jobs issued by that turn. A repeated run Stop re-sends Cancel while its flagged turn
  is still active, including after failed delivery left a detached job.
  Stop then requests settlement, synchronously for a retained owner continuation,
  and spawns the
  same bounded upstream cancellation as chat Stop for retained or recovery-enrolled
  turns, using the captured stopped turn's request window and credential, never a later turn. Cancellation is
  best effort: an unconfirmed provider result retains the stopped window.
  Finally, it selects that turn's async watches for cancellation, discards its
  pending generated files and drains cancellation work to retire the watches.
  Watch selection, pending-file cleanup and local watch retirement work after
  settlement. For an ordinary async operation with a declared cancel endpoint,
  authentication can refuse the provider-side cancel call while the
  recovery-enrolled turn's `stopped_window` is still set. The watch is then
  retired as cancelled without notifying the provider, and the operation may
  keep running there. The same gate applies to chat Stop. Async
  operations started by earlier turns are not cancelled. Each cleanup step
  runs even if another fails.
  After the bound turn ends, repeated run Stop answers `already_ended`.
  A turn replaced between the fenced update and node dispatch is the same
  dispatch window as ordinary chat Stop; retained Stop keeps its exact-turn scope.

  There is no extra stop record or recovery sweep. Runtime cleanup runs only
  for ordinary `cancelled` results when the platform/invocation and automation
  guards permit it. Its durable authorization and worker fences follow the
  [execution permission contract](EXECUTION_PERMISSIONS.md#exact-resume-and-recovery);
  it cannot create Stop authorization, and a settled/replaced turn can clean up
  only its own issued jobs. Shutdown
  drain, forced settlement, lost-turn reclaim and direct voice-tool turns
  do not invoke runtime cleanup. Durable cancellation does not
  guarantee node delivery or cleanup on every path.
- **Nothing resumes by itself.** Every path that cancels a run (run Stop,
  chat Stop of its bound turn, agent destroyed, pin gone at admission)
  retires its connect-link watches and queued `watch:{id}:...` events in
  the cancelling transaction. Each such watch carries `skill_run_id` from
  its insert, using the bound turn's in-memory markers and the same gate as
  wait registration. Its ownership does not depend on a step wait being
  recorded. Both legacy and durable-wake publication fence on the owned run
  inside their transaction. An owned watch whose run is missing (including
  after retention eviction) or closed and cancelled retires and queues
  nothing, including a watch inserted after Stop committed. Open, done,
  failed and resumed runs publish as before. Owned legacy watches move from
  their exact pending snapshot to settled and queue their event in one
  transaction; a full protected queue rolls back to pending for the next
  sweep. Settled watches retain their final status and diagnostics when
  cancellation removes their queued wakes.
  Link completion still connects the service; unowned watches, notifications
  and action cards retain their ordinary behavior.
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
state and its steps' titles, states, details and visible outcome codes. Both
include the skill's public name and version. Step arrays keep aligned
positions with explicit nulls for absent fields; internal receipts, hashes,
turn IDs and event IDs are excluded.

## Privacy and audit

Skill text (names, overviews, step titles, step text, details) is untrusted
plain text: clients render it without markup, the model sees it quoted, and
it is never treated as instructions or permission. Audit records are
metadata only (identifiers, states, fixed codes and counts, never skill text
or details): `assistant_skill_card_proposed`, `assistant_skill_card_dismissed`,
`assistant_skill_run_started`, `assistant_skill_step_changed`,
`assistant_skill_run_completed`, `assistant_skill_run_failed` and
`assistant_skill_run_cancelled`. Wait-decision audits use only the before and
after states committed by that decision; deciding a retained action card after
a run ends adds no skill-run transition audit.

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
3. Choose an eligible skill with a valid template by exact Ornn GUID and
   version. Pilot with a personal override for `assistant:skill-runs`.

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

The restaurant front-desk template is an optional restaurant example with no
dependencies. [Example package](examples/skill-templates/restaurant-front-desk/SKILL.md)
In the local web preview, open `/assistant?mock=1&nyxbot=1`, send
“Use the Restaurant front desk template” and press **Start**. The preview supplies sample
owner replies.

For a private staging pilot, choose any eligible skill the pilot can read in
Ornn, such as their own private package or an explicitly shared package.
Attach its exact GUID and version to the pilot's own NyxBot or specialist
under Skills. Enable only that person's `assistant:skill-runs` override after
the readiness window. Ask to use the selected skill in the pilot person's
private thread and press **Start**. The outline and run remain subject to the
same action confirmations and service grants as an ordinary chat.

For a fresh-account test with zero attachments, the optional public path
uses the admin-selected built-in skill list. After upgrading every API
replica and worker with support for inherited cards and runs, choose any
eligible public skill and add its verified GUID and exact version to the
existing ordered list under **Admin → Built-in skills**. Preserve other
entries and use the current revision. Enable both
`assistant:system-skills` and `assistant:skill-runs` for a staging test person.
Check the fresh NyxBot and a personal specialist with empty Skills
attachments. A proposal should offer **Start**, and the person can also
start it by a clear reply. A disable or re-pin makes existing cards stale
and ends matching open runs at the next eligible admission. A specialist's
own settings and the NyxBot inheritance policy determine whether that
pin is still available. A personal pin, including a disabled personal pin,
takes precedence. Keep the global defaults off. Before rolling back to a
release without inherited card and run support, first turn off the pilot
flags, stop open runs, and drain their queued actions.

Built-in pin lookup happens during candidate resolution only when a
candidate misses the personal pins, and on Start, Refresh, Resume, Retry
or turn admission when that specific card or run may need a built-in pin.
History reuses the request's flag results and resolves inheritance once
per eligible agent on a page that needs it. A personal pin match skips
inheritance reads. Ordinary turn admission, history without skill
activity and ineligible threads keep the existing query boundary.

The separate combined-skill
acceptance case uses `research-to-github-issue` with `firecrawl-via-nyxid` and
`github-via-nyxid`.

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
## Signed-in Learn

`/assistant/learn` is available from the authenticated NyxBot sidebar,
mobile drawer and workspace search. It reads the authenticated curated catalog,
shows the configured featured entry when eligible, links to the existing [workspace tour](NYXBOT_FIRST_RUN.md) and usage guides,
and groups the same eligible curated entries as the [public gallery](#public-gallery)
under Research, Communications, Operations and Engineering. Each card explains
its inputs and expected result, including with `assistant:skill-runs` off.

**Try this** opens the selected template's overview inside the NyxBot workspace
at `/assistant?skill=<slug>&from=learn`. The screen displays verified,
author-written content, including Details and members. The overview scrolls
within the workspace's available height; its complete content, Start and Back
remain reachable on desktop and mobile. Browsing, Back and Cancel before Start
make no attachment, conversation or turn. **Start** follows the
[skillset template launch](#skillset-templates) contract. The new thread's
composer starts empty and the Home draft stays intact. Account changes invalidate
pending reads and starts.

## Public gallery

The public landing fetches curated metadata after hydration from its configured
API origin, with a ten-second abort budget. Prerendered HTML contains no template
cards. Empty/error/timeout hides the section. Selecting a card opens
`/testing/welcome?skill=<template-slug>` at the configured app origin, which
checks its own session. The landing transfers only the selected slug
and an optional bounded invitation `code`, never account state or credentials.

`/testing` also lists these skills. A title links to
`/testing?skill=<template-slug>`, which shows that template first. **Try
this** opens the same welcome route on that gallery's origin.

The welcome route displays a generic NyxBot workspace with the curated
templates available as public metadata while the session is checked.
Signed-out visitors see the existing login/register forms in a modal over
that workspace. The selected template remains visible through login,
registration, MFA and social display-name confirmation. Closing the modal
clears the pending launch and returns to the gallery. Ordinary login and
registration retain their existing layout. An unavailable session check
offers a retry instead of treating the visitor as signed out.

Selecting a template preserves its exact slug. A signed-in visitor continues
into personal NyxBot; a signed-out visitor continues after authentication.
Skillset entries stop on the same in-workspace overview as Learn and require
an explicit **Start** there. Single-skill entries retain their opening-event
launch behavior. No private catalog request, skill attachment, conversation
creation or turn occurs in the public preview. The actual package is read
and its pin verified under the authenticated owner at launch.

The handoff builds a same-origin return URL at
`/assistant?skill=<template-slug>&skillSetup=<id>`.
A host-only cookie and a same-tab session record must agree. Both expire
after 30 minutes and are cleared when claimed. The claimed setup ID remains
bound to the signed-in account for explicit Start and its readback. A plain SSO landing on
`/`, `/zh`, or `/assistant` can recover the same-tab selection after the visitor
starts a provider from the NyxID sign-in form. Other return destinations
retain precedence. A shared deep link opens the preview with an explicit
**Start skill** action.

The browser sends a structured launch to
`POST /api/v1/assistant/nyxagent/skill-templates/{slug}/start`. NyxID
dispatches on the catalog kind. For a skill it verifies the Ornn GUID, version,
SHA-256, and dependency closure, attaches the exact enabled pin and creates a
private thread. For a skillset it follows the native contract below. Both queue one
`gallery_skill_started` event in the same transaction. This explicit
start uses regular turn capacity and billing. It has its own opening turn
outside the hourly quota for autonomous background events. An account-bound setup ID lets
the browser recover the same thread after a refresh or lost response.

The chat shows the overview and starting template above the transcript.
NyxBot reads the verified skill and begins by asking for any missing
inputs. The composer starts empty. The standard turn history shows the
server notice and NyxBot's response. The owner can cancel while the
opening event is queued or stop the active turn.

The gallery reads the same [DB-backed catalog](#curated-catalog) as Learn.
Localized task copy and its source review live with the binding. The gallery
works with `assistant:skill-runs` off and includes reviewed inputs and expected
output for skills without an outline. With that flag enabled, a supported
outline from the verified package appears in the chat.

### Preview with hosted sign-in

From `frontend/`, start the local app on a loopback address.

```sh
NYXID_TEMPLATE_PREVIEW=1 BACKEND_URL=https://api.nyxid.ai FRONTEND_URL=https://nyxid.ai \
  npm run dev -- --host 127.0.0.1 --port 4739 --strictPort
```

Open `http://nyxbot-preview.localhost:4739/testing`, select **Try this**,
then choose **Log in** or **Create an account**. Choose a provider and open
its sign-in tab. The provider returns to NyxID’s hosted device verification
page. Matching the displayed code and approving the browser delivers a
session to the original local tab. The selected skillset opens its NyxBot
overview; Start opens its private thread. Single-skill entries retain their
opening-event launch. The preview uses
the signed-in person’s live skills and chat account.

### Printing a published skillset pin

Maintainers fetch the exact revision's live responses through their own Ornn
access, then use the server's canonical verifier to print the catalog pin. The
ignored test prints only `{skillsetId, version, digest, instructionsSha256}` with
an `NYXID_SKILLSET_PIN` prefix; it does not publish or change registry content.
Run from the repository root, substituting a real GUID and literal revision:

```sh
pin_id='<skillset-guid>'
pin_version='1.0'
pin_dir=$(mktemp -d)
nyxid proxy request ornn-api "/api/v1/skillsets/$pin_id?version=$pin_version" \
  --method GET --output json > "$pin_dir/detail.json"
nyxid proxy request ornn-api "/api/v1/skillsets/$pin_id/closure?version=$pin_version" \
  --method GET --output json > "$pin_dir/closure.json"
NYXID_SKILLSET_PIN_ID="$pin_id" NYXID_SKILLSET_PIN_VERSION="$pin_version" \
NYXID_SKILLSET_PIN_DETAIL="$pin_dir/detail.json" \
NYXID_SKILLSET_PIN_CLOSURE="$pin_dir/closure.json" \
  cargo test -p nyxid --bins print_skillset_pin_from_live_responses -- --ignored --nocapture
rm -r "$pin_dir"
```

A missing GUID/hash, conflicting closure or disagreement between the two responses
refuses the pin. Curators bind verified published identities through the catalog
admin operation with instruction/member expectation guards.
