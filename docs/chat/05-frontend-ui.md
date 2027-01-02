# Assistant Chat Frontend Contract

## Agent details

Agent details retains Overview, Access, Skills, Memory and Channels in the existing grouped drawer. Available controls follow live ownership, sharing role, maintainer rights, lifecycle and feature flags.

| Tab | Organization |
| --- | --- |
| Overview | Ownership and saved approval source; Profile with identity, model and working Instructions; Tone and style; Call instructions; authorized avatar, governance, sharing, automations and lifecycle controls. |
| Access | Approval behavior first, followed by service grants, guest operations, machines, saved logins, account connections and optional Device voice. Organization members without maintenance rights can read their allowed grants; shared users manage their own connection consent. |
| Skills | Attached and built-in skills, Find skills, preload settings, history and learning proposals. Skill access checks verify package readability. |
| Memory | Personal or organization notes, or role-appropriate private and published team memory for shared agents. |
| Channels | Eligible connections, registration, owner verification, audience, per-chat posting, diagnostics and the agent-wide Channel progress reply draft. When Channels is unavailable, the progress editor appears in Overview. |

Instructions, approval override and channel progress retain independent drafts across tabs, nested pages and search. Review changes shows each changed section and translated field/value labels while preserving user content. Save changes reports partial success independently; Discard resets remaining drafts to saved values. The visible pinned summary names changed sections. Cross-links and search share the same draft guards, reveal path and focus handling; the readable Access target also exists for organization non-maintainers.


Machine assignments link to the nested workspace/capability editor; machine rows
show assignment, mode, enabled tools and pending updates. `details=grants` accepts
`machine=<node>` to reveal that editor. Machine and channel-connection targets
survive latest-conversation adoption when an agent link opens from a fresh page.
Machine-local saved-logins controls show
inherited, none and explicit choices, with specialist-grant and organization
boundaries and separated-browser reset disclosure. Capability drafts survive
refresh failures and external revision changes. Revisions with unchanged machine
permissions and authority retain drafts and adopt the new revision; changed
permissions require explicit recovery. The initial machine link is consumed once,
so returning to Access after Back does not reopen it. A blocked draft names its machine
and provides inline refresh/reload. Saves adopt the server-accepted values and
revision. Owner mode requests show the returned approval card inline outside the capability-save form and provide **Open owner approval card** for the same NyxBot card. They retain their independent owner approval path. See [Machine nodes](../MACHINE_NODES.md#shared-machines-action-cards-and-activity)
for the governing machine contract.

The expanded Agent details avatar is 44px; compact chrome uses 32px. Selected
service, machine and login checkmarks inherit the row text color. Read-only
explanations scroll with tab content. Machine cards separate identity/connection
from metadata. Connected and hosted machines share the Machines → Details sheet, with one visible header and close control, and scrolling tabs that reveal the selected section.

Connection, verification, audience, memory Forget/Delete and skill actions report their immediate outcomes separately. They are not undone by discarding staged forms. Adding or editing a memory note uses its registered Review changes / Save changes form. Learning is analysis of eligible conversations, and may yield a private proposal or none. A publication request can immediately publish and attach under the approving chat’s Full access mode; otherwise the server returns its confirmation card. Threshold editing is available only while learning is enabled, accepts integers 1–50 and displays the server-accepted value after saving.

Register a bot inside Agent details keeps the selected agent and retained drafts. Continue returns to Available bots; registration, connection and messaging-account verification remain separate steps. An organization specialist locks the registration owner. Managed Telegram setup resumes only requests for that owner; unrelated saved requests can be managed separately and cannot change the contextual scope or complete this registration. Choosing another platform remains available.

Search uses translated static labels, full or compact accessible prompts and breadcrumbs, including the Agent memory label. User-provided names, note text and skill titles remain verbatim. Section help caches only its finite static reverse lookup and refreshes when language or catalogs change.

The assistant page presents one continuous transcript, an anchored composer, and a conversation sidebar. Network and stream states change the same surface in place; loading, thinking, streaming, terminal, and recovery states do not replace the application shell.

Agent selection updates the existing sidebar buttons and avatars in place,
preserving keyboard focus. Leaving an agent clears its folded thread disclosure
and expanded thread limit, so returning opens its recent threads.
Returning Home resets that disclosure without replacing the rows or avatars,
including repeated Home clicks.
The row's options fade applies to its text and metadata; the avatar and status
dot stay outside that mask when hovering or opening a menu.

The sidebar creation menu opens modal agent and crew dialogs without retaining
a separate background pointer lock after they close. Keyboard focus enters the
dialog’s first control. Cancel or Escape returns focus to its Create opener in
the expanded sidebar, compact rail or mobile drawer. Successful creation leaves
focus to the destination instead of restoring the opener during navigation.

The NyxBot sidebar lists visible personal and organization specialists, with
their activity and pending-request indicators. This roster is account-wide;
it does not describe membership in the selected conversation or imply
permission to use every listed specialist. The conversation header identifies
the agent being addressed and offers Working context and Details controls.
Delegation and specialist replies appear in the conversation's activity cards.

The desktop thread column groups channel conversations by their source chat,
with the platform and bot connection on the group's secondary line. Each source
has one level of conversation rows; it does not add another bot tree. Sources
open by default, and searching by thread title, chat name, bot label
or platform exposes every matching row. Missing chat names use a platform/kind
fallback, while opaque bot and parent IDs keep distinct sources separate.
Pins retain their existing order within each bot, including separate pinned
and ordinary partitions with the parent context repeated when necessary.
Every source retains its header. Each previews five ordinary rows and always
includes pinned, unread, working, drafted and selected rows; Show more expands
only that source. Source status summarizes all of its rows. Pin/unpin opens the
receiving source and restores focus to the visible row or its exact source header.

On phones, Open chats opens a full-screen navigation view. A selected agent's
thread list uses the same source groups as desktop; Back to workspace shows the
agent roster. Browsing another agent loads its threads without navigating away
from the conversation. Selecting a thread navigates and closes the drawer;
opening it again restores the current conversation's agent and selection.
Workspace pages open the roster rather than a fallback agent list. Switching
between the roster and thread list moves focus to the new view's Back control
or the originating agent, without focusing the search keyboard.

Channel child rows use a thread icon and their conversation title. Existing
generic minute-resolution titles include creation-time seconds in a compact
time label, formatted in the selected interface language and marked UTC. Only
the exact default format whose minute matches conversation creation is recognized;
channel defaults also have `title_source=user`. Other owner titles stay verbatim.
Child-row date metadata shows creation date, and the full persisted title remains
available on hover and in both rename editors. Persisted titles, conversations
and reply routing are unchanged. An open
child conversation identifies the platform and source chat in its header. These
labels describe the conversation's origin, not its current follow status.

At desktop widths of 1024px and above, the navigation lists agents only.
Selecting an agent opens its threads in a separate, independently scrollable
column within the content area. Selecting a conversation keeps that list open;
selecting another agent replaces it with that agent's threads. Home, the close
button, or Escape inside that column returns to the landing page. The desktop
roster has no nested thread preview, Show more, or Show fewer controls.
Its header identifies the individual agent, offers New chat
and agent details, and searches thread titles and channel chat names locally.
Pinned threads precede Today, Yesterday, Previous 7 days, and Earlier sections;
channel conversations retain their bot and parent-chat grouping. Rows retain
unread, running, draft, pin, rename, and confirmed-delete behavior. Agents appear
in one flat roster. Navigation uses the existing sidebar surface, while the
thread list and conversation share the existing content surface, with
neutral selection highlights. Smaller screens keep threads
inside the agent drawer; collapsed desktop navigation retains its chat popovers.

The thread panel header shows Channels followed by compact platform-logo and
count capsules below the agent identity and thread total. Only external channels
appear; a list of app-only conversations has no channel summary. Logos have
channel-name/count hover labels and accessible names. Compact conversation rows
keep the title and external channel logo on one line, preserving the logo while
the title truncates. Expanded rows place date/message count (or a draft) on the
left and the external channel logo/name on the right. Ordinary app conversations
have no source label, logo, or header badge. Linked bots and platform-managed
personal chats use their saved platform, and search includes those channel names.
The external channel badge remains visible in both the expanded conversation
header and its compact pill.
Thread rows use the same horizontal inset on both sides. The options menu
overlays the right edge and fades the content beneath it when shown; it reserves
no additional space. Personal conversations contain private app and platform-managed
personal chats, grouped by date. Connected bot chats contain conversations from
linked bots, grouped by their source chat. Both sections explain this distinction
in a short caption. Source-group headers explicitly say Source chat above the
external chat name and bot metadata, distinguishing the expandable container from
the indented saved conversations inside it.

For organization specialists, eligible admins see retained guest conversations
under the existing Connected bot chats source groups. A guest conversation
opens a read-only transcript with guest messages, retained replies, and
available outcome codes. Source chat identity keeps conversations from the
same shared chat together.

In individual NyxBot and specialist threads, scrolling beyond 160px collapses
the agent row into a compact pill at the upper right, with icon buttons for
Working context and Details. Taller thread notices raise that threshold to
avoid an immediate reversal when the row is removed. The full row returns
within 24px of the start. The transcript gains the released space while its
scroll position compensates to keep the text being read in place. Returning
all the way to the top still shows the first message. Thread notices and
read-only warnings remain visible, and open panels keep their state.

Completed assistant replies have no generic sparkle avatar or reserved avatar
gutter. The header identifies the current agent; group messages retain their
author labels. Headers, transcripts, and composers share a content width,
defaulting to 758px. On desktop, two small downward-pointing triangles sit
flush beneath the app toolbar, before the chat padding, one at each actual
column edge.
Hover or keyboard focus reveals a vertical guide that stays visible while
dragging a tab. Either tab can be dragged to resize;
arrow keys adjust a focused edge, Home/End select its limits, and double-click
resets it. Chat layout and Settings → Display → Layout also expose the width.
One browser-wide preference applies to existing and new NyxBot, specialist,
group, Direct, and typed chats. It is capped to the available space and fits smaller screens
without horizontal page scrolling. Cancelled drags preserve the saved width.

Desktop individual threads have a right-side conversation index, following
Heca's rail: short ticks for user messages, longer ticks for assistant replies,
and an accent tick for the current message. Hover or focus previews the
message's first nonempty line; click or drag across ticks to jump. Arrow keys
move between messages, Home/End jump to the first/latest message, and PageUp/
PageDown move by an index window. The rail fills the available transcript
height and ends at the composer's top edge, resizing as the composer grows.
Tick spacing stays at 8px while all entries fit, then gradually tightens to fit
more entries, down to 5px at default density. Both limits follow the spacing
preference. Once the minimum spacing is reached, additional entries overflow.
Long indices show a bounded window with pronounced fades wherever more entries
are hidden above or below, without chevron controls. Rail fades extend up to
64px at each overflowing edge, capped at 20% of the rail's height. Scrolling over the rail
browses that window without moving the transcript. Fades disappear at either
end, or when all entries fit. Ordinary transcript scrolling follows the active tick.
The index includes loaded messages, including rows currently unmounted by the
virtualizer, and expands as earlier history is loaded. The rail has its own
gutter, outside the shared header/transcript/composer column, and disappears
below the desktop breakpoint or when fewer than two messages are indexed.

Scrollable navigation, transcripts, and nested message content fade at edges
that hide more content. The top fade is short and gentle. Fades update when
scrolling, resizing, or loading content and disappear when the content fits.
The composer keeps its existing scroll overlays and opaque bottom band.

`frontend/src/pages/assistant.tsx` selects NyxAgent, Direct or an unavailable
state. The HTTP fixture uses the same selection rules. Visible transcript contracts live
in `chat-message.tsx`, `chat-composer.tsx`, `assistant-sidebar.tsx`, and the
card components.

## Specialist setup handoffs

A specialist in a direct user turn can offer a `nyxbot-handoff` fenced JSON
artifact when account setup requires NyxBot, including creating an Agent Key,
setting up a channel bot, or connecting a service. Version 1 contains exactly
`version: 1`, `title` (1–120 characters), and `task` (1–4000 characters).
The task must stand alone, include only relevant user-supplied context, and
exclude credentials, private memory, and unrelated history.

Only the first top-level artifact in a completed assistant reply with
`origin: user`, no `via`, and server `handoff_eligible: true` renders an active
**Continue with NyxBot** card. Thread eligibility is defined in the
[engine's conversation DTO contract](08-nyxagent-engine.md#browser-routes).
Other replies render the artifact as inert code. Active cards also require an available,
non-destroyed specialist and a loaded personal NyxBot roster. Voice-grouped
replies use their grouped content renderer and remain inert.
The entire proposed task is visible and the CTA says it will be sent as the
person's message. Known credential patterns (NyxID, bearer, Telegram, OpenAI,
GitHub, Slack, JWT and PEM, among others) are refused. This screening does not
replace the rule that secrets belong in setup forms.

Rendering or restoring history starts no work. Clicking starts an ordinary
user turn with the owner's live NyxBot agent ID and no model override, then
opens the new conversation in the same app. The specialist's authority is not
inherited. NyxBot's profile, access mode, live checks and approvals apply.
If navigation changes while admission is pending, adoption does not undo it.

A bounded browser receipt stores only a payload hash and outcome, keyed by
actor, source conversation and message. It survives reload, navigation and
virtualized row remounts; returning to the source card opens the existing
NyxBot thread. Unknown admitted outcomes remain non-replayable. Web Locks
serialize duplicate clicks across tabs where available. Receipts are local to
this browser (at most 200); they are not a server-wide or cross-device
exactly-once guarantee.

The browser advertises support through the engine's
[current-turn capability contract](08-nyxagent-engine.md#session-instructions-and-per-turn-context).
Active handoff rendering is a browser feature; native mobile/CLI history renders
browser artifacts as inert fenced text.

## Platform setup and navigation over chat

| Journey | In-app surface | Completion |
| --- | --- | --- |
| Service connector link | Existing connection dialog | Existing server watch resumes the chat |
| Hosted channel-bot link | Existing token-bound bot setup in a dialog | Existing server watch resumes the chat |
| Fresh direct channel setup | Existing bot setup dialog | Explicit finish verifies metadata and sends a continuation to the source chat |
| Telegram request recovery | Existing bot setup dialog, retaining the exact request ID | Plain Back to chat; existing server watch or app webhook owns completion |
| Agent Key creation | Existing key form and one-time result dialog | Explicit Back to chat verifies the resource ID and sends a continuation to the source chat |
| Agent details / Access | Existing sheet over the selected chat | Existing permission controls |
| Automations, Machines, Saved logins and canonical Studio management links | Existing route within the same app | Existing page controls; Back returns to chat |

The shared platform completion contract accepts only a resource kind and UUID.
It reads the resource back through the authenticated API before sending a
user continuation to the captured source conversation. The actor and identity
revision are fenced across the read and send; changing the viewed thread does
not retarget the result. Raw API keys, webhook secrets, credentials and arbitrary
form values are never included. A rejected continuation preserves the one-time
result for retry, without creating the resource again. Hosted connector/bot
flows keep their server watches and do not add a second client continuation.
Request recovery is not bound to the chat in which its link was opened, so it
never synthesizes a continuation into that chat.

Same-origin links are classified through an explicit allowlist. Modified clicks
retain browser behavior. External, credentialed, fragmented and unsupported
queries are excluded. Bot dialogs inherit app theme and accessibility settings.
Hosted bot dialogs block Escape/outside dismissal. The Agent Key one-time
result blocks these gestures when it has a source-chat continuation. Hosted bot
embedding follows the
[bot-link contract](../CHANNEL_BOT_RELAY.md#bot-link-implementation-and-compatibility).
Telegram and other provider authorization steps use their external flow.

Advanced Studio links use their existing full app pages. The supported journeys
above use the shared setup/completion path; other account-management operations
retain their existing controls.

## Conversation selection

New chats use NyxAgent when enabled, otherwise Direct when enabled.
`nyxa-*` selects NyxAgent and enabled `org-guest-*` threads stay read-only.
Direct conversations use `direct-*` IDs and live in memory only. Existing
links never trigger a different engine or send any message automatically.

Retired `nyxid-chat-*`, `chatc-*` and unrecognized IDs display **Chat unavailable
here** without requesting a transcript. The sidebar and account menu stay
available. The page offers **New chat** when an engine is enabled. With
both engines disabled, **Open Studio** leads to `/dashboard`.

## 会话置顶 / Conversation pins

浏览器侧栏的会话菜单提供「置顶会话」和「取消置顶」。同一列表支持多个置顶项，
以中性图钉区分，保留标题、草稿、选中态及现有未读展示。NyxAgent 的置顶项排在
所属 agent 的普通会话列表最前；channel chats 只在所属机器人分组内置顶，
不移动机器人分组，也不改变其计数、展开状态或 parent chat 上下文。先按机器人分组，
再将组内置顶主题排在所有普通主题之前；两部分分别保留 parent chat 标签。
之后应用 Show more 上限；rail 保留 recent 顺序中的各 scope 原始槽位，只在同一
普通会话或机器人 scope 的槽位间重排，再取前 8 项；没有置顶时原顺序完全不变。
展开列表与折叠 rail 均先进行 O(n) 稳定分组，再应用已有展示上限；置顶和普通项
各自保留原来的顺序，取消后回到正常位置。共享 transport 的列表顺序保持不变，
进入 agent 时仍默认选择最新会话。置顶操作不导航、不执行已读操作。

The browser conversation menu offers **Pin chat** and **Unpin chat**. Multiple
pins lead their existing list with a neutral pin glyph, retaining titles,
drafts, selection and existing unread presentation. NyxAgent pins lead their
own agent's ordinary thread list. Channel chats pin only inside their own bot
group; bot order, counts, expansion and parent chat context stay intact. Split
groups before sorting within each list, then apply Show more limits. Within a
bot, all pinned topics precede ordinary topics; each partition groups topics
under their parent chat labels. Rail previews retain each scope’s original
recent-list slots, reorder only within
ordinary-chat or same-bot slots, then take eight rows. With no pins the original
recent order is unchanged.
Expanded lists and rail popovers use an O(n) stable partition before their
existing display limits. Each partition retains its original order; unpinning
restores normal placement. Transport ordering and the latest-thread default
are unchanged. Pinning neither navigates nor marks a conversation read.

只有置顶和取消置顶操作在菜单关闭后恢复行焦点；若取消置顶使该行移出 Show more
预览，则焦点返回该机器人标题。重命名表单打开后，标题输入框保留焦点。

Pin and unpin actions restore focus to the row after the menu closes. If an
unpinned row leaves the Show more preview, focus returns to its bot header.
Opening Rename keeps focus in the title input. Inline Rename actions keep the
mobile drawer open so Save can submit before the form unmounts.

置顶是本浏览器偏好，采用单一 `nyxid.assistant_pins` localStorage 记录，仅保存
version、ownerUserId 和会话 ID，不保存标题、正文或访问权限。经确认的登录身份
决定读取归属，刷新或重新进入 Chat 保留；登出、401 或切换账号会清除内存和持久化
记录。存储结构使用 Zod 校验；失败以本地 load/save/clear 阶段标记记录（没有 HTTP
请求或 Trace ID），侧栏展示本地化错误，写入失败不呈现为保存成功。删除成功后由
实际 transport/API 删除路径清理对应 ID；失败或运行中拒绝删除保留置顶。不能用
单个 agent 的局部加载列表修剪全账户 ID。记录只影响当前授权列表中已有的行。

Pins are a browser-local preference in one `nyxid.assistant_pins` localStorage
record containing only a version, owner ID and conversation IDs. Confirmed
identity scopes restoration; reload and Chat re-entry retain pins. Sign-out,
401 and account changes clear memory and storage. Zod validates stored data.
Local load/save/clear error phases replace HTTP trace correlation for this
storage-only operation; localized sidebar errors report failures, and failed
writes never appear saved. Actual successful transport/API deletion removes
the ID; failed or protected no-op deletion retains it. A partially loaded
agent list must never prune account-wide IDs. Pins only decorate rows already
present in the authorized list.

本期不包含跨浏览器/跨设备同步、群聊置顶或服务器 API；Direct 会话本身仍只在内存
中存在。清理浏览器数据会移除置顶。回滚前端提交即可停用功能；无服务端迁移。

This does not add cross-browser/device sync, crew pins or a server API. Direct
conversations themselves remain memory-only. Clearing browser data removes
pins. Reverting the frontend change disables the feature without a migration.

## Thread states

The thread distinguishes execution state from transcript content. An active turn can have no printable output yet, printable streaming output, or structured activity without text.

### Idle empty

When no turn has run and there are no messages, the thread shows:

```text
Ask NyxID to help with services, access, and account operations.
```

This empty state must not appear after a turn has started or ended merely because projection is delayed.

### Thinking

Thinking begins as soon as a send or continuation is pending and there is not yet a printable assistant tail. The thread renders a compact animated dot alongside its working status.

The semantic contract is:

```html
<article role="status" aria-label="Assistant is thinking">
  <span data-assistant-halo aria-hidden="true">...</span>
  ...
</article>
```

`[data-assistant-halo]` remains the stable test marker on the thinking dot. It
exists only while the streaming assistant has no printable content. The dot
itself is decorative; the containing status announces the state.

### Streaming before content

When the assistant message exists but its text block is still empty, the answer slot displays three streaming dots. In this placement the dots own the live-region semantics:

```html
<span
  data-streaming-dots
  role="status"
  aria-label="Assistant is answering"
>...</span>
```

`[data-streaming-dots]` is the stable test marker. The dots remain while the
canonical assistant text is empty, including when reasoning, activity, or a
card has already arrived, and disappear once text arrives or the message
settles.

### Streaming content

After a text delta or another printable assistant block appears, the thread renders the actual block. Text updates in place with its streaming treatment. The thread follows the tail while the reader remains within 48 pixels of it. A deliberate upward scroll suspends automatic following; streaming must not pull the reader back down.

A newly sent user message always restores tail following so the optimistic echo is visible.

### Settled

Completed, blocked, failed, and stopped turns stop thinking and streaming
treatment. Open text and activity are finalized according to the terminal. A
blocked turn keeps its recovery card visible. A stopped turn reflects local
Stop or server `RUN_STOPPED` and does not show a red error or an empty-turn
marker solely because no assistant text arrived.

### Empty-terminal detection

If a non-stopped turn closes without printable content, the UI waits 700
milliseconds before rendering a detection-only marker:

```html
<span data-empty-turn-error class="sr-only" aria-hidden="true"></span>
```

The marker is observable by tests and diagnostics but is not a visible alert and is hidden from the accessibility tree. Production evidence shows that a content-free terminal can be legitimate, and the console does not present a "didn't reply" alert. The grace period protects against status and transcript events arriving in opposite orders. A fresh episode resets the timer in render state, so an old settled flag cannot leak into a new turn.

The current local session is authoritative for detection. A later route restore
uses the stored assistant tail as evidence; no terminal-time transcript reread
is required.

## Stable semantic markers

The browser suite intentionally asserts three markers rather than CSS implementation classes:

| Marker | Meaning |
| --- | --- |
| `[data-assistant-halo]` | active thinking identity treatment, decorative inside a named status |
| `[data-streaming-dots]` | answer pending at the future content position |
| `[data-empty-turn-error]` | hidden detection marker for a closed non-stopped turn with no printable content |

These attributes are part of the testing contract. They can move with equivalent markup but must not be removed without updating both component tests and Playwright helpers.

## Message composition

Each canonical `ChatMessage` renders one identity row. User content is a compact
bubble with three 18px corners and a tighter 4px bottom-right corner. Its
background and text use the dedicated `chat-bubble` and
`chat-bubble-foreground` theme colors, editable per theme in Settings → Display
with a live chat preview and a 4.5:1 text contrast check. Light mode defaults to
a stronger neutral gray fill. An assistant row composes, in order:

- a collapsible thinking/reasoning disclosure;
- a collapsible step and tool-call activity disclosure;
- smoothly revealed Markdown text;
- typed authorization recovery as `ConnectCard`;
- `MEDIA_CONTENT` output as `ArtifactBlock`; and
- an error notice when the message settles in error.

[Workspace notices](14-guild.md#work-and-return-routing) use a localized
summary and icon. Questions, approvals and decisions that need the person
use a warning tone and name the action first. Classify the server sentence
outside quoted names and titles. Expand the row to show the complete
original notice as plain text, including its line breaks and indentation.
Unknown sentences keep the usual plain text fallback.

NyxAgent decisions and their transcript receipts follow the
[acknowledgement contract](08-nyxagent-engine.md#acknowledgements).

### CMA submission cards

NyxBot and specialist threads render CMA operation cards in the shared assets
preview column beside the chat when an owner chat key actually invokes a
supported CMA operation. Below the `lg` breakpoint, they share the bounded
preview area above the chat. They follow the live session card's layout, CMA
header glyph, status line, minimise control, and details disclosure, with the
same 500px maximum width, theme tokens and absence of internal dividers.
The card comes from the durable MCP watch, never assistant text or a promised
task plan. Submission details contain operation and agent IDs when available,
a safe idempotency key, the invoking assistant's name and the last check time.
An unconfirmed submission uses a CMA setup/task title until a real session
supplies its task title; it has no invented stream, action history or pin.
Agent status labels follow CMA's own vocabulary: **Starting**, **Ready**,
**Working**, **Needs approval**, **Paused**, **Stopped**, **Deleted**, and
**Needs attention**. Provisioning success is **Ready**; only a completed
Responses operation is **Completed**. Pending provisioning can show its last
reported phase; the card does not infer implementation or deployment milestones.

A **View in CMA** header control opens the exact agent in a new tab
only when CMA supplies a valid `callback_url`, projected as `cma_url` in
history. No destination is inferred from agent IDs or catalog configuration.
An omitted callback preserves the last supplied link; explicit null or an
invalid callback removes it. This gives users
the CMA conversation and work details while keeping the status card compact.
The checked timestamp includes the date and time so old observations are
identifiable after the tracking window ends.

A pending Responses request still reported as running after ten minutes shows
**Taking longer than usual**, with a notice that CMA still reports it as running
and the option to inspect progress or ask NyxBot to cancel that task. This is an
elapsed-request-time hint, not a no-progress detector or remote execution timeout;
`checked_at` records polling, not actual work. It does not resubmit or cancel the
request. Specific approval, connection, terminal and unavailable states take
precedence. The notice updates while the card is open and clears on completion.
At the two-hour watch deadline the card explains that automatic tracking
ended. A request waiting for sign-in retains its link and asks the person to
open it, sign in, then ask NyxBot for the result here. While the journal shows a
credential wait or pending setup the selected thread keeps refreshing history.
Confirmed creation is distinct from a task result. Other running requests warn
that CMA may still be running.

When CMA execution is enabled and the operation has a verified local Agent
reference, the **View execution** clipboard-list header icon opens a right-side Sheet within
the current NyxBot chat. The shared Agent view presents the continuous Conversation and
Desktop tabs, locating the operation's response only after its Agent binding
is verified. Closing the Sheet preserves the source chat, draft, and reading
position and disposes its live observers and desktop connection. **Back to
chat** returns focus to the composer. The Sheet can expand on desktop and uses
the full width on narrow screens. Direct `/assistant/cma-agents/:agentId`
links continue to render the same view as a standalone page.

History returns an owner/thread-scoped `cma_operations` metadata snapshot,
including settled operations whose initiating turn is on an older message page.
A successful provisioning receipt can include `first_task` with `pending`,
`waiting_approval`, `completed`, `failed`, `cancelled` or `needs_attention`.
Its card shows that task status even without a live session. Older receipts
keep the [Agent detail lookup](12-cma-sessions.md).
The transport carries this snapshot on the conversation session independently
of loaded message pages, so a pending or unconfirmed submission appears even
without an agent ID or its original reply. A live session card replaces its
normal operation receipt only when both service and agent IDs match; failed
or uncertain receipts remain visible. A consolidated live card retains the
receipt's status, request notices and metadata inside a single **Submission
details** disclosure, collapsed by default. Opening it shows all request records
together, with no per-request disclosures. **Session details** holds shared agent
information. One feature-gated
**View execution** header icon targets the newest pending request with a verified
local `agent_ref_id`, or the newest verified request when none is pending,
using its exact `response_id`, including while the card is minimised. The
**Agent:** line describes the overall agent and observer connection; **Request
status** describes each submitted request independently. Requests show pending
work first and initially
show three rows, with older rows revealed three at a time. Live cards precede
submission history, which also initially shows three cards with an older-history
control. The live card animates only the latest running action, with the overall
agent indicator as a fallback while minimised or before any running action is
reported. Other action markers and request statuses stay static; queued requests
use a clock. Reduced-motion preferences disable the spin. Cards do not render
inside replies.
While a watch is submitting, waiting or cancelling, the selected
thread refreshes history every five seconds, including after its assistant reply
settles. A provisioning request waiting for CMA credentials shows the
[reviewed connections](12-cma-sessions.md#owner-approval-for-cma-creation)
and **Allow**. For a prior all-services grant, show the
[replacement notice](../OIDC.md#app-consent-inside-nyxid) and **Allow only these**.
The earlier sign-in ends. Existing app keys keep their services and can
be revoked under Agent Keys. Mention Machine access only if it ends.
Show the five permissions, the app grant's duration even if creation fails,
and the **Access & Authorizations** destination at `/settings/consents`. Use the
card language for the full explanation. Whenever creation waits for the
owner's access, including an expired CMA sign-in, show the verified sign-in
link below the review until approval is recorded. Signing in preserves
all-services access. Until CMA accepts a creation request approved for
named services, the owner must review the list again if the required
services change or permission is withdrawn.
Only an open page repeats the
[access request](../API.md#post-apiv1usersmeapp-consentretry).
A retry never repeats an approval or creation. A missed reply leaves
the approval and progress display in place. The waiting panel confirms
approval immediately. If attempts end without confirmation, it adds that
the app can pick up access on the person's next call with their own NyxID sign-in.
With caller bindings off and no recorded approval, show one sign-in sentence and an
external button in place of the phase, including while minimised.
The next history refresh without the requirement restores normal progress.
Server polling continues independently of the page. Cards restore from
history after reload and remain in the thread that made the call. Submission
receipts never enter the global pin store. Verified live sessions retain the
pin behavior from the dedicated CMA card: unpinned cards appear only in their
source conversation; pinned cards appear across sessions and pages. Unpinning
immediately restores source-only visibility.

Approval, connection, paused, failed, timeout and unavailable states remain
distinct. A failed result download preserves an already confirmed CMA outcome.
Stopping a watch says **Tracking stopped** and explains that CMA may still be
running, since these adapters declare no upstream cancel operation. Card
metadata is retained for 30 days; encrypted result retention stays at four hours.
See [CMA operation contracts](../API_DISCOVERY.md#cma-operation-cards) for the
supported endpoints and tracking limits.

## Long transcripts

Rows re-render only when their message or the page's projection version changes,
so a streamed token re-renders the streaming row alone. Transcripts longer than
30 messages are windowed: only rows near the viewport are mounted, measured at
their real heights and the rendered row gap (display spacing scales it). Windowing
starts when a thread opens long or while the reader follows the newest message,
never under a reader who scrolled up, and then stays on for that thread. The
thread still opens at its newest message, follows a
streaming reply, keeps the reader's place when older messages load above, and
brings an unmounted row into view for a linked review card or a
`#message-<id>` link. Shorter transcripts stay whole so find-in-page works.

Workflow overviews use the transcript's existing scroll area and composer
reservation. Activating an overview summary pauses tail-follow before its content expands,
keeping the reader's place. Growth while paused offers Jump to latest; unrelated
introduction controls do not pause following. Windowed rows track changes to the
introduction's height. An appended user message resumes ordinary tail-follow;
loading an older history page preserves the reader's position.

## Optimistic user messages

The composer clears before `onSend` resolves. The page therefore carries a pending send echo from the start of the mutation until the transport projection contains the corresponding new user message.

The echo identity is count-aware. An older identical user message does not suppress the pending one; the number of matching messages must advance beyond the send-time snapshot. This keeps repeated prompts visible without duplicating the current prompt after projection lands.

The optimistic echo covers both:

- first send, while the local conversation and query identity are being created; and
- existing-conversation send, during the shorter gap before the transport emits the user message.

An HTTP failure before the stream is accepted restores the submitted message
and removes the optimistic turn. A 30-second start timeout or any post-start
failure settles the existing thread with an assistant error and resolves the
send; the composer is freed without restoring duplicate text.

## Composer

The composer is anchored at the bottom of the chat surface. The thread reserves its measured height up to half the visible viewport or 480px, whichever is smaller. Beyond that threshold, manual expansion overlays the chat without increasing its bottom inset. The opaque composer surface and fade move with the top edge.

NyxAgent uses one settings menu in the composer footer. By default, it contains
only **Thinking** (a toggle) and **Permissions**; the trigger shows the effective
access level, adding **, Thinking** only when enabled (for example, **Full access,
Thinking**), and exposes no model names. Thinking on selects `nyxagent/research`,
and off selects `nyxagent/chat`, using the same draft selection and persisted
thread-model mutation as the advanced selector. The toggle is disabled while a
turn runs or its target profile is unavailable.

The `assistant:model-controls` feature flag defaults off. Enable it through the
existing platform-admin user or cohort overrides for internal users. Flagged
users see **Model**, **Permissions**, and **Reasoning** when advertised, without the Thinking
toggle, and their trigger shows the current model name. The agent-details model selector uses the same flag. This is a UI
rollout flag; it does not change the model-selection API's authorization.

Model and permission choices open in submenus on desktop and
expand inline on narrow screens. Permissions are listed as **Full access**
(`autopilot`), **Auto** (`nyxmode`), and **Ask every time** (`ask_every_time`), without
explanatory paragraphs. An agent override remains authoritative and makes the
permission choices read-only; workspace changes cannot silently override it.
Permission changes are also disabled while a turn runs. Models use
upstream display names when present, with **Default model** for the legacy
`nyxagent/chat` alias. The routing ID remains unchanged. Model changes are disabled
while a turn runs. New-chat selections are local to that composer, passed on the
first send, and applied to any persisted upload draft before submission.

Connection selection is separate from the permission/model menu. **Agent Details →
Connections** groups accounts by service and identifies personal and organization
ownership. NyxBot's Details lets the owner edit the existing saved connection
order; this preference is account-wide and applies across agents. Eligible
personal connections still precede organization connections. Specialist Details
shows only granted connections; its Access section owns service grants and
operation/resource limits. Choosing a connection does not impose folder/database
restrictions or widen access.

For a one-message exception, the composer's **Add context** (+) menu offers
**Attach files** and **Use a connection**. The connection dialog is searchable
by service, account, slug or organization and groups results by service. Selecting
an account displays a removable chip naming the service, account, owner and
**This message**, visible before sending. It clears after successful send and
on navigation; a failed send retains it. If the selected connection becomes
unavailable, sending is refused until the owner removes or replaces it. Voice
is unavailable while a text-message connection is selected. Submission retains
the leading `/service <UUID>` and actual newline; the server binds the choice
to the admitted turn. Organization connections still require the existing action
card in Auto and Ask every time.

Composer 将明确不可执行的连接显示为不可用选项，通过 `aria-disabled` 和独立的
screen reader 描述说明原因。该判断优先采用 routing classifier 明确不可用的结果，
再检查后端 `execution_unavailable_reason`；`unverified`、可刷新的 OAuth access token
和有 fallback 的离线节点仍可选择。Agent Details 与长期 grants 保持原有语义。

The composer retains explicitly unavailable connections as unavailable choices
exposed with `aria-disabled`, visible reasons and separate accessible descriptions.
Its execution predicate first checks the routing classifier's hard-unavailable
results, then the backend's `execution_unavailable_reason`. Unverified connections,
refreshable OAuth access tokens and offline nodes with fallback remain selectable.
Agent Details and durable grants keep their existing eligibility rules.

选择只保存连接 ID；keys 刷新后，picker 和已选 chip 使用 live 数据。已选连接失效
或从列表消失时，提示重新选择或移除，在清除编辑器、持久化草稿或附件前拒绝鼠标
和键盘发送，不自动切换账号。异步 model 设置完成后、发送消息前，再次检查最新选择。
服务端仍是最终执行授权的权威。回滚只需回退前端变更，无数据迁移。

Selection stores only the connection ID; refreshed keys update both the picker
and the selected chip. An unavailable or missing selected connection asks the
owner to replace or remove it and refuses pointer/keyboard sends before clearing
the editor, persisted draft or attachments, without switching accounts. The send
path rechecks current selection after asynchronous model setup. Server admission
remains authoritative. Rollback is a frontend revert with no data migration.

不可用的选项仍可通过 Tab 聚焦；点击、Enter 及空格均不会选择它。打开选择器时
刷新一次连接（已有请求时复用），刷新期间保留当前列表。凭证到期计时器同步更新
选项和 chip；发送检查采用当前时间，即使后台页面延迟执行计时器也会拒绝已过期的
非 OAuth 凭证，并立即更新显示。节点路由仍遵循原有 fallback 语义。后端节点原因
通过固定模板本地化；未知状态统一显示节点不可用，不显示原始状态。节点名和其他
未知后端原因仅作为文本显示。

Unavailable options stay in the Tab order; click, Enter and Space leave them
unselected. Opening the picker refreshes keys once, joining an existing fetch
and keeping cached rows visible while it runs. One expiry timer updates the
picker and chip at the next credential boundary. The send guard also checks
wall time, refusing expired non-OAuth credentials and updating the display even
if a background tab delayed the timer. Node routing retains the classifier's
existing fallback semantics. Fixed templates localize backend node reasons;
unknown statuses show a generic node-unavailable reason without the raw status.
Node names and other unknown backend reasons remain literal text.

打开选择器后的连接刷新尚未完成时，列表继续显示，但激活的选项进入“正在检查可用性”
状态，向辅助技术暴露 busy 和原因描述。刷新成功后按最新缓存和当前时间重新检查：
可用才完成选择并关闭；不可用则保留对话框和原因；错误则显示 Retry。关闭对话框、
更换选项或导航会取消等待。已选连接刷新期间，发送在清空文本、草稿或附件前被拒绝，
chip 和提示均显示检查状态；没有选择连接的发送及 steering 不受影响。每次 dispatch
（包括 model 设置之后及恢复发送）均同步读取当前账号的查询缓存，避免 React 更新
延迟漏过撤销。激活时也检查当前时间，到期凭证不关闭选择器。
检查状态使用中性弱化文字。后台刷新仅更新可见文字，保留 live region 的上次结果，
避免每次窗口聚焦都播报；只有因刷新而拒绝发送后才播报检查状态，并提示就绪后再次发送。
离线时暂停的刷新同样属于检查状态：保留缓存列表，但等待恢复联网并完成刷新后才能
选择或使用覆盖连接发送；重新打开选择器不会重复发起刷新。

While the opening keys refresh is pending, cached rows stay visible and an
activated option shows **Checking availability…**, exposed through busy state
and an accessible description. Settlement rechecks the current cache and wall
time: an available option is selected once and closes the dialog; an unavailable
option keeps the dialog open with its reason; an error shows Retry. Closing,
choosing another option or navigation cancels the hold. Sends with an override
are refused before clearing text, drafts or uploads while keys are fetching;
the chip and refusal toast show the checking state. Sends without an override
and steering remain available. Every dispatch, including after model setup and
recovery sends, reads the current actor's query cache synchronously. Activation
also checks wall time, so an expired credential cannot close the picker.
Checking uses neutral muted text. Background refreshes update the visual text
while preserving the live region's last settled result, avoiding announcements
on every window focus. Only a refused send announces checking and asks the owner
to send again when the connection is ready.
Refreshes paused while offline also count as checking: cached rows remain visible,
but selection and override sends wait until the resumed refresh settles. Reopening
the picker joins the paused refresh instead of starting another one.

成功或已被服务端接纳的发送会消耗该消息的连接选择，即使后续响应流中断也不保留
给下一条消息。已接纳的恢复发送同时消耗恢复提示，避免重复提交；接纳前明确拒绝
仍保留选择、可编辑文本和原始附件以便重试。

A fulfilled or admitted send consumes the one-message selection, including when
the reply stream later fails. An admitted recovery send also consumes its notice
and action, preventing another submission of that admitted text. A definite
refusal before admission retains the choice, editable text and original uploads.

Chip 始终提供文字按钮 **Change**（更改）和移除按钮，失效前后均可直接更换账号。
这两个操作随 composer 一起锁定。精细指针设备在选择、关闭选择器或移除后，将焦点
返回编辑器。粗指针设备不自动弹出键盘：成功选择后聚焦 Change；未选择就关闭时，
若从 Change 打开则返回 Change，否则返回 **Add context**（添加上下文）按钮；移除后
也聚焦 Add context。锁定时关闭选择器，解锁后不自动重新打开。

The chip always offers a visible **Change** text button and a Remove action, so
replacing an account uses the same control before and after invalidation. Both
actions lock with the composer. On fine pointers, selection, closing the picker
and removal return focus to the editor. On coarse pointers, selection focuses
Change; closing without a selection returns to Change if it opened the picker,
otherwise to **Add context**; removal also focuses Add context. These controls
preserve focus without raising the keyboard. A lock closes the picker without
reopening it on unlock.

The composer stays in one row while empty or while its text fits alongside the
controls. It expands only when text wraps or contains a newline, then collapses
again when the text fits. In the expanded composer, the text occupies the full
upper row. Attachments sit
at the bottom left; the single settings trigger, optional voice action, and
Send/Stop sit at the bottom right. When enabled by `assistant:voice`, the voice
waveform remains available for an empty idle draft. Send is absent for empty or
whitespace-only drafts, regardless of voice availability. Non-whitespace text or
attachments replace Voice with the send arrow in the same action slot; pending
uploads keep Send disabled. Clearing the draft restores Voice. An active turn
keeps Stop available, and an active voice call retains its in-composer call controls.
The menu is bounded by the viewport and scrolls long model lists.

The advanced composer and agent profile use the selected model's
[reasoning capabilities](08-nyxagent-engine.md#reasoning-effort). A single
effort is read-only. With multiple efforts the picker marks the default,
checks the saved choice and offers a return to the model default. Unknown
effort names appear verbatim. The composer locks the choice during a turn.

### Input rules

- The textbox accepts at most 32,768 characters.
- Submission trims the whole value.
- Blank or whitespace-only input cannot send.
- Enter sends.
- Shift+Enter inserts a newline.
- Enter during IME composition does not send; both composition state and key code 229 are guarded.
- The composer uses a minimal Tiptap/ProseMirror editor with atomic inline mention pills. Agent pills show display names; attachment pills show numbered handles: `image-1`, `file-1`, and `text-1` for long pasted text. Autocomplete, plain-text paste, copy, undo/redo, and Shift+Enter are supported. Serialization preserves the existing `@handle` text contract; attachment handles still resolve before sending. Draft storage remains plain text. Undo history resets across conversation/owner changes, after sending, and when removing an upload so deleted references cannot return. Formatting controls are not enabled in this first iteration.
- Composer attachments occupy one horizontally scrollable row: square image previews and compact document cards with filename, type, and size. Long pastes show a text excerpt. Corner controls remove individual files; upload progress and errors remain within the fixed card height. Attachment mention handles remain available through autocomplete and card hover text. Adding attachments scrolls the row to the newest card; upload progress and removal preserve manual scrolling. Edge fades indicate additional cards offscreen.
- The text editor grows with the draft up to a shared maximum (92px by default), then scrolls internally. Settings → Display → Layout configures this maximum from 64px to 1600px. The expanded composer's top-edge resize handle updates the same browser-wide preference on release; cancelled drags preserve it. All existing and new chats share it, including across reloads. Explicit resizing still expands short multiline drafts; single-line drafts stay compact. The complete surface, including controls, attachments and padding, fits within 90% of the visible viewport and below the chat header without overwriting the saved maximum. Chat space stops growing at half the viewport or 480px; further expansion overlays the transcript. The index rail clears the actual composer surface even when it overlays the transcript. Arrow keys adjust the height, Home/End select its visible limits, and double-click resets it. Window and software-keyboard viewport changes recalculate the limit, keeping the grip and controls reachable. A persistent, draggable thumb appears while text overflows. Expanded controls sit 2px below the editor.
- A long one-line draft switches controls to the multiline layout before text overlaps the button.

The idle placeholder is `Message NyxID Assistant...`. During an active turn it is `Assistant is working...` and the textbox is disabled.

### Send and Stop

When idle, the control is an icon button named `Send message`. It is disabled for blank content or while the send mutation is still starting. Once the turn is active, it is replaced in the same control slot by an icon button named `Stop assistant turn`.

NyxAgent sends Stop to the durable turn resource. Direct cancels its local stream.

The controls have stable dimensions, so the send-to-stop transition does not resize the composer.

### Draft ownership

Drafts are owned by the authenticated user and keyed by screen or conversation:

```text
screen:{entryScreen}
conv:{conversationId}
```

Writes are debounced by 300 milliseconds and flushed on unload and unmount. Switching conversations saves the outgoing live draft and loads the incoming one. The first durable conversation adoption migrates an otherwise empty screen draft into the conversation key. A draft from another authenticated user is never shown.

Sidebar rows show an inactive conversation's normalized draft preview, limited to 80 characters, with screen-reader prefix `Draft:`. The active row does not repeat the composer draft below its title.

### Focus

Desktop/fine-pointer entry focuses the composer. Coarse-pointer devices avoid autofocus so opening a chat to read does not raise the software keyboard.

Explicit sidebar and New chat selections request focus. Canonical-ID repair and browser navigation can restore focus only when focus is parked. At turn end, focus returns only if the composer held it before disabling and the reader has not interacted elsewhere by pointer, keyboard, wheel, or touch. A request that occurs while disabled is held until the field is enabled, unless the reader moves on.

Restored drafts place the caret at the end.

Implementation: `frontend/src/components/assistant/chat-composer.tsx` and `frontend/src/stores/assistant-draft-store.ts`.

## Setup links in chat

Web and mobile chat render an inline code span as an ordinary chat link only
when the entire span is an HTTP(S) URL or root-relative path that the client's
existing NyxID link resolver accepts. Link labels keep their authored
destination. Other inline code and fenced blocks stay code.

NyxBot thread and group transcripts wrap
their existing message components in `AssistantLinkModalHost`. An ordinary
click on a same-origin `/connect/nyx_clk_<token>` or
`/channel-bots/connect/<platform>` link opens the shared setup component in
place. Links remain ordinary URLs: direct navigation uses the standalone page,
modified clicks keep browser behavior, and unrelated or external URLs are not
intercepted. Channel links retain only `label` and `target_org_id` query values.

The chat adapter owns link selection, the overlay, and focus restoration to the
initiating link. The connector overlay displays `ConnectLinkContent` directly
with a close button; its standalone page renders the same content. Channel
setup reuses `ChannelBotSetup` with an opt-in `stayInPlace` presentation, while
existing callers retain their navigation defaults. Completion stays in chat.

External OAuth authorization still uses the provider's window. It is reserved
during the submit gesture, and receives its recovery token in its own session
storage before navigating away. The return page can therefore complete even
when provider isolation removes `window.opener`; the chat also polls link
status. Dismissing setup while its request is pending cannot open a later
orphan window. Device-code and token entry keep their existing setup behavior.

When `turn_metadata.connect_links` arrives, web chat renders one labelled
Connect button per service from the reply's last eight issuances, using the
latest UUID for each service slug. Failed and stopped replies retain the
buttons. The targets work even if the model corrupts or omits the URLs.
Only replies with these buttons suppress model-written hosted service links.
Until metadata arrives, including while streaming, correct Markdown links
stay clickable. The OAuth popup stores only the public reference for chat
requests. See [assistant hosted connections](../API.md#assistant-hosted-connection-intent-and-discovery).

For a missing or expired request, the dialog and standalone page offer
**Open connections**. Chat references suggest asking NyxBot for a new link.
Other requests direct the user back to the original source. An expired
request with an automatic callback keeps the return notice instead. A manual
return button remains available alongside recovery. Preview errors replace
loading placeholders. Transient failures retain **Try again**.

## Workspaces

The assistant sidebar and collapsed rail show **Workspaces** beside Machines
when the [personal feature](14-guild.md#assistant-workspaces) is available.
`/assistant/workspaces` lists memberships with role and ownership. The
`workspace` search parameter opens the List. It groups work by status
and shows agents and connection health. List, Board, Map, Activity
and an individual work page share the same page width. A work page puts
goal, result, questions and messages beside plan parts, costs and runs.
The switch between them has a row of its own under the workspace name and
keeps its place in every view. On narrow screens the switch hides its icons
to keep labels readable. From 1280 px the buttons of a view sit beside the
name, below that they follow the switch.
The directory uses a narrower layout.

The optional **Workflows** view (`workflows=1`) requires the
[workspace contracts flag](14-guild.md#availability). Without it, the link
opens the ordinary workspace and the tab is absent. The fifth label fits on
a phone by hiding the icons and allowing the switch to wrap. Reads and
changes go through the [workspace route](14-guild.md#assistant-workspaces).
An unavailable service shows a retry action without sample data. A 403
explains the access denial without offering a retry. A 404 for a workflow,
version or run identifies the missing record. These rules also apply to
history verification. A temporary error loading more rows leaves the
earlier pages visible beside a retry for the same cursor. Recent
runs come from the newest work, including closed items. Their cursor and
retry state are separate from the task list. For workflows and recent runs,
**Load more** appears once a later page contains a row for the current list.
An older page can contain ordinary tasks or runs of another workflow.
Each list pauses after five more pages without a match if there is still
a cursor. If the list has no rows yet, it says more pages remain.
**Check for more results** searches only that list, shows progress and
displays the next matching page as soon as it arrives. The list reports
that it is empty only after the last page. The workspace owner, role, state
and stop notice remain visible on this tab. The list,
version and run share the board’s live update status, including reconnection
and automatic retries at the stream limit.
Links retain `workspace` and `workflows=1`. Use `run` with a work item ID,
`contract` with an optional positive `version`, or `builtin` with the library
key. The optional `example` selects `all_good` or `changes_once`. The
optional `step` identifies a node of that graph or the run. A run opened
from a version retains that version as its return destination. A run
opened from the list returns directly to the list. Opening a page moves
focus to its heading. The Workflows heading receives focus without a
visible outline. Changing only the version keeps focus on the selector.
Closing a page or step restores focus to its row or
card when available. A run gets its title from its own item even outside
the recent list.
The library, directory, recent runs, names, run title, decision version and
history can load and retry independently. Versions, questions and reviews,
and history each have a separate load button beside the content it updates.

The list shows origin, approval, a short description, recent runs and
built-in workflows. The library follows `replaces` from newest to oldest.
It groups older entries under **Earlier versions** and counts from the
first template, independent of workspace version numbers. Example steps in
the library use the same number as the heading. Broken links and cycles
stand alone. An exact hash match identifies the template version
even when the workspace started with a later template. After all workspace
versions load, a member who can create work can add a newer template unless
a built version already has its hash. Submitted and refused source still
allow the upgrade. It opens for approval. The current approval and active
runs stay in place.
The list, approved version and start form show up to two approved check
agents and a count of the rest. Recent runs omit check agents. A run header
names only agents on its own check steps. Copies with the same name keep
the shortest distinct ID ending (at least four characters) in all these
views. Comparisons include loaded pages still behind **Load more**.
Recent runs keep their names while the next directory page loads.
Unapproved copies also show an ID ending. A run whose outline name differs
from the original name distinguishes its ID against all copies. An incomplete
directory or an unavailable name calls for the full workflow ID.

A version shows example paths, what can follow each
state, roles, checks, limits and proven or stated promises. Only an exact
library version hash enables translation of names, inputs, roles and their
descriptions, steps, outputs, questions, choices, states and conditions.
The run header and back button also require the workflow name to match
the library entry.
English preserves the library wording. The page uses the state's name even
when its library block has a separate `phase`. A proven promise gets a short
heading when its ID and exact wording match the library statement, whoever
built the version. **What exactly is proven** reveals the original sentence.
Authors' statements stay literal. A proof covers program behavior, never
the quality of a review.
Approval shows the role assignments and owners of check agents. The version
and approval form show any role required within a department. This role
is read-only. Changing the department clears it. Start builds fields from
the version's inputs and preserves the types of answers.
A yes/no input starts blank. The first question mark in either script ends
its label and the rest of the description becomes help text.
A nonblank number must be a whole decimal integer between −9,007,199,254,740,991
and 9,007,199,254,740,991 inclusive. Start and assignment drafts stay in
memory per version while the workflow is open. Closing the form or
publishing another version keeps them. Success clears only the submitted
draft, preserving later edits and drafts from a different assignment link.
A failed request belongs to its own form.
The form closes when the person loses the right to submit.
When the complete library has no reviewed templates, an approved reviewed
version explains why it cannot start. A failed or pending library read
leaves the start action available.
The inputs are visible before approval. A new input type uses plain text
for server validation. Assignments are checked again on each edit. No
approval can be submitted with an empty candidate list. A pending action
or verification blocks a second submission immediately.
Mixed lists mark each promise as proven or unproven. Only a fully proven
version gets the overall badge. An active workflow opens its approved
version when the version and approval hashes agree. Archived workflows
show their state. When a newer version exists, the list names both versions and pairs the
template number with the approved version. The directory alone cannot
show whether the latest version is ready for approval.
Changing approval affects future runs only. A built version can be
approved with unproven promises. The approval form counts
and lists them before submission. When the overall proof is false but
every promise claims proof, both views mark all promises unproven.
Departments with unknown routing are unavailable. Guild’s independence
refusal marks the role it identifies and preserves the other choices.
Ordinary role pickers group agents that run checks last. Selecting one
explains that it also needs a model to fill the role. Check pickers retain
their department groups. A fixed reviewer or
check runner cannot also do the work. A department can fill independent
roles because different workers claim them. A decision needs an active
member with at least the effective member role. The judge in a reviewed workflow
must be a named agent who runs none of the checks. The form checks required
values, command and report support, connection and permission to start
for both manual assignments and prepared links. A missing choice or
conflict appears at the affected role.

The workspace map viewport groups steps by `wave`. Fit respects the same
20% minimum as manual zoom, including on the work map. On a run, planned
cards show the planned state alongside the role. Examples show planned
steps and their assumed outcomes. Order numbers start at one after Start
at zero. Step details distinguish the outline step and version that issued
the order. Parallel orders of the same step are separate. Repeats use the
outline step within its version across waves. A superseded step retains
its outcome and points to the replacement by node ID. Arrows connect adjacent
waves, even when a parallel group wraps onto several rows. Longer
dependencies and repetitions have separate local references. Keyboard
activation and the unscaled **Step list** expose the same assignments,
dependencies, parallel steps, check types, waits, repeats, replacements and
evidence. Checks show the raw output hash, byte count and command hash
when available, and the short ending commit ID with a full copy action.
Only explicit `timed_out` shows **Stopped at the time limit** on the card,
in the list and in the dialog. Exit code 124 alone is an ordinary failure.
A check ordered for a specific commit also needs a matching ending commit
to pass. Check reports keep their line breaks even on failure. A missing
or blank report shows the reason for failure when supplied. Work evidence uses
output descriptions and folds long values. Only HTTPS addresses without
sign-in details become links. On runs the graph, list and dialog show
the actual decision. The outline graph shows which choice continues work.

A run explains its ending by state and reason and shows any detail as plain
text. A `contract` end distinguishes a result from a stop without one.
If a stopped run with an ending reason has no visible open points, the
page directs the reader to the steps only when the complete graph shows
the final order. The access loss message covers every kind of starter.
A work limit names the depth, direct children or all descendants when known.
The stopped run and its work item show open points before earlier merges.
They keep step, reason, findings, report and commit even on incomplete rows,
link work keys to their items and flag hidden, omitted or shortened content.
A full commit ID links to GitHub only when the graph is complete and all
change links (`values.link` in work evidence) identify pull requests in one
repository. Query strings and fragments do not change the repository.
Otherwise the ID remains copyable.

For an open run, the graph, step dialog and step list match each step to
the Board's open questions by work item and, when present, question ID.
They name the person and action and link to the question. Only a recipient
who can respond sees **Waiting for your decision**.

Run details explain [order counts and run states](14-guild.md#assistant-workspaces).
History distinguishes workspace stops and resumptions from the end of a run,
keeps unfamiliar event names as text and shows the object or marks it erased
when the service sets `erased`. An answer names its order and outcome
when the graph identifies the step. A turn names the preceding answer
it processed when the adjacent entries identify it.
**Verify history** reloads the run and graph first. A match requires the current head
and one result per entry from one through that head, each following the
chain or erased. A match shows the number of entries checked. The individual
results open on request and expand automatically for a mismatch.
A finished step gets a green mark only for a successful
known outcome. Contradictory evidence overrides a successful outcome.
A failed state or outcome also takes precedence over positive check or
review evidence, including in the evidence line itself.
The evidence line shows **Passed** or **Approved** only for the matching
outcome. A check must pass with exit code zero and a review must approve.
A `changes` outcome shows
**Changes requested**. Open and canceled steps show the command or findings
without a verdict.
The list distinguishes sequence, ordering and use of a
result even where the graph summarizes a long list of connections. Unknown
step, state, wait and evidence kinds show their label without enabling actions for them.

Questions preserve single line breaks on the work item and in the dialog.
A decision lists failed checks on the same result above its text in both
views, even when the version cannot load. When
a plan decision offers another plan, selecting that choice reveals an
optional note of up to 2,000 characters. A failed answer keeps the note
visible and sends it again with the same choice even if the graph or version
fails to reload. Changing the choice leaves the note out of the request.
When the last plan question omits the return choice, the continuation
hint remains and the note field stays hidden.

Question dialogs normally give long Markdown text at least 60% of the
viewport height. The text scrolls independently of the answer controls.
On short, narrow screens, including when the keyboard opens, the text
area shrinks first. The dialog can scroll to keep the choices, text field
and buttons reachable. Short landscape windows place the controls beside
the question.
When a question repeats the work goal exactly, the work page
shows the text once with the question and keeps any acceptance criteria.
A closed question offers exact choices as buttons followed by confirmation.
Other questions allow free text even when suggestions are present. The outline graph
and the question show which answer continues the work when the version and
a unique outline step identify it. The step number takes precedence over
the name. If either the step item or graph node omits its outline step
number, their names must match. Without a number, the outline lookup
requires a unique name match within the relevant state, role and options.
Orders from a different version never borrow the current version's release
or labels. A library hash match enables
translated decision labels and continuation hints. The reply always uses
the original choice. Runs, checks and decisions omit the warning about
unassigned work. A run cannot be assigned or restarted.
A decision cannot be assigned or resumed. Check assignments stay bound to
their command. The item editor offers only the title for runs and steps.
Cancel remains available under the usual rules. Copy creates ordinary work.

The optional `item` opens the goal, result, runs, messages, comments,
child work (plan parts) and questions. **Facts to report** lists the
[expected values](14-guild.md#expected-values) of open work with readable
names and their descriptions, and marks the optional ones. Once there is a
result the section is **Reported facts**, sits after the result and shows
each answer beside its question, or **Not reported**. Values that nobody
asked for follow at the end. All of them are plain text. Goals, criteria,
results, comments, messages, questions and department instructions show as
Markdown through the chat's sanitized renderer, with raw HTML as text and
headings below the page's own. Text that a person approves word for word
stays plain. A notice with an additional `ask`
opens the answer field only for its current recipient on an open question
on that item. A linked decision opens the current recipient’s form with
no choice selected. A link with `workspace` and `ask` alone opens a workspace-wide
question under the same checks. If the linked question returns 404, the
message identifies that question and the rest of the page remains usable.
Opening a link sends no answer. Links work at phone widths. This page
is separate from Sandbox storage.

Private chat shows a [workspace request](14-guild.md#answering-workspace-asks)
on its own row, with the sender, title, question, burst count when grouped,
and an **Open request** link. The card language controls the labels, fallback
names and shortening note. The original question remains plain text.
The link uses only the structured IDs on the event.

In the Agents list, agent details, Map and Activity, match the agent ID
to the [agent directory](14-guild.md#map-reads). Show the current
`runs_with` model, effort and permission on one tertiary line separated
by middle dots. Truncate with the full text in the title. On Team, place
it below the computer label. Omit missing parts and empty lines. Use
**Default model** for `default_model` and keep the historical model on
each run separate.

**Chat** opens a right-hand panel over the current workspace. The workspace
keeps its selection, filters, scroll, map position and live updates. The map
remains interactive beside the panel on desktop. Links between the directory,
workspaces, tasks and views keep the same chat open. On phones the panel fills
the available height and traps focus. Close, Escape and Back dismiss the panel
without leaving the current view and restore focus to the last opener when it
still exists. **Open in full page** opens the same chat in the assistant.

Each panel send or retry uses the current route's `workspace` and, when
open, `item` for the [private turn](14-guild.md#assistant-workspaces).
If you switch workspaces while a reply is running, guidance sent to that
reply omits the new selection. The next message in the same chat uses
the new workspace. The directory and full-page chat send neither identifier.

The optional `chat` parameter addresses `agent:<local agent ID>`, an exact
`nyxa-…` conversation or the private `setup` draft. Opening adds one
history entry. Switching agents, selecting their latest thread and adopting
the first conversation replace that entry. Reload and direct links retain
the selection. The panel loads on demand and shares the chat page's thread,
live updates, access checks and [draft keys](#draft-ownership). Closing it
releases its subscriptions. A stale agent link never selects another agent.

Use only the signed-in person's [Map chat targets](14-guild.md#map-reads).
Team and Work use their own snapshots. The agent and department lists, work
details, questions and Activity match workspace agent IDs to the paged Team
response. Setup results can open their source conversation. Keep work
messages, answer controls and links to other destinations separate.

A writable work detail offers [a message to the working agent](14-guild.md#messages-to-a-working-agent)
or a comment in one field. Keep the draft on refusal and make posting it
as a comment an explicit choice. Show the recipient and any pickup status
in Messages, including the returned row before a list refresh completes.
For a comment on open work with a running NyxID agent, show “The agent
reads this before it hands in its result.” For waiting work and for CMA
and other connected agents, even during a run, show “The agent reads this
when it continues.” Without an agent on the work, show “People and later
runs can read this comment.” On any closed item, the comment field says
“This work is finished. Agents won't act on new comments.”

When a complete directory is empty, explain how agents work together on
goals. With setup and NyxAgent available, **Set up with NyxBot** opens a
private, editable first message. Keep this draft separate from the user's
other drafts and out of the URL. Only Send starts the chat, which can use
credits. **Create it myself** asks for a name. **More settings** contains
the suggested work item prefix, starts, and any organization and access
choices. A rejected prefix opens those settings with an editable alternative
and waits for another submission. An empty board points to sharing an agent
and, where supported, connecting a computer. Explain that unassigned work
waits until an agent can take it.

Before creating, assigning or starting work, show who pays, how credits
are used and the [spending limits](14-guild.md#assistant-workspaces).
Wait for the initial reads before a start. Show unavailable information as
such. A person with no available credits gets a link to **Billing**. Only
check the person's own funding and organization funding they can manage.
Translate known service failures and question instructions. Explain what
to check before retrying a failed run. Preserve the
original work, answers, agent explanations and runner commands.

An unresolved **Create work** request keeps its [request key](14-guild.md#planning-and-invitations)
in this tab’s session storage for ten minutes. Reloading never submits work
by itself. Only the same account sending the same work in the same workspace
can reuse the key.

Show [current waits](14-guild.md#waiting-for-an-agent) beside work, open
questions, agents, both Map views and activity. Keep an owner's count and
local estimated restart time private. Shared views explain whether the
agent is busy or has reached its owner's limit. A capacity hint refreshes
the board without advancing the event cursor.

List, item details, activity and both Map views show a calm status line
for an [administrator stop](14-guild.md#administrator-stops), with the
reason as text and reassurance that nothing is lost. Keep history, chat,
access lists, invitation revocation and **Manage sharing** for withdrawal.
Hide posting, planning, answering, invitation creation, sharing and editing.
A live update restores controls according to current role and state.

The directory shows active workspaces first. Within this list, entered
workspaces precede those open to the organization. Each group sorts by
descending workspace ID, which carries creation time. `entered` is a boolean.
Archived workspaces have a separate, initially collapsed list with its own
page size. The directory offers personal creation and organization creation
for the organizations returned by the receiver. Effective role and state guide the
controls. Viewers have read-only access. Only admins and owners see workspace
settings, which include **People with access** and invitations. Show unfamiliar
organization access as **Unknown**. Missing access on an existing organization
workspace means **Invitation only**. A rename leaves access unchanged unless the
administrator explicitly selects another setting.

Only owners see **Archive workspace** in settings and **Restore workspace**
in the archived list or on an archived board. Read the revision only
when a list row is opened. Explain what continues, which questions and invitations
end, and how to stop open work first. Explain what to check after restore.
Show the same consequences and the one signed action in private chat.
See [workspace actions](14-guild.md#assistant-workspaces).

In Ask every time, the [workspace approval](14-guild.md#review-rounds)
shows the title, goal and criteria or the exact question as plain text.
Show the recipient, workspace and any reviewer and revision limit. A long
request opens in full before Allow becomes available. Preserve line
breaks and spacing. Older cards without a preview retain their summary.

Under **People with access**, show the stored role and only the changes
offered by the [role review](14-guild.md#leaving-and-switching-agents).
Explain the proposed role before confirmation. The page and private chat
both let the last owner choose **Hand over and leave**. Show a single
successor by name and leave multiple choices unselected. If only the
promotion succeeds, say so and require a fresh review before another try.

Workspace settings let an administrator or owner edit starts, how work
can be split and, in a credit workspace, [spending limits](14-guild.md#assistant-workspaces).
Show **Levels below a goal** and **Parts of one step** when the server
supplies the respective [split limits](14-guild.md#workspace-setup-in-chat).
Explain each field and show the agent limit in the same help text when
the entered value exceeds it. Preserve existing values outside the editor
range. Save only edited limits.
Label the actual rolling window. Show the highest allowed value from the
deployment meter when available. Only starts offer **No limit**, where
supported. Manual creation and the setup editor use the existing starts
range. Show the cost implication and every old and new value on the
signed-in chat action. Keep reviews that change split limits distinct
from spending and start-only reviews. A page that cannot display the
whole change offers no confirmation.
For work held by a limit, prefer the item's reported limit, its scope, visible use and time
when room returns. Fall back to the full meters in Activity and work
details when a precise reason is absent.
Offer settings only to people who can change the workspace start limit.
When adding agents to an existing runner file, copy only the `[[agents]]`
sections and restart the runner. For an existing agent, explain how
to edit `name`, `description` and `offered_by` while keeping its ID.

Workspace settings let an administrator or owner choose a coordinator.
Explain its workspace-wide read access before saving. Both the coordinator
picker and the department lead picker disclose any new permission to create
work. If only the agent’s owner or an organization administrator can grant it,
show who can do so under **Agents** and allow the appointment without it.
An unavailable agent stays blocked. Show a neutral **Saving…** while
publication is pending, including after a repair. Keep appointment disabled
until the share is ready. Show [the repair action](14-guild.md#departments)
on an existing lead or coordinator to the person who can grant creation,
including an ordinary member who owns the agent.

Personal computer agents show **Not connected yet** until a first contact,
then **Last seen a moment ago** for the first minute and the local date
and time thereafter. **Create work** names the computer by its owner.
Connection health and assignment obstacles remain separate.

Keep the viewed revision while an assignment, start, resume or
cancellation dialog is open. On a revision conflict, close the dialog,
read the item once and show its current status in one sentence.
Leave the next action to the person.

Show **Remove from workspace** on the agent panel when the service
supports it and the person owns the agent or administers the workspace.
The button opens a question that explains the effect on work. It also
says when the workspace needs a new coordinator or a department a new
lead. Nothing changes before the person confirms there.
Keep removed agents together in one collapsed **Removed agents** list.
Show the removal time and the member's name when available. Only admins
and owners see **Bring back** outside a stop. Explain that the computer
may need to share the agent again. Hide these actions on older services.

An open question or review offers a response to its recipient. For an open
request to an agent, the item shows what the agent was asked and the local
date and time of the request. The current review also appears under the
reviewer. List links the agent's oldest loaded request to the item. When
the key is unavailable, the line refers to a work item. After ten minutes
the line shows a future handoff time and the contact's name when available.
If the contact made the request, the line says when it ends without an answer.
The line updates at both deadlines without a reload.

A failed task shows its reason under the title in the List and on the Board,
at most three lines. The task page shows the whole text.

On closed work, **Time taken** measures the interval from the first
agent’s start to `closed_at`, even after a handoff or restart. The List,
Board and task page use the optional `first_agent_started_at` on the
work item without fetching runs. When it is absent, the task page uses
the run history it already loads, oldest first. It shows no durations on
open work or when either endpoint is missing, invalid or out of order.

Once all pages are loaded, **Working time** adds up the runs held by
agents and people within that interval. The page rounds down elapsed
time and the sum of run durations to whole seconds. **Waiting** is the
difference between those displayed values, including gaps between runs
and review after submission. Omit both parts of the breakdown if the first
agent run does not match the start, or any run lacks a valid start or end,
ends before it starts, overlaps the next run or ends after closure.

On open work, show **Edit** to a planner in a writable workspace when the
item has a revision and the server reports `edit_work`. The dialog keeps
the title, goal and individual acceptance criteria at the opened revision.
If the identity check for a planner fails, the dialog keeps the draft and
offers **Retry**. **Save** stays disabled until the page confirms permission.
On a conflict show the latest text alongside the draft. Let the person
keep their changes against the new revision before saving again. Closing
the dialog with Escape or a click beside it keeps the draft while the item
stays open; **Back** drops it. If a later read of the item, the workspace
or the work list fails, show the problem with **Retry** and keep the page
and the draft. A refusal closes both. The page keeps cached content hidden
until the refused read succeeds, even if a retry fails for another reason.
The same rule applies to each Board status, the Board’s open requests
(`waits`) and claimants (`team`), search results and [Map reads](#map).
A successful work list alone cannot restore them. **Retry** resumes a
failed next page at its cursor. The Board and Map show one alert for
access refusals across the workspace, work list, identity, directory and
current view. One click retries all refused reads together, including
the Board's shared chat directory. Show **Loading…** until the retries
finish, then show the remaining failure or restore the view.
If the work ends meanwhile, the dialog says so and disables **Save**.

**Start again with the new text** is selected by default during an active
agent run. If the agent takes no messages, a warning appears beside the
choice. Without a restart, the page saves the text and asks the service
to tell the agent. When the page cannot confirm that the agent accepts
messages, it explains that the next run gets the text if the agent cannot
receive it now. Offer no new start when a person holds the run.
The item and chat card show whether the service woke, notified or restarted
the agent. For `next_start`, they confirm only that the new text was saved.
The work can still be held, need a decision or have failed. A refresh that
shows closed work or a pending decision clears the delivery notice.
An absent or unfamiliar `effect` keeps the usual save result.
A live update with unchanged text advances the revision without a review.
A 412 always shows the latest text beside the draft and ends any retry.

When a save returns `agent: "not_told"` with `reason: "cannot_hear"`, the
dialog stays open. It confirms the save, explains why the agent continues
with the old text and offers **Start again with the new text**. A private
chat edit shows the same warning and restart button beside **Open work**.
When an approval card disappears on confirmation, a notification keeps
the restart button available. Restart reuses the original edit and key.
Closing the notice sends nothing.

When a planner opens **Edit** for an active agent that takes no messages,
**Start again with the saved text** is available while the text is unchanged
and restart is selected. **Save** stays disabled until the text changes.

Only a successful reply to the edit confirms the save. If the reply is
lost and a newer revision matches the submitted title, goal and criteria,
the dialog says that the save and delivery are unconfirmed. Another
planner can save the same text. If the person clicks **Save** again before
the live update, a 409 `idempotency_in_flight` or a 429 leaves that same
edit unconfirmed. When the save succeeds but delivery fails, the dialog
confirms only the save.

In both cases the retry uses the original request and key. Its description
and button reflect the original choice to **Tell the agent again** or
**Start again with the new text**. If the text changes again, the dialog
shows the latest version for review before another submission. See
[Messages to a working agent](14-guild.md#messages-to-a-working-agent).

A private chat edit shows the work key, revision, exact proposed text and
any restart request. Show an empty criteria list as removal. Only the
signed-in person's click on the button or approval card saves the edit.

On open work with a known reviewer or lead review and a revision, the
originator, department lead, administrator or owner can **Change reviewer**
in a writable workspace. While the dialog is open, read the agent choices
for this item with `may_start_for`, as for **Assign to**. Both dialogs
use the owners from the loaded pages and hide choices after a refused
read. Exclude the current reviewer, the one the item names if the review
has moved on, and anyone who did the work, including on earlier runs.
During an open review also exclude paused agents.
The dialog identifies the selected agent's owner.
It asks the person to look again if the work changed while it was open.
A member can choose themselves unless already reviewing. **No review** is
available only before a result awaits review. See [Review rounds](14-guild.md#review-rounds).

Translate the reason a question moved and keep any agent note in its original
words. For a queued offline assignment that can be reassigned, show the
reported deadline in local time or the approximate default if absent.
On the list and item page, keep the offline status but omit **Reassign work**
and reassignment advice for any workflow step with a named assignee.
Unassigned steps keep their usual routing options. Use `closed_at` or the map's
`closed` flag for an unfamiliar work status. Start and assignment still
require their specific statuses. When the count is available, **Search comments** searches the discussion.
**Open at this comment** opens a link starting at that comment without the
search text. **Show all comments** returns to the whole discussion.
A [comment can name agents](14-guild.md#messages-to-a-working-agent) when
the item offers that option. On closed work label the names **Mentions**
instead of **For agents**. On completed or canceled work with a revision,
people who can create work see **Continue as new work** on each comment
that names an agent. Open **Use as new work** with the first named agent
selected, subject to the usual assignment checks. Prefill the editable goal
with a line identifying the source by key and title, then the exact comment.
Let the person change the goal and recipient before **Create work**.
On failed work, point to **Start again** when available.

A [restart pause](14-guild.md#assistant-workspaces) offers **Resume work**
with a warning that earlier actions can repeat. A new pause requires a new
confirmation. The receiver enforces each action. A refusal explains the reason and refreshes
the view. Before assigning an agent the
form identifies the payer. Keep an allowed agent with an unfamiliar
obstacle in the picker and flag a possible wait. A passed question can
cite an offline agent or a missing connection without guessing which.
The organization pays for its own agents, and an
agent's personal owner pays for theirs. The page never displays platform
administrator controls. Text is plain, including results and comments. Each
account and login has its own queries. A single stream invalidates views
without polling. Use the [change hints](14-guild.md#assistant-workspaces)
to refresh only the lists an event concerns. Start the first refresh after
200 ms and subsequent ones at least two seconds apart per query. Include
the last change even if a read is still in flight. Only work item, run
and contract changes narrow the refresh. Any other change in a batch, or a missing or
invalid hint, refreshes the whole workspace, including open dialogs and
the directory. A gap does this immediately. A hidden tab starts no reads
and catches up once on return.

Views share a query for identical reads, keeping different filters and the
[Team history bound](14-guild.md#map-reads) separate. Start up to six reads
at a time in arrival order. Retry a GET once on 502, 503 or 504, after
`Retry-After` of up to five seconds or a random 400–900 ms otherwise.
Keep visible data during the retry and retain access checks on every read.
Writes bypass the queue and never retry automatically.

Each connection has 15 seconds to receive
its first live notice. A silent stream closes and shows Reconnecting while
the browser retries from the last position. A live stream can stay idle.
After it ends, reopen at once, at most once a second. Only failed
handshakes back off, doubling from one second to 30 seconds. Respect a
longer retry delay from the response or a renewal signal. A live signal
resets this delay.
At the [live update limit](14-guild.md#assistant-workspaces) the page
explains automatic retries. Increase the delay with jitter while refused.
Pause those retries in a hidden tab, retry immediately on return and load
the board and directory once the stream is back. An upstream renewal with
a cursor retains the local capacity stream and needs no reload.
Changes follow the [request key rules](14-guild.md#planning-and-invitations)
and refresh the board on success or a stale revision.

### Personal CMA links

Keep an open **CMA agent** dialog, its draft and any running creation in
place as workspace connections load and when the first agent joins. On
close, return focus to the **CMA agent** button, or to **Add an agent**
when that replaces it. Progress names the step that CMA is working on, so
say “Preparing the Sandbox.” until the next step starts.

The [new agent form](14-guild.md#personal-cma-agents) asks for a name, system
prompt, explicit rules and 1, 7, 14 or 30 days. Trim the name and check for
controls and both creation limits before confirmation. Allow up to 64
characters and 80 UTF-8 bytes, about 26 Chinese characters. Offer a new
Sandbox first when available. Before confirmation show CMA usage, for example
“You use 5 of 8 CMA Sandboxes. Paused ones count too.” If the count is
unavailable, including a null count, explain that the limit could not be
checked and keep **New Sandbox** selectable. Block on a known full quota or
an occupied place.
Distinguish a confirmed Sandbox from an earlier creation still holding the
place. Show that warning on a failed or cancelled job too. Link to the
catalog management address. Refresh the Sandbox list and quota when the
page regains focus, even within the first minute. Do not poll the list.

Use **In an existing Sandbox** with the Sandbox name. Load its places on
expansion. Append the place name if there are several. Reserve “workspace”
for the team. Say “Agents in the same Sandbox share its files.” A paused
Sandbox can start again. Never change the selection silently. Keep
**Use one I already have** below the form.

Explain who pays, owner-only assignment, the connection change if any, the
rules and chat visibility below. Permission lasts from grant. Unlinking
leaves the agent in CMA. Keep one request key for the same submission across
retries and reloads. Release the matching key when progress or history reports
that job ready. Offer **Create again** with the draft after a definite
failure or cancellation with no possible agent. There is one exception for
a known agent. The [worker verifies the agent's own status](14-guild.md#personal-cma-agents)
before reporting `cma_agent_start_failed`. On this final result at the agent step
with an ID, no permission and no registration, show the ID and explain that
CMA could not start the agent and NyxID did not link it. Show
**Manage Sandboxes in CMA** when the catalog supplies a valid link. Offer
**Create again** in the original workspace. The person must confirm the new
creation and the current Sandbox choice must still be available.

Release only the key from that job’s receipt. If the confirmation reply was
lost, verify the job ID and result with the saved key on the next matching
submission. Start another job only after the person saw **Ready** or chose
**Create again** for that exact job.
Reading history alone preserves an unconfirmed key. Resume running and waiting
jobs. Automatically open a finished job marked `check_first` only when it is
the newest request. If a new submission after **Create again** is refused,
keep the draft and the new refusal visible. The previous job stays available
in **Recent requests** without reopening automatically. When an
agent may already exist and the result is uncertain, warn the person and
show **Use one I already have**.
Show the agent ID on failed or cancelled jobs. When CMA reports an agent
after cancellation, explain that linking stopped and refresh the inventory.
Refresh progress if the review reports that the agent was deleted.
At the 24-hour deadline name the known agent and show the
granted expiry or unverified access. A key conflict opens **Recent requests**.
At the creation limit show jobs in progress across this person's workspaces.
Identify each workspace and open the selected job in its own workspace,
preserving the original draft. Refresh the list after cancellation.
Keep progress in the workspace with elapsed time, observed phase and cancel.
Use “Creation may still finish in CMA” when cancellation is uncertain and
there is no agent ID. For a cancelled or expired job with a held place,
continue [limited progress reads](14-guild.md#personal-cma-agents) even if
recovery finds the Sandbox before it reports the agent ID.
For sign-in open the supplied login link on a click and keep polling the same
job automatically, including when CMA requires credentials before admission.
A poll due while the tab is hidden waits for the tab to become visible.
Keep the elapsed time and **Cancel** visible. Show a fresh review
with the current workspace, owner, role and place when requested. A long
sign-in can use up the 30 minutes for permission. After dispatch of permission,
offer **Continue** for a new session without requesting a duration.

When [personal CMA links](14-guild.md#personal-cma-agents) are enabled,
**Add an agent** offers **CMA agent**. Show the current rule set and require
explicit agreement, with a choice of 1, 7, 14 or 30 days and the expiry date.
Full access never asks. Guarded starts read-only and asks when an action needs
more access. Change rules in CMA. Before confirmation explain that prior chats
can influence work, later chats can see it and workspace participants can read
final answers. Distinguish a grant from workspace readiness. Show both names
when they differ. A successful lookup with no unique match means waiting
for CMA. A failed lookup shows the error. A paused registration
means the agent is linked but cannot take work yet. Show daily usage,
end reason, stopping progress and separate stop and unlink controls. Explain
 renewal next to the active expiry. Offer Renew only after permission ends.
 While stopping, an active link can still be unlinked. A cancelled link presents as Not linked with
 Link agent even if an earlier grant exists. A replaced agent cannot be linked
 again. A permanently closed link directs the person to choose another agent.
 An agent deleted in CMA appears only while its link is active, says that it was
 deleted and offers no link or renewal.
Only for rows marked `cma: true`, the **Remove from workspace** dialog on the
workspace page explains that the agent and its Sandbox stay in CMA.
If the agent was removed from the workspace, explain how to share it again.
Show **Ended** for an unknown end reason. Allow renewal when an owner-only
grant has ended and stopping is done. For other unknown values show **Unavailable**.
On the page and in chat, keep **Unlink** available for an active link and
**Stop taking work** for a reported active grant, even with unfamiliar access.

Before agent selection, explain when an administrator must connect CMA or
when the connection is disabled. Keep stop and unlink available. Offer
**Connect CMA** to workspace owners and administrators for earlier links.
If confirmation will connect CMA, say so alongside the rules on the page,
in chat and during setup.

A CMA action card loads its review from the signed-in owner's session. Link and
renewal require explicit agreement to the current preset and show the same
expiry, owner-only access and two privacy notices as the page. In Ask every
time, the owner accepts or denies the proposed ending on the card. In Auto
and Full access, show the named agent and workspace with one Stop taking work
or Unlink button. Show the current response only after the click succeeds.

The proposal team picker includes the owner's CMA inventory when available.
The diagram identifies the agent by its CMA name. Review shows the existing
preset and both notices. A CMA confirmation counts toward the team choices
and approves only the agent's place on the team. An organization specialist
requires its own publication decision. After the workspace is created, the proposal presents
the personal link decision with duration and date. Pending or paused registration
is distinct from an outstanding permission. Retry only checks registration.

### Workspace setup requests

The [connected app review window](../API.md#connected-app-review-window)
opens one private card at `/assistant/review/requests/{id}` or
`/assistant/review/plans/{id}`. Wait for the signed-in account and preserve
only that path and optional `?popup=1` across sign-in and MFA. Replace
the sign-in entry in browser history so Back returns to the app. The owner sees
their account, the requesting app, the deadline, the destination, all
changes, who pays and what the app can read. Other accounts see the usual
missing page. Keep all agent confirmations, version and digest checks.

When access changes on a new workspace plan, **Refresh review** requests
a new version of the same plan. Show the updated access and require fresh
confirmations. If an older server rejects the refresh or decline option,
keep the card open and let the owner try again.

Show each specialist’s instructions and access before their individual
confirmation. When an edit ends app tracking, replace the review with a
link to confirm the revised plan in the owner’s private chat.

Require a fresh key or pointer press with the final detail and controls
visible in a focused, stable window. Losing focus, resizing, moving the
controls or changing the review cancels the press. A saved approval or
decline closes a popup. If it stays open, show **Done. You can close this
window.** A failed save stays on the page. Only a normal tab offers the
checked return address after a decision or browser Back. An expired
review or a decision made elsewhere leaves the popup open without either
control.

See a [setup request at 480 × 640](img/workspace-review-window.webp) and
a [workspace plan at 360 px wide](img/workspace-review-phone.webp).

A signed-in person with `assistant:workspace-requests` opens
`/assistant/workspace-requests/{id}` to [review a set of requests](../API.md#workspace-setup-requests).
The page shows the same missing page for an unknown ID, another person’s
ID or a disabled feature. It names the app or agent key that asks, or NyxID
itself, and lists the requests in order. Both review surfaces say that
the requester can read each response, including any new signing secret.
Each entry explains the change and shows its targets and every body
field as plain text. The page pairs each
workspace ID and direct computer ID with its name. For an external computer
ID, the connection names the new or existing computer it refers to.
The page shows permissions in words, push addresses and instructions in
full, and unfamiliar fields by name with their original values. It receives
no signing secrets or workspace responses.

A coordinator change names the agent and explains that it and the service
that runs it can read all work in the workspace. Removal leaves the
workspace without a coordinator. Each workspace limit shows the current
and proposed values and marks a default. A schedule shows the time and
zone, the next start in the person's own zone from the server instant,
the title, goal and recipient. Show the current and proposed settings on
a change, including who set it up. A restart can leave another person's
stop in force. Explain that possibility and omit the next start until the
service confirms the schedule is on. Show retained failure settings,
roles and unfamiliar fields under **Stays as it is**. Show defaults for
omitted fields. Without an assignee, explain whether a coordinator will
assign the work after all changes in this list. Distinguish an archived
workspace from a department this list archives. An earlier restore
makes an archived department available for the schedule. Name any
agent chosen for work or review that takes no work. A stored target
does not prevent switching the schedule off, renaming it or changing
its time. If a replacement drops a limit or required review, name each
missing setting. Show the name and both values of each raised limit
and say when the required review changes. In each case, explain that
the app needs to send a corrected list.
For an agent that signs in by itself, show its name, description, key
name, access and permissions. Department access includes the owner,
direct members and people who own an agent in the same department.

Department limits use readable labels with units for time and spending.
Creating a department without a simultaneous run limit shows the default
of 10. An update shows only the changes requested, including explicit
`null` values that remove limits.

While the request waits, **Approve** and **Decline** apply to the entire
list. Waiting requests expire after 24 hours. If a workspace, computer,
department, agent, member, schedule or key cannot be read, the affected
request names the kind of target and shows its ID when available.
A missing registration shows the external computer ID.
In either case, or whenever the review has no digest, the page offers
**Reload** and **Decline** only. A confirmed change to a workspace,
schedule or department revision ends the request as **Failed** with
neither decision available.

Approval sends the digest of the visible review. Both buttons stay disabled
while the decision is in flight. A changed review loads again and needs a
new decision. The page follows delivery while NyxID sends the requests and
shows the status of each entry. A failure distinguishes a refusal, a changed
revision, an unknown outcome and an expired approval. Explain which
requests took effect, which were refused or left unsent and that the app
can send a new list. Direct people to workspace settings for a raised
or removed workspace limit. When Workspaces refuses a schedule with
`person_required`, explain that this page cannot approve the change
and the person can edit the schedule on the workspace page. If approval expires,
the page says whether anything was sent and asks for a new request only
for the unsent entries. After a decision, a valid `return_to` offers
**Return to the connected app**. Only a press leaves the page.

### Proposals in private NyxBot chat

A [workspace answer](14-guild.md#answers-from-a-private-chat) shows its
whole proposed text as plain text. Only **Send this answer** or the
owner’s exact confirmation with the draft code sends it. A question
notice with a reply code explains how to send a listed choice or the
owner’s own text and keeps its link to the question. If confirmation
requires a person, direct them to answer on the workspace page.
Show the code and its seven-day lifetime
in all three languages. An expired code or draft links to the question
when available and otherwise to Workspaces.
Render only the server’s confirmed outcome as success.

With the personal `assistant:workspace-setup`, Workspaces and NyxAgent
features enabled, a private NyxBot thread shows its server proposals below
the transcript. The most recent proposal opens first. A private personal
specialist chat also shows the owner's [answer cards](14-guild.md#answers-from-a-private-chat)
for workspaces the specialist coordinates. Wait for history.
A negative `workspace_cards` hint skips the list until a new history or a
workspace event indicates a possible card. Missing hints retain compatibility
with older servers. Workspace changes wake the affected chat and pending
setups. A matching workspace cursor across live connections preserves
the setup queries. Unknown positions and resyncs refresh them. Message
text cannot supply a card or authorize an action. The card renders server
labels, jobs and explanations as text. On screens at least 768px wide, the
setup card opens in graph view for teams of any size. Each sub-department
has its own box connected to its parent, as on the [Map](#map). Use
**Tree view** and **Graph view** to switch within the card. Pan and zoom
stay inside the graph. Phones show the tree list without a toolbar.
Both views show agents only. Below the diagram, the draft shows the audience,
payers and what the coordinator can read. A create-ready draft also shows
costs, daily starts and spending limits before the first confirmation.

Each filled role has a row in proposal order. For an existing workspace
agent the row shows its ID next to its name, its owner and payer, and
the coordinator's authority to read, give out, move and stop work. Use
the member name when the server supplies it. If the plan only appoints
a coordinator, the final step shows that setup is checking the appointment.
For a specialist the row shows who can assign work, whether the specialist
can create work for others, the payer, permission mode and model. The card
and individual review show the public description from the sharing
proposal. For connected agents, the job is the public description.
Existing and requested access stay
visible without expanding the row. Existing access includes the current
model and permission mode when available. An empty section says **None**.
The review distinguishes selected skills from those a new specialist
inherits.

Both views show each connection's name and ID and every operation's
name, ID, method and path. A limited selection states that no other
operations are included. Unrestricted access says
**All operations**. Long names, IDs and paths wrap on phones. See the
same ten specialists on a [wide screen](img/workspace-proposal-wide.webp)
and a [phone](img/workspace-proposal-narrow.webp).

A separate private sharing draft keeps its named destination and consent
generation. Only an unbound draft offers a destination picker. The owner
reviews the same sharing dialog as the board and explicitly saves it.
Chat text cannot open this dialog or change sharing by itself.

With the additional Guild and `assistant:workspace-templates` flags,
**Start from a template** opens the [library](14-guild.md#workspace-templates)
beside **Create workspace**. Show personal, received, organization and
built-in designs with the setup diagram and role, department and computer
counts. Preview the words before Use or Save a copy. Use opens the returned
private chat. Workspace owners and administrators can preview and save
from settings. Reuse the setup team editor for portable fields. The owner
reviews the audience and content before changing sharing on the page or
on the same private template card in chat.

Display a new link only in the confirming view. Keep it out of transcripts,
query and mutation caches, diagnostics and audit data. Capture and remove
the `#workspace-template=` fragment on `/assistant/workspaces` before routing.
A single-use tab handoff expires after 15 minutes to allow sign-in.
Redemption opens the preview without saving a copy or creating a draft.

A connected app's proposal identifies the app and explains which setup
results it can read. Show the selected key IDs, also in the review of one
agent. Name the own AI plan as payer of a connected agent and leave it out
of credit checks. Keep department text in folded details. If a selection
becomes unavailable before review, offer a reload alongside any other cards.
Render the registration name, jobs, descriptions and instructions literally.
When the server offers `confirm_team` for a ready team of NyxBot and keyed
connected agents, **Create workspace** is the single decision for that team.
Any specialist or linked agent requiring separate consent keeps the existing
reviews.
Hide **Start the goal now** when no goal was supplied. After creation,
show **Open workspace** without a computer connection step for the app's agents.

When the plan names an existing workspace, keep one card visible throughout.
The card shows the destination and each new specialist's name, duty,
department, access, assignment rules, payer and model. It shows **Default
model** when no model was chosen. **Edit access** opens the person's
choices. **Create and share** authorizes the displayed team in one click.
For each department specialist, show the proposed assignment and workspace
tools and start the editor with those choices. Offer **Only me** and
**Everyone in this workspace** even when department assignment is unavailable.
Let the owner choose whether the specialist can only receive work, look up
work and agents, or also create work. Show the revised choices before confirmation.
When the plan omits `tools`, leave the field out of the edit unless the owner
changes the workspace tools.

For a coordinator show the specialist, who they replace, visibility of all
work and permission to create and assign work. **Share and appoint** confirms
the team and replacement together. When the incumbent's name is unavailable,
say the specialist replaces the current coordinator. An existing specialist
keeps its settings. **Decline** stops an undecided plan.

After confirmation, fold the reviewed access into details. Show the
completed appointment even if a later check fails. Keep active shares,
tool grants and assignment choices visible on paused and stopped cards.
Offer **Continue** for retryable pauses and **Stop setup** separately to
preserve completed work. If Stop reports `unknown` for the appointment,
the card says it may have succeeded, even when a previous attempt was
refused. **Open workspace settings**
opens the coordinator choice for an owner or administrator without saving
a change. List each new specialist eligible for removal.
Exclude the live coordinator and explain that the person must choose
another coordinator first. Show **Remove created specialists** only when
the card supplies `progress.removal_review`. Send it as `removal_review`
on every removal, including department hires. If the list changes, show
the refreshed list and require another click. When a previous server
rejects the field with HTTP 400, say removal failed and the person can
try again in a moment. Read the card again. If the previous server also
answers that read, keep the reviewed card and its button for a manual
retry. Never resend without a review. If the coordinator cannot be checked,
keep Stop available and let the person refresh the card. After removal, show a
missing coordinator or an unavailable check separately from the completed
appointment. Link to **Workspace settings** to check or choose a coordinator.
After a decision, only
show the return action when offered by NyxID. Fetch the checked address
at the time of the click.

In chat, only an approved proposal with complete setup folds into a summary
with its name, **Workspace created**, **Open workspace** and any applicable
computer settings. **View setup** opens the full card in a dialog. Keep its
open or closed state through live refreshes of the same proposal. Leave
unfinished setups fully visible. Put the workspace actions after the proposal,
nearest the message field. Keep each confirmed result in the conversation
until the next message, even if a refresh has removed its button.

A disconnected personal agent shows the owner the reason on its workspace
board. **Reconnect** opens the existing settings for that agent and workspace
if the owner can publish again. For an organization specialist this action
requires an organization administrator and explicit publication confirmation.
Use the same visible owner label on the sharing card and approval list as on the board. Only **Reconnect and continue** on the
current private chat card also resumes the original request. Keep all saved
choices visible and allow confirmation without editing them. Refuse a stale
generation. Show membership or permission problems without a reconnect
button. An archived or stopped workspace offers no reconnect action.
When only publication settings need confirmation, show **Review** with
the agent name. Show the pending review or temporary delivery wait on
the work. A grouped notice keeps the agent and workspace names and tells
administrators without access who can confirm.

A change in chat or in the editor creates a version and clears confirmations.
The plan editor counts up to 2,000 Unicode scalar values per trimmed job.
A supplementary character such as 📋 counts once. Show an error and keep
the full text available for editing if it exceeds the limit.
If a proposed service is missing from the setup inventory, explain that
it is not connected and let the person remove the selection.
When the server refuses a selected operation, show the error beside that
operation on the affected agent. Removing the last selected operation
removes the proposed service addition.
Earlier versions are read-only. Review shows each agent's existing and added
access, assigners, payer and effective mode. New specialists default to Auto.
Existing agents retain their mode unless the person changes it. Full access
explains the effect on incoming work before saving. An unavailable agent
shows its reason and prevents approval. Each agent confirmation and the
final decision (including the coordinator) bind to the displayed version
and digest. A conflict requires fresh review. Expired and refused proposals
cannot be used. A create-ready version shows editable daily starts, costs
and **Start the goal now**, initially off. Reopening approval on that draft
keeps the choice. A different draft starts with it off. Explain coordinator
visibility before Create.
Older approvals stay inert. Poll progress while creating. Show blocked steps
with reasons, a link to the workspace and an owner-only retry on the card
and workspace page. A [prefix conflict](14-guild.md#workspace-setup-in-chat)
offers an editable suggestion and an explicit confirmation to continue.
Show a [temporary retry](14-guild.md#workspace-setup-in-chat) as in progress.
For changed or unknown steps, explain how to check
the result and offer retry only for other eligible steps. Offer Stop setup
while running or paused. Explain that created work stays and remaining
steps will not run. Show the stopped result with completed and outstanding
steps, including how to finish on the workspace page or with NyxBot.
A connected agent needs its runner to start work.
Show **NyxID keys** only on the signed-in member’s own agent on a verified
private runtime. Show linked names with short ID suffixes. Link a replacement
before offering separate, confirmed removal. Remind the owner to change the
program first. Never display or request a key value.

Show **Connect your computer** on the finished setup card and the owner's
agent row when [computer setup](14-guild.md#connect-a-computer) is configured.
Show the runner guide, a copyable file, the repository placeholder, sign-in,
check and start commands. Default to read access. Offer edit, never full.
Show last contact or **Not connected yet** without polling. Offer Heca and the command line.
For Heca show the signed-in person's eligible keys and instructions to keep
the app open instead of a file. For the command line ask only for a name.
Explain that agents on this computer can also give work. Explain when an administrator needs to connect it.
Offer **Agent on your computer** in the draft editor when available. The
completed card offers one file for all such agents. Let the person set the
coding tool and repository access for each before copying the file. Use
the suggested tool if present. Show the requested access beside the
selector. Editing always requires the person to change the selection.
Private chat uses the same owner controls. Show the settings picker only
under the reply that requested it. Offer agents with no recorded contact,
or include previously connected agents on an explicit settings request.
Hide an empty suggestion. Keep the owner's agent row and the file for a
completed setup available. Never ask for an agent key value.
Invalid edits keep the form open. Show localized reasons beside the affected
field, selecting the agent and expanding access when needed. Only schema
paths and known reason codes determine these messages.

### Activity

**Activity** (`activity=1`) shows [costs, finished tasks and events](14-guild.md#activity-and-costs)
for the open workspace. The board stream refreshes all three. The page keeps
List and Map available if a reader lacks these views. Filters by agent,
goal and event category apply to history. Load older continues even after
a page with no matching entries. Work links open the ordinary detail page.

Costs separate dated spending from live rolling limits. Changing the date
range leaves current room and event history alone. Department meters load
on request. Show an unfamiliar meter as **Unknown** alongside the known
limits, without guessing its unit. A hidden amount says **Not visible to you**.
Apply the [workspace cost notes](14-guild.md#activity-and-costs) to the
Costs page, selected work on the Map and item detail. Show the current
payment rule by agent ownership. Group rows describe the rule
without inferring a payer split. Goal ceilings and shared limits do not
imply an individual balance or a reset date.

**Finished tasks** groups completed tasks by agent or department. The
period defaults to the last seven UTC days. The last 30 days, inclusive
custom dates and all time affect only this report. Request custom dates
only when both years have four digits and the start is on or before the
end. Keep the group and dates on each page. Show failed, canceled and
rejected counts separately. If the report omits a name, look it up
in the directory. Fall back to **Agent** or **Department**. Reserve
**Unattributed** for the row without an agent or department ID.

Show the completed count beside the average and median. If only some
tasks have times, show how many. For one timed task, show **Time taken**
once. Without a recorded time, keep the count and omit the durations.
Distinguish an empty report from one that is unavailable or too large.
If a later page reports either problem, clear the earlier figures. Keep
the other sections usable in all three cases.

### Board

**Board** (`board=1`) shows the work of a workspace in columns, from left to
right **To do**, **In progress**, **Waiting**, **Needs you**, **In review**
and **Done**. An item is in one column only. It is in **Needs you** while
someone asked this person about it or they can give the pending permission.
Only the personal agent's owner gets `approval_agent` with the item.
Failed, canceled and rejected work is in **Done** with its own mark.
**Done** shows the last 7 days until the person chooses the last 24 hours,
the last 30 days, a first day or any time in the filter row. The other
columns have no age limit, and work without a known end stays visible.

On the Board, List, Map and work page, **Review** opens the exact personal
permission card. Back returns to the previous page. For an organization
agent, **Review** opens the existing request dialog in place. The server
supplies the reference for both. An open question, review, routing request
or decision addressed to this person links to its action on the work page.
The decision dialog shows the reason, including a spending limit, and any
details before the person chooses an option.
The List shares the Board's open question read and automatic page limit.
Everyone who can read the workspace sees open requests to agents in List,
including viewers and readers of stopped workspaces. Only someone who
can answer, decide or approve sees the work in **Needs you** with
**Waiting for you** and the response controls. On the Board and Map,
read-only requests say **Waiting for a person** and include the recipient's
name or role when available.

When a partial directory omits the workspace, a successful identity read
still lets a member review questions, routing requests, decisions, reviews
and permissions addressed to them. Other workspace actions still require
the corresponding role. During a stop, the owner can still review a
personal permission. Organization permissions and answers stay on hold.

At the top of List, **Needs you** shows each request once, oldest first.
It closes when empty. Each row gives the request, when it arrived, any
associated work and department, and the lead or coordinator who passed it
on when known. **Review** opens the same card or answer controls as on the
Board. The directory shows the count beside each workspace with requests.
Work changes refresh **Needs you** even without an ask event. Recheck
counts when the person returns to the directory. An incomplete read
shows a warning and never claims that the list is empty.

A card names the agent that has claimed the work, also when the work was
given to a department. It shows the department, the item that it is a part
of, what it waits for and when it last changed. A card opens the usual
details, and the way back leads to the Board.

The Board reads each status on its own (`view=work&status=…`), so that
finished work never hides older work that is still open. It reads up to four
pages per open status, one per finished status and five of open questions
automatically. A **+** beside a count indicates a partial column. **Load
more** continues the relevant lists. Use the List snapshot for a status
only until its Board list loads. When two Board lists contain the same
item, the higher revision wins. A part whose parent is outside the loaded pages
still shows as a part. Its goal filter names a visible part until the goal
itself loads. A job running in NyxID counts as in progress even while the
workspace waits for its result, so the count and pages of **In progress**
include waiting items. Only its owner sees the service details. For approval,
use `approval_agent` first, then the job's agent and then the assignee.
**Needs you** takes precedence over **In progress**.

A goal is in **Waiting** while its agent has handed out the parts and no turn
of it is running, also when Guild still reports it as working (see
`waits_for_parts` in [Guild](14-guild.md)). List, work page and Map use the same status.
**Waiting** therefore also reads the pages of working items. **Group by reason**
separates work that needs somebody, is stuck, waits for other work or
waits for a time.

Before filtering, follow the oldest open part or blocker to its own reason.
Compare creation times at full precision and break ties by work ID. Stop at
a cycle or incomplete list. Use the highest revision of each item. Follow
dependencies only when every open page has the same known `as_of` position.
Backlog counts as open. An unfamiliar wait or
hold reads **Unknown**. A part stuck on a service explains its parent's wait
and supplies the service start time even if the part also has an open question.

Use the existing work, question, agent and team reads. The board and private
member view request `may_start_for=new` for offline evidence. A complete
Team map gives the current offline state for each agent it lists. Use the
directory for that check only when Team is incomplete or lacks the agent.
Removal, a switch-off or a disabled account still prevents pickup. Only a capacity
wait for an active agent who holds other work gets a queue number. Count
work held solely for that agent's capacity, highest priority first, then
creation time and ID. Omit the number when the queue or priority is unknown.
Show the current work key when available.

Use the question or service start for elapsed time. The last edit gives a
lower bound for queued or waiting work. For a working goal marked
`waits_for_parts`, it can date the claim. Without a separate wait time
show neither a duration nor a missing-parts warning. On the board and item
page, offer **Continue now** to a planner only when the server returns
`can_continue_now: true` for a future queued start or a time pause with
a paused run. Hide the button if the field is absent or the planned start
has arrived. The board uses one timer for the nearest start and the minute
update. When **Continue now** succeeds, a newer revision in the workspace's
cached work lists, parts or item details takes precedence. In that case
the response leaves all cached copies alone. Otherwise it updates the
item and lists before they refresh. If the Board has loaded the new
status list, the item moves there even when the list is empty. Until
then, the old list keeps the updated item so its card can appear in the
new column through a failed refresh. Lists with other filters only
update existing matches.
A scheduled time is the earliest possible start. Other holds may
still apply. A scheduled hold without a start time keeps the short label.
Show a refusal above the cards so it survives a refresh.

Mark **Stuck** only with a complete list for the item's status, a complete
question list and the evidence below. Only **No open parts remain** requires
all open lists at one known position. When a live change leaves the lists at
different positions, that mark waits for the next full refresh. Other marks
can still appear. A local wait keeps its own reason and never gets a mark.
Offer **Give it to somebody else** through the assignment dialog only for
assignable work outside review. Omit reassignment controls and advice on
workflow runs and steps. A stopped workspace shows no **Continue now** or
**Give it to somebody else** button and no reassignment advice.

- A waiting item has waited for parts for over five minutes since its last
  edit, with no open parts, hold, scheduled time or question.
- A service has waited over an hour, or a running agent has an explicit
  offline obstacle and was last seen at least an hour ago. Last seen alone
  never establishes absence.
- Queued work awaits pickup by a removed, switched-off or explicitly offline
  agent, or by a department with no person and no available agent.
  Check a department only if the assignment names no role and the team
  confirms the department has no roles. A role can include agents in
  departments below it. A future start, question or other wait keeps its
  own reason.

A work change refreshes the current status list and the working list.
A move also refreshes the previous status list. When the last part closes,
a goal can resume without changing its own status. The same applies to
working parts in the open plan. Refresh Team, **Needs you** and the open
item, which can depend on its parent's state or its descendants' costs.
Refresh the changed item's eligibility list while assigning work or
changing its reviewer. See the
[refresh rules by view](14-guild.md#assistant-workspaces).

Filters by department, agent and goal apply to every column. **Goals only**
hides the parts of a goal. On a narrow screen one column shows at a time and
starts with work that is going on. Assign, answer and cancel in the details
of an item. Permission reviews use the card or dialog described above.

### Map

The workspace opens in **List**. **Map** opens Team (`map=team`).
**Work** (`map=work`) and **Show on map** follow the goal containing the
selected `item`. The [Map reads](14-guild.md#map-reads) refresh through the
board stream. Item links open the usual details. **Review** opens the
same request as on the [Board](#board).

If a required read is refused, the Map stays hidden until every refused
read for the current view succeeds. Team retries failed weekly reports
with the other failed reads. If a server lacks the reports, Team stays
usable and explains that the reports are unavailable.
A refusal for one goal’s tree or item details applies only to that goal.
When another goal loads or is temporarily unavailable, the Map header,
view switcher and goal selector stay available.

Team places the appointed coordinator above one column per top-level
department. Columns wrap on narrow screens. The graph, phone tree and
department list nest a department under the first other department where
its lead is a member. Sharing a lead alone does not imply a parent.
Departments in a cycle and those without a visible lead stay at the top.
Show a nested lead in the department they lead and identify additional
memberships outside the parent. Other shared agents appear in each department.
Shorten a nested heading by removing its parent's full name when a nonempty
suffix remains. Preserve the full name for hover and assistive technology.
On the desktop Team graph, each department has its own box containing
its agents. Stack child boxes below their parent in the same column.
A line on the left connects the parent to each child. Announce the
parent on the child box and its fold button. Keyboard order follows
the parent, its agents and each child branch before the next sibling.
Folding a department hides its entire branch. Counts cover distinct agents
shown in the branch, including folded descendants.

Team also shows each agent’s and department’s [finished tasks](#activity)
and time over the last seven UTC days. A department keeps its own figures
when folded.

Show the first sentence of the agent description below its name, omitting
a leading name and comma. A clipped role is readable on hover and focus.
Show the computer supplied on an agent row as plain text with a monitor
icon. Use one label at the department only when the whole branch shares
that computer. Keep different or missing labels separate. With at least
one named computer, identify agents running in NyxID or CMA without
the icon. With none, omit all three labels. A runtime can serve several
computers and its name never identifies the machine.
Historical person leads have a neutral label. People with access
stay in settings. **Chat** opens the signed-in owner's NyxBot or specialist
in the [workspace panel](#workspaces). Other agents show when chat is unavailable here.
On Team, mark **Needs a person** on the department for an open request
to a member or a pending decision. Show the item link and recipient on
that department's lead, or on the coordinator when the lead or department
is unavailable. A folded heading includes requests in its hidden branches.
With no coordinator, show unplaced requests above the departments.
For a personal request, **Waiting for you** opens the same **Review**
action as the List, even when the work is outside the recent pages.
Keep the worker's own task and agent-directed waits on the worker.
In both Team views, show the oldest open request addressed to an agent
below its state, with the same time and handoff as List and a count of
additional requests. Keep the request visible while the agent is busy,
waiting, disabled, disconnected or offline. Omit **Idle** on a request.
An agent without its own task links to the requested item. A review count
alone shows **Review requested**.

Work connects a goal to its parts with solid arrows. Dashed arrows point
from waiting work to what it waits for: its blockers, including outside
work, the open parts of a lead or NyxID coordinator with no turn running,
and each person or agent with an open ask or review. That last group is
drawn as a small dashed card below the work. Cards identify
handoffs, asks and reviewers. Summarize the newest 20 questions per item
and show how many older questions remain open. The tree view lists dependencies in words.
Desktop supports pan, zoom and fit. Phones use the indented tree.
Departments and finished parts can collapse. Status changes preserve the
layout. Incomplete or unavailable pages are marked, with loading or retry
controls where possible. The Map never infers a missing answer or a role
from an agent's name.

### Departments

The board lists [departments](14-guild.md#departments) with their lead,
agents and who chooses the worker. Display department instructions as
plain text with line breaks. Owners and administrators can enter up to
20,000 characters when creating or editing a department. An empty edit
clears the instructions. Additional directory pages load on request.
Owners and admins in active workspaces can create, edit and confirm an archive. Live updates leave the draft and its original revision
intact. A conflicting change blocks submission until the person reviews
the latest version. Only workspace agents appear in the lead and agent
pickers. Changing the lead keeps a former agent lead unless removed.
Historical person leads remain readable outside the agent list. Replacing
people with agents requires confirmation and preserves workspace access.
An unrelated edit leaves the roster intact.

**Assign to** offers agents and active departments for new work, assignment and
decision reassignment. It explains how the department finds a worker
and who pays for organization and personal agents. Routing questions
offer individual agents only. Historical assignments to people stay readable.

### Assigning work and inviting people

The [sharing address](../API.md#open-the-sharing-choice-from-another-product)
offers the enabled sharing choices after sign-in and the usual access checks.
Personal CMA linking works independently of the NyxID agent connection. It never preselects an agent or tool level. Closing the dialog
leaves the choice available to reopen. The optional return link uses
only the server-verified address and shows its host separately from
the untrusted application name. It remains available when personal sharing
is disabled or the workspace cannot be opened.

Create, assign, routing and decision dialogs share the workspace agent
picker. It offers only agents allowed by the service for that person and
the selected item or new work. Agents ready to start appear first on each
page. A paused or offline agent or one waiting for a workspace connection
is still selectable when allowed. Show Offline only on an explicit service
mark and include the last seen time when available. The team and picker
refresh with existing reads, without a presence timer. Show the same
offline label in Agents and beside queued assignments. Planners can
open **Reassign work** there. Load current choices for that item on open.

Board search matches title words or an exact key across all states,
newest first within each section. Clearing it restores the board.
Detail lists lifetime cost for this item and for its parts under **Costs**,
above its runs. The Map shows the same list below the map. Identify
hidden, unknown and incomplete amounts as in [Activity](14-guild.md#activity-and-costs).

The picker shows the payer and loads additional pages
on request. Agent settings use the same directory as the page for personal
sharing. An empty board and an empty assignment picker offer the next
step. An administrator or owner can [turn on agents](14-guild.md#turning-on-agents)
before anyone shares their own agent. The page directs others to a workspace
administrator and explains when personal access to the feature is disabled.
**Share my agent** lets the owner choose NyxBot or a personal specialist.
The same dialog names the agent and workspace, explains [personal
consent](14-guild.md#personal-sharing-and-consent) and offers **Workspace
tools** for a specialist. **Share** records the choice directly. Agent
settings keep their switch, workspace field and change review.

Every member, including a viewer, can [leave the workspace](14-guild.md#leaving-and-switching-agents)
from List. The same review appears on the private chat card or button.
Only the signed-in click sends the request. Show consequences and any
choice of successor first. A missing reply never implies success.
Show the workspace deletion review and administrator queue only when
`workspace_erasure_enabled` is true in [public config](../API.md#get-apiv1publicconfig).
With that setting, when the owner is alone in an active workspace and can archive it, show
**Archive workspace** in place of leaving. Explain restoration and the
same effects as in workspace settings. The [account deletion review](14-guild.md#leaving-and-switching-agents)
shows these effects when the person selects archive for everyone.
Agent cards explain a switch and offer the next permitted action.
After a change display the returned state, even when another reason
keeps the agent off.

The dialog shows progress and errors in place. Acceptance queues registration.
While registration or withdrawal is pending, the open dialog checks only
the local sharing status. Confirmation refreshes the workspace agent list
and closes the dialog. An existing share shows its state and offers **Save**
for changed specialist tools, description or visibility choices. Owners can replace the
default description with plain text for this workspace in either sharing
dialog. Show skill and model controls only when publishing is supported.
The [agent address](../API.md#open-one-agents-settings-from-another-product)
opens Overview or Skills after a fresh personal ownership check and keeps
the same optional Back link as the sharing address. **Stop sharing** asks for one confirmation.
“Also shared with” includes only active, pending or paused shares elsewhere.
Show directory names and count unnamed workspaces. Agent settings keep
individual status and withdrawal controls even for an unavailable share.
Show a missing-name label in place of a workspace ID in the list and review. Sharing here requires fresh consent with
private defaults and leaves other workspaces alone. Explain a temporary
restriction when the fleet cannot yet support another workspace. Organization agents on the board are available for assignment
under the receiver's access rules.

The originator, department leader or a workspace administrator can start
backlog work or restart failed work with no closed parent. Start again and
Resume both warn that actions the agent already took may repeat. An open decision
offers only its supplied choices. Reassignment and routing require a worker.
**Use as new work** on a closed item shows the goal, criteria, review
and expected values. Choose a fresh recipient and optional due date.
If the original reviewer is unavailable, return to the workspace and
choose **Create work**. A fresh item does not inherit the review.
The new item links to its source when that reference can be read.
The private chat review uses the same form or offers **Start again**
for eligible failures.
[Planning and invitation rules](14-guild.md#planning-and-invitations) apply.

Invitation links put the invitation in a fragment. The app strips it
before routing, telemetry and sign-in and keeps a short-lived handoff in
the same tab through sign-in. The recipient previews the workspace and
role and explicitly joins or dismisses the invitation. Secret-bearing
actions bypass query and mutation caches and wire capture. Sharing a link
requires a deliberate copy action.

### Recurring work

The workspace board opens the [recurring work](14-guild.md#recurring-work)
list on demand. Show the schedule in its configured zone and the next start
in the viewer's local time. Presets cover exact intervals, hourly, daily,
weekdays and weekly. Advanced accepts five cron fields. Default to the
browser zone, the coordinator and skipping overlaps. Show the same payer,
funding and limits before creating, editing or switching on a schedule or
GitHub rule, including linked reviews. Say when a computer must be on.
A private review link opens a
preview with one signed-in action. GitHub issue proposals allow edits before
confirmation. Show the repository, label, author policy, target, work text
and selected personal connection. Keep manual webhook setup secrets only
in the current result view. List the last recorded issue and link to its
work. Explain where to find skipped deliveries. Never apply on navigation.
After confirmation the same link says that the change was already confirmed
and shows the workspace board with its recurring work open. An expired link
or one of another account shows one generic unavailable message.

## Sidebar and history

The assistant **Approvals** page combines service requests with the person's
[NyxBot action cards](08-nyxagent-engine.md#acknowledgements). Waiting orders
loaded requests by expiry. History groups decisions and expirations by local
day. **Open in chat** leads to the source conversation and card or its group,
including when a different thread received the notification. The chat retains
its existing review and decision controls. A hidden workspace execution
opens a review with the agent's name and the linked card. It has no composer,
machine controls or model selector. The full request keeps identifiers and
available exact arguments under collapsed **Details**. A workspace message card shows
the recipient, workspace and literal message with spacing and line breaks
preserved. Long messages use the full review before Allow. Both tabs offer more chat cards
when the server returns a cursor. A trailing plus on the waiting count marks
a partial list. Failed reads show a retry instead of claiming the queue is empty.
The sidebar and page share the Waiting query. Both action-card lists refresh
on mount, approval and group events, live reconnect and the next visible
deadline. A disconnected live stream enables a 30-second fallback poll.

Verified CMA sessions appear automatically only in their source NyxID chat,
with a CMA activity indicator beside the existing machine control. Each card
links to that original conversation/specialist and optionally to CMA's validated
supplied callback. Pinning makes a card available across chats and every page;
unpinning restores source-only visibility. Account-bound pin/minimise preferences
survive reload and clear on account changes. One app-level provider owns streams.

Cards align left within their container and fill the available width up to
500px. They reuse the shared resizable preview column alongside machine cards;
on narrow screens they sit above chat while retaining composer space. Other pages
show pinned cards in a bounded floating stack. Automatic discovery uses only
server-verified personal connection receipts, never account inventory or the
current route as origin evidence. Status-filtered active inventory is joined to
exact receipts before the card limit; pins use a separate exact query. The
compact card combines glyph/title and controls in its header, task/stream state
on one line, and three recent actions with expandable history. Header icon
controls have hover/focus tooltips, and the card has no internal horizontal
dividers. Connection,
session ID, and timestamp stay behind Session details. The root floating
surface uses matched shell-route ownership, including global monitoring on
standalone desktop and not-found pages. Retryable refresh outages retain the
last valid observation for the same connection/account/source; one denied or
unavailable connection cannot suppress healthy peers. Authorization and terminal
detail clear the affected observation. Explicitly pinning a visible authorized
session keeps its card and stream through navigation, including an older
empty/error pin cache, while the pin receipt refresh is pending or retryably
unavailable. A successful withdrawal or denial clears the promoted observation. The fixed header and internal scrolling recovery/activity
body keep Reconnect accessible at short keyboard heights, even when minimised.
See [CMA session status cards](12-cma-sessions.md)
for attribution boundaries, scoped polling, preferences, and recovery.

The sidebar has a primary New chat command, workspace destinations, and a Chats navigation list. The chat list is a semantic `nav`. Each conversation title is a button whose accessible name is the title.

Conversation metadata comes from the fully drained NyxID index. The row displays the server title and preserves newest-first ordering from the backend. The active row remains selected across placeholder alias adoption by using the canonical history ID when available.

Each row has a separate options button named:

```text
Options for {conversation title}
```

The button opens a menu; opening the menu does not itself open a delete prompt. On pointer-less devices the options button remains visible and tappable. On hover-capable devices it appears on hover, focus, or while open.

The mobile sidebar is a drawer with controls named `Open chats` and `Close chats`. The application brand link is named `Assistant home`.

## Delete UX

The row menu's Delete command opens a dialog named by its title:

```text
Delete chat?
```

The description names the conversation and states that its history is removed permanently. Cancel dismisses without mutation. Delete may show pending state.

One shared dialog serves the list. Pending delete identities are stored as a set, allowing a request to outlive a dismissed dialog and preventing duplicate submission for the same conversation even if another conversation is deleted concurrently. A failed request leaves the dialog open and retryable. A successful request closes the matching dialog and removes the row through query updates.

Deletion is refused while that conversation is streaming. A successful delete
removes its local session and server history row and navigates an active reader
to exactly one fresh draft.

Implementation: `frontend/src/components/assistant/assistant-sidebar.tsx`,
`frontend/src/hooks/use-assistant-nyxagent.ts`, and
`frontend/src/lib/assistant/nyxagent-transport.ts`.

## Loading and fetch failures

All toasts on `/assistant` routes appear at the top right on desktop and top
center on mobile. NyxBot chat send, stop, retry, and group-action error toasts
show a short explanation and next step, without diagnostic IDs. The inline
chat notice retains the error explanation and trace ID after the toast disappears;
a new send or control attempt clears the previous request notice. Request
notices stay scoped to their conversation, including new-thread adoption.
Conversation/group load failures and the latest failed turn appear above the
chat, outside its scrolling transcript. Historic failures retain their message
context and retry controls. Inline HTTP failures use short, actionable copy and show
the server-issued `X-NyxID-Trace-Id` when available; internal and upstream 5xx
details are never displayed. The server generates a fresh UUID for each
assistant HTTP request. The ID is searchable as `trace_id` in the
`assistant_request` server span, including the detached NyxAgent turn. Persisted
turn failures use the durable turn ID (searchable as `turn_id` in server logs and
stored messages). Approval `request_id` values are unrelated and never used as
support trace IDs.

A broken accepted reply stream retains the HTTP trace and tells the reader
NyxBot may still be working. It never restores the already-admitted prompt or
uploads. If no response arrives, the UI explains that the message may have
arrived and has no server trace ID to display. IDs are diagnostic references,
not credentials or permission to access a conversation.

When a selected conversation is loading and no messages are available, the chat surface shows:

```text
Loading conversation...
```

It does not briefly show the new-conversation empty state.

A transcript 404 for an ID still present in the drained index shows a
no-transcript-yet notice above a usable composer. A 404 for an ID absent from
the index repairs the route to New chat. An empty `projectionStatus: pending`
transcript is reread on the bounded 250/500/1000/2000 ms cadence and remains a
nonblocking placeholder if exhausted. Other transcript failures appear as a
status notice above the usable thread and composer.

Conversation-list failures appear as a sidebar notice. HTTP and session state
remain scoped to the current authenticated identity; attributed dead-session
401 codes clear auth, while an uncoded upstream 401 preserves it.

## Accessibility contract

The surface exposes these stable roles and names:

| Element/state | Role or accessible name |
| --- | --- |
| thinking row | `role=status`, `Assistant is thinking` |
| pre-content answer dots | `role=status`, `Assistant is answering` |
| empty terminal detection | hidden `[data-empty-turn-error]`, no live role |
| transcript fetch failure | `role=status` |
| composer | textbox |
| send button | `Send message` |
| stop button | `Stop assistant turn` |
| chats list | `navigation`/`nav` |
| conversation row | button named by conversation title |
| row menu trigger | `Options for {title}` |
| delete confirmation | dialog with title `Delete chat?` |
| artifact download | `Download {artifact name}` |

Decorative icons, halo sprites, and dot children are hidden from assistive technology. Live roles are removed or hidden during exit transitions. Action and approval components expose their own controls through native buttons and dialog semantics.

## Rendering continuity

The page must not render incoherent overlaps or empty gaps during state handoff. In particular:

- the optimistic user echo covers conversation allocation;
- thinking begins before a transcript query identity exists;
- dots occupy the future answer slot;
- loaders disappear without retaining stale active markers;
- empty-terminal detection waits its 700 ms grace;
- loading detail does not show the empty-chat prompt;
- active streams preserve local transcripts while list metadata refreshes;
- scroll following respects deliberate reader position; and
- fixed message, card, toolbar, and composer dimensions prevent dynamic content from shifting controls.

The Playwright continuity probe described in [Testing and gaps](07-testing-and-gaps.md) observes DOM mutations to catch transient states that ordinary final assertions would miss.


## Generated file cards

Generated attachments display their safe filename, verified type/size, revision
and expiry. Known rasters open a full preview; supported MP4 uses native controls.
Unknown MIME, origin or preview values use a download card. Browser decode failures
keep the verified download available. The reader accepts future delivery states and
rejection reasons without rejecting the whole conversation.

A session-only cache shares authenticated fetches and object URLs across consumers
and list remounts. It retains at most 32 MiB of payload and 64 resident files, fetches at
most two concurrently, and bounds every response to 8 MiB and its reserved size.
Canceled fetches retain their reservation until their response body settles.
Known file sizes let all eight small files in one result fit together. Visible cards pin entries and release them on leaving the viewport, so later
previews in the same reply can load. Idle LRU eviction, two-minute idle expiry, file expiry and account transitions
revoke URLs. No file bytes enter persistent browser storage. Recovery refreshes the
original reply's history page and invalidates the conversation query, preserving
the draft and page state. Controls use the existing Button variants.

## NyxBot settings navigation

The NyxAgent account panel opens over any assistant workspace route with
`?panel=nyxbot`. Its title is “NyxBot settings”. The root has three inset groups:
Permissions; Tasks & specialists, Automations, Notifications; Chats & channels.
Each disclosure has a leading icon and chevron. Permissions summarizes the saved
access mode, Automations counts active assistant automations, Notifications shows
“Off” or the number of enabled push kinds, and Chats & channels counts channel
bots, including the organisation bots in the all-scope inventory shown by the
manager (connected bots and Connect another bot). Saved summaries remain visible
during background refetches; omit them before first load and on error.

The account submenu includes NyxBot settings and Upper limits when the NyxAgent
engine is available. NyxBot settings opens the root; Upper limits opens
`?panel=nyxbot&panelTab=tasks`, with personal limits and the Organization agents
disclosure in the same settings hierarchy.

`panelTab` is namespaced to this panel and identifies a page:

| Section | Contents |
| --- | --- |
| `permissions` | Access mode and specialist access requests in two checkmark groups; Full access warning |
| `tasks` | Five limits in continuations and specialist/group hand-off groups; feature-gated Built-in skills for specialists |
| `tasks/organizations` | [Organization specialist limits](../ORG_AGENTS.md#specialist-limits) |
| `automations` | Capped automation list, Manage automations, timezone and budgets |
| `notifications` | Push-kind switches and the independent workspace request chat switch |
| `channels` | Channel bot manager |
| `channels/adapters` | Feature-gated adapter bindings list |
| `channels/links` | Personal platform links list |

On iOS and Android, **Settings → NyxBot limits** shows the same five personal
limits and their server ranges. Saving sends only the edited limits. Each field
retains the value displayed when its edit began for conflict detection; pristine
fields follow refreshed server values, including after an edit is reverted.

For example, `/assistant?panel=nyxbot&panelTab=tasks` opens all task limits.
The section vocabulary is defined once in `nyxbot-settings-sections.ts`; parents
come from slash paths. Removed/unknown descendants normalize to the nearest
surviving ancestor; missing or malformed paths select the root and drop `panelTab`.
Unavailable adapter bindings replace the URL with `channels`. The Notifications
row and search entry require the notifications feature; its unavailable URL
replaces to the root. Personal links renders loading, empty, error and populated
states, so its row is always reachable. NotificationPreferences renders nothing
when its feature is off.

Opening the panel pushes history. All section changes, in-panel Back and URL
normalization replace history, preserving underlying conversation/workspace
search. Browser Back immediately after opening closes the panel. A nested deep
link mounts its ancestors; in-panel Back walks up one level. Search indexes the
available sections, their synonyms and the current-language labels of every
setting on each page, using the same field and option definitions as the forms;
personal-link completion opens its exact
page. The NyxBot options menu opens settings at the root.

Retained `GroupedDetail` pages share one viewport form scope and dirty-only save
bar outside the scroll viewport. Drafts survive navigation and query refetches;
Back guards the departing page and descendants, and closing guards all drafts.
Each save retains its review, validation and dirty-field payload. Channel actions
keep their immediate behavior. Owner settings live events invalidate the settings
query: pristine fields refresh and dirty fields retain the owner's draft. Load
errors leave existing drafts mounted. Drill-in focuses the page title; Back
returns focus to its originating disclosure. Shared compact headers and scroll
viewports work in the desktop dialog and full-width mobile sheet.

## Account and billing section navigation

Account Settings trials two panes when the editing container has at least 42rem
available width, in both `?panel=settings` and Studio `/settings`. The sidebar
shows search, then Profile, Security, Sessions, Notifications and Privacy, followed by a divider
and Display and MCP. Category labels have icons and one `aria-current` selection;
no sidebar summaries. The content region has the category title and scrolls
independently. Opening without `panelTab`/`tab` shows Profile without writing the
URL. Delete account opens inside the pane and Back returns to Security. The
assistant dialog keeps the accessible name Account Settings and uses the existing
`max-w-4xl` width and fixed height. Studio retains its page header and route.

Below 42rem, keep seven icon disclosures in the same account and app groups: Profile, Security,
Sessions, Notifications, Privacy, then Display and MCP. Profile shows the loaded display name (email
when absent), Security the loaded MFA state, Sessions the loaded active-session
count, and Display the local theme. Keep loaded summaries during background
refreshes; omit them before first load and on error. Narrow opens read
`/users/me` and `/sessions` for those summaries. Wide opens read only `/users/me`;
Sessions first reads `/sessions` when visited. Both layouts defer onboarding
bindings, public config and analytics consent to first visits of Security, MCP
and Privacy respectively. Retained categories share their existing queries.

Sidebar search matches categories and individual rendered labels from the same
translated definitions as workspace search; password settings are absent for
accounts without a password. Results name the setting and category. Selection
replaces the section URL and scrolls, focuses and briefly highlights the actual
setting, including its Display view or MCP client. Empty search shows categories;
no matches is plain text. Arrow keys move between navigation items; activation
focuses the pane heading. Escape clears a nonempty search before the usual
dialog dismissal. One viewport save bar spans the content pane, and drafts,
review, discard, step-up and immediate-control behavior are shared across widths.
The Studio `/settings` page uses `tab` instead of `panelTab`.
Existing category URLs remain valid. Sections are:

- `profile`, `sessions`, `privacy`: the existing short editors/lists, including Profile logout and Privacy crash diagnostics, policy v2 review and Global Privacy Control.
- `notifications`: approval delivery preferences, Telegram and push devices. Its lazy editor reads `/notifications/settings` and `/notifications/devices` only on first visit.
- `security`: MFA, approved-sign-in policy, password (password accounts only),
  linked accounts and the existing destructive `security/delete` page.
- `mcp`: one page with a Cursor / Claude Code / Codex client selector.
- `display`: Appearance (theme, motion/reset, text size and spacing),
  `display/layout` (chat and sidebar) and `display/colors` (three color groups, preview and readability checks for the theme being edited).
  These are addressed peer views in one retained shell titled Display; the segments name the views. On phones, Back returns to Account Settings.

Agent details uses the canonical `overview`, `grants`, `skills`, `memory` and
`channels` tabs described above. Its machine editor remains addressed with
`details=grants&machine=<node>`. Settings section search covers Account Settings,
NyxBot settings and Billing & Usage.

Billing retains Billing and Usage tabs. Assistant URLs add
`panelSection=<section>` alongside `panelTab=billing|usage`; Studio `/billing`
uses `section` alongside `tab`. Both roots show existing available credits,
period spend and benefits figures plus rows. Billing sections are
`billing/topup`, `billing/benefits`, `billing/bill`, `billing/machines`,
`billing/activity`. Benefits combines wallet, grants and allowances in one page;
grant/allowance lists are capped with Show all and retain pagination. Usage shows
its full summary inline and opens `usage/charts` (both charts) or `usage/explorer`.
Organisation billing omits
personal machine/activity pages. Figures, tax, rounding, owner and service/period
filters keep their original computations. Root reads are limited to wallet, benefits, period usage, catalogue and the existing owner selector. History, bill/invoices and activity fetch on first visit; benefit pages share one query owner and section navigation does not refetch. Compact spend/benefits values appear only at the root. Top-up history retains its
independent period selector. Organization funding links and transfer history render on
`billing/topup` when funding is available; root Add credits supports buying,
transferring and linking funding. Stripe billing-details and hosted purchase-document
actions are available on `billing/topup`; the [Stripe purchase contract](../BILLING_OPERATIONS.md#stripe-owned-credit-purchases)
governs their prepayment receipt and tax treatment. Personal checkout uses the account billing
capability while usage history is loading or fails outside 401/403. `panelAction=topup`/`action=topup` remain one-shot;
a user navigation consumes a pending action before moving. Lago still returns to
Studio `/billing`, including checkout started from an assistant panel.

Opening an account panel pushes; Account Settings root rows, nested pages and
in-panel Back replace, as its former tabs did. Billing/Usage tab switches, owner,
period and service-filter changes retain push in both shells. Only new Billing
drill-ins, their parent Back and automatic cleanup replace. Browser Back after
opening (or only drilling in) closes the panel; Back after an explicit close
reopens it with any pending top-up already consumed. Studio retains the same
tab/filter/cleanup rules, and Back/Forward cannot replay a consumed checkout.
Slash paths derive parents and mount ancestors for settings deep links. Unknown descendants and
unavailable pages replace to the nearest valid available ancestor (or root).
Canonicalization waits for navigation to settle. One viewport form scope/save bar
owns the retained editors. Only visited editors mount; labels remain searchable before visiting without fetching their data. Account roots read the user for name/MFA and sessions for the count; MFA needs no extra endpoint. Security loads linked accounts on first visit; MCP loads its config on first visit. Distinct icons mark first-level categories only. Review, dirty-field payloads, immediate controls, MFA
step-up, password handling and dismissal guards are unchanged. Workspace search
indexes the available pages using their rendered field/option labels in the
current locale from shared definitions, plus existing synonyms. NyxBot's
`nyxid__settings_link` validates per-area sections against backend lists with
frontend drift guards; this adds link destinations and no new write authority.
