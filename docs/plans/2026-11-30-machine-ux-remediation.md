# Machine UX Audit & Prioritized Remediation Convergence List

- **Date:** 2026-11-30
- **Scope:** Machine assignment, capability editing, saved logins, W9.4 separation (`selection_required` / `separated` / `shared_legacy`) and owner-card approval, save/discard/refresh/error lifecycles, mobile hierarchy, settings navigation, localization, and specialist filtering.
- **Ownership:** AGY Neon `gemini-4-neon-xhigh` produced the independent source audit. The primary implemented and personally verified the corrections.
- **Final review:** Neon approved its source correction rounds. A subsequent independent Opus 5.5 review approved the additional corrections and final documentation; its independent tests and browser probes are recorded below. The primary implemented the fixes and owns the final integration/build/browser checks.
- **Verification method:** Neon independently inspected source, backend contracts, catalogs and regression coverage. The primary performed automated and visual checks.


## Final disposition and validation

All MUX-01–17 items and the seven follow-up observations are closed. The original
finding details below preserve the audit rationale; this record describes the
implemented result.

| Item | Completed result | Main verification |
| --- | --- | --- |
| MUX-01 | Parse/cache authoritative PUT options and reset to the accepted revision; preserve specific errors. The initially proposed rapid-click race was not reproduced because `onSettled` already awaits refetch. Response handling additionally covers refresh failure without guessing a revision. | Hook response/cache and consecutive-save regression. |
| MUX-02 | Nested error, refresh and explicit reload remain reachable without losing edits. | Unit and 390/1280 Chromium refresh-failure/revision cases. |
| MUX-03 | Inherited/none/explicit login scope; specialist subset, NyxBot inventory and org exclusion; browser reset/sign-out disclosure; revoked IDs removable with browser off. | UI, wire payload, review labels and localized Chromium saves. |
| MUX-04 | Parse owner-card identifiers and link to the card; specialist settings points to the actual agent/machine editor. Feedback expires with its revision. | Hook schema, stale-feedback and browser handoff cases. |
| MUX-05 | Assignment, mode, enabled tools and pending state; exact machine deep-link; hosted preselection; truthful loading/error/missing states. | Drawer/hosted UI and browser deep-link checks. |
| MUX-06 | Unsaved and blocked-change summaries identify the machine and explain recovery. | Coordinated-form blocked-draft/recovery regression. |
| MUX-07 | Hosted context flag parity; healthy legacy downgrade is an explicit, fully warned advanced disclosure using flat grouped rows. | Hosted flag-off and legacy-consent tests. |
| MUX-08 | One eligibility helper across setup/create/settings; excludes shared, destroyed, non-maintainable and incompatible owners. | Existing picker/creation/maintenance suites. |
| MUX-09 | Only the requested inventory query runs; Retry stays outside disabled controls; loading/failure/missing labels differ. | Picker query, read-only retry and retained-selection tests. |
| MUX-10 | Login origins, username hints, sign-in confirmation and setup/management links; effective-browser and per-machine guidance; restricted empty states avoid misleading account setup. | Picker metadata and browser review tests. |
| MUX-11 | Browser prerequisites, cascade disclosure and setup/create parity; blocked forms show workspace selection guidance. | Capability and setup dependency regressions. |
| MUX-12 | Real disabled desktop button; URL-backed machine settings; pristine polling sync, dirty retention, acknowledgement reset and nearby errors; agent retry/empty states. | Machines/settings/setup suites, including partial-save retry. |
| MUX-13 | Fixed controls, warnings, states, review/search metadata and interpolated labels translated in en/zh-CN/zh-TW; user names and diagnostics preserved. | i18n guard, Chinese UI tests and runtime Chinese flows. |
| MUX-14 | Cache-only readable machine names and maintenance explanation; no maintainer endpoint read by org non-maintainers. | Read-only endpoint-boundary regression. |
| MUX-15 | Read-only note scrolls with the tab body; expanded avatar 44px, compact 32px. | Drawer assertion and browser avatar bounds. |
| MUX-16 | Identity/live connection row separate from metadata badges. | Card hierarchy and disconnected-button regression; visual review. |
| MUX-17 | One visible hosted sheet header; one close control; overflow affordance and selected-tab reveal. | Hosted detail suite and source review. |

The follow-up fixes also compose nested drawer reveals, scope login search
breadcrumbs to the machine, retain allowlist editing with browser off, remove
nested grouped padding, scope pending owner-card notices to revisions, gate empty
flags-off targets and cross-links together, remove duplicate empty guidance, and
finish desktop/accounting/residual-warning translation.

Primary validation on the final product source:

- **515 tests passed across 20 suites** in `/tmp/agent-details-opus-final-unit3.log`.
- **25/25 Chromium scenarios passed** in `/tmp/agent-details-opus-final-browser3.log`;
  English 390/1280 and Chinese 390 flows include exact-machine deep-link, nested
  login search reopen/focus, login scope review/save, owner-card handoff, draft
  retention/recovery, registration, connection, persona persistence and creation
  focus in the expanded sidebar, compact rail and mobile drawer.
- The existing creation/display-name/persona browser case also passed **10/10
  repeat runs** after the handoff correction
  (`/tmp/agent-details-opus-persona-repeat-final.log`).
- Final lint: **0 errors / 58 pre-existing warnings**; typography and i18n guards
  passed (`/tmp/agent-details-opus-final-lint3.log`). No new warning remains.
- Production build and TypeScript passed, including credential-accept,
  mock-footprint and **92 public pages** (`/tmp/agent-details-opus-final-build3.log`).
- The final integration includes revealing a linked tab after
  asynchronous detail loading. The active-tab effect follows both the selection
  and the availability of the loaded machine.
- The CLI wizard was rebuilt and its **216-module** source closure independently
  hashed to `08c2318f580ad4eae89ed9075e4c3fdfa24e7bd04571ef2390c415d91f7c3e84`.
- Current guide captures are committed assets from fictional local fixtures.
  No authenticated production data or writes were used.


---

## 1. Independent Verification of Primary's Current Working-Tree Fixes

| Area | Status in Working Tree | Source & Test Evidence Verified | Residual Gaps (Tracked Below) |
| :--- | :--- | :--- | :--- |
| **1. Header avatar 112 → 44** | **Verified applied** | `frontend/src/components/assistant/nyxbot-agent-details.tsx:330-331` (`size-11` / `pixels={44}` / `size="xl"` expanded; `size-8` / `pixels={32}` / `size="lg"` compact); `frontend/src/components/assistant/nyxbot-agent-avatar.tsx:57-58`. | `ReadOnlyNote` remains pinned inside `<CompactChrome>` `.agent-header-subtitle` on mobile (`MUX-15`). |
| **2. Picker load / error / retry** | **Verified applied** | `frontend/src/components/assistant/machine-grant-picker.tsx:52-57, 77-82, 130` separates loading, error + `Retry` preserving selections, and empty state; `frontend/src/components/assistant/machine-grant-picker.test.tsx:33-48`. | Both `useNodes()` and `useSavedLogins("all")` still mount unconditionally; `Retry` sits inside `<fieldset disabled={disabled}>`; errored unknown IDs still say `(unavailable)` (`MUX-09`, `MUX-10`). |
| **3. Revision-key draft loss** | **Applied with residual bugs** | `frontend/src/components/assistant/machine-capabilities.tsx:77, 183-197, 236` (`key={machine.node_id}`, `baselineRevision`, stale alert + `Discard edits and reload`); `frontend/src/components/machines/remote-machine-agent-access.tsx:290, 293`; tests in `machine-capabilities.test.tsx:218-254` and `remote-machine-agent-access.test.tsx:451-466`. | Self-save staleness race (`MUX-01`), silent `unavailable` lock inside `GroupedDetail` (`MUX-02`), and drawer-wide `Save changes` deadlock (`MUX-06`). |
| **4. Disabled browser prerequisites** | **Verified applied** | `frontend/src/components/assistant/machine-capabilities.tsx:373, 379-387` (` · Off on node`, ` · Enable Secure browser first`, uncheck cascade); `machine-capabilities.test.tsx:256-263`. | Missing uncheck-cascade note in Agent Details, misleading prerequisite copy under `needsSelection`, internal term `"node"`, and missing `computer` → `browser` enforcement/help in `machine-setup.tsx` / `remote-machine-create.tsx` (`MUX-11`). |
| **5. Localization** | **Partially applied** | Newly wrapped controls and review labels verified in `machine-capabilities.test.tsx:266-274`, `nyxbot-agent-details.test.tsx:1877-1892`, and `frontend/src/i18n/locales/app/assistant/zh-CN.json:36-37`. | Multiple remaining untranslated strings, raw constant warnings, CJK-breaking string concatenations, and English-only drawer search keywords across 8 machine/agent files (`MUX-13`). |
| **6. Shared / readonly specialist options** | **Partially applied** | Fixed in `frontend/src/components/shared/machine-settings.tsx:76-80, 318-321` (`machine-settings.test.tsx:206-216`), `remote-machine-agent-access.tsx:58-65`, and readonly guard preserved in `nyxbot-agent-details.tsx:638-644`. | Same filter missed in `machine-setup.tsx:389-399` and `remote-machine-create.tsx:199-205` (`MUX-08`); `ReadOnlyGrants` still shows raw machine UUIDs (`MUX-14`). |
| **Bonus verified: Assignment → access link** | **Applied** | `nyxbot-agent-details.tsx:1378` adds `"Review machine access"` button scrolling to `agent-machine-access`; tested in `nyxbot-agent-details.test.tsx:1894-1905`. | List rows still do not distinguish assigned vs. unassigned machines, enabled capability summary, or pending revocation/quarantine, and machine settings deep-link stops at tab top (`MUX-05`). |

---

## 2. Guardrails (Must Be Preserved Across All Remediations)

1. **Backend `maintained_agent` GET authority:** `GET /assistant/nyxagent/agents/{id}/machines` (`backend/src/handlers/machine_access.rs:47`) enforces `team::maintained_agent`. **Do not broaden readonly reads** or invoke `useMachineAccess` for org non-maintainers or `share_role` users.
2. **Owner-card approval for mode changes:** `PUT /assistant/nyxagent/agents/{agent}/machines/{node}` rejects `mode` (`machine_access.rs:162-167`). Mode transitions (`selection_required` → `separated` / `shared_legacy`, or switching between modes) must continue going strictly through `POST .../context-request` and the owner action card.
3. **Feature flags & ceilings:** Preserve `FEATURE_FLAG.MACHINE_CAPABILITIES`, `FEATURE_FLAG.MACHINE_CONTEXTS`, `protocol_v2`, `can_edit`, and per-node `ceiling` gates. Never silently fall back from `separated` to `shared_legacy`.
4. **Saved login backend invariants:** In `backend/src/services/machine_access_service.rs:983-988, 1024-1037`, `separated` mode requires explicit `saved_login_ids: Some(vec)` (never `null`), specialist selections must be a subset of `agent.saved_login_ids`, org specialists (`agent.user_id != actor`) must keep `[]`, and changing `saved_login_ids` resets the separated browser profile (`generation += 1`, `mark_profile_reset`).
5. **Design System & Forms (`DESIGN.md`, `AGENTS.md`):** Use grouped lists (`GroupedList`, `GroupedRow`, `GroupedDisclosure`, `GroupedDetail`), `useAppForm`, `GroupedFormActions` / `ChangeReview`, semantic tokens, and sorted 3-locale i18n (`en`, `zh-CN`, `zh-TW` + `npm run check:i18n` / `npm run sync:i18n`). Update `docs/chat/05-frontend-ui.md` / `docs/MACHINE_AGENT_ISOLATION.md` in the implementing PR wherever navigation/UI contracts expand.

---

## 3. Prioritized Remediation Convergence List

### P0 — Blocking Journeys, False Conflicts & Silent Capability Lockouts

#### `MUX-01` — Self-save staleness race in `MachineCapabilityForm` & `useSetMachineAccess`
- **Priority:** P0 (Save / Refresh / Error)
- **Status:** `closed — see final disposition`
- **Trigger:** User saves capability edits on a machine, then toggles another capability before the background `invalidateQueries` refetch completes.
- **Source:**
  - `frontend/src/components/assistant/machine-capabilities.tsx:184-197, 216-221` (`MachineCapabilityForm.save`)
  - `frontend/src/hooks/use-machine-access.ts:31-38` (`useSetMachineAccess`)
  - `backend/src/handlers/machine_access.rs:154-184` (`put` returns `Json<Vec<MachineOption>>` with the new `revision`)
- **Problem:** `PUT .../machines/{node}` already returns the updated `MachineOption[]` (with incremented `revision`), yet `useSetMachineAccess` ignores the payload and only triggers an async `invalidateQueries`. Meanwhile `save()` calls `form.reset(selection)` with the **old** `selection.expected_revision`. If the user makes a second edit before the refetch resolves, `dirty` is `true` while `baselineRevision` is still `N`; when the refetch arrives with `N + 1`, `stale && dirty` trips a false `"Machine access changed while you were editing"` conflict lock caused by the user's own save.
- **Precise Fix:**
  1. In `useSetMachineAccess` (`frontend/src/hooks/use-machine-access.ts:31-38`), parse the `PUT` response with `machineAccessSchema.array().parse(...)` and immediately call `client.setQueryData([...nyxBotQueryKeys.agents(owner), id, "machine-access"], updated)` in `onSuccess` (keeping `invalidateQueries` for broader agent caches such as `machine_node_ids`).
  2. In `MachineCapabilityForm.save` (`machine-capabilities.tsx:219`), read the returned array, find the matching `node_id` row `next`, and call `form.reset({ expected_revision: next.revision, capabilities: next.capabilities, saved_login_ids: next.saved_login_ids })`; never guess a revision or use an invalid test-response fallback.
  3. Preserve server error messages (e.g. conflict vs. validation) in `catch` instead of always masking with a generic string, while keeping a safe localized fallback.
- **Acceptance Checks:**
  - Unit test: mock `useSetMachineAccess` returning `[{ ...machine, revision: 4, capabilities: { ...off, files: true } }]`; save `File tools`, immediately click `Shell commands` before any background refetch resolves, then rerender with `revision: 4` — verify no stale-conflict banner appears, `Save capabilities` stays enabled, and the second save submits `expected_revision: 4`.
  - Existing stale-conflict test (`machine-capabilities.test.tsx:218-234`) continues passing when an external revision bump (`3 -> 4`) arrives during a dirty draft.

---

#### `MUX-02` — Silent `unavailable` lockout inside `GroupedDetail` machine capability view
- **Priority:** P0 (Save / Refresh / Error)
- **Status:** `closed — see final disposition`
- **Trigger:** While the user is inside a machine's `GroupedDetail` capability form (`MachineCapabilityPage` open), a background `useMachineAccess` poll/refetch fails (`query.error` becomes truthy).
- **Source:**
  - `frontend/src/components/assistant/machine-capabilities.tsx:63-65, 95-101, 131-141, 167, 222-229`
  - `frontend/src/components/ui/grouped-detail.tsx:78-101` (`GroupedDetail` covers parent `Access` tab content)
- **Problem:** The error alert (`line 64`) and `Refresh machine status` button (`lines 95-101`) live on the parent `MachineCapabilities` list, which is covered and `inert` behind the `GroupedDetail` overlay. Inside `MachineCapabilityForm`, `unavailable={Boolean(query.error)}` silently disables `<fieldset>`, workspace request buttons, and `Save capabilities` with **no visible error message and no Retry/Refresh action**. If the user has unsaved edits, clicking `Back to Access` triggers a discard-changes prompt just to reach the Refresh button.
- **Precise Fix:**
  1. Pass `onRefresh?: () => void` and `refreshing?: boolean` from `MachineCapabilities` (`() => void query.refetch()`, `query.isFetching`) and `AgentAssignment` in `remote-machine-agent-access.tsx` into `MachineCapabilityForm`.
  2. Inside `MachineCapabilityForm`, when `unavailable` is true, render a prominent top `<GroupedList>` alert (matching the `stale && dirty` banner pattern at `line 236`) stating `"Could not refresh machine capabilities. Your edits are kept; refresh machine status before saving."` with an inline `Retry refresh` `<Button type="button" variant="outline" disabled={refreshing} onClick={onRefresh}>` (placed outside `<fieldset disabled={blocked}>`).
- **Acceptance Checks:**
  - Extend `machine-capabilities.test.tsx:243-254`: with `Work Mac` `GroupedDetail` open and `File tools` dirty, set `query.error = new Error("Unavailable")`; assert an inline `role="alert"` and enabled `Retry refresh` button are visible inside the open detail page, clicking `Retry refresh` invokes `query.refetch()` without discarding the `File tools` draft, and `Save capabilities` re-enables once `query.error` clears.

---

#### `MUX-03` — Saved login understanding & silent zero-login trap in `MachineCapabilityForm`
- **Priority:** P0 (Saved Logins / Separated Mode)
- **Status:** `closed — see final disposition`
- **Trigger:** Any `separated` machine assignment (which starts with `saved_login_ids: []`), or any `shared_legacy` assignment approved via `POST .../context-request` (which converts `null` → `Some([])`).
- **Source:**
  - `frontend/src/components/assistant/machine-capabilities.tsx:180-182, 208, 395` (`saved_login_ids` tracked in form state & `GroupedFormActions`, zero UI controls rendered)
  - `backend/src/handlers/machine_access.rs:139, 271` (`saved_login_ids: Some(option.saved_login_ids.unwrap_or_default())`)
  - `backend/src/services/machine_access_service.rs:133, 680-688, 983-988, 1024-1037` (`Some([])` denies all `fill_login`; separated mode requires explicit `Some(vec)`; changing `saved_login_ids` resets separated browser profile)
- **Problem:**
  1. Backend enforces `saved_login_ids: Some([])` as **zero saved logins allowed** on that machine — even when the specialist has agent-level saved logins granted, or when the agent is NyxBot (which has no agent-level `GrantsForm` picker at all).
  2. `MachineCapabilityForm` stores `saved_login_ids` in form state and even configures `describeChanges` for it (`line 395`), yet renders **zero visibility or controls** for it. Users have no way to know whether a machine inherits logins (`null`), allows specific logins (`[...]`), or blocks all logins (`[]`), and **zero way in the UI to allow saved logins on a separated machine** (completely dead-ending NyxBot and specialists on separated workspaces).
  3. On `shared_legacy` mode, `machine_access.rs:271` silently collapses `null` ("inherit") to `Some([])` ("allow none") when requesting context approval via UI; the user is never warned that saved logins were narrowed to zero.
- **Precise Fix:**
  1. Pass `agentKind: "nyxbot" | "specialist"`, `ownerKind?: "personal" | "org"`, and `agentLoginIds?: readonly string[]` into `MachineCapabilities` / `MachineCapabilityForm` (available from `agent` in both `nyxbot-agent-details.tsx` and `remote-machine-agent-access.tsx`).
  2. Add a `<GroupedList title={translateUi("Saved logins on this machine")}>` section inside `MachineCapabilityForm` (only for personal agents; for `ownerKind === "org"`, render a concise read-only status row explaining that organization agents cannot use personal saved logins):
     - **Status summary row:** Clearly state effective scope:
       - `saved_login_ids === null` (only valid in `shared_legacy`): `"All agent saved logins (inherited)"` (for NyxBot: `"All account saved logins (inherited)"`).
       - `saved_login_ids.length === 0`: `"None allowed on this machine"`.
       - `saved_login_ids.length > 0`: `"{{count}} allowed on this machine"`.
     - **Mode-aware selector** (gated by `blocked` and enabled when `caps.browser` is on, with a clear note if `Secure browser` is off: `"Saved logins require Secure browser."`):
       - In `shared_legacy`, offer an explicit toggle/choice between `"Use agent’s saved logins"` (`null`) and `"Limit to specific logins"` (`string[]`), so users can also recover from accidental `[]`.
       - In `separated`, `null` is backend-forbidden (`machine_access_service.rs:1024-1026`), so present explicit per-login checkboxes populated from `useSavedLogins("all")` filtered to: all personal saved logins for NyxBot (`agentKind === "nyxbot"`), or the intersection with `agentLoginIds` for specialists (`machine_access_service.rs:985`), plus any currently stored unknown IDs shown as `{{id}} (unavailable)` so they can be unchecked.
       - For specialists with zero agent-level logins granted (`!agentLoginIds?.length`), show an inline hint (`"Grant saved logins to this specialist in Saved logins above before allowing them on this machine."`) and link to `/assistant/machines?tab=logins` when account logins are empty.
     - **Footer disclosures:**
       - Explicitly note: `"Saved logins fill only in Secure browser (never Developer browser)."`
       - Explicitly note when `machine.mode === "separated"` or `saved_login_ids` is dirty: `"Changing saved logins on a separated machine resets its browser profile and signs out existing browser sessions."` (matches `machine_access_service.rs:1027-1037`).
     - **ChangeReview formatting (`line 395`):** Resolve login IDs to human labels (`login.label`, falling back to ID) and display `null` as `"Inherited"` and `[]` as `"None"` instead of raw UUIDs or empty strings.
  3. **Backend disposition:** Retain the existing server-side context-request snapshot contract, including inherited (`null`) to explicit-empty conversion. The UI explains this before submission and makes the machine-local allowlist editable after approval. No backend permissions or owner-card policy changed.
- **Acceptance Checks:**
  - Unit tests in `machine-capabilities.test.tsx`:
    - `separated` + `saved_login_ids: []` clearly displays `"None allowed on this machine"`, lists eligible personal logins (NyxBot: all personal logins; specialist: subset of `agentLoginIds`), checks one login, shows localized login label in `Review changes`, and submits `saved_login_ids: [loginId]`.
    - `shared_legacy` + `saved_login_ids: null` displays inherited state without mutating `saved_login_ids` on capability-only saves (existing test at `line 78` continues passing).
    - Org specialist hides personal login picker and explains org agents do not use personal saved logins.

---

#### `MUX-04` — Dead-end owner-card approval handoff & broken `"Open specialist settings"` link
- **Priority:** P0 (New vs. Legacy Mode / Settings Navigation)
- **Status:** `closed — see final disposition`
- **Trigger:**
  - (a) User clicks `"Separate workspace and browser for this agent"` or `"Request shared legacy owner approval"` in `MachineCapabilityForm`.
  - (b) User clicks `"Open specialist settings"` in `RemoteMachineDetail` (`Overview` → `Using this machine`).
- **Source:**
  - `frontend/src/components/assistant/machine-capabilities.tsx:175, 202-211, 271-273` (`contextMutation.mutateAsync` return value discarded)
  - `frontend/src/hooks/use-machine-access.ts:40-51` (`useRequestMachineContext` returns untyped JSON)
  - `backend/src/handlers/machine_access.rs:192-198, 305-310` (`ContextRequestResponse { status, acknowledgement_id, conversation_id, message }`)
  - `frontend/src/lib/assistant/search.ts:36-47` (`AssistantSearch` supports `c` and `card`)
  - `frontend/src/components/machines/remote-machine-detail.tsx:591-598` (`to="/assistant/automations" search={{ agent: machine.specialist_id }}`)
- **Problem:**
  1. `POST .../context-request` returns `{ acknowledgement_id, conversation_id }`, but the frontend discards them and shows static text `"Owner approval requested in the NyxBot Assistant thread."` with **no actionable link** to review and approve the card — leaving users stranded in Agent Details or Remote Machine Details.
  2. In `RemoteMachineDetail`, `"Open specialist settings"` navigates to `/assistant/automations?agent=...` (the **Automations** page!) instead of the specialist's Agent Details Access sheet.
- **Precise Fix:**
  1. Define a Zod schema `machineContextRequestResponseSchema` in `frontend/src/schemas/machine-access.ts` (`status`, `acknowledgement_id`, `conversation_id`, `message`) and parse it in `useRequestMachineContext` (`use-machine-access.ts:40-51`).
  2. Store `{ conversationId, acknowledgementId }` in `MachineCapabilityForm` state (`contextRequest`), and render an inline action link/row right below the status notice: `<Link to="/assistant" search={{ c: contextRequest.conversationId, card: contextRequest.acknowledgementId }}>{translateUi("Open owner approval card")}</Link>` (using `Link` / `GroupedRow asChild interactive`). Ensure draft guard runs cleanly if leaving an open sheet.
  3. In `remote-machine-detail.tsx:591-598`, fix the link destination from `to="/assistant/automations" search={{ agent: machine.specialist_id }}` to `to="/assistant" search={{ agent: machine.specialist_id, details: "grants" }}` (and include `machine: machineId` once `MUX-05` adds machine deep-linking).
- **Acceptance Checks:**
  - `machine-capabilities.test.tsx`: mock `contextSave` returning `{ status: "pending", acknowledgement_id: "11111111-1111-4111-8111-111111111111", conversation_id: "conv-1", message: "..." }`; clicking separation or legacy request renders a link to `/assistant?c=conv-1&card=11111111-1111-4111-8111-111111111111`.
  - `remote-machine-detail.test.tsx`: verify `"Open specialist settings"` links to `/assistant?agent=<specialist_id>&details=grants` (not `/assistant/automations`).

---

### P1 — High-Impact Discoverability, Mode Clarity, Save/Error & Navigation

#### `MUX-05` — Assignment → capabilities discoverability, unassigned-machine ambiguity & deep-linking
- **Priority:** P1 (Assignment → Capabilities Discoverability / Settings Navigation)
- **Status:** `closed — see final disposition`
- **Trigger:**
  - (a) Owner opens Specialist `Access` tab in `AgentDetailsSheet` and inspects `Machines` vs. `Machine access`.
  - (b) Owner clicks `"Review {agent} separation"` in self-hosted `MachineSettings`.
  - (c) Owner opens `Access` tab in `RemoteMachineDetail` (`RemoteMachineAgentAccess`).
- **Source:**
  - `frontend/src/components/assistant/machine-capabilities.tsx:75-85, 119-130` (`MachineCapabilityPage` row shows only name + mode)
  - `frontend/src/components/assistant/nyxbot-agent-details.tsx:588-644, 1378` (`MachineGrantPicker` separated from `MachineCapabilities` by 4–5 sections; no `machine` deep-link param)
  - `frontend/src/components/shared/machine-settings.tsx:324-328` (navigates to `/assistant?agent=...&details=grants` without identifying `node.id`)
  - `frontend/src/components/machines/remote-machine-agent-access.tsx:56, 66, 282-305` (no default selection of `machine.specialist_id`; shows `"Capabilities are not yet available from this Node."` even while `query.isPending` or `query.error`)
  - `backend/src/handlers/machine_access.rs:63-65` (returns all active owner machines regardless of specialist `machine_node_ids`)
  - `backend/src/services/machine_access_service.rs:1033` (saving capabilities implicitly adds `node_id` to `agent.machine_node_ids`)
- **Problem:**
  1. For specialists, `GET .../agents/{id}/machines` returns **every** active owner machine, even those **not assigned** in `agent.machines`. `MachineCapabilityPage` rows show only `machine.name` and mode — users cannot tell which machines are assigned vs. unassigned, which tools are currently enabled (e.g., `"All off"` vs. `"Shell · Files"`), or whether revocation/quarantine is pending without opening every machine row. Worse, saving capabilities on an unassigned row silently assigns it (`machine_access_service.rs:1033`).
  2. Clicking `"Review {agent} separation"` in `MachineSettings` opens the top of the `Access` tab (`Approval behavior`, `Services`, `Machines`, `Saved logins`, `Account`, `Service operations`...) far above `Machine access`, forcing manual scrolling and a second click to find the machine they just came from.
  3. In `RemoteMachineAgentAccess` (`lines 288-305`), while `useMachineAccess(agent.id)` is loading (`query.isPending`) or errored (`query.error` with no cached row), the fallback renders `"Capabilities are not yet available from this Node."`, falsely blaming the node instead of showing a loading row or letting `ErrorBanner` stand cleanly. Also, `RemoteMachineDetail` knows `machine.specialist_id` (and assigned agents have `agent.machines?.includes(machineId)`), yet the `Agent` dropdown starts blank and doesn't badge already-assigned agents.
- **Precise Fix:**
  1. Pass `assignedNodeIds?: readonly string[]` (`agent.machines`) and `initialMachineId?: string` into `MachineCapabilities`.
  2. On each `MachineCapabilityPage` disclosure row (`machine-capabilities.tsx:121-130`), render a concise scannable secondary line following `DESIGN.md`:
     - Assignment state for specialists: `"Assigned"` vs `"Not assigned"` (and sort assigned / `needsSelection` machines first, or group `Not assigned` cleanly with a footnote that saving capabilities assigns the machine).
     - Mode badge/label (`"Needs owner selection"` in `text-warning`, `"Separate workspace"`, or `"Shared legacy"`).
     - Enabled capabilities summary (`"All off"` or `"Shell · Files · Browser"`, etc.) + pending badge/cue when `revocation_pending || delivery_pending || quarantine_pending`.
  3. In `nyxbot-agent-details.tsx:1378`, when `dirtyFields.machines` is true, adjust the `"Review machine access"` prompt copy to clarify `"Save machine assignments first, then review workspace separation and capabilities below."` so users aren't confused why newly checked machines aren't saved yet.
  4. Support an optional `machine?: string` search param in `frontend/src/lib/assistant/search.ts` (`details === "grants"`), pass it from `MachineSettings` (`search={{ agent: agent.id, details: "grants", machine: node.id }}`) and `RemoteMachineDetail`, and auto-reveal `machine-detail-${machineId}` in `MachineCapabilities` when present.
  5. In `remote-machine-agent-access.tsx:288-305`, distinguish `query.isPending` (`<GroupedRow role="status" title={translateUi("Loading capabilities…")} />`), `query.error && !assignment` (omit the misleading `"Capabilities are not yet available from this Node."` row since `ErrorBanner` is already shown), and genuine missing node record (`!query.isPending && !query.error && !assignment`). In the `Agent` selector (`lines 115-119`), append a concise `" · Assigned"` indicator for agents where `agent.kind === "nyxbot" || agent.machines?.includes(machineId)` and pass optional `initialAgentId={machine.specialist_id}` from `RemoteMachineDetail` so the assigned specialist is preselected when present.
- **Acceptance Checks:**
  - `machine-capabilities.test.tsx`: row displays assignment status, mode, enabled capability summary (`All off` vs `Shell · Files`), and pending revocation indicator; passing `initialMachineId` opens the matching machine `GroupedDetail`.
  - `machine-settings.test.tsx`: `"Review Coder separation"` href includes `&machine=node`.
  - `remote-machine-agent-access.test.tsx`: when `useMachineAccess` is pending, shows `"Loading capabilities…"` instead of `"Capabilities are not yet available from this Node."`; when errored with no cached row, renders `ErrorBanner` with `Retry` and hides the false unavailable-node row.

---

#### `MUX-06` — Drawer-wide `Save changes` deadlock when one machine form is stale or unavailable
- **Priority:** P1 (Save / Discard / Refresh / Error)
- **Status:** `closed — see final disposition`
- **Trigger:** User edits `Profile` (or `Approval behavior` / `Grants`) AND also has a dirty `MachineCapabilityForm` that becomes `stale` (external revision bump) or `unavailable` (refresh error).
- **Source:**
  - `frontend/src/components/ui/grouped-form.tsx:90, 132` (`disabled={busy || !dirty.length || dirty.some((entry) => entry.disabled)}`)
  - `frontend/src/components/assistant/machine-capabilities.tsx:396-403` (`label={translateUi("machine access")}`, `disabled={blocked}`)
- **Problem:** `GroupedFormBar` disables the single viewport `Save changes` button whenever **any** dirty form has `entry.disabled === true`, without explaining why `Save changes` is disabled or which form is blocking it. Even if the user navigates back to `Overview` or `Access`, `Save changes` is inexplicably disabled, and `Unsaved: profile, machine access` does not name which machine is stale/blocked.
- **Precise Fix:**
  1. Use a machine-specific form label in `MachineCapabilityForm`: `label={translateUi("{{name}} capabilities", { name: machine.name })}` (instead of generic `"machine access"`), so both `Unsaved:` and `Review changes` identify the exact machine.
  2. In `GroupedFormBar` (`grouped-form.tsx:106-135`), when `dirty.some((entry) => entry.disabled)` is true, surface a short inline status note inside `GroupedSaveBar` naming the blocked form(s) (e.g., `"Resolve or discard blocked changes in {{names}} before saving."`) — or allow `MachineCapabilityForm` to isolate its stale/unavailable state cleanly while keeping `Discard` / per-machine `Discard edits and reload` discoverable.
- **Acceptance Checks:**
  - Unit test: dirty `Profile` + dirty stale `Work Mac capabilities` shows `"Work Mac capabilities"` in the unsaved bar and explicitly states that blocked changes in `Work Mac capabilities` must be reloaded or discarded before saving; clicking `Discard edits and reload` on `Work Mac` immediately re-enables `Save changes` for `Profile`.

---

#### `MUX-07` — New vs. legacy mode parity & noise in `HostedCapabilities` and `MachineCapabilityForm`
- **Priority:** P1 (New vs. Legacy Mode / Owner-Card Approval)
- **Status:** `closed — see final disposition`
- **Trigger:**
  - (a) User opens `RemoteMachineAgentAccess` (`HostedCapabilities`) when `FEATURE_FLAG.MACHINE_CONTEXTS` is enabled.
  - (b) User opens `MachineCapabilityForm` for a machine already running healthily in `separated` mode (`mode === "separated"`).
- **Source:**
  - `frontend/src/components/machines/remote-machine-agent-access.tsx:326, 345-352` (`HostedCapabilities` does not read `FEATURE_FLAG.MACHINE_CONTEXTS` or pass `contextEnabled` to `MachineCapabilityForm`)
  - `frontend/src/components/assistant/machine-capabilities.tsx:267-269, 325-347` (renders full `SHARED_LEGACY_WARNING`, legacy consent switch, and `"Request shared legacy owner approval"` button unconditionally whenever `mode !== "shared_legacy"`, including already-`separated` assignments)
- **Problem:**
  1. `HostedCapabilities` omits `contextEnabled={useFeature(FEATURE_FLAG.MACHINE_CONTEXTS)}`, so hosted remote machines never offer the `"Separate workspace and browser for this agent"` button even if the flag is on and the node reports confirmed support.
  2. When a machine is **already** in `separated` mode (`mode === "separated"`), rendering the full amber `SHARED_LEGACY_WARNING` paragraph, consent switch, and `"Request shared legacy owner approval"` row right above `Allowed capabilities` makes the healthy default state look broken/alarming and adds unnecessary vertical height on mobile. (By contrast, when `needsSelection` is true, showing the warning + explicit consent inline is appropriate because an owner decision is actively required.)
  3. Notice also `machine-capabilities.tsx:270`: when `dirty` is true, workspace request buttons are disabled, which is good — keep that invariant, and make sure toggling `legacyAccepted` does not silently clear if user scrolls/interacts within the same revision.
- **Precise Fix:**
  1. In `HostedCapabilities` (`remote-machine-agent-access.tsx:326, 345-352`), pass `contextEnabled={useFeature(FEATURE_FLAG.MACHINE_CONTEXTS)}` (and `capabilityEditing={enabled}`, keeping `disabled={false}` instead of `disabled={!enabled}` so `selection_required` owner-card actions stay usable even when `MACHINE_CAPABILITIES` is off — matching `machine-capabilities.test.tsx:188-201`!).
  2. In `MachineCapabilityForm` (`machine-capabilities.tsx:267-269, 325-347`):
     - When `needsSelection` is true (`mode === "selection_required"`): keep the `Separate workspace and browser` option first (when `contextEnabled && separationAvailable`) as the primary recommended action, followed by the explicit `SHARED_LEGACY_WARNING`, consent switch, and `"Request shared legacy owner approval"` button so the owner can make a clear A-vs-B decision.
     - When `machine.mode === "separated"` and `separationAvailable` is true: tuck the downgrade path (`SHARED_LEGACY_WARNING` + consent switch + `"Request shared legacy owner approval"`) behind an explicit `<details>` / disclosure row (`"Switch to shared legacy access (advanced)"`) so the happy path stays calm while keeping the full verbatim warning and affirmative consent mandatory before any request can be sent. When `machine.mode === "separated"` and `!separationAvailable`, keep the recovery path expanded because execution is refused.
- **Acceptance Checks:**
  - `remote-machine-agent-access.test.tsx`: with `MACHINE_CONTEXTS` enabled and confirmed `separated` support, `"Separate workspace and browser for this agent"` renders; with `MACHINE_CAPABILITIES` off and `selection_required: true`, owner-card selection remains actionable.
  - `machine-capabilities.test.tsx`: healthy `separated` assignment hides downgrade noise behind disclosure until opened, then requires affirmative switch + button to send `shared_legacy` request; `selection_required` and refused-`separated` keep warning + consent immediately visible.

---

#### `MUX-08` — Incomplete specialist filtering in setup & hosted-create wizards
- **Priority:** P1 (Specialist Filtering / Authority Consistency)
- **Status:** `closed — see final disposition`
- **Trigger:** User opens `"Add a machine"` (`MachineSetupPage`) or `"Create remote machine"` (`RemoteMachineCreate`) while their account has shared specialists (`share_role`), read-only org specialists (`can_maintain === false`), or org specialists incompatible with the selected owner.
- **Source:**
  - `frontend/src/pages/machine-setup.tsx:389-399` (filters only `kind !== "nyxbot" && status !== "destroyed"`, renders raw `agent.name`)
  - `frontend/src/components/machines/remote-machine-create.tsx:199-205` (omits `!agent.share_role` and `agent.can_maintain !== false`)
- **Problem:** Primary fixed specialist filtering in `MachineSettings` (`machine-settings.tsx:76-80`) and `RemoteMachineAgentAccess` (`remote-machine-agent-access.tsx:58-65`), but both creation wizards still offer unassignable specialists that fail backend authorization on submission/pairing. `machine-setup.tsx:397` also displays internal slug `agent.name` instead of `agent.display_name ?? agent.name`.
- **Precise Fix:**
  1. Extract a small shared helper (e.g., `isEligibleMachineSpecialist(agent, owner)` in `frontend/src/lib/machine-access.ts` or similar) enforcing: `agent.kind !== "nyxbot" && agent.status !== "destroyed" && !agent.share_role && agent.can_maintain !== false` plus owner compatibility (`owner.kind === "org"`: personal or matching org; `owner.kind === "personal"`: personal owned by current user).
  2. Apply it in `machine-setup.tsx:389-399` (accounting for the selected `org_id` owner scope and resetting `grant_to` if the owner changes to an incompatible scope, displaying `agent.display_name ?? agent.name`) and in `remote-machine-create.tsx:199-205`.
- **Acceptance Checks:**
  - Unit tests for `MachineSetupPage` and `RemoteMachineCreate`: shared (`share_role`), read-only (`can_maintain: false`), and mismatched-org specialists are excluded from the selector; display names render instead of slugs.

---

#### `MUX-09` — `MachineGrantPicker` redundant queries, disabled Retry trap & error label
- **Priority:** P1 (Save / Discard / Refresh / Error)
- **Status:** `closed — see final disposition`
- **Trigger:** Rendering `MachineGrantPicker` for `kind="machines"` or `kind="logins"` (including org specialists where logins are unused, or read-only views where `disabled` is true).
- **Source:**
  - `frontend/src/components/assistant/machine-grant-picker.tsx:33-34, 54-56, 68-85`
  - `frontend/src/hooks/use-nodes.ts` & `frontend/src/hooks/use-saved-logins.ts` (verify `enabled` option support)
- **Problem:**
  1. Both `useNodes()` and `useSavedLogins("all")` execute unconditionally in every `MachineGrantPicker` instance regardless of `kind` — so an org specialist rendering only `kind="machines"` triggers an unnecessary saved-logins fetch, and `kind="logins"` triggers a nodes fetch.
  2. The `Retry` button (`line 80`) sits **inside** `<fieldset disabled={disabled}>` (`line 68`), so if `disabled` is true (or during a read-only fallback), `Retry` is inert.
  3. When `error` is truthy (`!loading`), existing selected IDs render as `{{id}} (unavailable)` (`line 56`), indistinguishable from deleted resources (`node-gone (unavailable)`).
- **Precise Fix:**
  1. Gate the unused query by `kind` (pass `enabled` flag or split into `MachineNodesPicker` / `SavedLoginsPicker` inner hooks).
  2. Render the `GroupedList` footer `error` + `Retry` block **outside** `<fieldset disabled={disabled}>` (or avoid wrapping the footer inside `<fieldset>`).
  3. Distinguish `loading` (`{{id}} (loading…)`), `Boolean(error)` (`{{id}} (could not load)`), and confirmed missing (`{{id}} (unavailable)`).
- **Acceptance Checks:**
  - `machine-grant-picker.test.tsx`: `kind="machines"` does not call `useSavedLogins` with `enabled: true`; when `error` is set, selected unknown ID reads `selected (could not load)` and `Retry` remains clickable even when `disabled={true}`.

---

#### `MUX-10` — Saved logins discoverability, row disambiguation & error recovery
- **Priority:** P1 (Saved Logins Understanding / Settings Navigation)
- **Status:** `closed — see final disposition`
- **Trigger:** User grants saved logins to a specialist in `AgentDetailsSheet` (`Access` → `Saved logins`) or manages logins on `/assistant/machines?tab=logins`.
- **Source:**
  - `frontend/src/components/assistant/nyxbot-agent-details.tsx:1359, 1378` (`footer={undefined}` for `kind === "logins"`; no note explaining why saved logins are absent for org agents)
  - `frontend/src/components/assistant/machine-grant-picker.tsx:48-51, 118, 137-139` (renders only `login.label`; no link to Machines or Saved logins setup when empty)
  - `frontend/src/pages/saved-logins.tsx:68-72` (no `Retry` button on `logins.error`)
- **Problem:**
  1. In `GrantsForm`, `Saved logins` has **no footer** explaining the prerequisites: a specialist needs (a) an assigned machine, (b) `Secure browser` enabled on that machine (and for `separated` mode, the login also allowed on that machine — see `MUX-03`), and (c) single-user typing allowed on shared-OS-user machines. Without this, users grant a login to a specialist and wonder why sign-in still fails.
  2. In `MachineGrantPicker`, saved login rows display only `login.label` — when a user has two logins with similar labels (e.g., staging vs. prod or two accounts on one site), `allowed_origins` and `username_hint` are hidden, making accidental over-granting easy.
  3. Empty states (`"Pair a machine first…"`, `"Save a login first…"`) give no link to `/assistant/machines/new` or `/assistant/machines?tab=logins`.
  4. `SavedLoginsPage` renders a plain red `<p role="alert">` on fetch error without a `Retry` button (`ErrorBanner`).
- **Precise Fix:**
  1. In `MachineGrantPicker`:
     - Show secondary metadata under each row: for `logins`, show `login.allowed_origins.join(", ")` and `login.username_hint` (and a subtle `"Confirms each sign-in"` note when `confirm_each_sign_in` is true); for `machines`, show `Connected` / `Disconnected` and enabled capability count/summary.
     - In empty states (`lines 131-141`), add a subtle navigation row/link (`Pair a machine` → `/assistant/machines/new`, `Manage saved logins` → `/assistant/machines?tab=logins`).
  2. In `nyxbot-agent-details.tsx:1378`, add a concise footer for `kind === "logins"`: `"Saved logins work only in Secure browser on assigned machines (never Developer browser). On separated machines, also allow each login under Machine access below."` + `"Manage saved logins"` link to `/assistant/machines?tab=logins`.
  3. In `saved-logins.tsx:68-72`, replace the bare error `<p>` with `<ErrorBanner message={...} onRetry={logins.error ? () => void logins.refetch() : undefined} />`.
- **Acceptance Checks:**
  - `machine-grant-picker.test.tsx`: saved login row displays `allowed_origins` and `username_hint`; empty state links to setup/saved-logins routes while preserving the existing assertion that copy never defers to NyxBot (`machine-grant-picker.test.tsx:24`).
  - `nyxbot-agent-details.test.tsx`: `Saved logins` section renders Secure browser + separated-machine guidance and link.

---

#### `MUX-11` — Browser prerequisite messaging & setup wizard parity
- **Priority:** P1 (Browser Prerequisites / New vs. Legacy Mode)
- **Status:** `closed — see final disposition`
- **Trigger:**
  - (a) User views `MachineCapabilityForm` in Agent Details when `needsSelection` is true, or unchecks `Secure browser` while `Full computer control` / `Developer browser` is checked.
  - (b) User configures a new self-hosted machine in `MachineSetupPage` or hosted machine in `RemoteMachineCreate`.
- **Source:**
  - `frontend/src/components/assistant/machine-capabilities.tsx:363, 373, 379-387`
  - `frontend/src/pages/machine-setup.tsx:342-364` (allows checking `computer` without `browser`, no disable/cascade or help text)
  - `frontend/src/components/machines/remote-machine-create.tsx:320-346` (disables `computer` when `!browser` and cascades uncheck, but renders no inline `"Enable Browser first"` help text)
- **Problem:**
  1. In `MachineCapabilityForm` (`line 373`), when `needsSelection` is true, the entire `<fieldset>` is disabled because an owner separation choice is required — yet `Full computer control` and `Developer browser` still append `" · Enable Secure browser first"`, which misleads users who try to click `Secure browser` (also disabled).
  2. `line 373` says `" · Off on node"` using internal jargon `"node"` instead of user-facing `"machine"`.
  3. Unlike `HostedCapabilities` (`remote-machine-agent-access.tsx:332`), `MachineCapabilityForm` in Agent Details never warns that unchecking `Secure browser` also clears `Full computer control` and `Developer browser`.
  4. `machine-setup.tsx:342-364` does not disable `computer` when `browser` is unchecked or cascade-uncheck `computer` when `browser` is turned off, allowing invalid combinations; `remote-machine-create.tsx:320-346` enforces the dependency silently without telling the user why `Computer` is disabled.
- **Precise Fix:**
  1. In `machine-capabilities.tsx:363, 373`:
     - Replace `" · Off on node"` with `" · Off on this machine"` (updating locale catalogs).
     - Suppress `" · Enable Secure browser first"` when `needsSelection` or `!machine.protocol_v2` or `!capabilityEditing` disables the whole fieldset (or show `" · Choose workspace mode above first"` in the `Allowed capabilities` footer when `needsSelection` is true).
     - Add one concise sentence to the `Allowed capabilities` footer (`line 363`): `"Turning off Secure browser also turns off Full computer control and Developer browser."`
  2. In `machine-setup.tsx:342-364`, mirror `remote-machine-create.tsx`'s dependency logic (`computer` disabled unless `capabilities.includes("browser")`; unchecking `browser` removes `computer`) AND add `"Enable Browser first"` inline `FieldHelp` in **both** `machine-setup.tsx` and `remote-machine-create.tsx`.
- **Acceptance Checks:**
  - `machine-capabilities.test.tsx`: when `needsSelection: true`, `Allowed capabilities` footer explains workspace mode must be chosen first and checkboxes do not falsely suggest clicking `Secure browser`; when `machine.ceiling.shell === false`, help says `"Off on this machine"`.
  - Setup wizard tests: `Computer` checkbox is disabled until `Browser` is checked, displays `"Enable Browser first"`, and unchecking `Browser` clears `Computer`.

---

#### `MUX-12` — Self-hosted `MachineSettings`, `MachinesPage` & `MachineSetupPage` navigation, polling sync & error recovery
- **Priority:** P1 (Settings Navigation / Save-Discard-Refresh-Error)
- **Status:** `closed — see final disposition`
- **Trigger:** Interacting with `/assistant/machines` (self-hosted cards, settings sheet) or completing `/assistant/machines/new`.
- **Source:**
  - `frontend/src/pages/machines.tsx:101-107` (disabled `<Button asChild disabled={!node.is_connected}><Link ... disabled={!node.is_connected}>`)
  - `frontend/src/pages/machines.tsx:251-255` (self-hosted load error without `Retry`)
  - `frontend/src/pages/machines.tsx:334-338` (closing self-hosted settings sheet does not clear `search.machine` URL param)
  - `frontend/src/components/shared/machine-settings.tsx:61-67, 98-105, 309-336, 342-346, 399-403`
  - `frontend/src/pages/machine-setup.tsx:419, 683` (`"allow it later in Nodes settings"`, `<Link to="/nodes">View nodes</Link>`)
- **Problem:**
  1. **Clickable disabled desktop link (`pages/machines.tsx:101-107`):** HTML `<a>` (rendered by `<Button asChild><Link>`) ignores the `disabled` attribute — clicking `"Watch / Take over desktop"` on a disconnected self-hosted machine still navigates to the desktop route (unlike `remote-machine-detail.tsx:581-590`, which properly renders `<Button disabled>`).
  2. **URL state desync on sheet close (`pages/machines.tsx:334-338`):** Opening a self-hosted machine via `/assistant/machines?machine=<id>` and closing its `MachineSettings` sheet leaves `?machine=<id>` in the URL; refreshing the page unexpectedly reopens the closed sheet (and clicking a second self-hosted machine doesn't sync URL).
  3. **No Retry on self-hosted load failure (`pages/machines.tsx:251-255`):** Inconsistent with Remote machines (`ErrorBanner` with `onRetry`).
  4. **`MachineSettings` stale defaults, misplaced errors, and empty card (`machine-settings.tsx`):**
     - Uses `defaultValues` (`lines 63-66`) without syncing pristine values when `MachinesPage`'s 5-second `useNodes` poll updates `node.machine_confirm` or `node.allow_single_user_saved_logins`.
     - After saving `allow_single_user_saved_logins`, `acknowledged` state (`line 70`) is not reset to `false`.
     - Save errors (`lines 399-403`) are placed inside the `Saved logins` footer at the very bottom — far from `Owner confirmation` or `Specialist access` where the error happened.
     - `Agent separation choices` (`lines 309-336`) renders an empty card border when `agents.isPending`, `agents.error`, or zero matching agents exist, and `agents.error` (`line 342`) has no `Retry` button.
  5. **Misdirected navigation in setup (`machine-setup.tsx:419, 683`):** Directs users to `"Nodes settings"` and `<Link to="/nodes">` (Studio Nodes) instead of Assistant → Machines (`/assistant/machines`), where machine confirmation, saved-login typing, and separation choices actually live.
- **Precise Fix:**
  1. `pages/machines.tsx:101-107`: Match `remote-machine-detail.tsx:581-590` — render `<Button disabled>{translateUi("Watch / Take over desktop")}</Button>` when `!node.is_connected`, and `<Button asChild><Link ...>` only when connected.
  2. `pages/machines.tsx:251-255`: Use `<ErrorBanner message={...} onRetry={() => { void nodes.refetch(); void orgs.refetch(); }} />`.
  3. `pages/machines.tsx:269, 334-338`: Clear `search.machine` on sheet close (`void navigate({ to: "/assistant/machines", search: { tab: search.tab } })`) just like the remote machine sheet (`line 284`), and optionally update `?machine=<id>` when opening via `onSettings`.
  4. `machine-settings.tsx`:
     - Sync pristine form values (`values: { confirm: node.machine_confirm ?? "none", allow: node.allow_single_user_saved_logins ?? false }` with `resetOptions: { keepDirtyValues: true }`, matching `GrantsForm` at `nyxbot-agent-details.tsx:1283-1284`).
     - Reset `setAcknowledged(false)` after `settings.mutateAsync` succeeds (`line 104`).
     - Move `error` alert out of `Saved logins` footer into a dedicated alert block directly above `GroupedFormActions` (or inside a status banner right above the save bar) so it is always visible near Save regardless of scroll position.
     - In `Agent separation choices` (`lines 309-336`), render a `<GroupedRow role="status" title={translateUi("Loading agents…")} />` when `agents.isPending`, an inline `<ErrorBanner onRetry={() => void agents.refetch()} />` when `agents.error`, and an explicit empty row (`"No assigned agents to review yet"`) when zero rows match; also add a `Retry` button to `Specialist access` when `agents.error` is set.
  5. `machine-setup.tsx:419, 683`: Update copy to `"allow it later in Machine settings"` and change fallback link from `/nodes` to `/assistant/machines` (`"View machines"`).
- **Acceptance Checks:**
  - `machines.test.tsx`: disconnected self-hosted card renders a real disabled `<button>`, not an `<a>`; closing a `?machine=<id>` self-hosted sheet clears `machine` from search params; self-hosted error renders `Retry`.
  - `machine-settings.test.tsx`: when `node.machine_confirm` updates while pristine, Select reflects new value; when dirty, user draft is preserved; `agents.isPending` / `agents.error` never render an empty `Agent separation choices` list and `agents.error` offers `Retry`.

---

### P2 — Localization, Readonly Boundary & Mobile Hierarchy

#### `MUX-13` — Remaining untranslated strings, CJK-breaking concatenations & English-only search keywords
- **Priority:** P2 (Localization)
- **Status:** `closed — see final disposition`
- **Trigger:** Switching UI language to `zh-CN` or `zh-TW` across Machines, Agent Details, Remote Machine Detail, and Setup pages, or searching in the Agent Details drawer in Chinese.
- **Source:**
  - `frontend/src/components/assistant/machine-capabilities.tsx:51, 116, 135, 268` (`GroupedDetail info`, `SHARED_LEGACY_WARNING`, English-only search `breadcrumb`/`keywords`)
  - `frontend/src/components/shared/machine-isolation.tsx:39, 51-62, 78-84, 89, 91` (`SINGLE_USER_SHELL_WARNING`, `supportReasons`, `label`, `SEPARATED_SETUP_NOTE`)
  - `frontend/src/components/shared/machine-settings.tsx:277, 314, 328` (`SINGLE_USER_WARNING`, `SHARED_LEGACY_WARNING`, concatenated `"Review " + name + " separation"`)
  - `frontend/src/components/machines/remote-machine-agent-access.tsx:150-156, 262, 268` (`OwnerConfirmation` values, concatenated `"Assign this machine to " + name`, untranslated ChangeReview label `"Machine membership"`)
  - `frontend/src/components/assistant/nyxbot-agent-details.tsx:162-164, 343-344, 634` (`"Personal agent"`/`"Specialist"`/`memory`/`memories`, `"Created by "` concat, `accessory="Full access"`, `sandbox`/`direct` interpolation fragments)
  - `frontend/src/pages/machines.tsx:71, 367-384, 399-400` (`"Update available (" + version + ")"`, untranslated `resource_state`/`billing_state`/`authorization_state` enum labels)
  - `frontend/src/components/machines/remote-machine-detail.tsx:320-375, 422, 552, 567-574` (`desktopUnavailable`, `title`, `attention`, `capabilityLabels`, `"No fixed capacity declared"`, `specialist_assignment_state` map)
  - `frontend/src/pages/machine-setup.tsx:347, 590, 634, 642, 665` (`labels[capability]`, `states[...]`, `SINGLE_USER_SHELL_WARNING`, `MACHINE_SAFETY`)
- **Precise Fix:**
  1. Wrap every constant warning (`SHARED_LEGACY_WARNING`, `SINGLE_USER_WARNING`, `SINGLE_USER_SHELL_WARNING`, `SEPARATED_SETUP_NOTE`, `MACHINE_SAFETY`), `supportReasons[reason]`, `label`, `OwnerConfirmation` values, `ChangeReview` labels, enum label maps, and `GroupedDetail info` in `translateUi(...)`.
  2. Replace prefix/suffix concatenations with single interpolated keys: `"Review {{name}} separation"`, `"Assign this machine to {{name}}"`, `"Update available ({{version}})"`, `"Created by {{creator}}"`, `"Generation {{value1}}"`, `"{{value1}} GiB workspace"`.
  3. Include translated capability labels and status strings in `useDrawerSearchEntries` / `useDrawerSearchTarget` `keywords` (`machine-capabilities.tsx:51, 116`) so localized drawer search finds machine settings.
  4. Add all new/updated keys in sorted order to `frontend/src/i18n/locales/app/{assistant,machines}/{en,zh-CN,zh-TW}.json` and run `npm run check:i18n` and `npm run sync:i18n`.
- **Acceptance Checks:**
  - `npm run check:i18n` passes cleanly with zero missing/unsorted keys.
  - RTL tests in `zh-CN` and `zh-TW` assert translated `OwnerConfirmation` accessory, `Review changes` `"Machine membership"` label, `MachineSeparationSupport` label/reason, and `Review {{name}} separation` grammar.

---

#### `MUX-14` — `ReadOnlyGrants` machine display without broadening `maintained_agent` GET
- **Priority:** P2 (Readonly Specialist UX / Authority Boundary)
- **Status:** `closed — see final disposition`
- **Trigger:** An organization non-maintainer (`owner_kind === "org" && can_maintain === false`) opens a specialist's `Access` tab.
- **Source:**
  - `frontend/src/components/assistant/nyxbot-agent-details.tsx:590-591, 638-644, 1248-1259` (`ReadOnlyGrants`)
  - `backend/src/handlers/machine_access.rs:47` (`team::maintained_agent` — **must NOT be broadened**)
- **Problem:** `ReadOnlyGrants` renders raw UUIDs (`agent.machines?.map((id) => <GroupedRow key={id} title={id} />)`) and provides no explanation of why per-machine capability/separation details are omitted compared to maintainer views.
- **Precise Fix:**
  1. **Do not** call `useMachineAccess` (preserving `maintained_agent` authority).
  2. Resolve machine names opportunistically from the user's already-authorized `useNodes()` cache (`nodes.data?.find((n) => n.id === id)?.name ?? id`, and similarly `useKeys()` for `agent.services`), falling back gracefully to a friendly masked/short ID or raw ID when the viewer has no node-list access to that node.
  3. Add a concise `footer` on the `Machines` `<GroupedList>` in `ReadOnlyGrants`: `"Detailed workspace separation and per-machine capability settings are visible only to maintainers."`
- **Acceptance Checks:**
  - `nyxbot-agent-details.test.tsx`: for `owner_kind: "org", can_maintain: false`, verify `GET /assistant/nyxagent/agents/{id}/machines` is **never** called, visible node names resolve when present in `useNodes()`, unknown nodes fall back safely without error, and the maintainer-only capability footer renders.

---

#### `MUX-15` — Mobile Agent Details header height & compact-scroll indentation (`ReadOnlyNote`)
- **Priority:** P2 (Mobile Hierarchy)
- **Status:** `closed — see final disposition`
- **Trigger:** Viewing a read-only or destroyed agent's `AgentDetailsSheet` on a 390px mobile viewport and scrolling down.
- **Source:**
  - `frontend/src/components/assistant/nyxbot-agent-details.tsx:191-228, 325-350` (`ReadOnlyNote` rendered inside `<CompactChrome>` `.agent-header-subtitle`)
  - `frontend/src/app.css:1557` (`.agent-details-sheet[data-compact="true"] .agent-header-subtitle` stays visible and adds `padding-left: 44px`)
- **Problem:** While primary reduced the expanded header avatar from 112px to 44px (`size-11`), `ReadOnlyNote` (a 3–4 line `<section role="note">`) still lives inside the sticky `<CompactChrome>` header. On 390px screens it consumes ~90–120px of persistent sticky chrome, and on scroll it shifts right by 44px under the compact title instead of scrolling away with the body.
- **Precise Fix:**
  1. Move `<ReadOnlyNote agent={agent} />` out of `<CompactChrome>` `.agent-header-subtitle` into the top of the scrollable tab body (or hide `<ReadOnlyNote>` in compact state via `[[data-compact=true]_&]:hidden`, keeping the `Overview` `Ownership` section and inline note visible at top of scroll).
  2. Verify `<ReadOnlyNote>` remains accessible on every tab when scrolled to top (or render it cleanly inside `CompactScroll` above the active tab content so it scrolls away naturally while staying visible on initial open of any tab).
- **Acceptance Checks:**
  - `nyxbot-agent-details.test.tsx`: `ReadOnlyNote` remains visible on initial open for destroyed and `can_maintain: false` agents, and does not reside inside `[data-agent-header]`.

---

#### `MUX-16` — Mobile `MachineCard` header crowding on 390px viewports
- **Priority:** P2 (Mobile Hierarchy)
- **Status:** `closed — see final disposition`
- **Trigger:** Viewing self-hosted machines on `/assistant/machines` at 390px width, especially when `Update available`, `Not isolated`, and `Sharing set per agent` badges are all active.
- **Source:**
  - `frontend/src/pages/machines.tsx:65-80` (`MachineCard` header row puts icon, `h3.flex-1.truncate`, `Update available` badge, version, `NodeStatusBadge`, `MachineIsolationBadge`, and `MachineSharingBadge` in one `flex flex-wrap` container)
- **Problem:** With 3–4 badges plus version sharing one flex row with `min-w-0 flex-1 truncate`, the machine name collapses to a few truncated characters or forces awkward multi-row wrapping where the primary status is visually lost among secondary badges.
- **Precise Fix:**
  1. Separate `MachineCard`'s top header into two clean tiers per `DESIGN.md`:
     - **Row 1 (identity + live status):** `<Monitor />` + `<h3 className="min-w-0 flex-1 truncate ...">{node.name}</h3>` + `<NodeStatusBadge ... />` (always legible, never squeezed by 3 secondary badges).
     - **Row 2 (metadata & warning pills):** `flex flex-wrap items-center gap-1.5` containing `Update available`, `MachineIsolationBadge`, `MachineSharingBadge`, and version `vX.Y.Z`.
- **Acceptance Checks:**
  - `MachineCard` retains `data-machine-card-title=""`, displays full machine name alongside connection status on row 1, and wraps warning/sharing/version badges cleanly on row 2 without horizontal overflow at 390px.

---

#### `MUX-17` — Mobile `RemoteMachineDetail` double header, duplicate close control & 7-tab scroll affordance
- **Priority:** P2 (Mobile Hierarchy / Settings Navigation)
- **Status:** `closed — see final disposition`
- **Trigger:** Opening a Remote Machine detail sheet from `/assistant/machines` on mobile (390px) or narrow tablet viewports.
- **Source:**
  - `frontend/src/pages/machines.tsx:288-292` (outer `SheetHeader` with generic `"Remote machine details"` + close `X`)
  - `frontend/src/components/machines/remote-machine-detail.tsx:379-433, 498-509` (inner `PageHeader`, redundant `"Back to machines"` ghost button, and 7 horizontal `TabsTrigger`s in `overflow-x-auto scrollbar-none`)
- **Problem:**
  1. Opening the sheet stacks two stacked headers (`SheetHeader` `"Remote machine details"` + `PageHeader` with machine name) and two close buttons (top-right `X` + inline `"Back to machines"`), eating ~200px before tabs or status appear.
  2. Seven horizontal tabs (`Overview`, `Access`, `Jobs`, `Confirmations`, `Billing`, `Events`, `Settings and rules`) overflow off-screen on 390px viewports with `scrollbar-none` and no fade/scroll indicator, hiding `Events` and `Settings and rules`.
- **Precise Fix:**
  1. Make the outer `SheetHeader` visually compact (`sr-only` title/description when `RemoteMachineDetail` renders its own `PageHeader`, preserving Radix Dialog accessibility while eliminating duplicate visual header chrome), and omit the redundant inline `"Back to machines"` button when `RemoteMachineDetail` is mounted inside the closable `Sheet` (keep it in the error/not-found fallback at `line 306`).
  2. Add a subtle right-edge scroll fade mask / affordance on the `TabsList` wrapper when horizontally scrollable, and ensure the active `TabsTrigger` scrolls into view on programmatic tab jumps (e.g., `"Review billing"` or `"Review agent access"`).
- **Acceptance Checks:**
  - Opening the remote machine sheet renders one visible title (`machine.name`), keeps accessible `dialog` title (`Remote machine details`), eliminates the redundant header close button while preserving `Escape` / `X`, and scrolls the active tab into view on programmatic `setTab(...)`.

---

## 4. Recommended Implementation Sequence for Primary

1. **Wave 1 (P0 correctness & dead-ends):** `MUX-01`, `MUX-02`, `MUX-04`, `MUX-03` (including optional backend `machine_access.rs:271` preservation for `shared_legacy` `saved_login_ids`).
2. **Wave 2 (P1 flows, navigation & guardrails):** `MUX-05`, `MUX-06`, `MUX-07`, `MUX-08`, `MUX-09`, `MUX-10`, `MUX-11`, `MUX-12`.
3. **Wave 3 (P2 polish, i18n & mobile):** `MUX-14`, `MUX-13` (finish with `npm run check:i18n && npm run sync:i18n`), `MUX-15`, `MUX-16`, `MUX-17`.
4. **Spec sync (per `AGENTS.md`):** Update `docs/chat/05-frontend-ui.md` (deep-link `?machine=` param, saved-login controls in Agent Details) and `docs/MACHINE_AGENT_ISOLATION.md` if any UI behavior description changes.


### Repeat the principal checks

From `frontend/`:

```sh
npm test -- src/components/assistant/assistant-chat-page.details.test.tsx src/components/assistant/machine-capabilities.test.tsx src/components/assistant/machine-grant-picker.test.tsx src/components/assistant/nyxbot-agent-details.test.tsx src/components/machines/remote-machine-agent-access.test.tsx src/components/machines/remote-machine-detail.test.tsx src/components/machines/remote-machine-create.test.tsx src/components/shared/machine-settings.test.tsx src/components/shared/machine-isolation.test.tsx src/pages/machines.test.tsx src/pages/machine-setup.test.tsx src/hooks/use-machine-access.test.tsx src/hooks/use-machines.test.tsx src/hooks/use-machine-desktops.test.tsx src/lib/drawer-search.test.tsx src/lib/assistant/search.test.ts src/components/ui/grouped-form.test.tsx src/components/assistant/assistant-sidebar.test.tsx src/components/assistant/nyxbot-agent-forms.test.tsx src/components/assistant/nyxbot-group-forms.test.tsx
./node_modules/.bin/playwright test e2e/agent-details.spec.ts e2e/agent-connections.spec.ts e2e/nyxagent.spec.ts --grep 'Agent details retains|registration returns|Agent Details groups|Add context keeps|agents get a display name and persona|Find skills keeps|Machine access keeps|Machine login scope|Machine assignment and capability drafts|Creation returns|Creation keeps|mobile drawer: a crew' --output=/tmp/agent-machine-ux-browser-results
./node_modules/.bin/playwright test e2e/nyxagent.spec.ts --grep 'agents get a display name and persona' --repeat-each=10 --output=/tmp/agent-creation-repeat-results
npm run lint
npm run build
npm run build:wizard
```


## Additional independent Opus 5.5 review

After Neon’s review, the user requested a separate Opus 5.5 completeness check.
Claude Opus 5.5 independently reviewed the source and backend contracts, ran
**346 tests across 15 focused suites**, checked touched-source ESLint and locale
coverage, and exercised fictional browser probes against the local mock preview.
The primary implemented and personally verified the corrections below. After
rechecking the source and final specification updates, Opus returned **APPROVE**,
with no remaining product or documentation findings.

| Finding | Final correction and evidence |
| --- | --- |
| Coordinated grants save advanced the agent-wide machine revision and blocked its own capability draft. | Compare the saved machine permissions and authority, retain dirty values and adopt a newer equivalent revision. Actual capability, login, mode or ceiling changes retain the conflict lock. Unit and 390/1280 browser regressions verify both PUTs and the accepted revision. |
| Accepted capability cache updates briefly produced a false conflict during awaited readback. | Pending writes do not present their own accepted update as a stale draft. The reviewer verified this with a delayed GET; browser coverage watches for transient false alerts. |
| Returning to Access reopened an exact-machine page after Back. | Keep the initial machine target stable across tab selection and consume its reveal once. Reviewer browser probes and retained-page tests cover Back → Overview → Access. |
| Fresh machine/connection links dropped their nested targets during latest-thread adoption. | Preserve both targets in canonical replacement and dependencies. New regressions failed before the correction and passed after; the reviewer also verified fresh machine links in the browser. |
| Owner approval of an unassigned machine could also assign it and grant available capabilities without explaining this. | Explain membership and the precise backend ceiling-snapshot condition before the request; document it in Machine nodes. |
| A login removed from specialist grants remained selected on a machine and caused unrelated saves to fail. | Retain the known inventory label, identify revoked entries, block saving with recovery guidance and keep removal usable with Browser off. Organization agents have a stale-personal-login removal action. Unit and en/zh-CN/zh-TW browser coverage exercise recovery. |
| Member-visible self-hosted links could be mistaken for remote tombstones. | Known self-hosted IDs show their maintenance-status notice instead of a remote detail sheet. The role regression verifies the boundary. |
| Read-only cached machine names did not update when the cache changed. | Subscribe through a disabled node query; the renamed cache entry updates without a network read. |
| Duplicate error banners, misleading empty-state creation guidance, inconsistent Chinese terms and missing dynamic fallback translations. | One retryable agent-read error; eligibility-specific empty state; established Chinese specialist terms; all fixed fallback strings in both Chinese catalogs. |
| Creation menu and modal dialogs could retain a pointer lock, and restoring the opener after success stole destination focus. | Use a non-modal creation menu, suppress its close autofocus while opening a dialog, restore the recorded opener only on cancellation, and prevent delayed success restoration. Both dialogs invoke submit handlers inside event/save closures. Expanded/rail/mobile Escape, agent/crew success and mobile crew creation browser checks pass; the reviewer independently verified behavior and 116 creation tests. |
| Publication details lagged final behavior and verification. | Update the governing revision/approval/login/member contracts, final counts and guide; remove local preview-session addresses and internal provider diagnostics from published documentation. |

Final primary checks: **515 tests / 20 suites**, **25 Chromium scenarios**,
production build with TypeScript, credential/public/mock gates and 92 public pages,
and lint with zero errors and 58 existing warnings. Typography and i18n passed.
The embedded wizard source closure remains unchanged by these follow-up source
files and is independently verified against its committed hash.
