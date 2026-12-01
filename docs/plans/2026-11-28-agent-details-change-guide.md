# Agent details: change guide and preview

Agent details keeps the existing five-tab drawer and grouped design while placing related controls together. The main changes make settings easier to find, show which edits need saving, and explain the consequences of actions that apply immediately.

## Current organization

| Tab | Groups and nested features | How to reach related controls |
| --- | --- | --- |
| **Overview** | Ownership and saved approval source; Profile with identity, model and working **Instructions**; **Tone and style**; **Call instructions**; authorized avatar, organization governance, sharing, automations and lifecycle controls. | Click the approval summary to open its actual editor in Access. Call instructions links to optional Device voice when available. |
| **Access** | **Approval behavior** first; service and account grants; guest operation limits; machines, workspace/capabilities and saved logins; connected accounts and connection order; optional Device voice. Shared users see their own connection consent. | Audience settings links to the readable service-access section, including for organization members without maintenance rights. Connection order explicitly identifies its account-wide scope. |
| **Skills** | Attached and built-in skills; **Find skills**; pinned version detail and skill access check; preload settings; history; learning proposals with nested draft review and publication. | Find skills focuses the catalog search input. Skill access checks explain package readability. Preload drafts remain part of Save changes. |
| **Memory** | Personal or organization notes; role-appropriate private notes and published team memory for shared agents. | Search can reveal a remembered note without changing its user-written text. Chinese search uses the same Agent memory term as the tab. |
| **Channels** | Connected bots; Available bots; contextual registration; messaging-account verification; audience; chats and posting; diagnostics; agent-wide **Channel progress reply**. | Register a bot returns to this agent’s Available bots. Nested Back returns focus to the originating control. If Channels is unavailable, the progress editor appears in Overview. |

Controls continue to follow the agent’s ownership, sharing role, maintainer rights, lifecycle and existing feature flags. Organization access governance, avatar editing and built-in skill controls from the current `dev` base are retained.

## What became easier

| Earlier friction | Result |
| --- | --- |
| Profile mixed identity, communication style, approval and channel behavior. | Instructions, tone and call guidance have clear groups. Approval is in Access; progress replies are in Channels. |
| Related settings required remembering a tab or navigating away. | Approval, voice and audience links open the actual setting through the same navigation path as search. |
| The summary of unsaved sections was visually hidden. | A pinned, visible summary names the sections with drafts. Review changes shows their individual field/value changes. |
| Moved forms could lose state when their placement changed after loading. | Profile, approval and progress have separate retained forms; progress has one form instance even when its host moves. |
| Registration left the selected agent and obscured the next step. | Registration stays contextual and explains registration → connection → account verification. |
| “Saved” or “updated” feedback could describe another item or an unaccepted value. | Skill feedback follows its affected pin, and learning displays authoritative values and skips unchanged writes. |
| Search and change review contained English fragments in Chinese. | Fixed labels, values, prompts, breadcrumbs and help are localized; arbitrary names and user text stay verbatim. |


## Machine UX follow-up · 2026-11-30

The expanded avatar is now **44px** (32px while compact), and selected service,
machine and login checkmarks use the row's text color. The grouped design,
typography, theme tokens and permission boundaries remain in place.

Access separates **machine assignment** from **Machine access → machine name**.
Each machine row shows assignment, saved workspace mode, enabled tools and pending
updates. **Review machine access** keeps other drafts. Links from machine settings
open the exact agent/machine editor, and hosted Access preselects its specialist.

Inside that editor, **Workspace and browser** explains the stored mode and links
a new request to its owner approval card. A healthy separated workspace keeps the
fully warned legacy downgrade behind an advanced disclosure. **Allowed
capabilities** explains browser dependencies. **Saved logins on this machine**
shows inherited, none or selected access and lets personal agents choose eligible
logins. Specialist choices stay within the agent's saved grants; organization
agents cannot use personal logins. The UI states that changing a separated
machine's logins resets its browser profile and signs out its browser sessions.
A login can still be removed while Secure browser is off. If a specialist loses
an agent-level login grant, its machine picker retains the known label and asks
for removal before saving. Owner approval of an unassigned workspace also assigns
the machine, with available-tool grants disclosed when the server uses that
snapshot. Organization members get a truthful maintenance-status notice for known
self-hosted machines they cannot manage.

Saving uses the server-accepted values and revision. Revision changes that leave
the machine’s saved permissions and authority unchanged retain the draft and
adopt the new revision, so assignment and capability drafts save together. Actual
permission changes and refresh failures retain edits and expose recovery inside
the nested page. A pending save does not announce its own accepted update as a
conflict. Fresh machine and channel links survive adoption of the latest
conversation, and leaving a linked machine with Back consumes its initial reveal.
The pinned summary names the affected machine and explains blocked changes.
Inventory states distinguish loading, failed read and confirmed absence, with
Retry available even when editing is disabled. Saved-login rows include origin,
username hint and sign-in confirmation. Nested search distinguishes agent-level
and machine-level grants, reopens the right page and restores keyboard focus.

Self-hosted settings follow polling while pristine and retain dirty choices.
Disconnected desktop actions use real disabled buttons, settings selection is
URL-backed, and error recovery stays reachable. Setup and hosted creation share
specialist eligibility and Browser/Computer dependency behavior. Mobile machine
cards have separate identity/status and metadata rows; hosted sheets have one
visible header and reveal the selected scrolling tab. Read-only agent notes scroll
with tab content.

AGY **Neon XHigh** independently audited the source, then reviewed both correction
rounds and returned **APPROVED — source converged with no remaining actionable
findings**. The primary implemented and personally verified all corrections.
[The remediation and verification record](2026-11-30-machine-ux-remediation.md)
contains the disposition of all 17 original items and follow-ups.

| Machine-local login scope · 390px | Machine-local login scope · desktop |
| --- | --- |
| ![Machine login scope on mobile](../assets/agent-details/machine-logins-mobile.png) | ![Machine login scope on desktop](../assets/agent-details/machine-logins-desktop.png) |

| Owner approval handoff · Simplified Chinese | Login scope · Traditional Chinese |
| --- | --- |
| ![Owner approval in Chinese](../assets/agent-details/machine-owner-card-zh-cn.png) | ![Login scope in Traditional Chinese](../assets/agent-details/machine-logins-zh-tw.png) |

## Save behavior and immediate actions

**Review changes / Save changes / Discard** coordinates independent form scopes. Editing Instructions, approval override and progress replies produces three review sections. Keep editing, changing tabs, opening nested pages and searching retain all three drafts. Each successful save settles its own scope. If another save fails, its draft remains; Discard then resets the remaining draft without reverting the successful save.

Immediate actions explain their own consequences and feedback: connecting or disconnecting bots, verification, audience and per-chat changes, skill attachment/version/enabled/removal, Forget/Delete of memory notes, learning settings and voice setup. Adding or editing a memory note uses the registered Review changes / Save changes form. Discarding a form draft does not reverse an already completed action. Connection order also states that it applies to all of the current user’s agents.

Learning analyzes distinct eligible conversations and may produce a private proposal or none. Analysis does not publish a learned draft. Requesting publication may **publish and attach immediately under the approving chat’s Full access mode**; otherwise the server supplies its confirmation card. Existing card, recovery and authored-draft paths remain available.

Learning settings wait for a successful read and offer Retry when unavailable. Threshold editing is disabled while learning is off, accepts whole numbers from 1 to 50, skips unchanged blur events and renders the accepted server value. Rejected edits restore the saved threshold. A readback after saving takes precedence when another maintainer changes the settings concurrently.

Approval descriptions explain behavior within existing permissions. Protected organization connections may independently require instruction or approval, including for reads. Channel progress timing is measured from turn start: after at least five seconds, observed external work can trigger a short interim reply while the turn is still running. Attached skill reads and tool discovery alone do not trigger it.

## Organization registration and access

An organization specialist’s registration scope stays fixed to its organization. Token registration uses that owner. Managed Telegram setup also checks the owner of saved requests and mutation responses. A personal request or a request for another organization is not adopted, launched, cancelled or accepted as completion from this contextual flow. The user can open that existing setup separately or choose another platform. A matching request resumes normally.

Registration alone does not attach the new bot or verify the messaging account. Continue returns to Available bots for the same agent. Organization connection preflight and its existing confirmation remain in force. Non-maintainers can read the allowed Access section from the audience link; modified clicks preserve ordinary browser behavior.

## Preview walkthrough

1. Open `/assistant?mock=1&nyxbot=1`, choose **researcher**, then **Agent details**. The preview uses fictional fixtures.
2. Edit **Instructions** in Overview. Click the saved approval summary, select an override in Access, then search for **Channel progress reply** and enable it in Channels.
3. Check the visible summary, open **Review changes**, and inspect all three sections. Choose **Keep editing**, open **Connect another bot**, and use **Back**. The drafts and keyboard focus are retained.
4. Save and reopen to verify persistence, or Discard to restore the saved form values. A partially failed save keeps only the failed scope pending.
5. Create another Instructions draft. In Channels, choose **Register a bot**, cancel and return, then register a fictional Telegram token bot using `demo-bot-token`. Continue, connect it to researcher, and observe the separate account-verification step. Discard an existing form draft and verify that the immediate connection stays.
6. In Skills, choose **Find skills** and type immediately. Open a pinned skill to inspect access-check, version and preload guidance.
7. Repeat the draft/review/search flow in Simplified or Traditional Chinese and at 390px/1280px. Organization administrators, members, viewers and shared roles receive only their authorized controls.

For a local preview after checkout:

```sh
npm --prefix frontend ci --no-audit --no-fund
npm --prefix frontend run dev -- --port 4612 --strictPort
# Open http://localhost:4612/assistant?mock=1&nyxbot=1
```

These are application captures from the current change using fictional fixture data, committed so the links remain available to PR and gist readers:

| Overview at 390px | Access at 390px |
| --- | --- |
| ![Overview groups](../assets/agent-details/overview-mobile.png) | ![Approval behavior in Access](../assets/agent-details/access-mobile.png) |

| Channels and retained drafts | Review of three form scopes |
| --- | --- |
| ![Channels and save summary](../assets/agent-details/channels-mobile.png) | ![Review changes](../assets/agent-details/review-mobile.png) |

![Desktop drawer](../assets/agent-details/overview-desktop.png)

![Chinese review](../assets/agent-details/review-zh-cn-desktop.png)

## Review and verification

A fresh Heca **gpt-6.2-astra, xhigh** session reviewed the flow and implementation independently, requested corrections, re-reviewed them and returned **APPROVE**, with no outstanding actionable product findings. It ran **324 tests across 13 files** and exercised 390px Chinese save/search/focus flows and 1280px registration/connection/Discard flows. It used local fixtures.

The original Agent details verification after rebasing onto `dev` includes **487 tests across 25 files**, **88 tests across three transport/preview suites**, and **8 Chromium scenarios** for retained drafts, nested navigation, registration, keyboard focus and existing display-name/persona persistence, production build with TypeScript and the public/mock artifact gates, lint, typography and localization checks. The embedded CLI wizard is rebuilt because the shared UI/search/help closure changed. Exact final commands and results are recorded in the [implementation plan](2026-11-28-agent-details-implementation.md).

The current behavior contracts are documented in [Agent details](../chat/05-frontend-ui.md#agent-details), [progress replies](../chat/09-nyxbot-orchestrator.md#progress-replies-during-external-checks) and [Telegram setup](../TELEGRAM_NEW.md#what-the-customer-sees).

The 2026-11-30 machine follow-up passed **515 tests / 20 suites**, **25 Chromium
scenarios**, production build/TypeScript and the credential/public/mock gates,
and lint/typography/i18n checks. Neon performed source review; the primary performed
the automated and visual checks. The remediation record links each result to its
scope and keeps the original findings with their final dispositions.

The final integration includes the hosted-tab loading regression. The
embedded CLI wizard was rebuilt and its 216-module source hash independently
verified.


## Additional Opus 5.5 review

A fresh **Claude Opus 5.5** review independently challenged completeness after the
Neon review and returned **APPROVE** after the corrections and final documentation
updates. It reproduced and rechecked coordinated assignment/capability saving,
false conflict feedback during readback, revision-only rebasing, genuine permission
conflicts, exact-machine navigation and fresh-link adoption in Chromium. It also
checked owner-request consequences, revoked-login recovery, organization-member
machine links, cache-only read-only labels, empty/error states and Chinese copy.
It also checked the creation menu/dialog handoff: cancellation restores the opener,
success does not pull focus back, and closing leaves no background pointer lock.
Its independent focused runs passed **346 tests / 15 suites** for the machine
review and **116 tests / 3 suites** for creation; no-cache lint on all 20 changed
TypeScript files passed. The primary fixed the findings and completed the final **515-test / 20-suite** integration and
**25-scenario** browser checks. The remediation record distinguishes the reviewer’s
checks from the primary’s verification. The existing creation/display-name/persona
browser case also passed **10 consecutive repeat runs** after the focus and
pointer handoff correction.
