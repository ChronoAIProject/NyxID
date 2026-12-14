# Oracle Relay: call browser LLMs through NyxID

> **Retired on 2026-10-22.** NyxID's built-in oracle is permanently deprecated.
> Every route under `/api/v1/oracle` answers `410 Gone` with error
> `oracle_retired` (code 11099), the `nyx__oracle_*` MCP tools are no longer
> listed and refuse every call with the same message, and `nyxid oracle`
> commands fail with that server error. Do not retry. The rest of this
> document describes the design as it was and is kept for history only.
> The [retirement router layer](../backend/src/routes.rs) returns the error
> before consumer and worker handlers run. Preserve the permanent-deprecation
> message on HTTP, MCP, and CLI paths.

The oracle relay turns a logged-in ChatGPT Pro browser into shared capacity
that any NyxID user or agent can call. A **pool** is one capacity unit. Its
owner runs the supervised CDP worker or the NyxID userscript in one or more
ChatGPT tabs. These clients are the **workers**. Consumers submit prompts
through the NyxID API and poll for answers. They never touch the browser, the
ChatGPT account, or any credential.

NyxID stays a **neutral async task relay**. Nothing in the backend is specific
to ChatGPT. All browser-specific behavior, including prompt injection,
completion detection, answer extraction, and crash recovery, lives in the
worker clients. The pool's `chatgpt_project_url` and `default_model_label` are
opaque hints relayed verbatim to workers.

```
consumer (any NyxID user / nyxid_ag_ agent key)
   │  POST /api/v1/oracle/pools/{slug}/tasks   → task_id
   │  GET  /api/v1/oracle/tasks/{task_id}      (poll, seconds-scale)
   ▼
NyxID backend — MongoDB-backed FIFO queue (no in-memory state, any
   ▲              instance serves any request)
   │  GET  /api/v1/oracle/worker/task?worker=worker_1
   │  POST /api/v1/oracle/worker/{ack,heartbeat,result,pin-conv-url}
   ▼
CDP worker + dedicated Chrome, or ChatGPT tab + userscript
```

Why route a browser LLM through NyxID instead of an API key: ChatGPT Pro
(o-series deep reasoning, long thinking) has no comparable API tier. The
relay lets a pipeline, a cloud worker, or a teammate consume that capacity
with NyxID's auth, per-agent rate limiting, audit attribution, and quotas
for free.

---

## Concepts

| Term | Meaning |
|---|---|
| **Pool** | A capacity unit owned by a user or org (`OraclePool`). Holds the worker token, visibility, quotas, and optional project/model hints. |
| **Worker** | A CDP daemon or userscript tab, identified by a label unique within its pool. New CDP installations also bind the label to a stable installation ID. |
| **Task** | One prompt → one answer (`OracleTask`). Async: submit returns a `task_id`; the answer arrives later. |
| **Session** | A multi-turn conversation (`OracleSession`), addressed by `conversation_id` (`conv_…`). |
| **Worker credential** | Normal CLI installs enroll automatically using a private installation credential. Existing shared-token workers use the pool's `nyx_owk_<64 hex>` token. Both authenticate through `Authorization: Bearer`; only hashes are stored on the server. |
| **Command** | A manager request delivered through the next capable-worker heartbeat. Commands have delivery leases, bounded redelivery, and a terminal result code. |

### Visibility

A pool's `visibility` controls who may submit:

- `private` (default) — only the owner (or, for an org-owned pool, an org admin).
- `org` — any member of the owning org. Only valid for org-owned pools.
- `platform` — any authenticated user on the instance. This is the
  "anyone can call NyxID to use Pro" setting.

Management (update settings, rotate token) is always restricted to the
owner or an org admin, regardless of visibility.

For an org-visible pool, active org members with Member or Admin role can
contribute workers and manage their own installations. Viewers may submit to
the pool but cannot enroll workers. Pool owners and org admins may also enroll
in pools they manage. Pool list/show returns `can_enroll`, displayed as `Join`
in the CLI list and `Can join` in the detail view.

### Join an organization's pool

On the worker machine, sign in to the NyxID CLI, then run:

```bash
nyxid login
nyxid oracle pool list
nyxid oracle worker install --pool <org-pool> --label <my-worker>
```

No shared token is requested. Complete ChatGPT login in the dedicated Chrome
window that opens. Your worker serves the same pool queue as the other
contributors; consumers keep using that pool for all requests. Members can
list, inspect, drain, resume, restart, upgrade, and forget their own workers.
Org admins can manage all workers. Worker responses include `owner_user_id`,
`credential_type`, and `can_manage` so clients can show the available actions.

Each contributed worker uses its own browser account. Shared saved-login
profiles and pool-wide login uploads continue to serve installations configured
with the pool token; they never replace a contributor's browser account.

Enrollment is limited to 256 installations per pool. This inventory limit is
separate from `max_workers`, which limits concurrent task dispatch. Forget an
unused installation to release its slot. Removing a member, changing their role
to Viewer, disabling their account or organization, or rotating the pool token
invalidates their worker access. After access is restored, the contributor runs
`worker install --force --pool <org-pool>` with the original `--profile`, if any,
to renew enrollment while retaining the Chrome profile and worker label.

---

## Quickstart (pool owner)

You have ChatGPT Pro and want to share it.

1. **Create a pool**:

   ```bash
   nyxid oracle pool create chatgpt-pro \
     --name "ChatGPT Pro" \
     --visibility platform \
     --model chatgpt-6-pro
   # → prints a worker token: nyx_owk_…
   ```

   Optional: pin workers to a ChatGPT Project (carries system instructions
   / attached files) with `--project-url https://chatgpt.com/g/g-p-…/project`.

2. **Join a worker machine.** Log in to the NyxID CLI on that machine, then
   run:

   ```bash
   nyxid oracle worker install --pool chatgpt-pro
   ```

   The command enrolls using your NyxID login. It verifies Node 18 or newer,
   npm, and Chrome or Chromium. It reserves a unique worker label (server-generated,
   or your own with `--label share-account-8`; see below), verifies the
   server-embedded bundle checksum, installs the exact `playwright-core`
   version from the bundle manifest, writes mode `0600` config and token files,
   installs a launchd or systemd user service, starts a dedicated Chrome
   profile, and starts the worker. Use `--profile <name>` for a second
   installation of the same pool on one machine.

   **Choosing labels.** Labels are how you address a worker (`worker show`,
   `drain`, `upgrade --label`). Pass `--label <name>` (letters, digits, `-`,
   `_`; max 64) to keep a naming convention such as `share-account-8`. The
   server refuses any label already used by another worker (error 11014).
   When explicitly installing with the pool token, a label that only a
   legacy worker uses (no installation binding) can be **adopted** — the managed
   install takes it over and the legacy process is rejected on its next poll
   with 11014, so unload that legacy worker after the managed one reports
   online. This is the in-place migration path for existing named workers.
   Automatic enrollment keeps its label; use a separate profile for a new
   identity. Renaming a pool-token install (`install --force --label <new>`) leaves the
   old label row bound to this installation; it stays offline and is hidden
   from `worker list` (visible with `--all`) until it ages out of interest.

   The installed service uses KeepAlive on macOS or `Restart=always` on Linux.
   Its token stays in a mode `0600` file. The service environment contains only
   the token file path.

3. **Log in to ChatGPT** in the worker's dedicated Chrome window. The profile
   is retained across worker restarts and upgrades.

4. **Verify** worker presence:

   ```bash
   nyxid oracle worker list chatgpt-pro
   ```

For a manager-operated worker that should receive shared saved logins, pass
`--worker-token-file <path>` at installation, then use
`nyxid oracle login chatgpt-pro --worker-token-file <path>` for remote login,
or `--login-profile <name>` to bind a saved profile during install. Existing
pool-token installs keep that path on `install --force`. Use a separate
`--profile` when adding a shared-login installation alongside an enrolled one.
See [Pool-wide ChatGPT login](#pool-wide-chatgpt-login).

The Tampermonkey userscript remains supported without changes. Install
`integrations/oracle/nyxid_oracle.user.js`, then configure a distinct label and
the same pool token. Userscript workers execute tasks but do not receive manager
commands or login snapshots.

### Rotating the token

```bash
nyxid oracle pool rotate-token chatgpt-pro
```

This invalidates the old pool token and enrolled installation credentials
immediately. For automatically enrolled workers, sign in and run
`worker install --force --pool chatgpt-pro` with the original profile to renew;
no shared token needs to be copied. For pool-token workers, replace their token
files and re-paste the token into every userscript. Worker install and
`oracle login` never rotate the token implicitly. The server stores only its
SHA-256 hash, so an existing raw token must come from an installed token file,
`--worker-token-file`, `NYXID_WORKER_TOKEN_FILE`, `NYXID_WORKER_TOKEN`, or the
hidden prompt.

---

## Quickstart (consumer)

You have a NyxID account or an agent API key and want to ask Pro a question.

```bash
# One-shot, wait for the answer (answer prints to stdout):
nyxid oracle ask chatgpt-pro "Prove that the BEDC closure of item 8 is well-defined."

# From a file, with a PDF attached:
nyxid oracle ask chatgpt-pro --file prompt.txt --pdf paper.pdf

# Fire-and-forget, fetch later:
TASK=$(nyxid oracle ask chatgpt-pro "…" --no-wait --output json | jq -r .task_id)
nyxid oracle result "$TASK"

# Multi-turn:
nyxid oracle ask chatgpt-pro "First question" --new-conversation
# note the conv_… id from the output, then:
nyxid oracle ask chatgpt-pro "Follow-up" --conversation conv_abc123…

# Attach an EXISTING conversation by URL (a worker tab must have access):
nyxid oracle attach chatgpt-pro https://chatgpt.com/c/<uuid>
# scrapes the whole transcript into a conv_… session, then:
nyxid oracle session conv_abc123…                     # read the imported history
nyxid oracle ask chatgpt-pro "Keep going" --conversation conv_abc123…  # write back into it
```

### Attaching an existing conversation

`oracle attach` is the bidirectional bridge: instead of NyxID originating
the chat, you point it at a conversation you already have in the browser.
A worker tab navigates to the URL, scrapes every user/assistant turn, and
NyxID imports them as a normal session (`origin: "imported"`). From then
on the conversation is first-class — read it with `oracle session`,
continue it with `oracle ask --conversation`. Each scraped
(user, assistant) pair becomes a completed turn, so the transcript and
continue flows work unchanged. The worker must be in a tab that can open
the URL; if the pool pins a ChatGPT Project, attaching conversations
inside that project works best.

Agents authenticate with a scoped key instead of a session:

```bash
NYXID_ACCESS_TOKEN=nyxid_ag_… nyxid oracle ask chatgpt-pro "…"
```

Because `oracle ask` prints only the answer to stdout (status goes to
stderr), it composes in pipelines:

```bash
nyxid oracle ask chatgpt-pro --file q.md | tee answer.md
```

---

## HTTP API

### Consumer endpoints (JWT or `nyxid_ag_` API key)

All under `/api/v1/oracle`. Submits accept a base64 PDF, so this router
has a 16 MiB body cap. The login-snapshot route overrides that limit with a
bound based on the 512 KiB decoded envelope cap.

| Method · Path | Purpose |
|---|---|
| `POST /pools` | Create a pool. Returns the pool + one-time `worker_token`. |
| `GET /pools` | List visible pools (platform + owned + your orgs'). |
| `GET /pools/{id_or_slug}` | Pool detail (`can_manage` and `can_enroll` reflect the caller). |
| `PATCH /pools/{id_or_slug}` | Update settings (owner / org admin only). |
| `POST /pools/{id_or_slug}/rotate-token` | New worker token, shown once. |
| `GET /pools/{id_or_slug}/workers` | All workers for managers; own contributed workers for eligible members. |
| `DELETE /pools/{id_or_slug}/workers/{label}/commands/{command_id}` | Manager or contributing owner withdraws a queued or delivered-but-unexecuted command (status `cancelled`, result `cancelled_by_manager`). Settled commands return 409. |
| `DELETE /pools/{id_or_slug}/workers/{label}?force=` | Manager or contributing owner removes a worker and command history and releases session affinity atomically. Refuses an online worker or one with a task in flight unless `force=true`. An enrolled credential loses access immediately. |
| `POST /pools/{id_or_slug}/workers/allocate` | Manager-only worker label allocation. Body `{"label": "..."}` requests a specific label; `null`/empty body generates one. Returns `{label, adopted}`. |
| `POST /pools/{id_or_slug}/workers/enroll` | Enroll using the caller's NyxID authentication. Body: UUID `installation_id`, optional `label`, and client-generated `credential`. Returns `pool_id`, `pool_slug`, `label`, `installation_id`, and `credential_type: "installation"`; no secret. |
| `GET /pools/{id_or_slug}/workers/{label}` | Manager or contributing owner's worker detail. |
| `GET, POST /pools/{id_or_slug}/workers/{label}/commands` | Manager or contributing owner's command history and enqueue. |
| `POST /pools/{id_or_slug}/login-snapshots` | Validate and fan out an opaque encrypted login snapshot. |
| `GET /pools/{id_or_slug}/login-profiles` | Manager-only metadata: name, generation, revision, status, retention deadline, and bound worker labels. Never returns ciphertext. |
| `PUT /pools/{id_or_slug}/login-profiles/{name}` | Save a named E2E envelope with the snapshot fields and `expected_generation` (null to create). An intervening human save returns 409; bindings remain. |
| `DELETE /pools/{id_or_slug}/login-profiles/{name}` | Delete saved material and bindings. Local browser sessions remain. |
| `PUT /pools/{id_or_slug}/workers/{label}/login-profile` | Bind one installation using `login_profile`, optional install-time `installation_id`, and `replace_existing` (default false). |
| `DELETE /pools/{id_or_slug}/workers/{label}/login-profile` | Stop saved-login import and publication for this worker. |
| `GET /worker-bundle` | Authenticated embedded worker source, version, SHA-256, and exact `playwright-core` version. |
| `POST /pools/{id_or_slug}/tasks` | Submit a task. Returns `task_id` + `queue_position`. |
| `POST /pools/{id_or_slug}/attach` | Attach an existing conversation by `{chatgpt_url, tag?}`. Returns `conversation_id` + `task_id` (a `scrape` task). |
| `GET /pools/{id_or_slug}/status` | Queue depth + active workers. |
| `GET /tasks/{task_id}` | Poll a task. Terminal `status` carries `response`. |
| `POST /tasks/{task_id}/cancel` | Cancel a queued/in-flight task. |
| `GET /sessions[?pool=&limit=]` | Your conversations. |
| `GET /sessions/{conversation_id}` | Transcript (turns with prompts + answers). |
| `POST /sessions/{conversation_id}/close` | Block further turns. |

**Submit body** (`POST …/tasks`):

```json
{
  "prompt": "…",                 // required
  "model": "chatgpt-6-pro",    // optional; defaults to the pool's
  "require_model_match": true, // optional; inherits the pool setting
  "tag": "bedc-deep",            // optional
  "conversation_id": "",         // omit = single-shot; "" = open session; id = continue
  "pdf_base64": "…",             // optional; worker uploads on turn 1
  "pdf_name": "paper.pdf",       // required if pdf_base64 set
  "client_ref": "retry-key-1"    // optional submitter-scoped idempotency key
}
```

**Task poll** (`GET /tasks/{id}`): `status` is one of `queued`,
`dispatched`, `completed`, `failed`, or `cancelled`. While queued,
`queue_position` is 1-based. Every response carries `attempts`, `retry_count`,
and `max_retries`, plus `reroute_count` and `require_model_match`. Failure
attribution is retained as optional `failure_detail`, validated against
`^[a-z0-9_]{1,64}(@[a-z0-9_]{1,40})?$` (e.g.
`page_crashed@waiting_response`). A completed task carries `response`. A failed task carries
`failure_reason`, such as `extraction_failure`, `empty_response`,
`prompt_delivery_uncertain`, or `infrastructure_retry_exhausted`.

### Result artifacts

The CDP worker captures generated images and ChatGPT-hosted download links from
the last assistant turn. Generic links are not followed. The privileged,
cookie-bearing fetch accepts only `chatgpt.com` / `chat.openai.com`
`/backend-api/` paths, `*.oaiusercontent.com`, and page-local ChatGPT `blob:`
URLs; every redirect is checked against the same allowlist. File names come
from the link's `download` attribute, anchor text, or URL and are reduced to a
128-character safe basename. A file already captured as an image is omitted
from the generic file list.

The worker captures at most four images and eight files, with a 6 MiB per-item
limit and a 9 MiB decoded-byte budget shared by all artifacts. Nine decoded MiB
base64-inflate to about 12 MiB, leaving headroom under the 16 MiB worker request
limit. The server independently accepts at most eight images and eight files,
caps each item at 8,000,000 bytes, and enforces the same 9 MiB combined budget.
Malformed or over-limit entries are skipped independently. Empty response text
is successful when at least one valid image or file remains.

`nyxid oracle ask --artifacts <dir>` and
`nyxid oracle result <task-id> --artifacts <dir>` save every returned artifact
with collision-safe suffixes. Table output lists each artifact's name, MIME,
and size even when it is not saved. `--output json` includes artifact bytes as
base64. The legacy `--out` option remains image-only. Old workers omit `files`,
and the deployed userscript remains compatible and unchanged.

Artifact bytes live as BSON Binary on the task document and expire with the
prompt and response after `ORACLE_TASK_RETENTION_DAYS`. File bodies and file
names are private task content: logs and audit events contain counts and sizes
only.

### Model family, tier, and reasoning effort

New pools default to `chatgpt-6-pro`. Before typing, the CDP worker discovers
the model switcher and verifies **GPT-6 + Pro**, selecting a recognized
entry when necessary. The header test ID and semantic header candidates take
priority. Only when both yield no candidates, the worker accepts a unique
visible menu button inside the discovered composer's nearest form whose whole
label is a numeric major/optional minor version plus one tier: Pro/专业,
Auto/自动, Instant/极速, Thinking/思考, Medium/均衡, High/高级, or Extra High/超高.
Whitespace may separate family and tier (e.g. `6` and `Thinking` on separate
lines). Attachment buttons, ambiguous candidates, bare numbers/tiers, and
trailing prose are rejected. The same whole-label adapter recognizes compact
items in the opened model picker, using the usual family/tier matching and
exact-entry preference. Raw trigger and item labels are retained for click
revalidation. Compact labels supply family/tier evidence only; Pro is never
proof of Pro Extended effort. The worker then selects the composer effort level. Plain `-pro`
and explicit `extended`/`扩展` prefer **Pro Extended** when Pro is split;
`standard`/`标准` explicitly requests **Pro Standard**. The existing Extra High,
High, Medium, and Instant effort aliases remain available. Unknown model
labels cannot pass strict verification. Families parse generically as a one-to-three-digit
major and optional minor version, yielding `gpt_<major>[_<minor>][_pro]`.
Majors must match; minors must match only when both request and observation
expose one (e.g. GPT-6 accepts GPT-6.1, but GPT-6.1 rejects GPT-6.2).
GPT-60 never matches GPT-6, and prose such as “Try GPT-6 Pro” is unrecognized.

The verified model switcher trigger is never an effort-pill candidate, so
effort exposed only inside the compact model menu is neither selected nor
verified and the task sends with the page's current effort (use
`NYXID_ORACLE_LOG_PICKER_LABELS=1` to collect labels if that UI appears).

`require_model_match` defaults to `true` on pools, including legacy pool rows.
A submit may override it; the effective value is frozen on the task and sent
to workers. CLI `oracle pool create/update` and `oracle ask` accept
`--require-model-match true|false`. With strict matching, an absent or
unrecognized switcher, wrong family/tier, or unverifiable effort pill fails
**before Send** with `model_unavailable`. A UI with no effort pill may verify
through its model switcher. Tools/attach controls whose labels and opened menu items
contain no recognized effort levels count as absent for verification. Effort
fails strict verification when an observed recognized level mismatches, or a
picker exposed recognized levels but selection/read-back could not verify the
requested level. Recognized tokens separated by `·:()|/—-` are accepted (e.g.
“Pro · Extended”); prose such as “Upgrade to Pro” and “Pro plan” is rejected. Both controls are read again
immediately before the durable Send fence. This final read-back makes at most
three attempts within a shared five-second budget when reads fail. Exhaustion
records both observations as `absent`: strict tasks fail as `model_unavailable`
with reason `presend_unverified`; non-strict tasks proceed. Only page crashes or
CDP disconnects propagate into browser recovery from these reads.
Explicitly opting out permits a
best-effort selection and records what was observed.

Each picker interaction uses a bounded cooperative deadline, real pointer
clicks, and page-side identity tracking of menus that appeared after its own
trigger. It prefers exact recognized entries before fuzzy ones, ignores
pre-existing sidebar menus and arbitrary actions, and verifies the resulting
control rather than trusting the clicked entry. The switcher also accepts exact
first-line tier entries “Pro”/“专业” when its trigger already shows the requested
family. It may open one submenu whose first line is exactly the requested
family token (e.g. “GPT-6”); nested discovery records a new menu-identity baseline.
It never clicks an unrecognized family, arbitrary navigation, or upgrade prose.
Prompt typing and sending
still require unobstructed, actionable controls and composer read-back.

Completed and failed results retain the requested `model_label` and add canonical
`observed_model_switcher` (e.g. `gpt_6_pro`) and `observed_model_effort`
(e.g. `pro_extended`). These appear in `nyxid oracle result`. They describe UI
observations, not an upstream API attestation. Raw picker labels never enter
presence or task diagnostics. Before a strict failure, `selecting_model` acknowledges
`switcher=<meta> effort=<meta> reason=<selection reason>`. Failed results and
capacity reroutes retain both observations; worker `last_error` stays
`model_unavailable@selecting_model`, including a final pre-send read-back failure.
Local logs include raw labels only when explicitly
enabled with `NYXID_ORACLE_LOG_PICKER_LABELS=1`.

No live ChatGPT account was available for the 0.20.1 implementation. Chromium
tests use synthetic DOM fixtures: they verify selector behavior and safety,
not the current production DOM. The header test ID, semantic header/menu
fallback, composer pill, unique composer/form-submit fallback, alert roles,
and explicit streaming attributes all need validation against live UI when
operators can access it. Missing or changed controls fail closed.

### Worker endpoints (pool worker token)

Under `/api/v1/oracle/worker`, each handler authenticates
`Authorization: Bearer nyx_owk_...`. These routes mount outside the JWT
middleware, like `/api/v1/node-agent`. Results can carry multi-megabyte
answers, so this router has a 16 MiB body cap. Existing request and response
fields remain valid. New fields are additive.

| Method · Path | Body / Query | Response |
|---|---|---|
| `GET /task` | `?worker=worker_1&script_version=&instance_id=` | Idle response, or a task with retry counters, optional `dispatch_attempt_id`, prompt, attachment, conversation URL, and project hint. |
| `POST /heartbeat` | Presence, capabilities, health, current task, and command reports | `{status:"ok", command?, cancelled_command_ids?}`. The server leases at most one capability-compatible command and lists recently cancelled delivered ones so the worker drops them. |
| `POST /ack` | Task identity, phase, optional `instance_id` and `dispatch_attempt_id` | `{status:"ok"}` or `{status:"cancelled"}`. |
| `POST /result` | Task identity, response, optional images/files and attempt fences | `{status:"saved"\|"saved_failed"\|"requeued"\|"ignored"}`. `requeued` means either an infrastructure retry or a separate capacity reroute. |
| `POST /pin-conv-url` | Task identity, URL, optional attempt fences | `{status:"pinned"}`. |
| `POST /transcript` | Task identity, turns, URL, optional attempt fences | `{status:"imported"\|"ignored", imported_pairs}`. |
| `GET /bundle` | None | Worker-token-authenticated embedded worker source, version, SHA-256, and exact `playwright-core` version. |
| `GET /login-snapshots/{snapshot_id}` | None | The still end-to-end-sealed login envelope for the authenticated pool. |
| `GET /login-profile` | `worker`, `instance_id`, optional `known_revision` | Bound profile metadata and E2E envelope, only for the matching installation with `saved_login_v1`. Status is `unbound`, `available`, `expired`, or `token_changed`; unavailable and known-revision responses omit the envelope. |
| `POST /login-profile` | Worker/installation, profile/binding IDs, human generation, expected revision, fresh publication UUID, format version, E2E envelope | Publish refreshed browser state by compare-and-swap. Retrying the same publication is idempotent while it remains current. |

A `task` poll carries `kind` (`"prompt"`, `"scrape"`, or `"extract"`): on
`"scrape"` the worker navigates to `conversation_url`, extracts the full
transcript, and POSTs `/transcript` instead of injecting a prompt; on
`"extract"` it navigates to an arbitrary `target_url` and POSTs the page's
readable main text back as the `/result` (see the SSRF note under Security).

`ack` doubles as the cancellation back-channel. An acknowledgement for a task
that was cancelled or replaced returns `{status:"cancelled"}`. The worker then
abandons that attempt and polls again.

Legacy userscripts omit `instance_id`, `dispatch_attempt_id`, capabilities,
and heartbeats. The server preserves their old claim, acknowledgement, result,
pin, and transcript behavior. It sends commands only to workers that advertise
the command's required capability, so legacy and unknown clients never receive
a protocol shape they cannot parse.

---

## Queue semantics

- **FIFO per pool** uses MongoDB `find_one_and_update` with a `created_at`
  sort. There is no in-memory queue, so any backend instance can serve a poll.
- **Lease and heartbeat** give a claimed task a `task_timeout_secs` lease.
  The default is four hours. `ack` refreshes the lease.
- **Bounded infrastructure retry** requeues an expired lease at the front by
  preserving `created_at`. The lease expiry increments `retry_count`. New and
  legacy task rows default to `max_retries = 3`; older rows deserialize without
  a migration. A worker can also report `browser_recovery_exhausted` before it
  attempts prompt delivery. The server requeues that task immediately and uses
  the same retry budget. If the next retry would exceed the budget, the server
  marks the task failed with `infrastructure_retry_exhausted` and starts its
  retention TTL. Model failures and content failures do not use this budget.
- **Worker capacity**: `usage_limit_reached` and `model_unavailable` exclude the
  reporting worker from this task's future FIFO claims. At most 20 reroutes
  increment `reroute_count`; they never increment `retry_count`. An alternate
  must have `last_seen_at` within `WORKER_RECENT_SECS` (120 seconds), be outside
  the exclusions, and not be draining, logged out, unhealthy, or cooling down.
  Heartbeat, ack, and claim refresh presence: a worker busy on a long task
  remains eligible without polling for new tasks. Claim and terminal recheck
  use the same presence predicate.
  Without an eligible alternate, or at the bound, the original capacity code
  becomes terminal. Claim/status also settle a queued reroute if its alternate
  disappears. Account-pinned follow-ups retain affinity and fail terminally
  rather than crossing accounts. Fresh sessions do not reuse the rejecting
  account's conversation URL after rerouting.
- **Visible attempts** increment `attempt_count` on each fresh dispatch.
  Idempotent reclaims by the current worker do not increment it.
- **Idempotent reclaim** returns a worker's current leased task, including the
  known ChatGPT conversation URL. This lets the CDP worker recover after a
  process restart, Chrome restart, or tab replacement.
- **Attempt fencing** gives each fresh dispatch a `dispatch_attempt_id`.
  Capable workers echo it on acknowledgements, results, conversation pinning,
  and transcript settlement. Traffic from a replaced attempt is ignored.
  Stable installation IDs also stop two new CDP installations from sharing one
  label. Legacy clients omit both fences and retain the previous behavior.
- **Quotas**: `max_queue_length` caps queued tasks per pool (`429`
  `oracle_queue_full`); `per_user_max_inflight` caps queued+dispatched per
  submitter (`429` `oracle_quota_exceeded`); `max_workers` caps concurrent
  dispatch.
- **Idempotency**: a submit carrying a `client_ref` already used by the
  same submitter returns the original task instead of enqueuing a
  duplicate.
- **Extraction-failure detection**: an empty or `ERROR:`-prefixed worker
  result marks the task `failed`, mirroring the local oracle servers.
- **Retention**: terminal tasks (prompt, response, generated image, and
  generated file bodies and filenames) are TTL-expired after
  `ORACLE_TASK_RETENTION_DAYS` (default 30). Queued/dispatched tasks are never
  auto-expired.

---

## Worker recovery

The CDP worker keeps a mode `0600` JSON state file. It contains the stable
installation ID, current task ID, dispatch attempt ID, conversation URL,
phase, and transcript baseline. It never contains a prompt, response,
transcript, cookie, storage value, signed image URL, generated file body, or
generated filename.

HTTP failures use capped exponential backoff with jitter. Transient fetch,
timeout, rate-limit, and server failures do not terminate the process. The
worker tracks consecutive HTTP, CDP, tab, and task-recovery failures. It
reconnects over CDP, replaces a crashed or navigated-away tab, restores the
project URL, and relaunches Chrome with the configured executable, debug port,
and profile after repeated failures. Task recovery stops after a bounded count. Authenticated pre-send composer or
send-control shape failures permit one relaunch cycle. `page_crashed` replaces
the tab. Generation detection uses the composer stop control and explicit live
state on the latest assistant turn; persistent header/pill and collapsed
reasoning text do not keep a task generating forever. DOM core installation is
verified after navigation and restored when absent; probes tolerate its absence.
After Send, an idle empty/unextractable turn or scoped error banner reloads the conversation
once and reruns the recovery decision. Continued absence fails as
`no_assistant_output` or `chatgpt_error_response`, without browser recovery or
infrastructure retries. A `wait` resume decision always re-enters the bounded
response wait, including a queued turn with no generation indicator yet.
Before Send, a generic ChatGPT error banner reloads the page once; a persistent
banner uses the DOM-shape failure path (one relaunch cycle, then
`browser_recovery_exhausted`). Pre-send capacity banners retain capacity classification.
Maximum generation timeout is `response_timeout` and
never returns an empty/partial success.
A pre-send failure reports `browser_recovery_exhausted` for server retry. A
post-send failure reports `prompt_delivery_uncertain` and cannot trigger a
prompt replay. Each failed result includes the last underlying stable code and
phase in `failure_detail`; infrastructure exhaustion and uncertain delivery do
not replace that cause. Worker `last_error` and CLI result/status expose it.
One structural probe line logs booleans/counts, a bounded host classification,
and the latest turn role only. It contains no prompt, response, raw label,
conversation URL, or upstream error message.

After `usage_limit_reached`, the worker persists a cooldown (15 minutes by
default; `NYXID_ORACLE_USAGE_COOLDOWN_SECS`, bounded to one day), reports
`cooldown_remaining_secs` in heartbeats, and claims no new tasks until it
expires. Invalid or less-than-one values use the 900-second default and emit
one metadata-only startup log line. Presence exposes server-resolved
`cooldown_until`. Legacy `page_url` query/body fields are accepted but ignored;
every presence write removes any previously stored URL.

Prompt delivery uses a conservative recovery rule:

1. Before clicking Send, the worker records the transcript baseline and writes
   `send_attempted` to disk.
2. After recovery, it reclaims the same task and opens the known conversation.
3. If the matching user turn has a completed assistant turn, the worker
   extracts and submits that answer.
4. If the matching user turn is present but still running, the worker waits.
5. If the task was still in a pre-send phase, the worker sends it once.
6. If `send_attempted` was durable but the transcript cannot prove delivery,
   the worker fails with `prompt_delivery_uncertain`. It never guesses by
   sending the prompt again.

This rule prefers an explicit failed task over a duplicate user message in an
existing conversation. The server's bounded lease retry handles a worker that
does not recover before its lease expires.

The supervised worker keeps the Chrome debug port fixed because launchd or
systemd pins both `CHROME_CDP_URL` and `CHROME_DEBUG_PORT`. Silently probing a
fallback inside the worker would split runtime state from persisted supervisor
configuration and could attach to an unrelated local browser. A later port
collision appears as `Chrome: no` in `nyxid oracle worker list <pool>` and as a
sanitized connection error in `worker show`. Close the dedicated Chrome window
if it is still running without CDP, then run
`nyxid oracle worker install --force --pool <pool>` with the original CLI
`--profile` when applicable. Forced installation retains the label, token, and
browser profile; it keeps the existing port when a live Chrome still serves
CDP there (so a running, logged-in Chrome is never stranded) and selects a new
free port only when the endpoint is dead or squatted, then rewrites the paired
settings and restarts supervision.

## Worker presence and control

`nyxid oracle worker list <pool>` shows the online workers (heartbeat within
the last 90 seconds) with label, bundle version, login state, current task,
Chrome state, and desired state. Offline workers are hidden and counted in a
footer; pass `--all` to include them with their last-seen age. JSON output
carries the same filter plus a `hidden_offline` count.

`nyxid oracle pool list` shows each pool's `Online` worker count (heartbeat
within the last 120 seconds, the same window `oracle status` uses) next to
`Max tasks`, the pool's dispatch concurrency cap (`max_workers`). The two are
unrelated: a pool can cap dispatch at 20 with a single worker online. The pool
API responses carry this as `online_workers`. `worker show <pool> <label>` also shows the sanitized last error,
platform, cooldown, and recent command results. `oracle status <pool>` returns
`bundle_version` and `outdated_workers`, counting online workers whose
`script_version` differs (including missing versions). Worker list marks these
rows `(outdated)` using `bundle_outdated`; no automatic upgrade occurs.

Managers can queue these commands for any worker; eligible members can queue
them for their own contributed workers:

| CLI command | Worker behavior |
|---|---|
| `worker drain <pool> <label>` | Finish the current task, then stop claiming. |
| `worker resume <pool> <label>` | Resume claims. |
| `worker restart <pool> <label>` | Finish the current task, report, then exit for supervisor restart. |
| `worker relaunch-browser <pool> <label>` | Recreate the dedicated Chrome process and tab. |
| `worker cancel-command <pool> <label> <command-id>` | Withdraw a queued or delivered-but-unexecuted command (ids from `worker show`). A worker holding a delivered one drops it on its next heartbeat. Use this to stop a pushed upgrade before it runs. |
| `worker forget <pool> <label> [--force]` | Remove presence and commands and release session affinity. Live or busy workers are refused without `--force`. An enrolled worker must enroll again; a running pool-token worker can re-register on its next heartbeat. |
| `worker relogin <pool> <label>` | Open ChatGPT login on the worker's own screen. For a shared pool-token installation, `oracle login` can instead push a login from another machine. While logged out or on a login page the worker leaves its tab untouched and claims no tasks. |
| `worker upgrade --pool <pool>` | Upgrade the installed local profile. The CLI waits for task drain, verifies the local source, version, dependency manifest, and restarted worker presence. |
| `worker upgrade --pool <pool> --label <label>` | Queue an asynchronous remote upgrade. The worker drains, verifies, replaces the bundle, and exits for supervisor restart. |

The server audits the actor, pool ID, worker label, command ID, command kind,
and result metadata. It never audits command payload bodies or session
material. A command has a 60-second delivery lease, at most 10 deliveries, a
24-hour deadline, and seven-day terminal retention. The worker journals command
IDs before side effects, so redelivery returns the stored result.

Commands bind to an immutable worker generation as well as its label and
installation. A forgotten worker's commands cannot migrate to a replacement
that reuses the label. Enqueue, cancellation, and forget validate the
authorized worker inside their database transaction.

### Enrollment credential lifecycle

The CLI generates `nyx_owi_` plus 32 random bytes encoded as lowercase hex.
It atomically persists a private pending credential and the server/pool/
installation identity before enrollment. Interrupted installs reuse that
pending request. The server stores only the credential hash. Enrollment
responses use `Cache-Control: no-store` and the request body is capped at
4096 bytes.

Every installation-authenticated worker endpoint checks current account and
organization activity, Member/Admin eligibility, the membership ID, join
timestamp and eligibility revision, the pool token epoch, and the enrolled worker identity. Authenticated
re-enrollment after a membership or pool-token epoch change requires a new
credential (409, code 11016); the CLI persists one and retries once. Raw worker
credentials cannot renew their own authority. Worker bundle responses include
the pool ID so installation can reject a credential for a different pool.

Local service controls mirror `nyxid node daemon`:

```bash
nyxid oracle worker start|stop|status|logs|uninstall --pool <pool> [--profile <name>]
```

The default install is under `~/.nyxid-oracle/<pool>/`. Named CLI profiles use
`~/.nyxid-oracle/<pool>/profiles/<profile>/`. `uninstall` removes the launchd
or systemd service but retains the worker files, Chrome profile, and token.

## Pool-wide ChatGPT login

`nyxid oracle login <pool>` performs the human login only on the CLI machine.
It does not ask the user to visit each worker.

This manager flow targets shared pool-token installations. Automatically
enrolled workers keep their contributor's local browser account and cannot
read these envelopes or saved login profiles. Their capabilities exclude both
login-import protocols, and the backend enforces that boundary independently.

1. The CLI obtains the existing raw pool worker token from a local install,
   `--worker-token-file`, an environment variable, or hidden input. It never
   rotates the shared token.
2. The CLI installs the checksummed capture worker and opens a dedicated local
   Chrome profile. Password, OTP, SSO, and Cloudflare interaction stay local.
3. After the DOM verifies authentication, the capture worker collects cookies
   for ChatGPT and OpenAI domains plus allowlisted local and session storage for
   `https://chatgpt.com` and `https://auth.openai.com`.
4. The CLI derives a 256-bit key with HKDF-SHA256 from the raw worker token and
   a random 32-byte salt. It encrypts the capture with AES-256-GCM and protocol
   AAD. Plaintext is capped at 350 KiB; the sealed envelope is capped at 512
   KiB.
5. The manager endpoint compares the supplied token SHA-256 with the pool hash,
   then stores only the sealed envelope. `EncryptionKeys` adds the normal
   server-side envelope encryption. The row expires after one hour.
6. The server queues `session_import` only for workers that advertise both
   `commands_v1` and `session_import_v1`.
7. A worker with an active task defers the import until settlement. A logged-out
   task may import only in a known pre-send phase. A sent or uncertain prompt
   never permits login import to navigate away from its conversation. The worker decrypts locally, injects only allowlisted
   cookies and storage through CDP, reloads ChatGPT, and reports a stable result
   code after DOM verification.
8. The CLI polls each command and prints one result per worker. The command
   exits unsuccessfully if any target does not verify, expires, or times out.

After the upload, the CLI terminates the capture Chrome and deletes its entire
temporary workspace, including the profile and plaintext capture file. Error
paths use the same cleanup guard.

The server's persisted state cannot derive the session key because it stores
only the worker-token hash. The backend does see the raw bearer token while it
authenticates live worker requests, so this design does not protect against a
malicious live backend process. It protects session plaintext at rest, in
MongoDB, in audit records, and in logs.

ChatGPT can bind a session cookie to device or risk context. An import that the
site rejects reports `session_import_verification_failed`; it never reports a
successful login based only on cookie injection. The worker list continues to
show that worker as logged out.

## Saved login profiles

Saved profiles are opt-in and scoped to a pool. They keep different accounts
separate even when their workers share one pool token. Existing workers are
never enrolled automatically. `--profile` still selects the NyxID CLI/local
installation profile; `--save-as` and `--login-profile` select a saved browser
login.

```bash
# Complete each human login in a fresh local Chrome window.
nyxid oracle login chatgpt-pro --save-as account-a
nyxid oracle login chatgpt-pro --save-as account-b

# Join on a remote machine, including after the old one-hour snapshot TTL.
nyxid oracle worker install --pool chatgpt-pro --login-profile account-a

# Bind an existing installation. An already logged-in account is preserved.
nyxid oracle worker bind-login chatgpt-pro remote-a --login-profile account-a
# Explicitly authorize replacing the account already on that worker.
nyxid oracle worker bind-login chatgpt-pro remote-a --login-profile account-a --replace-existing

nyxid oracle login-profile list chatgpt-pro
nyxid oracle worker unbind-login chatgpt-pro remote-a
nyxid oracle login-profile delete chatgpt-pro account-a
```

`login --save-as` uses the same temporary Chrome capture, cleanup, domain/origin
allowlists, and E2E envelope as the one-hour fanout. It stores a named login
without sending a pool-wide command. Only explicitly bound installations pull
it. The binding includes a fresh UUID and installation ID; rebinding or
forgetting a worker invalidates its previous publication authority. Account
switches and removal use MongoDB transactions so a failed switch preserves the
previous binding. A profile supports at most 256 bindings.

Assignments require a worker advertising `saved_login_v1`. Binding an older
installation is allowed, but the CLI reports that it needs an upgrade before
it can use the saved login. Install-time binding works before the first
heartbeat. `login-profile list` returns metadata only, including `expires_at`
and whether the stored material is available, expired, or tied to an old token.

A saved envelope is retained for 30 days after the latest successful human
save or worker publication. This is storage retention, not a promise that
ChatGPT will accept its cookies for 30 days. Chrome performs normal upstream
refresh. NyxID does not implement an OAuth refresh flow for browser cookies.
Workers capture all browser cookies, then filter by the ChatGPT/OpenAI domain
allowlist, preserving path-scoped and subdomain cookies. Storage is restricted
to the two existing allowed origins, and captures retain the 350 KiB plaintext
and 512 KiB sealed limits.

Workers poll their assigned profile every minute and publish authenticated
browser state while idle, at most once every five minutes. A human save creates
a new generation. A worker publication changes only the revision. Workers
import new human generations when their task state permits it; they do not
reimport every sibling cookie update. Publication is fenced to the exact
profile, binding, installation, human generation, token hash, and revision
actually imported. Observing a newer revision never authorizes a worker to
overwrite it with older local cookies. A journaled publication UUID resolves a
lost HTTP response without repeating the import.

If the current publisher stops updating for 15 minutes, an idle worker may
take over by importing and verifying the latest revision before publishing.
Automatic takeover keeps an in-memory backup of a healthy local session and
restores it if the saved login is rejected. Failed import revisions are
journaled and not retried until the revision or human generation changes.
Import and refresh failures appear in worker `last_error`, including after
restart; transient refresh failures do not stop task processing. An explicit
local `worker relogin` or legacy snapshot import stops publication of that
browser's state to its saved profile until a new human generation or binding
reestablishes the source.

Saved publication also checks account identity before and after capture, and
before automatic takeover. After a verified saved import, the worker reads
only `user.id` from the browser's `/api/auth/session` response and persists a
pool-keyed HMAC fingerprint in its private state file. The lookup bypasses
cache and has time and response-size bounds; upstream access tokens and the
full response stay in the browser. A changed account, including a GUI switch
while the worker was stopped, preserves that browser and blocks publication
to the old saved profile. Observed human login/logout flows likewise suspend
publication and leave the login tab alone. An observed logged-out browser can
recover by verifying a saved import when its task is still before Send.

An unavailable identity lookup blocks publication without blocking tasks and
retains the original fingerprint for retry. If identity was unavailable during
the initial import, the worker cannot learn a baseline from an arbitrary later
browser session; a new human generation or explicit binding with
`--replace-existing` must establish it through another verified import.
Automatic takeover also restores its backup when the imported identity is
missing or differs from the original account. Refresh diagnostics remain
visible until successful publication or an explicit recovery action.

When refresh cannot recover, run `oracle login <pool> --save-as <same-name>`
from any machine. It replaces that saved login and existing bound workers pull
the new generation, including workers returning later. The CLI reads the
generation before opening Chrome; an intervening human save causes a conflict
instead of overwriting the newer login. Expiry immediately blocks fetch and
publication. An hourly cleanup deletes expired encrypted material while
retaining names and bindings, so the same relogin workflow revives expired
profiles. Token rotation likewise blocks old-key material until a fresh human
save under the new token; it cannot re-encrypt the old E2E envelope on its own.

Deleting a profile revokes server delivery and publication, and removes its
bindings. It does not log out already authenticated Chrome profiles or revoke
the upstream account's sessions. Recreating a deleted name creates a new
profile identity and requires new bindings.

### Local verification

The worker unit tests run with `npm test` in `integrations/oracle/cdp-worker`.
Browser tests use only synthetic login pages, an isolated temporary profile,
and a local mock Oracle API:

```bash
NYXID_TEST_CHROME_EXECUTABLE="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" npm run test:browser
```

CI installs the pinned Playwright Chromium and runs with
`NYXID_TEST_BROWSER=1`. No real account, Chrome profile, or login state is needed.

### Selector validation for 0.20.1

“Verified by test” below means synthetic pages in real Chromium. No selector
was verified against a live ChatGPT session during this change.

| Selector / structure | Coverage |
|---|---|
| `button[data-testid="model-switcher-dropdown-button"]`; `header button[aria-haspopup="menu"]` | Verified by test: generic family read-back, full-label and tier-only selection, one family submenu, wrong-family/prose rejection, sidebar isolation |
| `header button[aria-haspopup="listbox"]`; `[role="banner"] button[aria-haspopup]` | Assumed fallback; no dedicated fixture |
| `button.__composer-pill[aria-haspopup="menu"]`; composer-local menu buttons | Verified by test: Extended preference, explicit Standard, unrecognized Tools/attach controls, strict evidence, cancellation, deadlines |
| `[role="menu"]`, `[role="listbox"]`, `[role="menuitemradio"]` | Verified by test: menu identity, nested selection, stale menus and read-back |
| `[role="menuitem"]` | Verified by test: tier selection in a family submenu |
| Selectable `[role="option"]`; `composer-intelligence-pro-thinking-effort-trigger` | Assumed fallback; option exclusion is tested, selection through these variants is not |
| `#prompt-textarea`, `[data-testid="prompt-textarea"]`, `[contenteditable="true"][role="textbox"]`, unique `main form textarea/[contenteditable="true"]` | Verified by test: uniqueness, fill and read-back |
| `button[data-testid="send-button"]`; unique composer `button[type="submit"]` | Verified by test: actual clicks, guard, no duplicate Send |
| Send buttons identified by English/Chinese `aria-label` | Assumed fallback; no dedicated fixture |
| `[role="alert"]`, `[data-testid="error-message"]`, `[data-testid="conversation-error"]`, composer `[role="status"]` | Verified by test: scoped errors/caps and ordinary answer exclusion |
| Latest-turn `button[data-testid="retry-button"]` | Assumed fallback; no dedicated fixture |
| Composer stop button test ID and Stop generating/Stop streaming/停止生成 labels; latest-turn `data-is-streaming`, `data-state="streaming"`, `aria-busy`, `.result-streaming` | Verified by test: visible live state, hidden/old-turn exclusion |

### ChatGPT's 2026-09 layout (0.33.1, DOM core 6)

ChatGPT rolls its newer front end ("Chat | Work" home) out account by account,
so one pool can mix both layouts. The DOM core recognizes both, and the classic
markup keeps priority, so classic accounts behave exactly as before. The new
layout was verified live on a Pro account on 2026-09-24; classic behaviour was
re-verified live on the same day.

| New-layout structure | Handling |
|---|---|
| Content search units keyed `…:user` / `…:assistant`; the finished answer's `ChatGPT said:` heading carries `data-conversation-role="assistant"` | Layout-agnostic turn model (`turnNodes`, `turnRole`, `turnContainerOf`); transcript keys fall back to the units' message IDs |
| Busy `role="status"` "ChatGPT is responding" | Counts as generating |
| Screen-reader-only labels on the same line as the answer | Removed before text extraction |
| ProseMirror `[role="textbox"]` "Ask ChatGPT"; `Send` and `Stop` buttons | Composer, send and stop recognition |
| `button[aria-label="Select ChatGPT model"]` ("Pro"); effort slider inside the "Power" menu item; family in the menu's "Select model" row ("6 Pro") | Structural pill; slider found through its menu item; family read from the "Select model" row, then the version radios |

Workers pick this up with the bundle upgrade (`nyxid oracle worker upgrade`).
Workers drained because their account moved to the new layout can then be
resumed.

## Bundle distribution and trust

The backend embeds `integrations/oracle/cdp-worker/worker.mjs` at compile time.
Its version is the backend package version plus the first 12 characters of the
source SHA-256. Both the manager and worker-token endpoints return the source,
version, full SHA-256, and an exact `playwright-core` version.

The CLI trusts its authenticated NyxID base URL and TLS connection to select
the bundle, then verifies the returned bytes against the returned SHA-256. It
also checks that the manager and worker-token endpoints agree. A pushed upgrade
downloads through the worker-token endpoint and verifies SHA-256. If the
installed `playwright-core` already matches the manifest pin (the common,
bundle-only upgrade) it skips npm entirely; otherwise it runs the install-time
absolute npm (`NYXID_NPM_EXECUTABLE`, with node's directory on the daemon
`PATH`, since launchd/systemd start the worker with a minimal one) with a
five-minute timeout, and restores `package.json` if that fails
(`upgrade_npm_unavailable`, `upgrade_dependency_install_failed`,
`upgrade_dependency_install_timeout`, `upgrade_dependency_version_mismatch`).
It then replaces `worker.mjs` and exits; the supervisor starts the new source.
npm validates the registry package integrity when it runs. The bundle checksum detects transport
or storage corruption. Neither check is an independent code-signing authority
beyond the NyxID backend, the npm registry, and TLS.

---

## Security & privacy

- Worker credentials are 32-byte random values; only SHA-256 hashes are stored.
  Shared pool tokens are shown once at create/rotate; installation credentials
  are generated and stored privately by the CLI. Deactivating a pool
  (`--active false`) detaches all workers immediately.
- Shared pool tokens authorize pool-wide worker access. Installation credentials
  authorize only the enrolled worker and require live contributor eligibility.
- Consumer access is gated by visibility ACL + per-API-key rate limiting +
  `allowed_service_ids`-style scoping on agent keys.
- **Prompt and response bodies live only on the task document** (and are
  TTL-expired). Audit events and tracing are **metadata-only** — task id,
  pool id, sizes, outcomes — never the prompt or the answer, matching the
  WS-frame-injection logging discipline.
- Login captures exist as plaintext only in a mode `0600` temporary file on
  the CLI machine and in zeroizing CLI memory. The CLI deletes the temporary
  profile and file after upload, including on error paths. The server accepts
  only the end-to-end-sealed envelope. Saved profiles add the same outer server
  encryption and bind its AAD to pool, profile, human generation, and revision.
  Audit and tracing record the snapshot/profile ID, byte
  count, target count, and outcome codes. They never record the sealed blob,
  cookies, storage, raw token, prompt, response, transcript, conversation URL,
  attachment filename, signed image URL, generated file body, or generated
  filename.
- The browser side runs under the operator's own logged-in session with
  the default User-Agent; the userscript does not spoof or evade. Routing a
  browser-automation bridge through a shared service changes the *consumer*
  transport only — be mindful of the upstream provider's terms when
  widening `visibility` to `platform`.
- **`extract` (read any web page) is an SSRF-shaped primitive — opt-in per
  pool, off by default.** Because the worker fetches `target_url` inside the
  operator's real browser (on its private network, with its cookies), an
  unrestricted `extract` on a `platform` pool would let any authenticated
  submitter read internal dashboards, cloud-metadata
  (`169.254.169.254`), and other private-network services and get the text
  back. Three layers contain this: (1) the pool's `allow_extract` flag must be
  explicitly enabled by the owner (default `false`, gated with
  `oracle_extract_disabled` / **11010**); (2) the server-side
  `validate_extract_url` rejects non-`http(s)`, credentialed URLs, and
  loopback/private/link-local/ULA/CGNAT/metadata hosts (literal IPs and an
  internal-name denylist); (3) the worker re-resolves the host at navigation
  time and refuses any non-public address, closing the DNS-rebinding gap the
  server can't see. Only enable `allow_extract` on pools whose submitters you
  trust with that blast radius.

---

## Error codes

Oracle errors occupy the **11000–11099** block (see
`nyxid-core/src/errors/mod.rs`):

| Code | Variant | HTTP |
|---|---|---|
| 11000 | `oracle_pool_not_found` | 404 |
| 11001 | `oracle_pool_slug_taken` | 409 |
| 11002 | `oracle_pool_inactive` | 503 |
| 11003 | `oracle_worker_token_invalid` | 401 |
| 11004 | `oracle_queue_full` | 429 |
| 11005 | `oracle_quota_exceeded` | 429 |
| 11006 | `oracle_task_not_found` | 404 |
| 11007 | `oracle_session_not_found` | 404 |
| 11008 | `oracle_session_closed` | 409 |
| 11009 | `oracle_payload_too_large` | 413 |
| 11010 | `oracle_extract_disabled` | 403 |
| 11011 | `oracle_worker_not_found` | 404 |
| 11012 | `oracle_worker_capability_unsupported` | 409 |
| 11013 | `oracle_worker_command_not_found` | 404 |
| 11014 | `oracle_worker_label_unavailable` | 409 |
| 11015 | `oracle_login_snapshot_not_found` | 404 |
| 11016 | `oracle_worker_credential_renewal_required` | 409 |

---

## Compatibility

Startup idempotently rewrites exactly the retired seeded pool default
`chatgpt-5.5-pro` to `chatgpt-6-pro`; custom labels are preserved. It logs the
updated pool count once, without audit events. Explicit per-task GPT-5.5 requests
remain supported by generic family parsing when the account offers that family.

All added MongoDB fields use serde defaults or optional fields. Strict model
selection is enforced by updated CDP workers. Older CDP workers and userscripts
ignore the new fields and cannot provide that guarantee; use bundle drift
visibility to identify installations needing upgrade. Existing
`oracle_pool`, `oracle_task`, `oracle_session`, and `oracle_worker` rows remain
valid. The new `oracle_worker_commands` and `oracle_login_snapshots` collections
use UUID-string `_id` values and TTL indexes for terminal or expired rows.

The deployed userscript remains unchanged. The server accepts requests without
installation IDs or attempt IDs, preserves the legacy acknowledgement shape,
and omits commands unless the worker advertises a matching capability. The CDP
worker and userscript can continue to share one pool.

New backend fields and credential types are additive. Old CLIs keep using pool
tokens. The new CLI preserves existing pool-token installations and allows
manager installation against an older backend through the prior token flow.
Member enrollment requires the new backend; an older server produces upgrade
guidance without requesting the organization's shared token. Existing rows and
commands without a worker generation remain valid for their original worker.

## Relationship to the local oracle servers

The relay generalizes the local `bedc_oracle_server.py` / `oracle_server.py`
bridges (Python HTTP server on loopback + Tampermonkey userscript) into a
hosted, multi-tenant, authenticated service. The userscript at
`integrations/oracle/nyxid_oracle.user.js` is a direct fork of the
bedc-deep bridge: the DOM-automation core is verbatim; only the config +
networking layer was retargeted from `http://localhost:8767` (no auth) to
the NyxID worker API over HTTPS with a Bearer worker token. The CDP worker uses
the same extraction rules but adds durable recovery, supervised Chrome, health
presence, commands, upgrades, and login import. Existing local pipelines can
migrate by pointing their consumer at `/api/v1/oracle` instead of the local
server. The submit and poll shapes remain close to the local servers.

## Pool ownership and deletion (unreleased: #1527, #1542)

These endpoints become available in the first tagged release containing these
changes. They are not features of an already published release. Deploy every
backend replica with the Oracle transaction fences, then drain all old
replicas and in-flight old requests **before enabling lifecycle operations**.
Old binaries ignore tombstones and cannot enforce these fences. Do not roll
back to an old binary against pools which have been transferred or deleted.
MongoDB must support transactions (replica set or sharded deployment).

`POST /api/v1/oracle/pools/{id_or_slug}/transfer` requires the current pool's
manager and management of the destination. The body is at most 4096 bytes:

```json
{"owner_user_id":"<person-or-org-UUID>","rotate_worker_token":false}
```

A personal destination must be the caller's own active person account. An org
destination must be active and the caller must have active org-admin access;
org-owned API keys retain their existing direct owner authority. Platform is
visibility, never an owner type. Visibility is preserved. Moving an org-visible
pool to a person requires `"visibility":"private"`; other audience changes use
PATCH separately. The destination's limit of ten nondeleted pools is enforced
with the same owner inventory fence as creation.

The 200 response contains `pool` (the full updated pool DTO with transactionally
computed management/enrollment permissions and online count) and, only on explicit
rotation, `worker_token`. The response is `Cache-Control: no-store`. Pool ID,
slug, settings, workers, tasks, sessions, saved profiles and history are retained.
The shared pool token is preserved by default; anyone holding it continues to
have pool-wide worker authority. Rotate explicitly to revoke those holders.
A constant-size installation epoch on the pool invalidates credentials without
rewriting its unbounded worker inventory. All installation credentials must be
renewed after an owner change, even when
the shared token is preserved: destination eligibility alone cannot revive a
source credential. Contributed workers must enroll with a fresh credential
under their destination membership. Worker identity and task/session affinity
remain. Rotation also makes old-token sealed login material unavailable until
human re-save; NyxID cannot re-encrypt its end-to-end envelope.

A same-owner request without rotation is a no-op. Explicit rotation is a fresh
rotation per successful request; a lost response cannot recover its raw token.
To retry an uncertain transfer, read the current pool first. Repeating the same
owner transfer with rotation disabled preserves the current token.

`DELETE /api/v1/oracle/pools/{id_or_slug}` requires the pool's current manager,
including for personal, org-owned and platform-visible pools. Platform consumers
cannot delete someone else's pool. A successful 200 response is self-contained:

```json
{"id":"<pool-UUID>","slug":"chatgpt-pro","status":"deleted","cleanup":"asynchronous","deleted_at":"<UTC timestamp>"}
```

Authorized repeated deletes return the identical acknowledgement, including the
BSON millisecond timestamp. Unknown pools return 404; unauthorized managers return
403. Queued/dispatched tasks or queued/delivered worker commands return typed 409
`oracle_pool_active_work`. Settle/cancel executable work and retry. DELETE itself
settles commands whose deadline has already passed, including orphaned commands
from older worker generations. It drains at most sixteen batches of 256 ID-only rows per request,
committing each batch under current manager/pool fences before checking deletion.
Exhausting this budget returns the same 11017 conflict; retry DELETE to continue
from the remaining rows, even if no executable work remains. Interrupted requests
also resume on retry. Expiry progress remains committed even if
unexpired work then returns 409 or lifecycle audit fails; logical deletion and
its audit still commit together. Expired commands retain the existing seven-day
terminal TTL. Unexpired queued/delivered commands always block deletion; there is
no force-delete or implicit abandonment. Idle online workers do not block deletion; all worker credentials
are invalidated immediately. Physical worker removal and idle-session closure
continue asynchronously.

Deletion stores a permanent tombstone which reserves the slug and owner history.
Normal pool GET/list, submission, worker authentication and management omit or
reject it. Existing terminal tasks, prompts/results/artifacts keep their existing
retention TTL; deletion does not extend it. Sessions and their metadata remain
for existing history access by the original submitter and the tombstone's current
manager. Terminal worker commands keep their existing seven-day TTL. Worker
presence/enrollment rows and encrypted login snapshots/profiles/bindings are
removed by durable bounded cleanup. `status:"deleted"` acknowledges logical
deletion, not completion of physical cleanup; `cleanup:"asynchronous"` is a
constant acknowledgement contract and stays identical on retries. Open sessions
may retain a null `closed_at` until cleanup reaches them; they cannot accept new
work after the tombstone commits. Already imported browser logins on remote
machines are not upstream logout sessions and cannot be revoked by NyxID.

The tombstone, credential invalidation, durable pending-cleanup marker and
mandatory hash-chained lifecycle audit append commit in one transaction. An error
before that commit rolls them all back. Each DELETE attempts a bounded cleanup
pass after commit; cleanup errors defer work without changing its acknowledgement.
Every five seconds, each replica processes up to sixteen pending pools, up to
sixteen small transactions per pool. Each transaction removes at most one worker,
one profile, one snapshot and closes one session. Remaining rows are the durable
cursor; the pending marker clears only after an empty chunk. Restart and partial
failure resume safely. A last-attempt scheduling index rotates work so a large or
failing tombstone cannot starve later pools; open-session cleanup uses its own
pool/closed-at index. Terminal tasks/commands and history remain as above. Oracle
writers contend on the existing pool enrollment epoch, with expected lifecycle,
owner and token fences for snapshots captured before authentication/management.
Installation operations recheck membership identity and active accounts in that
transaction. Status-driven lease recovery, command expiry, saved-login cleanup,
enrollment and session/transcript writes use the same database boundary. Concurrent
submission/deletion has two outcomes: submission commits and deletion conflicts,
or deletion commits and submission fails. A stale heartbeat cannot recreate rows.
Audit includes actor, pool ID/slug and owner IDs only, plus token-rotation boolean.
It excludes tokens, hashes, browser material and task content.

```bash
nyxid oracle pool transfer chatgpt-pro --org research
nyxid oracle pool transfer chatgpt-pro --personal --visibility private
nyxid oracle pool transfer chatgpt-pro --org research --rotate-worker-token --output json
nyxid oracle pool delete chatgpt-pro
```

Lifecycle serialization also bounds ordinary lazy maintenance. A heartbeat or
worker command-list request settles at most 256 overdue/exhausted commands for
its worker generation; repeated calls drain the backlog and delivery always
excludes commands past deadline or delivery budget. Queued-task affinity release
and capacity-failure settlement write at most sixteen task IDs per invocation.
Capacity checks scan compact routing/failure metadata past still-routable rows,
so an earlier routable task cannot starve later unroutable tasks.

Login snapshot fanout retains its partial-success contract: snapshot creation
commits first, then the server streams worker inventory and enqueues each eligible
worker command in a separate transaction. Every write revalidates the captured
pool lifecycle and current manager/worker authority. A later worker/database or
authority failure returns an error while earlier commands and the snapshot remain
committed under their normal retention. Retry can create a new snapshot/fanout;
it does not roll back earlier imports. No worker-inventory cap is introduced.
