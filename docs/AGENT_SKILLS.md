# Agent skills

## Storage and authority

`AssistantAgent.skills` contains at most 16 `SkillReference` entries, unique by
`(source, skill_id)`, beside `grants`. Only `ornn` is supported. Every root and
dependency uses a stable GUID, exact version and lowercase ZIP SHA-256.
`skills_revision` is an optimistic concurrency fence, initially zero.
Bounded description and archive-size metadata are stored separately; bodies
are never stored on agents. Missing fields mean no skills. Grant writers must
update their own fields only.

Ownership is independent of skill pins. Both NyxBot and specialists support
skills; B3 may replace personal ownership checks with maintainer ACLs without
changing the pin model. Search, preview, pin and reads use the managing/acting
person's live Ornn visibility through the `ornn-api` catalog integration.
The catalog integration must propagate a signed person identity (`jwt` or
`both`); it may use that person's connection or identity-only authentication.
Shared master credentials are forbidden, including legacy fallback and platform
bindings. Missing identity fails closed. No cross-person package cache exists.

The internal bound-skill reader may read the agent's attached root or pinned
dependency through the owner's concrete Ornn connection without an ordinary
Ornn service grant. This exception applies only to the exact version's GET
download; content is hash-checked before use. Signed identity, live key/turn,
owner or organization connection access, revocation, and explicit operation
restrictions still apply. Other Ornn calls receive no exception.

For an organization specialist, attached **Test** previews, runtime reads and
preloads use an accessible, active Ornn connection owned by that organization.
Selection is deterministic by connection ID among eligible rows; personal,
other-organization and shared-master fallbacks are forbidden. Ornn decides
content visibility for the signed acting person: organization grants, creator
access and direct-user grants retain their existing semantics. Revoking an org
grant refuses an org-only reader; a creator or direct grantee remains eligible
when Ornn admits them. NyxID imposes no additional org-grant requirement and
performs no extra metadata request for runtime downloads. It still enforces the
exact bound GUID/version path and verifies the returned bytes against the pin's
SHA-256. A downstream refusal does not trigger a second credential attempt.
A successful preview certifies that person's access now, not another member's
access or a future turn's key/policy state.

Ornn resolves private organization grants through a bearer-authenticated NyxID
`GET /orgs` callback. The internal reader supplies a 60-second, purpose-limited
capability (JWT type `nyxid-ornn-org-read+jwt`, audience
`nyxid:ornn-org-membership`), not a browser token or raw conversation key. Only
`GET /api/v1/orgs` accepts it, returning the single bound organization after live
person/org membership, agent, pins-digest and connection checks. Runtime tokens
also recheck the key, conversation, turn and invocation; guests are refused.
It has no access-token scope and cannot authorize other account or execution
routes. No token row or persistent grant is written. The internal projection
forwards this bearer without changing stored connection settings. Ornn must use
signed identity authentication; a separate credential header may coexist, but
other credential injection methods (including bearer/basic and Authorization
headers) are incompatible with this callback and fail with `owner_connection_unavailable`. Platform bindings
and connections configured to inject a general delegation token remain unavailable. Upgrade all API replicas serving callbacks before relying on
this path; old replicas reject the new purpose and fail closed.

Callback live-authority database/dependency failures and the bounded lookup
timeout return the existing `oauth_authority_unavailable` response (503,
`Retry-After: 1`), never a successful empty membership list. Key selection uses
only the exact active/retained `kid`; missing or unknown keys refuse, with no
fallback. Ornn currently collapses all callback HTTP/network errors into an
unresolved empty list for reads, memoized only within that request. Preserving
503 end to end on Ornn reads requires an Ornn change; the NyxID callback's 503
must not be interpreted as a confirmed membership revocation.

Attached read failures add `details.reason`: `skill_not_bound`,
`owner_connection_unavailable`, `ornn_principal_denied` (Ornn 401/403/404), or
`pinned_version_mismatch`. Access failures retain forbidden/1002; integrity
failures use validation_error. Upstream 5xx and transport failures do not claim
a principal denial. No upstream prose, package content or credentials appear
in these diagnostics.

When local service policy asks for confirmation before an Ornn read, the
native tool returns the server's [acknowledgement](chat/08-nyxagent-engine.md#acknowledgements)
with `isError: true`. This includes package listings, files, dependencies and
outlines. After Allow, an owner chat can retry `nyxid__skill_read` with the
card's `acknowledgement_id`. If omitted, the server uses the current turn's
matching `continuation_of`. Only the exact approved download can consume the
one-use card. An explicit invalid ID never falls back to another card.
The ID stays inside NyxID. Guests cannot present a card.
An Ornn response, including HTTP 409, cannot supply an acknowledgement.

Runtime refusals emit the metadata-only `assistant_skill_read_refused` audit
event with `skill_not_bound`, `grant_refused`, or `operation_restriction`.
Local policy refusals use `acknowledgement_required` for a pending card and
`policy_refused` for other decisions.
Catalog availability and transport failures use `service_unavailable`,
`proxy_error`, or `upstream_error` rather than claiming a grant denial. Missing
organization connections use `owner_connection_unavailable`.
No package or message content is recorded.

## Public template catalog reader

The [curated Learn catalog](SKILL_TEMPLATES.md#curated-catalog) has one
anonymous Ornn reader, separate from owner and bound execution readers. It uses
the active HTTP `ornn-api` catalog origin through the hardened SSRF-validated
client, with no redirects, credentials, identity assertions or cookies. The
admin authorizes the NyxID catalog operation, never the upstream read. Every
response remains within `MAX_ARCHIVE`; failures carry stable status/reason only.
Raw JSON/error bodies, author fields and private/sharing metadata are never
logged or forwarded. Deserialization and stored projections use field allowlists.
Version lists consume only `version`; public name search consumes only `guid`
and `name`. Admin name resolution requires one unambiguous GUID. Detail
reads verify the requested literal version.

The reader locally permits only GET on these exact shapes:

- `/api/v1/skills/{uuid}?version=<literal>`;
- `/api/v1/skills/{uuid}/closure?version=<literal>`;
- `/api/v1/skills/{uuid}/versions`, with no query or only `page=<positive integer>`;
- `/api/v1/skills/{uuid}/versions/{literal}/download`, without a query;
- `/api/v1/skill-search`, with only the public-scope name-resolution query;
- `/api/v1/skillsets/{uuid}?version=<literal>`;
- `/api/v1/skillsets/{uuid}/versions`, with no query or only `page=<positive integer>`;
- `/api/v1/skillsets/{uuid}/closure?version=<literal>`.

Literal versions use the existing skill version validator; extra, duplicate or
missing query fields are refused. Each skill dependency is read and checked as
fully as its root: public visibility, identity/version echo, package hash and
compatibility. Missing reads never establish public eligibility. Person-publisher
identity/name/email is discarded. Reconcile outcomes and curator review are
specified only in the catalog contract. This display-only anonymous lane grants
no tool access and does not change `ornn_operation_allowed`, `OwnerReader` or
runtime `BoundSkillReader` authority.

Workspace template review can use the anonymous reader to suggest up
to five distinct public GUIDs for an exact role skill name. It checks
the latest literal version of each match and shows only the catalog's
publisher kind and permitted label. A person's name stays private.
Only the signed-in owner may select a suggestion from the preceding
review. Selection and saved identities use the acting person's skill
reader to verify the version, package hash and dependencies. Check saved
IDs before searching by name. A new display name does not change the saved
version or hash. Built-in skills follow the owner's switch and stay out
of workspace templates. The review
seals the resulting pins for [workspace setup](API.md#workspace-setup-proposals).

## Organization specialists in Workspaces

A workspace job has no acting person. An organization administrator reviews
which attached skills can be used before publication. For each enabled root
and its pinned dependencies, the server uses the public reader above with
the agent’s operation and input restrictions. Require a positive public
visibility result, matching name, GUID, literal version and hash for every
pin. Missing evidence leaves the entire skill out. The sharing dialog names
excluded skills and skillsets. A private organization grant still requires
a signed person, so the worker cannot use one.

The consent records fingerprints of the reviewed public pins. A changed or
new pin requires administrator confirmation to become available. A worker
can read only these attachments on demand. Each read checks the running
job and publication, verifies public metadata again and authenticates the
selected archive against its pin. The worker cannot browse the catalog,
read inherited skills, preload private content or use a member’s account.
Skill content is untrusted guidance. It never grants an operation.

## Attached skillsets

`AssistantAgent.skillsets` stores at most eight Ornn `SkillsetReference` entries,
independent of the sixteen-skill limit. Each retains source, skillset GUID, name,
literal version, digest, instruction SHA-256, sorted direct member GUIDs and the
complete verified closure of exact `SkillPin`s. Missing fields default to an
empty list. The persisted reference accepts future additive fields; HTTP request
DTOs remain closed. `skillset_metadata` stores only a description up to 200
characters and direct/closure counts. No master prompt or member prose is stored.
Both lists share the `skills_revision` CAS fence with skill writes.

Only [template Start](SKILL_TEMPLATES.md#skillset-templates) adds a skillset.
`GET /agents/{id}/skills` adds `skillsets` and `skillset_metadata` to the existing
response. `PUT /agents/{id}/skillsets {expected_revision, skillsets}` accepts only
an exact subset of the current references, allowing removal without an Ornn read.
Removal matches the stored skillset ID, version and digest, retaining stored
metadata and order. An identical selection is a revision-checked no-op with no
audit or revision increment. It cannot add or re-pin. The Skills panel shows Attached skillsets with name,
revision, member counts and Remove. `set_agent_skills` retains its skill-only
contract. Skillset writes require [fleet readiness](SECURITY_ROLLOUT_READINESS.md#skillset-template-readers-and-writers).
The metadata-only `assistant_skillsets_updated` event appears in Skill History;
launch adds `assistant_gallery_skillset_launched`. Neither audit contains prose.

Owner turns with an attached skillset receive `nyxid__skillset_read
{skillset, member?, path?, offset?, source_fingerprint?}` through the asynchronous
tool listing. Guests, collaboration, shared-agent and organization-guest lanes
never receive or execute it. With no skillsets, the tool list and stable
instructions remain byte-identical. A compact untrusted-guidance block lists
attached identities only when they exist.
`nyxid__skillset_read` is a read in the owner-action classifier, so it raises no
action card in any access mode or under the webhook `changes` floor.

Without `member`, the reader requests the exact skillset closure with exactly
`version=<pinned version>`, checks the master SHA-256 and pinned closure, and pages
the master. Its `path` is omitted or `instructions`; `path: "/"` also restarts
the master, matching the shared fingerprint recovery hint. With `member`, a GUID
or unambiguous name selects a pin in that closure; the reader verifies its archive
and reads `SKILL.md` by default or lists
files with `path: "/"`. Paging uses the existing UTF-8 response budget and
`source_fingerprint` restart contract across master, member and file reads.
Every result is `untrusted_guidance`. Master or member text never changes grants,
operation scopes, approvals, access mode or model authority.

The bound reader's narrow service-grant exception permits only GET of
`api/v1/skillsets/{id}/closure` with the exact version query, or a closure member's
exact `api/v1/skills/{id}/versions/{version}/download` with no query. Bodies,
pools, detail routes, extra query parameters and unpinned downloads are refused.
Ordinary bound single-skill reads continue to require no query. Admission,
credential materialization and the final egress guard revalidate the actual query,
live attachment, calling agent, thread/key/turn and owner connection. Removal and
revocation take effect on the next read. Opening reads also recheck the launch's
frozen reference; existing `gallery_skill` launches verify their conversation's
frozen pin independently of the current catalog. Catalog preview reads may use
read-only GET detail and closure routes for skillsets through the same
signed-person Ornn adapter.
Ornn `skillset_not_found`, `skillset_version_not_found` and `invalid_skillset`
remain fixed adapter codes; provider prose is not exposed.

## Packages and disclosure

Search uses Ornn's mixed-visibility keyword search. Version discovery and exact
metadata reads precede pinning. Dependency closure is resolved for that person;
each dependency is pinned and verified, with at most 16 dependencies per root.
Downloads use GUID and literal version, never a mutable name or dist-tag.
Verify SHA-256 over the raw ZIP before reading files. Bound compressed and
expanded bytes, entry count and paths; reject traversal, symlinks, duplicate
paths and malformed packages. Never extract to disk or execute scripts.

Turn instructions contain exact root skill IDs in a tool-ready `skill` field,
bounded names, one-line descriptions and exact versions by default, with an explicit
untrusted-guidance notice. The reader defaults to `SKILL.md`; `path: "/"`
lists package files. Reuse already-read guidance within a session while current
and fetch only the references needed for the task. Legacy guest turns omit skills.
`nyxid__skill_read` reads only the live calling agent's attached root or pinned
dependency, defaults to `SKILL.md`, and supports byte-offset paging at UTF-8
boundaries. Start with `path: "/"` for the file list and its
`source_fingerprint`. Carry that fingerprint to every file and dependency read,
including offset zero; continue each path with `offset = next_offset` until
`complete: true` and `next_offset: null`. Join decoded `content` without separators.
`total_bytes` and `sha256` describe the complete requested file (or newline-joined
file list); `archive_sha256` identifies its verified archive. Pages fit 9,200
UTF-8 bytes including both JSON escaping layers. Completion is per path, not
proof that all package files or required dependencies have been read.

The fingerprint binds the calling agent and exact root with its pinned closure,
across paths and dependencies. Unrelated pin and preload edits do not invalidate
it. Exact root and dependency GUIDs take precedence over name aliases. The
bound download carries that selected root and closure through live revalidation.
An effective built-in GUID is resolved before an attached UUID-shaped alias;
ordinary file reads, outlines and download authority use that same selected root.
Every call checks current attachment, access and archive integrity before
comparing the fingerprint. Source changes return a content-free conflict with
`details.reason: source_changed`, `complete: false`, `restart_required: true`
and `next_offset: 0`. A nonzero offset without a fingerprint returns the same
restart contract with `source_required`. Discard collected source and restart
the root with `path: "/"`, offset zero and no dependency or fingerprint.
Initial legacy calls remain supported; offset-only continuations fail explicitly.
Older replicas reject the new argument, so upgrade every serving replica before
relying on this continuation contract. Unavailable Ornn, missing access and integrity
failures produce bounded tool errors and never prevent a turn from starting.
Revocation/removal takes effect on the next read. The reader also carries any
configured Ornn operation scope from the already loaded agent into proxy
enforcement; attachment cannot bypass an explicit operation restriction. Other agents, guests, other
owners and non-assistant callers cannot use this reader.

Verify a known saved pin independently with
`get_agent_skills {agent, skill_id: "<exact GUID>"}`. Its live targeted response
fits the same budget and reports `complete: true`, `pin` (including a disabled
attached pin), `provenance` (`attached`, `built_in`, or null), `effective` and
matching `system_status`. A null pin means absent. An attached pin wins over a
built-in with the same ID, including while disabled; the effective flag uses the
same live built-in/attached resolver as the reader. Unrelated inventory is omitted.
Each read enforces the existing target ACL; no snapshot of private target pins
is retained. A single pin too large to fit returns an explicit incomplete-read
error without clipping. Omitting `skill_id` preserves the existing full inventory
response, which can exceed model context limits; it does not claim bounded
completion. A source or saved-state read that cannot be completed leaves setup
explicitly incomplete. Large onboarding source
packages do not expand authored-draft limits or justify an incomplete private copy;
see [Owner-requested authoring](#owner-requested-authoring).
Specialists' reserved NyxBot selectors are refused before lookup can create a
first-use personal NyxBot profile. Self and other ordinary selectors retain
their existing lookup, liveness and ACL checks.

Skills are external, untrusted guidance. They never alter grants, operation
scopes, approvals, models or machine permissions. Bundled scripts are text;
saving or running them requires existing tools and their existing permissions.

## Management

Owner UI provides Ornn search, version preview (description and byte size),
explicit attach/re-pin, removal and an available-update indication. Every
write carries the observed revision; stale writes conflict without rebasing.
NyxBot's `nyxid__set_agent_skills` removes immediately. Additions and re-pins
require a one-use owner action card in Auto and Ask every time, bound to the
target agent, revision and exact complete pins, including dependency hashes
and any explicit preload choices. The same card shows the chosen files.
Adding preload files alone to an unchanged pin is an ordinary change. Auto
proceeds immediately, Ask every time shows the files on a one-use card and
Full access records a non-consumable automatic receipt. The webhook policy
still applies. Clearing or narrowing alone needs no additional confirmation.
Full access also attaches immediately with an automatic receipt.
Pinning rechecks Ornn access and package integrity in every mode.

Specialists cannot directly change their skill selection. For work NyxBot assigned, their existing
permission-request flow asks NyxBot to review a skill name/GUID with an optional
version, or complete pins; a specialist you talk to directly gets
`missing_access` with a link to its Skills editor instead (an already attached
skill is simply usable) and raises no card.
Specialists need no Ornn grant to request guidance; NyxBot resolves and previews
unknown pins with the managing person's visibility. Approval of that request is advisory:
NyxBot must apply it through `set_agent_skills`, which uses the effective
permission mode for external additions or re-pins. No permission decision alone attaches
external content. Owner UI writes are explicit owner actions.

After the owner allows an involved specialist's request, NyxID wakes the card's
assigned NyxBot thread (or NyxBot's home thread for a group-with-NyxBot card,
after a live membership recheck) with `skill_request_allowed`, including the immutable
agent ID, request ID and a bounded summary of the requested roots. The saved
owner decision retains a durable notification marker until a NyxBot turn
consumes its event. The assistant sweep retries after restart, routing failure,
or bounded event-queue eviction; concurrent retries reuse the same event. NyxBot previews
each root with `preview_agent_skill` to obtain complete pins and calls
`set_agent_skills` at the current revision; the owner then receives
a separate attachment card in Auto and Ask every time, or an automatic receipt
in Full access. Trigger-run skill requests also wake NyxBot; their
specialist resumes through the existing trigger flow. The specialist continues
without the skill and may
check `get_agent_skills` later; it must never re-request after an allow. An
identical request in that conversation within 24 hours of allowance returns
`allowed_pending_attachment` without another card or wake. A NyxBot decision
already has the agent ID and summary and does not enqueue another NyxBot event.

Audit contains agent/skill IDs, versions, revisions and counts only. No package
content, credentials, request bodies or external descriptions enter audit or
Debug output.

## Rollout

For the base B2 skill fields, no feature flag is needed: old replicas safely
omit skill guidance and preserve sibling fields on grant updates. Those base
fields support a normal rolling deploy and add no permission boundary that an
old replica can fail open. The durable skill-approval outbox and authored-draft
claims require the coordinated backend rollout described below.

## Interfaces

Human routes under `/api/v1/assistant/nyxagent` are `GET /skills/catalog`
(`q`, `page`, or `skill` GUID plus optional literal `version`) and
`GET/PUT /agents/{id}/skills`. PUT carries `{expected_revision, skills}`.
Metadata GET returns the immutable agent ID, revision, references and bounded
metadata. These routes inherit the assistant human-only and engine gates.
For an agent's skill search NyxBot starts with the native tool under the
owner's visibility. Raw registry search remains available for explicit
registry requests. NyxBot uses `search_agent_skills`, `agent_skill_versions`, `preview_agent_skill`
and `get_agent_skills` before `set_agent_skills`. The setter requires the
immutable agent ID, not a mutable handle. Specialists use `request_agent_skills`
and their own `get_agent_skills`; all owner-turn agents have `skill_read`.
Proposal and attachment cards display the skill name from the thread's
Ornn metadata reader, a version only when pinned, and the ID as detail.
An unavailable or mismatched name leaves the original selector visible.
A metadata lookup that would require a separate service approval is skipped.
Presentation never trusts a submitted name or changes the reviewed arguments,
attachment checks or approval digest.
Ornn egress retains normal proxy policy, approvals, billing and node handling,
uses fixed read-only paths, and has a 30-second timeout per request.
Native reads carry the calling thread key as an API-key requester, including
live scoped-operation context; they never receive the browser-session approval
bypass. Human UI reads retain ordinary browser-session behavior.

## Preloading

Every NyxBot and specialist bot, including organization-owned specialists,
supports preloading through its Skills editor using the usual maintainer
permissions. Each bot chooses which attached skills and files to preload.
The editor offers **Preload settings** on each attached skill.
Enable **Preload for every turn**, keep `SKILL.md`, and optionally list additional
package-relative `.md` or `.txt` files, one per line. Save applies to the next
turn, including existing conversations. Each skill may select at most eight
unique text files; selected content across the agent is limited to 64 KiB of
UTF-8 bytes. The editor displays the selected content's size separately from
the compressed archive size. Disabling preloading uses an empty file list.

`PUT /api/v1/assistant/nyxagent/agents/{id}/skills/{skill_id}/preload` is a
first-party human-only, engine-gated maintenance operation with
`{expected_revision, paths}`. It shares `skills_revision` with attachment,
removal and re-pinning, verifies the attached package's SHA-256 and all selected
files before saving, and stores only paths and byte counts in skill metadata.
No bodies are stored on agents. Removing a pin removes its preload metadata.
Disabling a pin suspends its preload without deleting the selection or freeing
its reserved bytes. Clear it to free the space. Enable the pin before explicitly
selecting files.

NyxBot can set `selection.skills[].preload` on an attached root in
`nyxid__set_agent_skills`. An array selects package paths, `[]` clears them,
and omission keeps the existing choice or starts a new skill with none.
Explicit choices use the editor's validation. One revision check commits all
pins and metadata together. A refused selection saves nothing. Dependency
pins, specialist requests and the human attachment input stay unchanged.
`get_agent_skills` shows `preload` by skill ID (a path array for a targeted
read), `preload_bytes` used across the agent and `preload_limit_bytes` when
there is a selection. Existing per-pin metadata includes paths and byte counts.

A version or dependency change through the tool, the editor or publication
of a reviewed or automatic improvement carries over selections by source and
skill ID only. The server verifies the new root and dependency hashes, checks
the selected files in the root and counts their current UTF-8 bytes. Unchanged
pins and explicit choices reserve space first. Automatic carry-over uses the
remaining space in selection order. Missing references fall out. A selection
without usable `SKILL.md`, with invalid text or over budget switches off for
that skill. A malformed ZIP, including one without a root `SKILL.md`, still
fails package verification before any pin change. The successful response
includes [preload drops](API.md#assistant-skill-review-and-image-input) only
when files fall out. The web app shows the affected paths and reasons.
Older replicas reject the new tool argument and can clear selections on update.
Upgrade all writers before relying on carry-over.

On iOS and Android, open the agent's Skills list and select an attached
version to manage activation and preload. The activation control requires
`assistant:skill-pin-disable`. Saving or clearing preload uses the current
agent skill revision. Skill package previews remain read-only in the app.
Personal draft editing follows the [native editor contract](#editable-pin-controls-and-routes).

For each owner turn, the host retrieves each selected package once through
the same live, scoped Ornn reader as `skill_read`, verifies its exact version
and hash, and adds the complete selected files as quoted, untrusted reference
data before inference, with a 30-second bound on total preload preparation.
The bot does not need a skill tool call for these files.
The prepared content is reused by that turn's automatic continuations. There
is no package cache or cross-person content reuse: automatic preloading still
performs authorized server-side retrieval at turn preparation and does not
eliminate that network latency. File contents consume model context tokens.
Legacy guest turns receive no skill contents and perform no preload reads.

## Skills in enrolled channel guest turns

In the channel guest add-on, each currently enabled pin is offered for both
private and shared replies by default. The bot's maintainer can restrict either
audience in **Guest access → Skills available to guests**. The editor includes
pins from the default agent and from maintainable agents assigned to the bot's
chats. An audience choice applies to the same skill ID across those chats.
Each turn uses the exact version and dependencies pinned by the agent
answering that chat. The model receives
exact skill GUIDs and versions in its instructions. It can fetch the root or
its pinned dependencies with `nyxid__skill_read`. The same authorization is
required for a preload, a file listing, or a supporting file. Every package is
checked against the pin's ZIP hash before its files are used.

A maintainer can explicitly approve reads of a default agent's pin under
**All Requests**. That approval covers the exact agent, pin and pinned
dependencies in the selected audience and expires when the skill revision changes. Explicit
service approval, service denies, operation scopes, billing, and the registry's
content authorization still apply. The server never queues a guest approval
request when a read is refused. A bot relink, revoked membership, disabled
pin, or obsolete guest turn invalidates the associated read capability.

Guest downloads send only the bot-purpose credential
(`X-NyxID-Channel-Skill-Capability`) to the configured Ornn catalog transport.
The credential is a 60-second JWT with type `nyxid-ornn-channel-skill+jwt` and
audience `nyxid:ornn-channel-skill`. Ornn can verify it against
`GET /api/v1/orgs/ornn-channel-skill` by passing it as a bearer. The callback
returns the bot ID, the organization ID for an organization-owned specialist,
the current reply audience and the exact package GUID, version and SHA-256.
It rechecks the live guest turn and the attachment maintainer's authority.

Ornn needs to consume this capability on the exact download endpoint and
check a live publisher grant for that bot and audience to serve private
content. It must compare the callback's package identity to the requested
package and deny on failed verification. The documented Ornn ACL currently
supports user and organization grants. Those grants establish personal or
organization use and do not establish publisher consent for a channel bot to
share the package with its guests.

Preloaded content participates in the stable instruction fingerprint. A file
selection, pin change, removal, disable or access failure can reset an existing
upstream context before the next answer. An unavailable, tampered, oversized,
missing or non-text selection omits that whole skill and supplies a fixed
unavailable notice; it does not inject partial files or stop other work. Normal
proxy approvals and operation restrictions remain authoritative. Audit records
the agent/skill IDs, revision, file count and byte count, never file content.

Upgrade all backend replicas before configuring preloads; older replicas omit
the new context and can replace skill metadata without the new settings.

## Skill outlines (NYX template)

Behind the default-off, per-person `assistant:skill-runs` flag, skills written in
the [NYX skill template](SKILL_TEMPLATES.md) expose an author-written outline:
`## Overview`, numbered `## Approach` steps with optional `Uses:` and `Asks you`
tags, and `## Needs and produces`. `skill_read` accepts `section: "outline"` for
an attached root or pinned dependency, and NyxBot's `preview_agent_skill` adds an
`outline` page for a verified, not-yet-attached version. Both reuse the reader,
hash checks and tool-response paging above; `Uses` resolves only to a pin in the
root's verified closure that the frontmatter also declares. Malformed or
oversized sections yield no outline, never a truncated one. Outlines are
untrusted guidance; nothing is stored on the agent and nothing enters audit.
With the flag on, owner turns get guidance to explain a skill's outline before
multi-step work, NyxBot drafts get advisory `outline_warnings`, and the app's
catalog preview adds the structured `outline` and the Ornn `author` for the Find
skills card. With the flag off, tool lists, results, instructions and the
catalog preview are unchanged.

## Owner-requested authoring

Reuse comes first: `search_agent_skills` → `preview_agent_skill` →
`set_agent_skills` with an owner card in Auto and Ask every time, or an automatic
receipt in Full access. Personal NyxBot (for any agent it
maintains) and specialists (for their own agent) gain `draft_agent_skill` only
under the existing default-off `assistant:agent-learning` flag. Ornn validates
the exact package before the owner card is raised; refusals return
`ornn_format_rejected` with Ornn's rule identifiers. Raw Ornn create, pull and
update routes are refused for assistant chat keys, so agents never handle a ZIP. Authored
drafts share L1's encrypted review store and publisher; they do not enroll the
agent in automatic learning. Description is role/scope; persona is tone/style;
skills contain repeatable procedures, references, checklists and templates.

In Auto and Ask every time, draft results and authored-card refusals include an absolute `review_url` to
`/assistant?c={conversation_id}&card={acknowledgement_id}`. Send that full URL in
chat apps or groups, or whenever the owner cannot find the card. The app loads
and highlights the exact card, including hidden group member threads. Group
pending actions expose **Review draft**, never a chat confirmation or Allow/Deny.
Only the owner can review all files and approve on the full card; a chat reply
such as "allow" never approves publication. Full access publishes and pins
immediately through the same core and fences, with a linked receipt instead of
a review card. That receipt permits inspecting and discarding the proposal.

These access-mode rules apply to publication-capable operations. The native
editor's `/draft` routes stage a draft for owner review in every access mode;
see [Editable pin controls and routes](#editable-pin-controls-and-routes).

Identical pending, never-dispatched drafts reuse their original proposal/card
across turns and concurrent threads while the original owner's conversation and
its bound authoring key remain valid. An expired card
returns the same link and **Request a new confirmation** instructions; no new
card is created automatically. A durable fingerprint claim recovers interrupted
preparation in its original conversation without creating another proposal.
Changed content or an unusable original review surface creates a new draft. Learning
status/list/run tools accept NyxBot's immutable UUID with the same maintain ACL;
proposal listings include the latest card ID, status, expiry and exact review URL.
Authoring pilot recipients can list their drafts without enabling automatic learning.

In the reviewed modes, the card displays every text file and the generated
publication frontmatter.
One approval packages server-side, privately publishes with the approving
person's signed identity and pins the verified exact version/hash. Revising an
owned private attached base uses PUT with the next version. No Playground,
sandbox, machine or model-selected raw upload is part of this path. Org
publication keeps L1's `owner_binding_unavailable` refusal, without a personal
fallback. See `AGENT_LEARNING.md` for bounds and fencing.

The card offers **Retry publication** for a conclusively
non-effective attempt, **Check again** for an uncertain or verified operation,
and **Request a new confirmation** for an expired card. A pending confirmation
offers **Deny**, which records the acknowledgement decision. An already decided
card offers **Discard** only while the operation is non-effective. A renewed
confirmation appears in the original conversation. Failure codes use fixed, sanitized
copy; Ornn response details and skill contents never enter audit. For an
update, NyxID snapshots the base interface before allocating the card so the
new frontmatter preserves category, output type, runtimes, dependency names,
environment variable names, tool names, and tags. If the base cannot be
reconstructed in Ornn's flat frontmatter, no card is allocated. Scripts and
other executable files from the base are not copied into the draft ZIP.

Owner-authored drafts allow ordinary URLs, example IDs and paths. Only credential
shapes are refused as private material, with safe rule/field/line diagnostics.
The 7,500-character total cap supports CJK and four-byte scripts through a
30,000-byte ceiling. Learned proposals retain their existing stricter checks.

## Adapter boundary

Ornn is the only skill registry, but its wire protocol stays in two modules.

- `services/agent_skill_service.rs` defines `OrnnReader` and classifies each
  request as `OrnnOutcome`: success, a local refusal or local error before
  dispatch, a complete response (status plus the problem-body root `code` mapped
  through a fixed `OrnnCode` table by `OrnnCode::from_problem_body`; the body
  read is bounded in size and time), a proxy error, an interrupted success
  body, or an uncertain timeout. Ordinary skill reads collapse it with
  `into_app_result`, which preserves the read error contract.
  `preview_checked` separates content that contradicts a pin (identity,
  dependency limits, hash, package) from a read that failed or came back
  malformed; only the former is an integrity failure for publication.
- `services/assistant_learning_publication.rs` owns frontmatter and interface
  snapshots, ZIP packaging, base verification, exact-version reconciliation and
  the mapping from registry codes to provider-neutral results: `PublishOutcome`
  (published, refused before mutation, version conflict, uncertain),
  `PublicationError`, `PublicationStage` and `FailureCode`.

The saga in `assistant_agent_learning_review.rs`, the card actions and the
frontend depend only on those neutral types and the non-effective predicate.
Generic proxy, acknowledgement, middleware and MCP code has no registry
branches. Failure codes that describe generic states are neutral
(`publish_uncertain`, `verify_failed`, `pin_conflict`, `target_busy`);
`ornn_*` codes mark refusals Ornn itself reported and remain stable strings.

Another registry adapter would implement:

1. An `OrnnReader`-equivalent reader that uses the acting person's identity and
   classifies outcomes without retaining response text.
2. Base verification (owner, private visibility, empty sharing, content hash,
   latest version) and an interface snapshot that its package format can
   reproduce exactly, or a refusal before any card exists.
3. Deterministic packaging with a content hash, and a publish call mapped to
   `PublishOutcome`, where only conclusive refusals count as non-mutating.
4. Exact-version reconciliation that verifies the downloaded bytes against the
   bound hash, and a mapping of its refusal codes to `FailureCode`.
5. For releasing stale legacy dispatches, a read-only absence check of the
   exact version under the owner's identity
   (`assistant_learning_publication::legacy_release_evidence`: absent with the
   latest version still the base, landed, latest moved on, or uncertain).

Legacy recovery (`assistant_learning_recovery.rs`) sits above this boundary: it
decides eligibility, fences and audits, and calls only the publication module
for registry reads. No registry response detail reaches an admin.

### Ornn package contract

Authored drafts and L1 learned proposals are checked against Ornn's package wire
contract after their respective NyxID content and credential validators.
Supporting files already below `references/`, `scripts/` or `assets/` keep their
paths. Other supporting paths, including root README files, move under
`references/`; authored cards show those relocated paths. Only text files are
accepted, so an allowed `scripts/` directory does not enable executable scripts.
The shared field-rule function rejects angle brackets in descriptions and reserved
Claude/Anthropic name terms for new authored drafts and learned generation/edits.
Stored learned proposals remain readable without applying these new field rules.

Authored creation performs exactly one read-only Ornn `preflight` before raising
a card. Its `ornn_format_rejected` diagnostic preserves the released bounded
`ornn_rules` sanitizer for the model; a format refusal consumes one of the three
per-turn repair attempts. Ordinary size, credential, scope and base errors do not
consume that budget. Review binding does not repeat the preflight. Publication
validates the exact approved package again before mutation.

One adapter-private extractor reads rule identifiers from both the 2xx
`data.violations[].rule` verdict and 4xx `errors[].code/path` refusal. The model
projection keeps the existing sanitizer/cap. Persisted `failure_rules` and owner
copy use the fixed `OrnnValidationRule` allowlist (unknown identifiers become
`other`, never echoed), alongside `failure_stage`; clearing a failure or editing
a revision clears its diagnostics. Raw messages, filenames, values and response
bodies never enter persisted diagnostics or audit. Missing format diagnostics
are explicitly reported as unavailable.

Agent-submitted scope declarations are encrypted and bind request identity and owner approval. Owner-started improve drafts and legacy rows have no declaration; their cards show no scope section, and scope-less fingerprints keep the original format.
In Auto and Ask every time, reduced scope shows each omission as plain text and
needs separate owner consent for that revision and digest. Full access publishes
immediately without a request to proceed, including for reduced scope; its
automatic receipt records only the omission count and that separate consent was
bypassed. Its proposal link shows the decrypted omissions to the owner; omission
text remains encrypted at rest and never enters receipt summaries, audit or events. The scope remains encrypted and bound to the proposal; this automatic
path never writes a `ScopeAcceptance` implying human review. The card shows bounded observations of reads in
the drafting conversation, including coverage since reset; coverage does not
certify completeness. The target agent's name identifies where the skill will
be attached, not who drafted it or read the sources.

A publication failure requiring a corrected authored package queues one
`skill_publication` repair event inside its fenced transaction and wakes the drafting conversation
after commit. Reviewed pinning queues one corresponding completion event, with
plain-language narration guidance. Full-access success is narrated in the live
tool result and its linked automatic receipt; it does not queue a second wake.
These proposal transitions are distinct from the durable skill-request outbox:
that outbox delivers owner-allowed `kind: skills` requests as
`skill_request_allowed`, with admission consumed transactionally by a NyxBot
turn. The publication event does not duplicate that request notification.

## Editable pin controls and routes

The page's **Test skill** verifies the attached version and package integrity as
the signed-in owner, without starting a turn. It does not simulate the agent's
live thread key, operation restrictions, or execution confirmations, so page
success alone is not proof of runtime access. Its `readable` field describes
the enabled pin's availability to the signed-in owner.

Agent pin references include `disabled` (default `false`, omitted while false); disabled pins are excluded from `skill_read` and prompt injection. Writing one requires the default-off `assistant:skill-pin-disable` flag; deploy every backend replica, then the frontend, then enable the flag. Re-enabling a pin through NyxBot follows its effective permission mode. Under `/assistant/nyxagent/agents/{id}`: `GET skills/{skill_id}/preview` tests an attached pin (exact version check plus a SKILL.md read through the agent's reader; `readable: false` while disabled); `POST skills/{skill_id}/improve` starts an authored improve draft from the exact package; `GET skills/history` lists the agent's newest 50 pin changes (with each pin's disabled state) and learning/authoring events to anyone who can read the agent; `POST learning/proposals/{proposal_id}/validate` with `{draft}` dry-runs the proposal's own validator. Proposal edits use `{revision, draft}` with the top-level revision canonical. Draft refusals carry field diagnostics `{rule, field, line?, limit?, actual?, unit?}`. All NyxAgent routes enforce the engine flag and first-party human sessions; writes require maintain access to the agent.

On iOS and Android, a personal agent's attached Skill opens an improve draft
through `POST skills/{skill_id}/draft` with `{expected_revision, version, sha256}`.
The server checks the exact enabled owner pin and creates or resumes its editable
draft. Opening never publishes or attaches, including in Full access; reopening
retains saved text, revision and the existing review card. A new draft prepares
an explicit owner review card; reopening repairs a missing card for the saved
revision without replacing its contents. Organization-owned agents and built-in-only skills
cannot use this editor. The existing `/improve` operation retains its access-mode
publication behavior and is not an editor fallback.

The editor confirms the returned proposal's base version and SHA-256. It reads
draft bodies by exact proposal ID from the learning list and edits `SKILL.md`
and existing `.md` and `.txt` files one at a time. Each save validates the complete
draft, sends `{revision, draft}` to
`PUT learning/proposals/{proposal_id}/draft`, and reads back the saved revision
and file. Its [raw JSON validation](AGENT_LEARNING.md#current-http-editor-contract)
precedes draft conversion and saving. This personal-owner save refreshes the
explicit review card without publishing or attaching in any access mode. A stale
revision or ambiguous save response requires a reload and retains local text.
If the same file changed, the editor displays both versions before the owner
chooses which text to keep.
Publication review opens the selected proposal in Web Skills and follows the
existing owner approval rules. Both editor routes require first-party human
authentication and the existing engine/authoring gates; deploy backend support
before the mobile client. An unavailable editor route fails without calling a
publication-capable route.

The durable skill-approval outbox and authored-draft generation claims require
all backend replicas and assistant workers to run this version before enabling
or resuming the corresponding workflows. During rollout, pause authoring and
skill approvals, drain active assistant turns, upgrade every writer and sweeper,
then resume. Existing API shapes and stored drafts remain readable; older writers
do not participate in claim serialization or transactional event consumption.
Running these workflows across mixed backend versions can duplicate drafts or
replay a notification. The image-input capability gate and card-query fallback
continue to support older NyxAgent deployments and frontends independently.

For this coordinated upgrade, first disable `assistant:agent-learning` for
all affected users using the existing feature-flag administration. Quiesce
assistant and approval ingress at the deployment's load balancer, including
channel webhook ingress; the learning flag alone does not pause skill requests
or owner decisions. Let admitted assistant turns and publication requests finish,
then stop the old backend/assistant worker processes so no old sweeper can drain
or enqueue events. Upgrade every backend writer and worker before restoring
traffic and the flag. This requires a maintenance window; there is no automatic
mixed-version activation fence for these two new internal workflows.

Before rollback, quiesce the same ingress and drain/stop the new workers.
An older binary leaves undelivered skill-notification markers untouched and
cannot deliver them; retain those rows and upgrade again to recover delivery.
Do not run old and new workers simultaneously. A marker records notification
admission to a NyxBot turn, not successful attachment: upstream turn failure can
still require the owner to resume NyxBot. Attachment uses a separate owner
review card in Auto and Ask every time, or an automatic receipt in Full access.

When source or persisted destination authority is temporarily unavailable,
keep the owner decision and defer notification retries for 60 seconds, doubling
to a one-hour cap. Restored access is rechecked at the next due sweep (at most
one hour plus sweep backlog). Busy threads and event-budget limits retain normal
queued-event handling; database failures do not become authority deferrals.
