# Machine nodes: NyxBot and agents using the owner's machines

This document describes the machine-node contract, setup and operation.
[Validation and measurements](#validation-and-measurements) maps acceptance
criteria to automated coverage and gives repeatable performance commands.

## Owner guide for the Machines workspace

Open **Machines** in the web workspace sidebar. A machine can be online while an agent still needs permission to use it. Setup establishes the machine and its capabilities. Access settings select which agent may use those capabilities and how it shares the workspace.

The Machines tab lists connected computers, VMs and containers. Each card shows the machine name, owner, status and a **Details** button. **Personal connection** identifies a node connected under your personal account. **Organization connection** identifies a node owned by your organization. The cards show node information and available desktop or activity actions. The card and Overview offer the live desktop when the node advertises **Computer**. A browser-only card explains which capability to enable.

### Choose where the machine runs

| In Machines | Where it runs | What the owner does |
| --- | --- | --- |
| **Add a machine → This computer** | The computer on which you install the node | Select the owner, enabled tools and separation preference. Run the generated setup command on that computer. |
| **Add a machine → Remote VM** | A VM you administer | Run the generated command inside that VM. The node connects back to NyxID. |
| **Add a machine → Docker** | A container on your own host | Run the generated Docker setup on the intended host. Review the mounted workspace and the tools you enable. |

**Add a machine** opens on **This computer**. All three install methods start with all tools off. Personal and organization connections require at least one tool before you can generate a setup command. Enable **Commands**, **Files** or **Computer** when the task requires those permissions. The specialist assignment is optional. Reopening an issued setup shows the saved install method, name, capabilities and update preference as read-only fields.

For a self-hosted machine, select **Browser** if the agent will visit websites. Choose **Automatic** or **Require separated workspaces and browsers** to require confirmed host support. **Explicit shared legacy access** requires acknowledging the shared OS user and workspace. Select **Create my setup command** and run the single-use command on the intended host before the setup window expires. When the node connects, use **Open machine settings** or **Review machine separation** in setup progress to open that machine.

When NyxID has issued the command and the page cannot display it, the setup stays read-only and shows **Setup command unavailable**. If you did not save or run the command, select **Start a new setup** and review the owner and tools again. If you already ran it, watch setup progress for the connection. [Setup link recovery](#d13-nyxbot-sets-machines-up-it-must-be-a-breeze) describes the command lifetime and what a fresh review retains.

### What you can change after setup

Machine details links identify the machine with `machine` and the selected detail tab with `section`. Overview is the default. Switching detail tabs replaces the current history entry. Closing details returns focus to the card button that opened it when that button is still present.

| Where | Owner controls |
| --- | --- |
| **Details → Access**, all machine types | Assign or remove specialists, review each agent’s workspace, and edit its allowed tools when the machine and account support it. Each agent can use only tools enabled on the machine. |
| **Details → Settings and rules**, personal and organization connections | Set when operations need owner confirmation. Discard restores the latest saved confirmation and saved-login settings and clears the automatic-update draft. On supported nodes, configure automatic updates and saved-login typing. The node’s local configuration controls its enabled tools. |

### Give an agent access

1. On the Web pairing page, once **Machine connected** appears, select **Review machine access** to open that machine's **Access** tab. To return later, open **Machines → Details → Access** on the machine you want.
2. Select NyxBot or a specialist. NyxBot has owner membership. For a specialist, switch on **Assign this machine** and save the assignment. When capability editing is enabled, a newly assigned specialist starts with its tools off. An organization specialist can be assigned only to its own organization’s machines. A personal agent can use an organization machine its owner administers.
3. Review **Workspace** for that agent. **Approval needed** means the agent cannot use the machine until the owner approves an access option. On a supported host, select **Separate workspace and browser for this agent**. On Linux, separation requires Landlock ABI 6 or later and the other prerequisites shown in the capability report. For shared access, read the warning, turn on **I choose shared access and understand the risk of running commands**, and select **Request approval for shared access**. In shared mode, agents can share files and authenticated tabs. Enabled shell commands run as the machine's command user and may read node tokens, signing secrets, and stored credentials. Expand **Shared access risks** for the full explanation.
4. After requesting either workspace mode, look for **Approval requested. Review the request to continue.** next to **Review machine access approval**. The link opens the exact approval card in its NyxBot conversation. You can also review the card inline in Machines and select **Allow** or **Deny**. **Allow** applies the reviewed workspace choice. If the card expires, return to the same machine and request a new one.
5. Review the resulting **Allowed capabilities**. For a website visit, look for **Secure browser**. When capability editing is available, enable the tools the task needs and save the changes. The node's enabled tools set the upper bound. Workspace choice and owner approval are available even when capability editing is off.

### Use the machine from chat

Open the selected agent’s chat and name the machine and the action. The agent can use `nyx__machine_list` to discover machines and inspect its effective access. The chat needs no separate connection or pairing code. The node must be online and advertise the tool, and the agent must have a usable workspace and permission for the operation. The machine’s confirmation policy and the agent’s access mode can require approval during a turn.

These rules also apply to agent threads in group chats. Guest turns and shared-agent recipients cannot run machine tools. For organization specialists, NyxID checks the acting member’s live organization access and the specialist’s grants.

Every machine detail starts with its name, management label, refresh and close controls, status, enabled tools and workspace sharing. The tabs follow immediately. **Overview**, **Access**, **Activity**, and **Settings and rules** appear first on every machine. A connected machine shows node operations in Activity and offers owner confirmation, saved-login typing and supported updater controls in Settings and rules. The sheet has one close control, which checks unsaved drafts. Its tabs scroll horizontally, show a trailing fade when more tabs are available, and reveal the selected tab after linked or programmatic navigation.

For a cloud task, ask NyxBot for the result in chat. NyxBot can reuse or create a CMA environment when the task needs one. Follow progress in the chat’s task card. To inspect or manage that specific environment, open **View execution → Environment**. If setup stopped before the task had an agent, owners with CMA Sandboxes enabled can search for **Sandboxes** to review their allocation and recovery options. Use **Machines** when you want an agent to work on a particular computer.

### Verify a browser task

In the selected agent's owner chat, give the machine name and a page-specific request. For example, “Use the secure browser on my machine `my-remote-machine-test` to open https://pickcupcraze.com/joke-of-the-day/ and report the first five jokes displayed. If the page shows fewer, tell me how many you found.” Verify the machine identity and browser result in the turn.

| What you see | What to check |
| --- | --- |
| A self-hosted machine is **Disconnected** | Check the node daemon on the host where you ran setup. Use `nyxid node machine status` to inspect its local state. |
| The node is online and **Workspace** shows **Approval needed** | Open **Machines → Details → Access**, select the agent, and request the intended workspace mode. Use **Review machine access approval** to find the card. |
| The workspace is approved and the browser tool is unavailable | Check that the machine has Browser enabled and the selected agent has Secure browser access. |

The **Saved logins** tab in Machines manages website credentials. Agent Details may also expose a particular agent's machine membership, capabilities and login grants. Provisioning, owner settings and lifecycle operations belong in Machines.

For a site that uses an authenticator app, open **Machines → Saved logins** and
add or replace the login. Paste the site's setup key or `otpauth://` address in
the optional two-factor setup field. You can leave spaces, dashes and trailing
`=` signs in the key. Use the setup key from the site, never a temporary code
or a recovery code. Keep it out of chat.

## What the user asked for

> extend the credential node that we have, such that user can install it easily
> either on host, remote VM or container, so … nyxbot or/and specialist agents
> can use that to access the user's machine to help with stuff like coding,
> computer use etc, best is https://github.com/trycua/cua the cua driver … we
> recommend user to install on a remote machine or container that is not their
> own personal one to be safe and they can install multiple node as before …
> nyxbot or agents can fix or modify files for either coding or docs etc, or image
> generation, git clone from github etc as long as user have those services
> connected.

The credential node (`nyxid node`, `cli/src/node/`) keeps everything it does
today (proxying, node-held credentials, SSH). It gains **machine access**: the
owner of a node can let their NyxBot and chosen specialist agents run commands,
read and change files, use git with the owner's connected services, and operate
the desktop through the cua driver, on that machine.

Nothing here may break existing nodes, proxying, SSH, NyxBot or specialists.

## Shared machines, action cards and activity

Agent details → Access separates machine assignment from the per-machine workspace
and capability editor. The assignment picker shows loading, refresh failure with
Retry, and a confirmed empty inventory as distinct states. Saved selections remain
visible when their machine or login cannot be loaded. **Review machine access**
opens the editor without discarding other form drafts. Save the assignment before
reviewing its effective permissions; selecting a machine alone does not enable all
tools. The options list contains machines eligible for access review, including
machines that still need an owner selection.

Capability drafts survive polling, refresh failures and permission-revision
changes in both Agent details and Machines → Details → Access for connected machines. When the saved machine
permissions, workspace mode or editing authority change, the draft stays visible
and saving is blocked until **Discard edits and reload** or Discard accepts the
current server state. A revision change that leaves those values unchanged adopts
the new revision and retains dirty values, so saving machine assignments does not
block a capability draft in the same reviewed operation. Pending saves do not
announce their own accepted cache update as a conflict. A pristine editor follows
the current revision.
Refresh failures keep known controls visible and block writes until recovery. Capability-save failures retain the server-provided diagnostic inside the capability form; readiness, authentication and rate-limit responses retain shared recovery guidance, and unrelated Assistant requests retain the shared transport’s generic server-failure copy.
Workspace approval requests use saved permissions and require capability edits
to be saved or discarded first. They remain separate owner-card actions. Computer
and developer-browser controls explain that Secure browser is required. Local
capability ceilings, maintenance rights, feature gates and approval rules remain
authoritative.


Machine rows distinguish assigned and unassigned machines, the stored workspace
mode, enabled tools and pending permission delivery or cleanup. Saving capabilities
on an unassigned specialist row also assigns that machine; approving its workspace
request does as well. Approval grants the machine’s currently available
capabilities when protocol v2 is unavailable, or when owner selection is still
required and capability editing is off. The editor explains these consequences
before the request.
Machine settings links open the exact editor through
`/assistant?agent=<agent>&details=grants&machine=<node>`. The initial link opens
its target once; leaving it with Back and switching tabs does not reopen it.
Closing the unified Machines → Details sheet clears its `/assistant/machines?machine=<node>` selection and preserves the Saved logins tab when it was selected. A known machine visible to an organization member opens a maintenance-status notice when the member cannot manage it.
Setup assignment pickers exclude shared, destroyed and non-maintainable specialists and enforce the selected owner. Details → Access also offers same-organization read-only specialists with membership editing disabled. Their detailed workspace and capability settings are visible only to maintainers; the view does not request those settings for non-maintainers.

**Saved logins on this machine** shows inherited, explicit-empty and selected
scopes. Personal NyxBot can choose available account logins; personal specialists
choose from their saved agent grants. Organization agents cannot use personal
saved logins. Separate workspaces require an explicit selection; legacy workspaces
can inherit. Changing a separated assignment's logins resets its browser profile
and signs out existing sessions. Login filling requires Secure browser, but its
allowlist remains editable while the browser is off so revoked logins can be
removed. Selected logins no longer granted to a specialist retain their known
labels and explain that they must be removed before saving. Capability saves stay
blocked until those entries are removed. Organization agents with stale personal
login selections have an explicit removal action. Unknown selected IDs remain
removable. The developer browser receives no saved logins. Change review resolves known login IDs to labels.

Separate and shared workspace requests display **Review machine access approval**
beside the submission status. The link opens the NyxBot conversation and
approval card identified by the server's response. The notice is scoped to the
requested revision. Mode changes require owner approval even in Full access.
A closed request can be retried while selection is still required. A context
request starts with an explicit empty machine-login selection when the prior
selection was inherited. The UI states this before the request and points to
the machine login editor after approval. Healthy separated access places the
shared-access option behind **Switch to shared legacy access (advanced)**.
Missing selection and unavailable support keep recovery visible.

Capability saves parse and cache the server's returned machine options and reset
the form to the accepted revision and values. A blocked draft names its machine
in the pinned save bar and explains the required recovery. Inline refresh remains
available inside a nested editor. Browser-dependent controls explain their
prerequisite, and disabling Secure browser clears Computer and Developer browser.
Machine setup also requires Browser for Computer.
Machine and login inventory queries run only for the requested picker; read-only
Retry remains usable. Read-only organization members resolve names only from an
already-authorized node cache and never invoke the maintainer-only machine read.

Existing `shared_legacy` assignments share the node's legacy workspace and browser
session. A `separated` assignment uses its agent/person/group context's private
workspace and secure/developer browser profiles. The Machines page and node
settings say **Sharing set per agent**; each assignment shows **Shared legacy**,
**Separate workspace and browser**, or **Owner selection required**. Command/node
credential separation alone does not separate specialists' files or authenticated
tabs. Use a separate machine container or VM per agent for stronger separation;
containers still share their host kernel. See [the separation contract and
residuals](MACHINE_AGENT_ISOLATION.md#w94-new-assignment-selection).

Machine actions in chat have metadata cards: browser action and an existing
encrypted screenshot thumbnail when one was returned, file read/write byte
counts when the node reports them, and command/job status and observed exit
codes. Background admission is shown as running; subsequent history reads use
the job's current state. Missing historical exit/byte information stays unknown.
Stop cannot turn a late result into a successful receipt. MCP `isError` results
are failures for every tool, including tools transported with HTTP 200 or SSE.

Command excerpts are **off by default**. In a private owner thread, expand
“Command excerpt preference” to opt into future captures. NyxID stores at most
2 KiB stdout and 1 KiB stderr (40 lines combined), after the node's live secret
redactor, a second credential-pattern scrub and removal of terminal controls.
Output may still contain private data. Excerpts are envelope-encrypted attachment
rows (`origin: machine_preview`), never audit or log content. Disabling stops
future capture; it does not remove previous excerpts. They expire after the
shorter of 30 days and the admin's document retention, enforced on reads and by
the existing fenced sweep. Expired excerpts show a placeholder; deleting the
conversation or purging its owner removes them. Complete the server replica
upgrade before enabling captures so all reads enforce this retention contract.
Guests and agents cannot enable capture. Group cards publish metadata only,
without private excerpt/screenshot references or consent settings.

**Machines → Activity** shows actions and outcomes, with a picker of visible agents
by display name or @handle and an “Unknown (older node)” option for unattributed
rows. Names are batch-loaded under the viewer’s existing ACLs; raw IDs appear
only in the collapsed correlation disclosure. Cards and activity rows show the
current machine name, with a short-ID fallback when it is unavailable.
New `machine_operation` audit rows carry operation, activity, agent and job
correlation IDs. Older attribution stays unknown. Personal owners and organization
admins can see this bounded metadata view; it grants no transcript or attachment
access. It contains no commands, paths, URLs, file contents or output. Pages use
indexed cursor queries (50 rows by default, 100 maximum, a 3-second query limit)
and batched job lookups. No additional machine execution authority is introduced.

## Decisions

### D1. Capabilities and terms

A node's machine access has three independent capabilities:

| Capability | What agents can do |
|---|---|
| `shell` | Run commands (foreground or as background jobs) and use git |
| `files` | List, read, write and edit files, move files between the machine and the conversation |
| `computer` | Operate the desktop (screens, windows, apps, input) through the cua driver |

User-facing name: **machine** ("Let agents use this machine"). A node with no
capability enabled behaves exactly as today.

### D2. The machine's owner opts in on the machine (node-local authority)

The node's local configuration is the authority for what the machine exposes.
Nothing the server sends can enable a capability.

- New `[machine]` section in the node config (per `--profile`):
  - `shell`, `files` and `computer` booleans, default off;
  - `roots`: one or more directories the file tools and command working
    directories are confined to. The default is a dedicated workspace directory
    the enable command creates, `~/nyxid-workspace` (container:
    `/workspace`);
  - `computer_mode`: `standard` (default) or `unrestricted` (cua's mode, D7);
  - limits with safe defaults: max concurrent jobs (4), max command timeout
    (3600 s), output caps.
- CLI (all accept `--profile`):
  - `nyxid node machine enable [--shell] [--files] [--computer] [--root DIR]... [--computer-mode standard|unrestricted] [--allow-root]`;
  - `nyxid node machine disable [--shell|--files|--computer|--all]`;
  - `nyxid node machine status`: what is enabled, roots, cua driver version
    and permissions (macOS Screen Recording/Accessibility), and warnings.
  - `enable` with no capability flag enables `shell` and `files`.
- The node refuses to enable `shell` or `computer` while running as root unless
  `--allow-root` is given, with a warning.
- The node advertises its machine capabilities through the existing node
  capability reporting (`NodeCapabilitiesMsg`, `node_owner_service::record_capabilities`):
  enabled capabilities, OS, arch, root display names, cua driver version,
  computer mode and the cua tool list. Changes take effect when the daemon
  restarts or reconnects.
- The server stores the advertised machine profile on the `Node` (additive,
  serde-defaulted). It only ever narrows: a request for a capability the node
  did not advertise is refused server-side, and again node-side.

### Guest file handoff

This is a narrow, owner-preauthorized machine authority. Guest turns never get
machine tools. Only the personal specialist's first-party human owner can set
one destination in Agent Details. The owner selects a personal files node,
an existing absolute directory and optionally text-only delivery. All admitted
personal guest messages with attachments on that specialist's linked channels
qualify. Clearing stops new admissions. An admitted transfer may finish or fail.

Each admitted personal guest channel turn has one source event. Busy guests
do not queue and guest turns do not drain pending events. The handoff requires
the initiating guest message sequence and its exact source event metadata.
File delivery additionally requires the same single event in the message and
media receipt. Missing or inconsistent provenance fails closed.

The platform probes the directory before saving. Each delivery uses one signed
`guest_handoff` upload on a node advertising `guest_handoff_v1`. No shell,
job, agent grant, owner turn or guest-supplied path participates. The signature
binds the node, directory, stream length and manifest digest. The files worker
checks local roots and exclusions, opens each component without following links,
and creates an exclusive subdirectory named with receipt time in milliseconds
and a short SHA-256 prefix of the platform message ID. It verifies sizes and
SHA-256 while writing new files. Consume only directories with a complete
`manifest.json`, published last. Never execute files or interpret guest text
as instructions. The owner manages local retention, including incomplete items.

The manifest carries platform, bot, conversation, opaque bot-scoped sender,
platform message ID, receipt time, sanitized filenames, byte sizes, SHA-256
and untrusted message text. Each message allows ten files within the channel
media limits. A sender can submit 30 items per rolling hour and a bot 500 per
rolling day. Metadata receipts fence duplicates. There is no staging or retry.
An interrupted transfer can have an unknown outcome. See
[guest media](chat/10-uploads.md#personal-channel-guest-media) and
[readiness](SECURITY_ROLLOUT_READINESS.md#guest-file-handoff).

### D3. Who may use a machine (server-side authority)

- **Callers:** the owner's NyxBot and specialist agents, meaning their assistant
  chat keys (NyxAgent conversations, including group member threads), on turns
  started by the owner. That is the whole audience the user asked for. Guest
  turns (`ChatAuthority.guest`) never get machine tools, at any guest access
  level: machine access is the owner's, like SSH. Other API keys, delegated
  tokens, relay tokens and service accounts get no machine tools.
- **Which machines:**
  - NyxBot uses its stored assignments on machine nodes the owner can use;
    flag-off compatibility preserves reachability frozen at the W9.4 cutover,
    while new reachability requires a recorded owner separation choice;
  - a specialist may use only the machine nodes granted to it;
  - "can use" = the node's owner is the agent's owner, or the node is org-owned
    and `org_service::resolve_owner_access(owner, node.user_id)` gives the owner
    write access (org admins);
  - every call re-checks this live, together with the node being online and
    advertising the capability.
- **Specialist grants:**
  - a new `AssistantAgent.machine_node_ids`, stored **beside** `grants`, not in
    it, for the same rolling-deploy reason as `guest_access`: replicas that
    predate it rewrite only `grants`;
  - `nyxid__spawn_subagent`, `nyxid__grant_subagent` and `nyxid__revoke_subagent`
    accept `machines` (node names or IDs); `nyxid__list_subagents` and the
    agent summary show them;
  - the agent page's Grants form has a machine picker;
  - `PUT /agents/{id}/grants` accepts an optional `machines`, and left-out means
    unchanged;
  - a specialist calling an ungranted machine gets the existing permission
    request flow (`decider: orchestrator`), new kind `machine`, decided by
    NyxBot (`nyxid__decide_permission`) or the owner, never granted
    automatically.
- **Owner confirmation per node:** a server-side per-node setting
  `machine_confirm`:
  - `none` (default): no confirmation;
  - `changes`: every operation that changes the machine (exec, write, edit,
    git fetch/pull/push/clone, file save, computer actions other than pure
    observation) needs a single-use action card first, reusing the existing
    action-card/acknowledgement machinery of destructive account tools. In chat
    apps it is decided with the card's 4-digit code, as today;
  - `all`: reads need a card too.

  Only the owner changes it, on the Assistant → Machines page, through a human-only route.
  NyxBot cannot change it; it can hand out the settings link.

### D4. Tools

These are native MCP tools, listed and callable only for chat keys allowed by
D3. They are discoverable through `nyx__search_tools` and described so the
model knows when to use them. Names:

| Tool | Purpose |
|---|---|
| `nyx__machine_list` | Machines the caller may use: name, id, status, OS, capabilities, roots, computer mode, confirmation setting |
| `nyx__machine_exec` | Run a command. `{machine, command, cwd?, services? (explicit slugs or IDs; default empty), env?, stdin?, timeout_secs? (default 120, max node limit), background? }`. Foreground returns `{exit_code, stdout, stderr, truncated, duration_ms}`; background returns `{job_id}` |
| `nyx__machine_job` | `{machine, job_id, wait_secs? (≤ 60), output_offset?, stderr_offset?}` → status, exit code, new output since each offset |
| `nyx__machine_job_cancel` | Cancel a job (kills its whole process group) |
| `nyx__machine_list_files` | `{machine, path, depth?, glob?}` bounded listing |
| `nyx__machine_read_file` | `{machine, path, offset?, limit?, encoding? text\|base64}` paginated; binary files as base64 only when asked |
| `nyx__machine_write_file` | `{machine, path, content, encoding?, mode create\|overwrite\|append, expected_sha256?}` returns new sha256 |
| `nyx__machine_edit_file` | `{machine, path, old_string, new_string, replace_all?, expected_sha256?}`: exact-match replace (fails on 0 or ambiguous matches) |
| `nyx__machine_save_attachment` | Write an attachment from this conversation or group to a workspace path (up to 20 MiB; update older nodes before saving files over 5 MiB) |
| `nyx__machine_share_file` | Attach an image file from the machine to the conversation, so the owner sees it (same rules as tool images: PNG/JPEG/GIF/WebP, ≤ 5 MiB, verified magic bytes) |
| `nyx__machine_computer` | Call one cua driver tool the machine advertises: `{machine, tool, arguments}` |

- **Output bounds.** NyxAgent hands each result to its model as one string
  truncated at 10,000 characters (`docs/chat/08-nyxagent-engine.md`, Tool
  images). So results are compact JSON, streams are capped (head and tail kept,
  with `truncated` flags and byte counts), and reads, job output and listings
  paginate. Hard caps are server-side and node-side. Text pages from
  `nyx__machine_read_file` (`encoding: "text"`) and `nyx__machine_job`
  (`stdout` and `stderr`, each using its own byte offset) end on a UTF-8
  character boundary by backing off at most 3 bytes and returning the consumed
  source-byte offset; if `limit` is smaller than one UTF-8 character, a single
  complete character is returned so paging makes progress without replacing
  valid bytes, while genuinely invalid UTF-8 bytes keep lossy decoding and
  `encoding: "base64"` returns exact byte slices.
- **Images.** Screenshots and other images from `nyx__machine_computer` follow
  the existing tool-image pipeline: chat keys get a text note plus an owner-only
  conversation attachment; pixels never enter the result text. The driver's
  accessibility and element state (`get_window_state` and so on) is text, and
  that is what the model works from.
- **Where tools appear.** Tool descriptions say machines are the owner's and
  that commands run with the node user's full permissions on that machine.
  Stable instructions include machine use guidance for NyxBot when its already
  loaded v2 assignment policy grants any capability; specialists retain the
  machine-membership rule. Guests receive neither use nor setup guidance.
  This snapshot is guidance only: discovery and execution still recheck live
  access, node capabilities and restrictions. Removing or adding the guidance
  changes the stable fingerprint and refreshes an existing agent session.
- **Search delivery.** Native and service tools use one relevance ordering.
  Filler words do not score, and command/file descriptions include ordinary task
  wording. Assistant search responses fit NyxAgent's 10,000-character limit,
  including the escaped MCP content envelope. Lower-ranked matches are omitted
  as whole entries with an explicit truncation notice; narrow the query for more.
  A schema that alone exceeds the budget is explicitly omitted (available from
  `tools/list`), never partially rewritten. Failed machine discovery emits a
  fixed-reason, metadata-only warning and leaves unrelated tools available.
- **Configured shared mode is supported.** An assignment in `shared_legacy`
  runs its granted shell/file operations normally, including on headless hosts
  reporting `separated_requires_managed_browser`. This is the configured mode,
  not a fallback; no browser grant or extra separation approval is required.
  Keep the shared OS-user/workspace risk warning and all existing capability,
  confirmation and owner-control checks. Only a `separated` assignment refuses
  execution when separation is unavailable. Restore support or change its mode
  through an owner action card; conversational permission never downgrades it.
  `nyxid__machine_capabilities` returns `execution_note` and, when needed,
  `separated_setup_note`; `machine_list` includes the execution note too. Machines
  settings distinguish this effective mode from optional separation setup.
  Browserless separated contexts remain a follow-up described in
  [MACHINE_AGENT_ISOLATION.md](MACHINE_AGENT_ISOLATION.md#browserless-separated-contexts-follow-up-1800).

### D5. Protocol

- **Messages.** New node WebSocket messages for machine operations: a request
  from NyxID, a final result, and streamed output for jobs. They reuse
  request/response routing, cross-replica dispatch (`node_dispatch`) and the
  timeout patterns of `ssh_exec`/`ssh_exec_result` and proxy requests. Read
  `docs/NODE_PROXY_PROTOCOL.md` and follow its conventions; document the new
  messages there.
- **Signing.** Every machine request NyxID sends is signed with the node's
  signing secret, bound to request ID, node ID, operation and a digest of the
  parameters, with a timestamp and nonce the node checks (replay window). The
  node rejects unsigned, stale or replayed requests, even when
  `NODE_HMAC_SIGNING_ENABLED` is off for proxying.
- **Negotiation.** Nodes and servers that predate this ignore it. The server
  only sends machine requests to nodes that advertised machine capabilities.
  The node only accepts them when locally enabled.

### D6. On the machine (node agent)

- **Process model.**
  - Commands run as the node's OS user, never elevated, through the platform
    shell (`sh -lc` on Unix, PowerShell on Windows if the node supports Windows),
    with no TTY and stdin closed unless given.
  - Each command gets its own process group. A timeout or cancel kills the
    group (SIGTERM, then SIGKILL after a grace period).
  - Background jobs are bounded (max concurrent, retained 1 hour, output ring
    buffer), and survive a WebSocket reconnect but not a daemon restart.
- **Environment hygiene.**
  - Child processes get a clean environment: an allowlist (PATH, HOME, USER,
    LANG/LC_*, TERM=dumb, SHELL, TMPDIR) plus request-provided `env`, bounded.
  - Request-provided `env` values of at least 8 UTF-8 bytes (and their common
    encodings: base64, base64url, hex, percent-encoding) are scrubbed only from
    the output of the job that declared them (live streaming, foreground
    summaries and retained/paginated reads) within a bounded aggregate per-job
    scrub registry; values under 8 bytes are not registered, and request `env`
    values never enter the process-wide session redactor.
  - Process-wide session redaction covers node-injected credentials across all
    machine outputs — saved-login values of any non-empty length (including
    6-digit TOTP codes) and job-bound service gateway tokens — plus owner
    desktop input of at least 8 UTF-8 bytes. The node budgets 1 MiB of stored
    patterns for credentials and a separate 4 MiB for owner text, including
    encodings in each budget. Displays and separated contexts share the
    owner budget. Pending fields reserve capacity in that budget before
    insertion. Registration refuses new patterns that exceed available space.
    Registered values stay protected through hand-back, panel reopening, and
    node reconnect until the node process exits. Restart clears the registry.
    The agent may then see earlier text retained in the browser, jobs, or files.
  - They never inherit NyxID or node secrets: tokens, signing secret, keychain
    or credential-store paths, `NYXID_*` variables.
  - File tools refuse the node's own config/credential directories even inside
    a root.
- **Roots.**
  - File tools and `cwd` must resolve inside a configured root: canonicalized,
    symlinks resolved, no `..` escape, TOCTOU-safe opens (`O_NOFOLLOW` or
    re-checks) where the platform allows.
  - Writes are atomic (temp file plus rename) and keep existing permissions.
  - `expected_sha256` gives optimistic concurrency.
  - The shell itself can reach anything the node user can. That is what `shell`
    means, and `status`, docs and the UI say so plainly.
- **Git and other connected services** go through the machine's service
  gateway (D14). No credential is ever sent to the machine.
- **Transfers.** `save_attachment` streams the attachment from NyxID
  (owner-only, same conversation or group, up to 20 MiB on updated nodes;
  older nodes retain 5 MiB). See [assistant uploads](chat/10-uploads.md).
  `share_file` retains its 5 MiB limit and streams a verified
  image into `assistant_attachments` (≤ 8 per turn, existing rules).
  When the worker confirms a missing source inside the authorized workspace,
  the node sends a non-retryable `proxy_error` with status 404 and reason
  `machine_file_not_found` before starting the response stream. The server
  returns machine error 12423 and the share card prompts the owner to check the
  filename or relative path. Older nodes and older request-serving replicas
  give their generic transfer error in this case. Interrupted streams still fail
  through the existing transfer error path.

### D7. Computer use through the cua driver

- **What it is.** The cua driver (MIT, Rust, `libs/cua-driver` in trycua/cua)
  exposes GUI tools over MCP stdio (`cua-driver mcp`): screenshots/desktop
  state, window state with snapshot-bound elements, click, type, keys, scroll,
  drag, apps, windows, clipboard and so on (28 tools in the pinned 0.31.0 contract).
  It has no shell tools; ours cover that.
- **Managed install.**
  - `nyxid node machine enable --computer` installs a pinned cua driver release
    into the node's own directory. The download must be verified against
    SHA-256 values pinned in NyxID for each supported platform; there's no
    trust-on-first-use.
  - Alternatively, `--cua-driver PATH` uses an existing binary; its version is
    checked.
  - Never install or enable the optional `cua-perception` extension (AGPL).
  - Turn off cua telemetry.
- **Running.**
  - The node starts `cua-driver mcp` lazily on the first computer call, keeps
    one session, restarts it if it dies (bounded), and relays `tools/call`.
  - The advertised tool list comes from `tools/list`, filtered to the driver's
    public contract.
  - macOS: guide the owner through Screen Recording and Accessibility grants
    (`status` shows them). Linux needs a display; the container image provides
    one.
- **Permission mode.**
  - `computer_mode` selects cua's permission mode at launch (never over the
    tool protocol).
  - `unrestricted` needs the explicit flag, prints cua's own warning, and is
    the default only in the machine container image (D8), which is disposable.
  - In `standard` mode, actions cua reserves for human consent are refused on
    an unattended machine; the result says so.

### D8. Easy install on a host, a remote VM or a container

- **Host or VM:** the existing installer plus one setup command. The one
  command registers, enables the chosen capabilities, installs computer use if
  asked, and installs and starts the daemon (launchd/systemd, `--profile`
  aware):

  ```
  nyxid node setup --token nyx_nreg_… [--machine] [--computer] [--root DIR]
  ```

  `nyxid node register` and `daemon install` keep working as today.
- **Container:** a new image, `nyxid-node-machine`, published next to the
  existing node image by the Publish Images workflow. Remember that Dockerfiles
  stage workspace members by hand. It contains:
  - Ubuntu LTS, a non-root `agent` user, and a `/workspace` volume;
  - Xvfb with a light window manager;
  - the pinned cua driver, `computer_mode = unrestricted`;
  - git, curl, ca-certificates, python3, nodejs, ripgrep and build tools;
  - the node agent.

  On first start it registers with `NYXID_NODE_TOKEN` and persists its identity
  in a volume. `nyxid node docker … --machine` uses it.
- **Web (Assistant → Machines page):**
  - **Add a machine** offers **This computer** (default), **Remote VM** and **Docker**.
    After review, the page requests a single-use token from `POST /machines/setups/{id}/token`
    and shows the command for the selected install method.
  - A plain safety note: use a VM or container, not your personal computer.
    Agents act with that user's full access, and prompt injection is possible.
    On a non-separated machine, commands can read the node token, signing
    secret, config and locally stored credentials. Setup, Assistant → Machines and machine
    status say so explicitly, with a persistent Not isolated badge when shell
    is enabled. Recommend the container or `--separate-users`; proceeding
    remains the owner's choice.
  - Machine settings open in a sheet with capabilities, roots, computer mode,
    `machine_confirm`, the single-user login opt-in and specialist grants.
    Studio Nodes retains generic infrastructure management and a read-only
    machine summary linking here.
- **NyxBot:** leads the whole setup from chat (D13).

### D8a. Out of scope for this release

Interactive TTY sessions and Windows containers. Write these down as follow-ups;
do not half-build them.

### D13. NyxBot sets machines up: it must be a breeze

The user: "nyxbot need to help user to set up this, so setting up should be a
breeze". The owner says "set up a machine for coding" (in the app or in a chat
app) and NyxBot takes it from there. Setup never exposes a credential to the
model: a registration token in the model's context would let a prompt injection
register an attacker's machine as the owner's, and agents would then send it
commands and files. So registration tokens appear only on NyxID pages the
owner opens, or on the machine itself, never in tool results or the transcript.

**Two ways in, both driven by NyxBot:**

1. **Setup link.** NyxBot calls `nyxid__machine_setup_link`:
   - Arguments: `{name?, where: this_computer | vm | docker, capabilities?, grant_to?: specialist name or id}`.
   - It returns a link to a one-page setup at `/assistant/machines/new?...` with the
     choices prefilled, like `nyxid__channel_bot_setup_link`.
   - On that page, the owner:
     - reviews the choices, including "let <specialist> use it" when `grant_to`
       is given;
     - reads the safety note;
     - gets a single copyable command with a fresh single-use setup token:
       - host or VM: one line that installs the CLI if missing and runs
         `nyxid node setup` with the token and the chosen capabilities;
       - Docker: one `docker run` with the token in an env var.
   - The page shows live progress: waiting for the machine, connected, and each
     enabled capability. The open page follows the node offline and back online.
     If a paired machine loses its profile or is removed, progress links to **Machines**.
     A setup started from chat also links back to that conversation.
2. **Pairing code**, for a machine the owner is already logged in to, e.g.
   over SSH:
   - The owner runs `nyxid node setup --machine [--computer]` with no token.
     The machine prints a short code and a link, `…/assistant/machines/pair?code=…`, as
     in the device-login flow (`docs/DEVICE_LOGIN_PROTOCOL.md`).
   - To approve, the owner opens the link (the page shows the machine's
     hostname, OS, IP and requested capabilities, and requires an explicit
     confirm), or tells NyxBot the code. Reviewing another code clears the previous
     request’s decision feedback and starts a fresh confirmation.
   - If told the code, NyxBot calls `nyxid__machine_pair { code }`. That raises
     an action card showing the same machine details, which only the owner can
     decide (code-quoted confirmation in chat apps, as for other cards).
   - The code alone grants nothing. Until approved, the machine holds no
     credential and receives no requests.
   - The container image uses this when started without a token, printing the
     code and link in its logs.

**After connection:**
- **Watch.** Both paths are watched (`nyxbot_watches`, as for channel-bot setup
  links). When the machine registers and reports its capabilities, the waiting
  NyxBot thread is woken with a "machine connected" event.
- **Follow-up.** NyxBot can then confirm with `nyx__machine_list`, run a
  harmless check (e.g. `uname -a` / `git --version`), grant the machine to the
  specialist the owner named (the setup page's choice, or a normal grant), and
  continue the task.
- **Guidance.** NyxBot's instructions describe this flow, recommend a VM or
  container over a personal computer, and explain in one sentence what each
  capability allows. For computer use it tells the owner about the macOS Screen
  Recording/Accessibility prompts.
- **Failures.** They are reported back to the thread:
  - the setup expired;
  - the pairing was declined;
  - cua permissions are missing;
  - the machine is offline.

**Mechanics:**
- **Setup tokens.** Setup-link tokens reuse the node registration token
  machinery. They are single-use and short-lived, and carry the capabilities
  and grant intent. Only hashes are stored. The issuance response is the only
  source of the command. Setup metadata contains progress and reviewed choices.
  The command's lifetime uses the time remaining in the setup's fifteen-minute
  window, measured from setup creation. Registration enforces expiry. MongoDB
  removes expired registration records and purges setup records asynchronously.
- **Fresh setup recovery.** When a command was issued and is unavailable on the
  page, **Start a new setup** opens a separate review with only the install
  method carried forward. The rest of the form uses the new-setup defaults.
  The next explicit submission creates a separate setup. An earlier unused
  command remains valid until it expires, and any NyxBot watch stays attached
  to its original setup.
- **Pairing codes.** Pairing codes follow the device-code patterns already in
  the codebase: HMAC-stored codes, rate limits, expiry, and approve/deny racing
  atomically.
- **Result.** Both paths end in the same node registration as today, plus
  machine enablement on the node and the optional specialist grant.

### D14. Connected services from the machine: git, SDKs, scripts, CLIs

The user: "the git command and stuff can also be from the github service they
have connected on nyxid, and other services". Commands agents run on the
machine can use the owner's connected NyxID services (GitHub for `git`, OpenAI
for an image-generation script, any other connected service through its API)
**without the machine ever holding a credential**. Credentials stay in NyxID,
calls are audited, billed and approval-checked exactly like the agent's MCP
calls, and revoking a connection works immediately.

**Gateway:**
- **Least privilege per job.** `nyx__machine_exec.services` explicitly declares
  the services this command needs. NyxID validates slugs/IDs against live key
  access and stores both ID and slug on `MachineJob`. Omitted/empty means none.
  Every gateway call must match that declaration and remain accessible to the
  key. An undeclared request says to declare its service on `nyx__machine_exec`.
  Machine confirmation cards and audit records list those services.
- **Where it listens.** The node runs a service gateway on loopback only
  (`127.0.0.1`, an OS-assigned port), for the commands and jobs it starts.
- **Per-command token.** Each command or job gets a fresh random gateway token
  in its environment. The token is local to the node and meaningless to NyxID.
  It maps to that job and expires when the job ends. Requests without a live
  token are refused.
- **Forwarding.** Requests to `$NYXID_GATEWAY_URL/s/{slug}/{path}` are forwarded
  over the node's WebSocket as a node-signed "machine service call" and
  streamed back. Streaming responses and large downloads are streamed, not
  buffered. For a catalog CMA `GET` with an opaque request stream, the gateway
  verifies the stream is empty before [CMA admission](chat/12-cma-sessions.md#proxy-creation-and-responses-v2-journey).
  This lets a download resume with `Range` while keeping streamed uploads
  blocked. The gateway relays the upstream's `206` or full `200` response.
  Both relay hops share `nyxid-machine`'s end-to-end response-header
  allowlist (`content-type`, `content-encoding`, `content-length`,
  `content-language`, `content-disposition`, `cache-control`, `etag`,
  `last-modified`, `expires`, `vary`, `accept-ranges`, `content-range`,
  `retry-after`, `location`, `operation-location`, `content-location`), keeping
  `Content-Encoding` and `Content-Length` together on compressed SDK and git
  responses while dropping hop-by-hop, credential-bearing (`set-cookie`,
  `www-authenticate`, `proxy-authenticate`), CORS and `link` headers. Both hops
  apply the [proxy cache policy](SECURITY.md#header-allowlists) after filtering. Bodyless
  responses (`304`, `204`, `1xx`, `HEAD`) complete with an empty body
  (`204`/`1xx` omit `Content-Length`). On the server hop, `Location`,
  `Operation-Location` and `Content-Location` resolve against the service base
  URL and rewrite same-service targets into gateway coordinates
  (`/s/{slug}/...` or `/git/{host}/...`), dropping values outside the base path
  or carrying userinfo or injected credentials; cross-origin `Location` is
  forwarded verbatim only on 3xx redirects to explicit-scheme, non-loopback,
  non-metadata targets without userinfo or credentials.
- **Server-side execution.** NyxID runs the call through the existing proxy
  pipeline (`execute_proxy`) with the identity and authority of the chat key
  whose machine operation started that job: NyxBot's services, or the
  specialist's grants. That covers service allowlists, approvals, billing,
  node routing of node-held credentials, the platform-key ACL and audit.
- **Server-side checks.** NyxID honours a service call only when it names a
  job that NyxID itself started on that node, for that conversation, and that
  is still running. A compromised or rogue machine therefore cannot call
  services for another conversation, another agent or after the job.
- **Guests.** Guest turns never start machine operations, so they can never
  reach the gateway.

**Environment for commands:**
- **Always set:** `NYXID_GATEWAY_URL` and `NYXID_GATEWAY_TOKEN`.
- **Also set for commonly used SDKs**, only for services declared for this job:
  - `OPENAI_BASE_URL` / `OPENAI_API_KEY`, pointing to the gateway;
  - the equivalents for Anthropic and other `llm-*` catalog services whose SDKs
    honour a base URL;
  - the API key variable is set to the gateway token, which is useless outside
    this job.
- **Catalog is authoritative.** The server derives SDK variables from
  `inference.wire_protocol`, and git rewrites from catalog `git_http.origin` and
  `git_http.username`. GitHub OAuth/PAT seeds declare `https://github.com` with
  `x-access-token`. The signed exec request carries the environment spec; node
  releases contain no service-slug mappings. Git requires a non-platform
  connected credential. Discovery reuses the shared catalog/MCP ACL resolver,
  and execution reuses the middleware's API-key authority constructor.
- **Visibility.** `nyx__machine_list` shows which connected services are
  reachable from the machine and which environment variables are set.

**Git over the gateway:**
- **Remote side.** NyxID gains a git smart-HTTP route for connected git hosts:
  GitHub is required, and GitLab/Bitbucket follow if they are in the catalog.
  It forwards `info/refs`, `git-upload-pack` and `git-receive-pack` to the
  host (e.g. `https://github.com/{owner}/{repo}.git/...`) with the owner's
  connected credential injected server-side as the host expects (GitHub:
  Basic `x-access-token:<token>`). The same credential resolution, ACLs and
  audit apply, and platform keys are never used. Request and response bodies
  stream; the route must handle multi-GB clones and pushes within the existing
  proxy body limits, raising them for this route only if needed and
  documenting it.
- **Machine side.**
  - For each command, the node points git at the gateway through per-process
    configuration only: `GIT_CONFIG_COUNT`/`GIT_CONFIG_KEY_n`/`GIT_CONFIG_VALUE_n`
    for `url.<gateway>/git/github.com/.insteadOf https://github.com/` (and
    `git@github.com:`), plus the gateway token as an extra header for that
    URL.
  - Nothing is written to global or repo git config.
  - Remote URLs in cloned repos stay `https://github.com/...`.
  - So plain `git clone`, `fetch`, `pull` and `push` of private repos just work
    inside any command declaring the connected GitHub service in `services`.
  - With no git host declared, git goes direct, and public repos
    still clone.
- **Pushing.** A push goes through the approval pipeline like any other
  service write. With `machine_confirm = changes`, the command that pushes
  already needed a card.
- **The GitHub CLI and other API tools.** Use the REST API through the gateway
  (`curl -H "Authorization: Bearer $NYXID_GATEWAY_TOKEN"
  $NYXID_GATEWAY_URL/s/api-github/...`). Document this for agents. Do not
  hand CLIs a real token.

**Failures:** a service the agent may not use, one that isn't connected, or one
that needs approval. The gateway returns a clear HTTP error with the NyxID error
code and message, and the tool result shows it. NyxBot can then offer a
connect link or a permission request, as for MCP service calls.

### D15. Live desktop: watch the agent, take over, hand back

The user: "best is if the node can help to stream the desktop or browser etc
back to nyxbot so it can be controlled or watched on nyxbot on the web like
grok bot, muse …, which with the cua it can pass to user if require like
logging to a website and then hand back the control to nyxbot".

**What the owner sees**
- In NyxBot on the web, a conversation whose agent uses a machine's `computer`
  capability shows a **live desktop panel**:
  - it streams the machine's screen in near real time;
  - it shows the agent's cursor and actions as they happen;
  - it can be expanded or popped out.
  The Assistant → Machines page can open the same view for any computer-capable machine.
- **Controls:**
  - **Take control** switches the controller to the owner. The owner's mouse,
    keyboard (including typing and shortcuts), scroll and clipboard paste in the
    panel drive the machine after a takeover request and an owner-control
    state. While takeover is pending, the web viewer explains when typing can
    begin. A new grant clears prior keyboard focus on the canvas. The owner
    clicks or tabs to the screen after confirmation to send keyboard input.
    The button suppresses repeat clicks while its local takeover intent
    is pending. The viewer clears queued movement when it locally accepts a
    new grant; subsequent owner-control states preserve its queued movement.
    When the admitted node advertises `takeover_correlation`, the relay sets
    that flag on `connected`. Web sends a fresh `takeover_id` (a 36-character
    hyphenated UUID v4) with each `take_control`. The relay validates it before
    claiming control and passes it through the signed `DesktopControl` command.
    The node echoes it on success or refusal. The relay checks the grant before
    confirming it and includes the ID on the resulting state or error, including
    a refusal at the relay. Unrelated errors leave the request pending.
    Owner states carry the session's controller revision as a decimal string
    (`grant_id`). Only the pending request on this connection can start a new
    grant. Repeat states for the same grant preserve input, and late replies
    cannot restore a retired grant. Older viewers can omit the request ID.
    Without the capability, Web uses the legacy exchange. Any command error
    clears its wait and an owner state cannot identify the request it answers.
    A previous viewer's active lease shows a countdown from the server's
    stored expiry. The lease lasts 40 seconds from grant or last refresh.
    Only the acknowledged owner viewer refreshes it, every 10 seconds. An
    open owner viewer can therefore extend the wait. At zero the owner can
    click **Take control** again, even if the server still reports `taking`.
    A reopened viewer also allows an explicit retry when the server reports
    no lease wait. The countdown uses a monotonic browser clock and grants no
    input or control.
  - The web viewer sends the first eligible cursor move immediately and sends
    at most one move every 40 ms. It keeps the latest valid position during each
    interval and sends it when the interval ends, subject to the current control
    and socket checks. A pointer press, hand-back, loss of control, connection
    change or closure, or viewer unmount cancels the pending move.
  - **Hand back** returns control to the agent, with an optional note (e.g.
    "logged in"). Submitting it immediately withdraws local input permission;
    delayed owner-status updates alone cannot restore it. An error during the
    local hand-back wait that supports retry reopens the form with the note
    preserved. The owner can edit and retry while input stays revoked. A state
    with controls disabled clears the local wait. If the server remains in
    `returning`, the owner can request control again once the lease and any
    delivery hold clear.
    Input resumes only after an explicit takeover request and an owner-control
    state. An agent state with controls disabled or a newly accepted takeover
    clears the control error notice and its overlay. Clearing that notice does
    not grant input permission. An uncertain-delivery refusal takes priority
    over other control guidance. The panel keeps the desktop covered and
    shows one restart-and-reload notice even when collapsed. It disables
    input, **Take control** and **Hand back**. Connection and frame failures
    remain visible. If reconnect attempts are exhausted while a restart is
    required, the manual recovery action is **Reload page after restarting the
    node**.
  - On mobile, a machine action card that identifies a conversation, its exact
    turn and the live desktop session offers **Add task note** when the owner
    has control. **Hand back** returns control without a note. **Hand back and
    send note** attempts to deliver the note after the node confirms the
    transfer. The viewer shows delivery separately and offers **Back to
    original chat**. A reconnect can check the same request's receipt.
    Management and deep-link entry points without an exact task keep the
    regular hand-back action.
  - **Stop** stops the agent's turn (existing Stop).

When a control change is paused while the node checks text delivery, the
viewer keeps the desktop covered and input disabled. If automatic connection
retries stop, **Reconnect** opens a new connection to obtain fresh desktop
status. Input requires a new **Take control** request and owner-control
acknowledgement after the node confirms delivery.

**Agent asks for the owner (handoff)**
- **The request.** A new tool, `nyx__machine_request_control {machine, reason}`,
  lets the agent ask the owner to take over, for a login, a CAPTCHA, a payment
  confirmation or anything the agent should not do. It raises a visible request:
  - in the web conversation, a banner or card: "NyxBot needs you on <machine>:
    <reason>" with a **Take control** button;
  - in chat apps, a message with a link that opens the live panel (owner web
    session required);
  - a push notification where configured.
- **While waiting.** The request banner appears only in the `requested` state.
  Taking control clears the reason. In a separated workspace the web viewer
  offers the Dev switch only when the agent has developer browser access.
  The active turn completes with a system line, “Waiting for you on <machine>”
  for a request or “Paused while you control <machine>” for an unsolicited
  takeover. Neither path requests Stop or cancels asynchronous service work.
  Hand-back wakes the same thread with an event carrying the owner's note.
  A normally completed response keeps its upstream session and credential.
- **Bounded completion.** The worker allows 20 seconds for a final response
  while desktop access stays blocked. On expiry it interrupts the stream and
  requests cancellation of any enrolled background response. The chat turn
  still completes. An interrupted upstream session requires a recap on wake.
  An unconfirmed background cancellation retains the credential replacement
  safeguard. An explicit Stop still wins before settlement.
- **Task notes on mobile.** The relay advertises `task_handoff_note` on
  `connected`. An opted-in `hand_back` carries
  `task_note: {request_id, turn_id, desktop_session_id, text}` with UUID
  identifiers and nonblank text up to 1,000 UTF-8 bytes. The server associates
  the wait with the originating conversation, turn, desktop session and
  controller revision. A running turn uses its exact steering target. A turn
  finishing its machine hand-off can settle before the note is delivered.
  Once settled, the turn can continue only while it is the latest original
  task and still has the matching machine-control wait. Its
  continuation, consumed wait and chat receipt commit in the same transaction.
  An ordinary approval, a legacy unbound wait or a replacement turn cannot
  receive the note. The existing approval and event-admission rules apply.
  The separate `hand_back_note` result identifies the request and reports
  whether guidance applied, continuation was accepted, delivery was refused,
  or delivery could not be confirmed. `hand_back_note_status` reads the
  result without resending. The scoped note is never added to the
  conversation's general event queue. Clearing an unclaimed note window
  immediately attempts the matching desktop's ordinary wake. The release
  revision and pending watch are checked in its settlement transaction.

**While the owner is in control**
- **The agent is fully locked out.** Every `nyx__machine_computer` call, and any
  other machine call on that machine that would observe or act on the desktop,
  returns `owner_in_control` with instructions to wait.
  Viewer disconnect, lease expiry and node restart do not hand control back
  to the agent. Lease expiry permits a new explicit takeover. The database
  lease is independent of the node's input delivery state.
- **Privacy.** Nothing the owner types, and no frame captured while the owner
  is in control, is ever stored, attached, logged or given to the agent.
  Passwords typed during a login never reach the model. After hand-back, the
  agent observes the resulting state fresh.
- **Commands.** Shell and file operations on that machine are also refused
  while the owner has control, since they could observe the session. Other
  machines are unaffected.

**Streaming mechanics**
- **Node side.**
  - Agent actions and observations use cua MCP. The human live view uses
    in-process X11 capture on Linux and ScreenCaptureKit on macOS (the same
    Screen Recording permission). Linux owner input uses a separate XTest
    connection. The node disables auto-repeat on every Xvfb display it
    starts so a delayed XTest release cannot add characters. Existing native
    `--separate-users` installs keep their systemd display units until setup
    runs again. The owner's X session keeps its own settings, and the web
    viewer forwards repeated keydowns from the owner's keyboard.
    macOS uses a separate human cua session. Linux owner `drag`
    input moves to the start point, guards against Chromium's 500 ms X11
    double-click window (waiting only the remainder of 550 ms in bounded
    authority-checked slices if the immediately preceding press on the same
    button was within 16 px so `dragstart` is not suppressed as `detail=2`),
    presses, sends paced interpolated pointer motions across the path with two
    target settle motions (≥60 ms each) and a pre-release dwell (≥80 ms; active
    drag pacing bounded to 380–500 ms so Chromium's X11 drag-and-drop loop
    completes `dragenter`/`dragover`/`drop` even under CPU pressure without
    stalling input), and releases the held button even if controller authority
    changes or a stop cancels the drag mid-flight. Owner `click` frames treat
    `count` (clamped `1..=3`) as the number of clicks to emit (matching cua);
    interactive web and mobile viewers send one `count: 1` frame per physical
    press or tap so single, double and triple clicks emit exact press counts.
    Owner keyboard input (`type_text`, `press_key`, `hotkey`) following a
    `hotkey` waits only the remaining fraction of an 80 ms authority-checked
    settle window (incidental `move_cursor` and `scroll` do not cancel it) so
    focus-changing shortcuts such as `Ctrl+L` complete Chromium's renderer IPC
    and omnibox focus transition before the first typed character arrives.
  - Owner text input is bounded explicitly on both web and node: each
    `type_text` frame carries at most 8,192 raw UTF-8 bytes and at most 16,384
    UTF-8 bytes of serialized JSON payload/arguments, and the node accumulates
    up to 16,384 UTF-8 bytes per field. Before sending the first nonempty
    chunk to native input, it reserves the worst-case redaction cost for that
    field from the owner-text budget. `reserve_field` reserves the worst case
    for a 16 KiB field (about 187 KiB of the 4 MiB owner pool), so even a short
    field can be refused with `redactor_full` if less capacity remains.
    The node commits confirmed text before
    `click`, `drag`, non-`BACKSPACE` `press_key`, `hotkey`, or a control
    change. If protection
    cannot commit, the node keeps the pending field and its reservation.
    A refused control transition on a confirmed field retains the controller,
    revision, sequence, frame state, and authority epoch. If an edit is in
    flight, the control request instead advances the excluded epoch to cancel
    the old operation while retaining controller and revision. Disconnect and
    context disposal also cancel in-flight delivery while owner exclusion holds.
    A refusal proven to occur before native dispatch retains the last confirmed
    value. An ambiguous delivery holds the field and its
    reservation and refuses further input and controller changes for that
    desktop. Its first refusal reports `input_delivery_uncertain` with
    `input_paused` and leaves text arrival unconfirmed. The node reports
    confirmed, in-flight or uncertain delivery from the active display and
    context session on every desktop open. A control refusal while delivery is
    in flight temporarily revokes input and asks the owner to wait for the
    outcome. A confirmed observation can resolve that check. Redaction-capacity
    pauses have their own recovery rules.
    After reconnect or reload, the viewer restores uncertain-delivery guidance
    from the admitted node. Recovery requires restarting the NyxID node and
    reloading the page. The restart clears in-memory redaction protection, so
    the agent may then see text typed before the restart. The viewer requires
    fresh explicit control and an accepted owner state before resuming input.
    The web viewer uses `owner_paste_chunks` from the desktop WebSocket's
    `connected` message. The backend copies the flag from the admitted profile.
    Nodes with queued owner input and fast text insertion advertise `true`.
    On these nodes the viewer splits pastes up to the remaining field budget
    into ordered code-point-aligned frames without splitting a UTF-8 scalar
    value or UTF-16 surrogate pair. It refuses larger pastes before
    sending any frame, showing the paste size and remaining allowance.
    If the flag is absent or false, each paste must fit in one frame after
    accounting for JSON escaping, stay within the remaining field budget, and
    contain at most 250 code points above U+00FF.
    Older Linux nodes type characters missing from the X11 keymap inline while
    reading their socket, so they do not answer the backend's 10-second desktop
    heartbeat until typing ends. The viewer closes a desktop after 30 seconds
    without a heartbeat. At an estimated 45 ms per such character, 250 takes
    about 11 seconds, which stays inside that window and leaves time for the
    following key in the 60-second signature window. Actual timing depends on
    the keymap and machine load.
    The viewer refuses the entire paste when it exceeds a legacy paste limit
    and explains that a machine update enables long pastes. The node
    processes binary `Kind::Input` frames strictly in FIFO sequence order per
    desktop on a bounded queue without blocking the node WebSocket reader, and
    surfaces authorized owner input refusals back over `Kind::DesktopActivity`
    as metadata-only `input_error` events (`tool: ""`, `event: "input_error"`,
    `input_tool`, `reason`, optional `code` and `limit_bytes`, never typed text).
    When capacity is unavailable, the node refuses the first chunk before
    insertion and reports `redactor_full` with `input_paused: true` and
    `text_not_inserted: true`. Queued input for that controller stays paused.
    After reviewing the remote form, the owner can hand back and take control
    again to resume navigation on a newer controller revision. The viewer
    retains the warning through reconnect. Each new field still requires a
    reservation. A refusal without pause metadata carries no insertion receipt.
    The viewer asks the owner to verify the remote form and explains that
    restarting the node clears protection for earlier text that may still
    exist in the remote environment.
    On Linux, `type_text` types a chunk directly through
    XTest when every character is producible by levels 0/1 of the active X11
    keyboard map; if any character is unmapped (such as CJK, emoji, or accented
    characters), the node inserts the whole chunk (`<= 8,192` bytes) through a
    dedicated X11 `CLIPBOARD` selection connection. Its `TARGETS` reply
    advertises `TARGETS`, `UTF8_STRING`, `STRING`, `TEXT`, `text/plain` and
    `text/plain;charset=utf-8`. Both MIME targets receive the chunk's UTF-8 bytes.
    Before claiming the selection, the node gives the application time to
    process recently typed keys. Each injected XTest key press or release from
    typing adds 0.6 ms to this allowance, which decreases with elapsed time and
    is capped at 10 seconds. With no pending allowance, the node proceeds
    immediately. It sends `Shift+Insert` once, releases `Shift` and waits up
    to 10 seconds for the first text reply. It polls controller authority
    throughout the paste. After the first text reply, the node waits at
    least one second and until requests have been quiet for 500 ms. Every
    later request restarts the quiet period.
    If the window receiving the first text reply requests `TARGETS` at
    least twice before that read, the node also waits for four subsequent
    `TARGETS` requests from that same window. This pattern covers Chromium
    while it checks the selection. Further text reads do not reset the count.
    With a positive floor the hard cap is five seconds after the first
    text reply. At the cap, the node waives any missing checks and lowers
    that window's floor to the count observed. The floor never increases
    during the same period of owner control. With a zero floor or without
    the initial pattern, the cap is two seconds. A cancelled paste that
    makes all four checks adds no wait. X11 provides no acknowledgement
    of insertion.
    If the first text reply times out, requests have not settled by the
    cap, a supported conversion fails, or the node
    loses selection ownership during the handshake, it logs the failing
    stage and emits an `input_error` with reason `paste_not_accepted`.
    The node destroys the selection window on completion, refusal or control
    change, releasing the clipboard before processing the next input frame.
    A refused paste has no keystroke fallback. Each clipboard paste produces
    one info log with the ordered target names and their offsets from the
    shortcut, reply and refusal counts, first text reply and release offsets
    in milliseconds, the floor and follow-up count, the reason the wait
    ends and the outcome. Clipboard contents stay out of the log.
  - Capture runs at 30 Hz with changed 64-pixel tile detection, merging dirty
    tiles into a JPEG rectangle. Idle screens send no frames. Each rectangle
    identifies its base sequence; missed frames request a fresh complete frame.
    Cap dimensions at 1920×1200 and traffic at 2 MiB/s. At 1280×800, acceptance
    is ≥15 fps during activity (aim 24–30), p95 owner input-to-frame ≤100 ms.
  - No controller/session lock is held across capture, encoding or input I/O.
    Takeover flips a revisioned cancellation signal immediately, kills the
    in-flight agent cua session and command groups, cancels file workers, and
    discards late results. Target ≤150 ms even with a slow action/file transfer.
- **Transport.**
  - Frames and input events travel as binary WebSocket frames tagged by a
    desktop-session ID, over the node's existing WebSocket to NyxID.
  - NyxID relays them to the owner's browser over an authenticated WebSocket
    under `/assistant/nyxagent/...` (human-only, owner-only; add it to
    `delegated_read_denied_path` if it is a GET upgrade).
    The web viewer uses the frontend's same-origin `/api/v1/` WebSocket proxy,
    preserving session cookies and the page's `connect-src 'self'` policy.
    `node_ws_url` is companion ingress and must not select the human viewer host.
  - The node sends informational desktop activity on a best-effort basis and
    drops the notice if the shared writer queue is full. If it cannot enqueue
    an input refusal within 200 ms, it interrupts its shared WebSocket and
    reconnects. Viewers see the transport interruption through the existing
    recovery flow.
  - The backend signs the `DesktopOpen` request and accepts its reply on the
    authenticated node connection when the request ID matches a pending
    request. The reply can carry an `input_recovery` snapshot. The relay
    validates version 1 and the admitted runtime and desktop session IDs, and
    forwards the snapshot in `connected` before frames and in heartbeat `state`
    messages. Runtime IDs contain 1–128 ASCII letters, digits, underscores or
    hyphens. Typed control refusals and binary `input_error` events
    carry the same metadata when available. An uncertain observation remains
    terminal for that desktop until a fenced open admits a new runtime with an
    explicit non-uncertain snapshot. Missing, unsupported or mismatched metadata
    cannot clear the pause. No input or hand-back note is included.
  - Viewer snapshots include `control_wait` derived from the persisted
    controller lease. An active wait carries a remaining duration rounded up
    to milliseconds and bounded to 40 seconds. The backend uses each replica's
    UTC clock to write and compare expiries. A replica ahead of the writer can
    allow takeover earlier by the clock difference, and a replica behind can
    allow it later. Missing or non-date expiry in a protected state carries
    `unavailable`. An out-of-range BSON date is treated as expired and carries
    `none`. A takeover blocked by the lease returns
    `desktop_control_lease_active` (12425). A node refusal with typed uncertainty
    returns `input_delivery_uncertain` (12426). Both WebSocket errors keep safe
    fallback text. An older node can still report its typed refusal after a
    command reaches it. Proactive restoration after reload requires a node
    that supplies the snapshot. Legacy nodes without it remain usable and
    show conditional recovery guidance where applicable.
  - Each viewer's relay keeps the newest pending screen image, including its
    original sequence and rectangle base. The viewer requests a full image
    when a rectangle's base differs from the last drawn image. Desktop
    activity and refusals use a separate 32-event FIFO per viewer at each
    backend hop. The relay delivers desktop notices in order or interrupts
    the affected viewing connection.
    If that FIFO fills, the backend ends the affected viewing connection with
    `desktop_relay_overflow` and WebSocket close 1008 when the socket can still
    be written. The same policy applies to local and cross-replica viewing
    when both backend replicas support it. The backend bounds browser and
    internal desktop writes to three seconds.
  - The web viewer composites JPEG updates in sequence on an offscreen canvas.
    At most once per browser animation frame, it copies the latest composite
    to the visible canvas and draws the current agent cursor. It resizes the
    visible canvas only when the frame dimensions change and cancels pending
    presentation when the viewer closes or switches sessions. While the owner
    is in control, the canvas sets `touch-action: none` (and `user-select: none`)
    with guarded pointer capture so touch drags become one `drag` frame without
    the browser cancelling the pointer for scrolling; view-only mode and
    surrounding page elements retain normal touch scrolling.
  - Cross-replica: follow the existing browser SSH terminal (`/ssh/{id}/terminal`)
    and node dispatch patterns, so the browser and the node can be on different
    replicas.
- **Native desktop admission.** The upgrade uses the real auth extractor and
  first-party-human rejection layers. An explicit Authorization header must be
  exactly one nonempty `Bearer` credential verified as an `AccessToken`, with
  no OAuth client, acting client or API key identity; a present live authenticated
  session (`sid`); verified person provenance; unrestricted service/node authority
  and no resource restriction. This credential may omit Origin or send exactly
  the configured frontend or `BASE_URL` origin (Android's transport default).
  Null, empty, duplicate, malformed and unrelated Origins are refused. Origins
  come from server configuration, never Host or forwarded headers. Cookie auth
  still requires exactly the frontend origin and verified Person provenance.
  Bearer identity wins over cookies;
  invalid or malformed explicit credentials cannot fall back to a valid cookie.
  Node write ACL, capability, conversation and context checks still apply.
  After signing-secret decryption, a fresh authority check must finish within
  three seconds before the HTTP upgrade is accepted. The relay requires another
  successful check before subscribing or dispatching its first DesktopOpen.
  Each check covers the live session, active person/current MFA policy, node
  write ACL and DesktopOpen capability, selected context ACL and desktop identity.
  The relay admits the resolved desktop capability (Computer or Browser) of
  the current live owner.
  If that owner is still reporting its capabilities, the upgraded socket sends
  `{"type":"starting","code":"node_starting","retry_after_ms":1000}` once
  and waits up to two seconds, polling every 100 ms for that same owner. After
  a fresh authority check, subscription, DesktopOpen, refresh, control and
  input use the admitted connection. Web displays the preparation status
  during the wait.
  On expiry, Web receives an error with code `node_starting` and a retry hint,
  followed by Close 1013. An owner replacement uses `node_connection_changed`
  and Close 1013. A confirmed offline node uses `node_offline` and Close 1013.
  An unresolved setup failure uses `desktop_unavailable` and Close 1011.
  Web uses the shared four-retry limit for typed startup or replacement
  outcomes before `connected` and offers manual Reconnect on exhaustion.
  An independent watcher repeats the whole check every ten seconds with a
  three-second timeout, including while setup, node commands or socket writes
  stall. Frames and control dispatch require a successful check no older than
  ten seconds; a stale result triggers a fresh bounded check before the effect.
  For an active relay on a progressing executor, a persistent session/resource
  revocation stops forwarding within thirteen seconds. This does not retract
  already-buffered transport bytes or bound the whole pending HTTP request;
  pending setup must pass the fresh pre-upgrade and relay gates before effects.
  The policy close send has its own three-second bound. An authority failure
  closes with WebSocket policy code 1008. Closing a viewer
  releases only its connection; it does not Stop or take/hand back control.
- **Sessions.**
  - Desktop sessions start on demand (the panel opens, or the agent uses
    computer tools) and end when no viewer and no agent activity remain, after
    a short idle timeout.
  - After an established viewer loses its connection, Web and React Native try
    up to four viewing connections with jittered exponential backoff. Exhaustion
    offers manual retry. An explicit authority or policy refusal ends automatic
    recovery and shows the available reason. Closing the viewer or changing its
    desktop target cancels pending recovery.
  - The overflow policy close ends automatic recovery and asks the owner to
    review the remote state before manually reconnecting. If the socket cannot
    carry the close, the viewer follows its transport interruption flow.
    Viewing reconnects run normal admission and request a full image. They do
    not replay input, reconstruct missed receipts, restore control, or clear
    node-side privacy protection.
  - The standalone Web route binds its viewer to the signed-in assistant
    identity. An account switch clears the old canvas and input state, closes
    the old connection, and cancels its timers even when the URL stays the
    same. The replacement viewer starts with a fresh connection.
  - A connection reveals the desktop and enables takeover only after its own
    `connected` message and a drawn full frame.

    DesktopOpen's `streaming:true` acknowledges that the desktop stream request
    has been accepted and its session installed or refreshed. It does not
    confirm a captured, queued, delivered or displayed frame. The relay's
    `connected` message records accepted setup. Each viewer waits for its own
    successfully drawn full frame before revealing the desktop and offering
    takeover; the first-draw timeout and recovery rules below apply while capture
    or delivery is pending.

    Both viewers request a full frame on the same socket after 12 seconds
    without a first draw and use
    recovery if another 12 seconds elapse. The recovery budget resets after the
    first draw and 30 seconds of continuous status liveness. A static desktop
    can keep watching with healthy status messages. Control requires a fresh
    user request and the current relay's confirmation. Input of unknown
    delivery status is discarded.
  - A relay whose node exchange ends checks for current Node Agent ownership.
    If the Node Agent is confirmed offline, the relay tries to send
    `{"type":"error","code":"node_offline"}` and closes with code 1013 and
    reason `node_offline`. Clients display the remote offline message and apply
    the recovery budget. Transport failures with unknown cause display an
    interrupted connection message.
  - Web and React Native pause attempts when their platform reports no network
    link and display a network wait message. React Native resumes with one
    attempt when connectivity returns to the focused foreground viewer.
    Locking, backgrounding, leaving the page or changing accounts
    clears pixels and input and cancels pending recovery. Foreground return
    to the same page rechecks account, permission and renderer readiness.
  - Several owner tabs may watch. Only the tab holding the 40-second controller
    lease has `controls:true`. Takeover IDs identify replies and confer no
    authority. Input still requires the matching viewer and controller revision.
  - Bandwidth and frame caps apply per session.
- **Browser.** The machine container image includes Chromium, run as the
  node-managed browser of D16 with a persistent profile in the machine volume.
  Chromium's renderer sandbox is enabled through user namespaces and seccomp;
  the container uses NyxID's narrowly extended Docker seccomp profile with
  `--security-opt seccomp=...`, no added capabilities and no `--no-sandbox`.
  All dropped children set `PR_SET_NO_NEW_PRIVS` before exec.
  Agents can browse, and the owner can take over web logins in it. Sign-ins
  persist across tasks, so the owner logs in once, not every time.
- **Audit.** Metadata only: session start and end, control changes and the
  reason given by the agent. No frames, keystrokes or clipboard contents.

**Tests**
- Controller state machine: agent → owner → agent, the agent locked out while
  the owner controls, wake on hand-back, owner-initiated takeover.
- Frames during owner control are never persisted or returned to agents.
- Auth: only the owner, never guests or other users.
- Cross-replica relay.
- Frame diffing and rate limits.
- Frontend panel: watch, take control, hand back, request banner.
- An end-to-end run in the machine container: stream, owner types into a
  browser field, hand back, agent continues.

### D16. Saved logins: agents sign in without ever seeing the password

The user chose to add this in this release, after comparing OpenAI's dots
("Dots sign in with saved passwords without exposing them to the model"). The
agent signs in to websites on the machine using logins the owner saved in
NyxID. No password, one-time-code secret or username value ever enters the
model's context, a tool result, a transcript, a log, an audit record or the
machine's disk. Owner takeover (D15) stays available for everything else.

**Saved logins (NyxID)**
- **Model.** A new collection of saved website logins with:
  - an owner (a person, or an org, managed by org admins through
    `resolve_owner_access`);
  - a label;
  - allowed origins (exact `https://` origins, e.g. `https://github.com`,
    `https://accounts.google.com`);
  - the username, password and optional TOTP secret (entered raw or as an
    `otpauth://` URI), all envelope-encrypted with `EncryptionKeys`;
  - timestamps and last use.
- **Website two-factor setup.** Saved logins accept a Base32 setup key or a
  TOTP `otpauth://` address up to 4,096 bytes before normalization. The server
  ignores spaces, dashes, letter case and trailing `=` in the key, including
  the decoded `secret` query value. It encrypts uppercase unpadded Base32,
  preserving the address's other parameters. Reads accept both forms.
  Raw keys use SHA-1, six digits and a 30-second period. Addresses retain
  their algorithm, digit count, period and issuer checks.
  A site's key must decode to at least 10 bytes. NyxID's own MFA still
  requires at least 16 bytes. During rollout older replicas can generate
  codes from normalized keys of 16 bytes or longer. For shorter keys they
  return a validation error before sending a code to the machine.
- **Management.**
  - Owner CRUD on a new **Saved logins** page, through human-only routes.
  - Secrets are write-only: the API never returns them, only the label,
    origins, a masked username hint and whether a password and TOTP are set.
  - Replacement is atomic.
  - Deleting the owner purges the owner's saved logins.
  - The new-login form assigns one request ID when a valid submission first
    leaves the form. For up to 24 hours from that ID's issue time, the
    authenticated actor and selected owner can recover a committed create by
    repeating the same validated input with that ID. A retry returns current
    write-only metadata for the original login, including later replacements.
    A changed input conflicts with the original create. An expired ID or
    deleted login is unavailable. The original login's deletion retains its
    receipt through the retry window so a repeated submission cannot recreate it.
  - The open form retains the ID after an uncertain response or an unsupported
    replica response. It clears its credentials on success or dismissal.
    Opening another form starts another operation. Refresh the list before
    abandoning an uncertain attempt and starting another. Changing the owner
    or authenticated session closes the current attempt.
  - The keyed creation contract is in [Saved logins](API.md#saved-logins).
    Owner and acting-person erasure remove the corresponding create receipts
    after write admission closes.
  - Secret-bearing structs have redacted `Debug` and use `Zeroizing`.
- **Who may use a login.** NyxBot may use all the owner's saved logins.
  Specialists may use only the logins granted to them:
  `AssistantAgent.saved_login_ids`, stored beside `grants`. The grant tools and
  the Grants form accept logins, and an ungranted login raises the usual
  permission request. Guests never can.
- **NyxBot's role.** It sees labels and origins (in `nyx__machine_list` or a
  small `nyx__saved_logins` listing), never values. It sends the owner to the
  Saved logins page through `nyxid__settings_link` (new area `saved_logins`),
  and never asks for passwords in chat.

**Signing in (machine)**
- **The tool.** `nyx__machine_fill_login {machine, login, field: username |
  password | one_time_code}` fills the currently focused field of the node's
  **managed browser** with that value. The agent navigates and focuses fields
  with the computer tools as usual, then submits the form with a click or key.
  The result is only `{filled: <field>, login: <label>, origin: <matched
  origin>}`.
- **The managed browser.**
  - The node launches Chromium itself, with a persistent profile in the machine
    volume. Password saving and autofill are disabled, and there is no
    DevTools access of any kind: `DeveloperToolsAvailability` is disallowed by
    managed policy, which also disables DevTools pipes. The live desktop (D15)
    and the computer tools operate it like any window.
  - Filling goes through a **NyxID filler extension**:
    - It is force-installed by managed policy
      (`ExtensionInstallForcelist`/`ExtensionSettings` pointing to a local,
      signed, supervisor-owned package, with a pinned extension ID). The user
      and the agent cannot disable or remove it.
    - It talks only to a **native messaging host**, registered in a
      supervisor-owned manifest, which talks only to the node supervisor over
      a socket that the agent user cannot open.
    - The policy files, the extension package and the host manifest are
      writable only by the supervisor (root in the container, or the setup
      flag's service user on a separated VM).
- **Checks before typing (in the extension's isolated world).** The extension
  verifies that:
  - the tab's top-level origin (or the focused frame's origin) is one of the
    login's allowed origins;
  - the focused element is a suitable input: `password` for passwords;
    `text`, `email` or `tel` for usernames; text or numeric for codes.

  It then inserts the value with the input events a real keystroke produces.
  Any mismatch, including a different site, a different field or no managed
  browser, refuses without typing and says why. After a password, it pins that
  field to `type="password"` (a mutation observer in the isolated world) until
  submit or navigation.
- **Protocol.** Each fill is one supervisor→extension request (nonce, allowed
  origins, field kind, value) and one result (filled or refused, with a
  reason).
  - The value never touches the page's own JavaScript world, the DOM before
    insertion, or disk.
  - The request and native-messaging paths carry no value in logs.
- **Other platforms.** On macOS and single-user hosts, the same policies and
  extension are installed through the platform's managed-policy location,
  which needs admin once at setup; the setup asks for it. If the owner
  declines, saved-login filling there stays unavailable and the setup says
  why. Implement and test the Linux container path end to end, and implement
  the macOS policy path with tests for the generated policy.
- **One-time codes.** NyxID computes the current TOTP code (RFC 6238) and
  sends only the code, never the TOTP secret.
- **Transport.** The value travels only inside a signed machine request
  (D5). The node holds it in memory only until it is typed, and does not log
  it.
- **Output scrubbing.** For the lifetime of the node process, including across
  desktop sessions, the node replaces registered values with `[redacted]`
  in text output from that machine. That covers computer-tool text,
  accessibility trees, command output, file reads and job output. It is
  defence in depth against a "show password" toggle or a page echoing the
  value.
- **Isolation: recommended, the owner decides.** We cannot control what the
  owner installs the node on, so NyxID warns and recommends; it does not
  forbid.
  - **Isolated machines.** In the machine container, the node supervisor runs:
    - the browser and the cua driver as a `browser` OS user;
    - agent commands and file tools as an `agent` user (no ptrace, no access to
      the browser's processes or `0700` profile directory);
    - the node itself as a supervisor that drops privileges per child.

    A setup flag creates the same user separation on a VM; implement and
    document it. Such machines report `isolated` and saved logins work there
    without further steps.
  - **Single-user machines** (the owner's laptop, a plain VM). Saved-login
    typing is **off until the owner allows it for that machine**, through a
    per-machine setting on the Assistant → Machines page (owner-only, human-only route; NyxBot
    cannot change it). Turning it on shows a plain warning: agent commands on
    this machine run as the same user as the browser, so a misbehaving or
    prompt-injected agent could read what is typed into it. It also recommends
    the container or a separated VM.
  - **After the owner allows it,** typing works as on an isolated machine; the
    origin and field checks, TOTP handling and output scrubbing all still
    apply.
  - **Until then,** `nyx__machine_fill_login` returns a clear result saying the
    machine is not isolated and how the owner can allow it or use an isolated
    machine. NyxBot relays that with the Assistant → Machines settings link. The setup page
    (D13) and `nyxid node machine status` show the same warning and
    recommendation.
- **What is guaranteed, precisely (trust model).** The approved website and
  the node-managed browser profile are **trusted recipients** of a typed
  secret, as when a person signs in. The website may keep or re-display what it
  receives, and NyxID cannot control that.
  - **What NyxID guarantees:** it never places a secret in any channel it
    controls: model context, tool results, transcripts, logs, audit, the
    machine's disk or environment, the command line, or any TCP debugging
    port. It types only into approved origins and suitable fields.
  - **Closing the realistic ways back out.** In the managed browser, the agent
    cannot pull the value back out through it:
    - DevTools and `javascript:` URLs are disabled by Chromium policy
      (`DeveloperToolsAvailability` = disallowed, `URLBlocklist` for
      `javascript:*`), in a policy file only the node supervisor can write.
      Filling uses the force-installed filler extension, not DevTools;
    - the browser's password manager and autofill are off;
    - after typing a password, the filler extension pins that field to
      `type="password"` in its isolated world, so a "show password" toggle
      cannot reveal it until the form is submitted or the page navigates;
    - browsers already refuse to copy or cut from password fields.
  - **Defence in depth.** Output scrubbing covers the exact value and its
    common encodings (base64, base64url, hex, URL-encoding), from all outputs
    of that machine while the node process holds the value. Desktop hand-back
    and session closure preserve registered values.
  - **The one stated residual:** a website that deliberately writes the
    password back into its page as ordinary text could make it visible on
    screen, like to a person sitting at the keyboard. The Saved logins page,
    the tool description and the docs say this in one sentence, next to
    recommending owner takeover (D15) for the most sensitive accounts.
  - **Tests** prove each measure:
    - DevTools and `javascript:` blocked;
    - the extension is force-installed and cannot be disabled;
    - the native-messaging socket is unreachable for the agent user;
    - reveal-toggle pinning;
    - copy refused;
    - encodings scrubbed;
    - the no-secret-in-any-NyxID-channel sweep.
- **Owner confirmation.** A per-login option makes each sign-in raise an action
  card first in Auto and Ask every time (default off); Full access bypasses it with a `policy` receipt. A machine's `machine_confirm` applies as for other
  changing operations.
- **Audit.** Metadata only: login ID, machine, field kind, matched origin and
  outcome; never values.

**Errors:** add codes in the machine block (D10) for:
- login not found or not usable;
- origin mismatch;
- wrong field;
- managed browser unavailable;
- machine not isolated.

**Tests**
- Encryption at rest, and that the write-only API never returns secrets.
- Authorization: NyxBot, granted and ungranted specialist, guest, org.
- Origin and field checks in the filler extension (unit tests plus the real container browser), and refusal on a mismatch.
- TOTP code correctness, and that the secret is never sent.
- Output scrubbing.
- Single-user machines: off until the owner allows it (with the warning), then working.
- In the container end to end: sign in to a test site with username, password
  and TOTP.
- Across the whole transcript, tool results, logs and audit, a test asserts no
  secret value appears.
- Frontend: the Saved logins page and the grants picker.

### D17. Performance (measured, not assumed)

The user: "nyxbot … will be a competitor to muse/grok bot and dots … we need
to ensure the performance as well". This PR must show, with numbers, that
machine access is fast and does not slow anything else down:

- **No hot-path regressions.** Proxy, MCP `tools/list`/`tools/call` for
  callers without machines, turn start and channel inbound gain no extra
  database round trips. Machine lookups for chat keys are batched once per
  request, with no N+1 over nodes, agents or logins.
- **Machine operations.**
  - Measure the NyxID-side overhead of `nyx__machine_exec` (tool call to node
    and back, excluding the command's own runtime) on a local node: at most
    50 ms p95 added on loopback.
  - File reads and writes stream without whole-body copies beyond one bounded
    buffer.
  - Background job output is ring-buffered, never unbounded in memory.
- **Gateway (D14).**
  - Throughput of a large download through the gateway (≥ 100 MB) and a git
    clone of a medium repository through the smart-HTTP route, compared with
    direct. Report both.
  - Streaming must be end to end, with no full-body buffering.
  - The job-binding check is one indexed lookup, or cached per job.
- **Live desktop (D15).**
  - Report the frame rate and bandwidth achieved in the machine container
    (1280×800) and on macOS for idle, typing and scrolling.
  - Changed-frame diffing must keep an idle screen near zero bandwidth.
  - Input-to-screen latency for the owner in control: measure and report.
- **Setup (D13).** From the owner running the command to NyxBot being woken,
  under 10 s once the machine connects (watch plus change stream, not only the
  15 s sweep).
- **Benchmarks.** Add repeatable timing tests or benchmarks for the hot paths
  above. Report the numbers in the final report and in this document.

Measurements and reproduction commands are under
[Validation and measurements](#validation-and-measurements).

### D9. Audit, logs and privacy

- **Audit.** Every machine operation writes a metadata-only audit event
  (`machine_operation`) through the audit service: node ID, operation, tool,
  conversation, agent role, outcome, exit code, duration, byte counts and
  whether a card was used. Authority and lifecycle mutations commit
  metadata-only `security_effect_intents` in the same majority transaction as
  the change: external Machine grant creation (API-key and OAuth consent) and
  edits emit `machine_external_grant_changed` (`grant_id`, `revision`), owner
  revocation emits `machine_external_grant_revoked`, and automatic invalidations
  (API-key/OAuth/client/user invalidation, expired-grant replacement, and
  source sweeps) emit `machine_external_grant_invalidated` with a system actor
  (`user_id: None`) and `{grant_id, owner_user_id, revision, reason}`. Machine
  update requests emit `machine_update_requested`, and owner update-policy
  changes emit `machine_update_policy_changed` (`node_id`, `automatic`) only
  when the current owner's stored `automatic` flag changes (pairing defaults,
  no-op toggles, and previous-owner row archival emit no entry).
- **Never logged or audited:** command text, arguments, environment values,
  file paths or contents, stdout/stderr, git URLs with credentials,
  credentials, screenshots or clipboard. The same applies to the node daemon's
  logs.
- **Redaction.** Saved-login and signing types have redacted `Debug`, and
  decrypted secret material is wrapped in `Zeroizing`. Connected-service
  credentials stay in the server proxy pipeline; there is no git credential
  payload sent to the node.

### D10. Errors

- **Machine codes.** The registry in `nyxid-core/src/errors/mod.rs` reserves
  12400–12426 for machine operations. Codes 12400–12413 cover:
  - machine access not enabled for the capability;
  - a machine the caller may not use;
  - a path outside roots;
  - a job not found;
  - a confirmation pending or declined;
  - an unavailable cua driver;
  - an output or transfer limit;
  - owner control, single-user saved-login opt-in, login access, origin/field
    mismatches and managed-browser readiness.
- **Existing codes.** Reuse the node codes (8000/8001/8002) for not found,
  offline and timeout.
- **File sharing.** Code 12423 (`machine_file_not_found`, HTTP 404) identifies a missing share source in the authorized workspace.
- **Secure browser screenshots.** Code 12424 (`secure_browser_screenshot_refused`, HTTP 403) identifies a screenshot attachment request in the secure browser, including when the browser selector is omitted. The tool result gives the developer-browser retry steps and the Computer alternative.
- **Desktop control.** `MachineDesktopLeaseActive` (12425,
  `desktop_control_lease_active`) indicates that a live lease blocks takeover.
  `MachineDesktopInputUncertain` (12426, `input_delivery_uncertain`) identifies a
  control refusal while the node checks text delivery or cannot confirm it.
  Both map to HTTP 409. See [D15 transport](#d15-live-desktop-watch-the-agent-take-over-hand-back)
  for the WebSocket messages and recovery behavior.
- **Tool results.** Tool results carry the stable code and a short
  instruction.

### D11. Compatibility and rollout

- **Additive.** Every model field is additive and serde-defaulted. No new
  environment variables unless unavoidable; if one is added, document it in
  `docs/ENV.md` and `AGENTS.md`.
- **Mixed versions.** Nodes that predate machine capability never receive machine
  requests. Machine-capable nodes that predate W9.4 retain existing legacy
  assignments; absent evidence never establishes a new separated assignment.
  Upgrade and drain every API replica before relying on the W9.4 selection
  contract, then publish the matching frontend and CLI/images. Older servers
  ignore the new intent and do not enforce this contract. Keep old writers
  drained while relying on the new selection rules.
- **Desktop startup rollout.** Machine-capable CLI versions use their existing
  status update to resolve the connection profile. Mixed backend replicas use
  the existing signed dispatch envelopes and the stored connection profile.
  Deploy and drain all desktop ingress replicas before relying on the startup
  gate across the fleet, then publish the web viewer. Older clients ignore
  the preparation message and can reconnect manually after a startup close.
- **W9.4 cutover.** The first capable server atomically persists the immutable
  `machine-separation-defaults-v1` marker and snapshot through machine access
  index initialization. Its fixed snapshot version freezes enabled-node ceilings
  and pre-marker organization-admin reachability. Flag-off NyxBot compatibility
  materializes only that frozen reachability with live ACL checks. Later node
  enablement, promotions or broader capabilities do not enlarge it; tombstones
  and explicit restrictions win. Keep the marker and snapshot across restarts.
- **Support and choice.** New setup intent is automatic by default, with positive
  v4 OS evidence and positively verified `credential_custody` required for
  separated access. Earlier v1/v2/v3 reports, missing custody and unknown
  versions are insufficient for new automatic/required assignments.
  Browser evidence is bound to the launched package browser through a pidfd and
  kernel parent links, with UID/GID, map, PID-depth, network and seccomp checks;
  names/arguments never prove ancestry. These observations are not attestation.
  Containers hiding required facts explicitly report sandbox=false and
  `separated_browser_sandbox_unobservable_in_container`: use supported native
  Linux or a separate machine container/VM per agent, without adding capabilities.
  `node_custody_unverified` identifies the failing check and role without
  exposing secret paths or values and directs the owner to inspect
  `nyxid node machine status`, repair protected storage and rerun the probe.
  Explicit shared legacy requires the complete warning and
  owner consent. Missing intent or evidence surfaces
  `selection_required` in the API, settings and NyxBot result/watch; it grants
  nothing and directs the owner to Assistant → Machines. Changing a feature flag
  or node intent never rewrites existing assignments. New external OAuth/API-key
  grants support explicit legacy consent only; automatic and required contexts
  are refused until that authority supports them.
- **Existing features.** Proxy, credential, SSH and oracle behaviour are
  unchanged.

Linux managed-browser setup accepts `NYXID_MACHINE_BROWSER` as an absolute,
executable package path. An explicit missing, non-executable or unknown package
fails setup; it never falls back to another installed browser. Resolved package
metadata still selects the policy directory: Debian Chromium uses
`/etc/chromium/policies/managed`, Ubuntu Snap Chromium uses
`/etc/chromium-browser/policies/managed`, and Google Chrome deb uses
`/etc/opt/chrome/policies/managed`. This selection does not bypass the live
policy-effectiveness or renderer-sandbox checks.

Native acceptance (`bash cli/tests/machine_native_acceptance.sh --disposable`)
defaults explicitly to `/usr/bin/google-chrome`, regardless of installed Chromium
transitional shims. The prerequisite check and harness share one selector and
print every candidate's resolved path and the selected policy directory. The
hosted amd64 prerequisite requires the Google Chrome deb layout. Native Snap or
Debian acceptance must explicitly pass the corresponding supported package path,
for example `NYXID_MACHINE_BROWSER=/usr/bin/chromium`; these layouts remain covered
by package-detection tests and the Snap guest / Debian container acceptance runs.

### D12. Documentation

This document describes what shipped. Also update:
- `docs/NYXID_NODE.md` (setup, machine commands, container);
- `docs/NODE_PROXY_PROTOCOL.md` (messages, signing);
- `docs/chat/09-nyxbot-orchestrator.md` (machines for NyxBot and specialists,
  grants, permission requests, guests never);
- `AGENTS.md`: the Node Proxy Conventions and NyxAgent paragraphs, error codes,
  and commands (a short `AGENTS.md` paragraph pointing here, not a copy).

## Acceptance

- **NyxBot-led setup.** In the app and in a linked chat app, "set up a machine
  for coding" leads to the setup link or pairing code; the machine connects;
  NyxBot is woken, verifies it and continues. No registration token or other
  credential appears in any tool result or transcript (asserted by tests).
- **Owner flow.** With a node set up by `nyxid node setup --machine`, NyxBot, on
  an owner turn in the app and in a linked Telegram chat, can:
  - list the machine;
  - run commands (foreground and background, with cancel);
  - read, write and edit files;
  - run `git clone`/`pull`/`push` of a private GitHub repository inside an
    ordinary command, using the owner's connected GitHub service through the
    gateway; the credential never reaches the machine, as asserted by tests on
    the node side (environment, git config, remote URL, process arguments);
  - run a script that calls another connected service (e.g. OpenAI image
    generation) through the gateway and writes the result on the machine; and
    save a conversation attachment to the machine;
  - share a screenshot back to the conversation.
- **Specialists.** A specialist can do the same only on a granted machine; an
  ungranted one raises a permission request to NyxBot. Guests can do none of
  it.
- **Computer use.** It works in the machine container end to end (cua driver
  under Xvfb): desktop state, click and type.
- **Live desktop (D15).** The owner watches the agent work live in NyxBot on
  the web, takes control for a login (the agent requests it with
  `nyx__machine_request_control`), and hands back; the agent continues without
  ever seeing what the owner typed.
  - With `owner_paste_chunks` absent or false, a paste that needs multiple
    frames or exceeds the legacy character limit is refused with a warning
    and sends zero input frames. A smaller valid paste can follow. With the
    capability true, the same paste splits into ordered frames if it fits
    the remaining field budget. An active privacy pause blocks both paths.
- **Saved logins (D16).** With a saved GitHub login (password plus TOTP),
  NyxBot signs in to github.com in the machine container's managed browser by
  itself. No secret value appears anywhere the model, transcript, logs or audit
  can see.
  - Typing is refused on a different origin or a different field.
  - On a single-user machine it works once the owner allows it for that
    machine, after the warning; until then the result explains how.
- **Confirmation.** `machine_confirm = changes` gates exactly the changing
  operations with cards.
- **Tests.** Every D-item has tests:
  - authorization matrix: owner, NyxBot, granted and ungranted specialist,
    guest, other user, org admin and non-admin, offline node, capability not
    advertised, node-local disabled;
  - signing and replay rejection;
  - environment scrubbing;
  - root confinement including symlink escapes;
  - timeout process-group kill;
  - output caps and pagination;
  - job lifecycle across reconnect;
  - the gateway: a live job token, the server honouring only jobs it started
    for that conversation and node, specialist scope, expiry at job end,
    streaming, and git smart-HTTP clone and push against a test git server;
  - cua relay against a fake MCP stdio server, plus pinned-checksum
    verification;
  - confirmation cards;
  - attachments;
  - frontend (Add a machine flow, node details, grants picker);
  - container image build (CI).
- **Existing tests.** The backend, CLI and frontend suites stay green. Run
  `cargo fmt`, `clippy -D warnings` (CI uses Rust 1.100.1), the frontend lint,
  tests and build, and `npm run build:wizard` if wizard sources change.

- **Performance (D17).** The measurements are reported and meet the stated
  budgets, or document why not and the plan to meet them.

## Integration with NyxBot automations and service pools

Machine tools in scheduled turns retain the same live machine/login grants,
owner-control lockout and `machine_confirm` rules as owner-initiated turns.
Webhook turns add their per-run confirmation policy. One exact-argument,
one-use owner action card satisfies both policies when both require approval in Auto or Ask every time. Full access retains protected org-connection instruction cards and otherwise bypasses confirmation policies with automatic receipts (reason `webhook` or `policy`), while retaining grants, owner-control lockout and signed execution fences.
Exec, file writes/attachment saves, job cancellation and changing computer
input are destructive because they can overwrite data or interrupt arbitrary
work. Saved-login filling and requesting owner control are changing, but not
destructive: they are restricted field insertion or an owner handoff rather
than arbitrary execution. Machine listing, saved-login metadata, file listing,
file reads and job status pass the webhook read-only gate; machine-level `all`
confirmation applies as configured in Auto and Ask every time; Full access records its bypass. Both direct native
calls and `nyx__call_tool` use these checks. Guests and developer OAuth tokens
cannot use machine tools or the human desktop/control routes.

Machine gateway declarations bind service or pool IDs and slugs. A declared
pool accepts bounded, buffered JSON/form requests with its normal priority or
AI routing, per-member authorization and failover. Pool access confers no
member grant: only members allowed by the chat key and the owner's live ACL
can run. AI chat pools generate OpenAI SDK variables; same-API pools use their
catalog protocol. Opaque streamed uploads, including git, require a concrete
connection and cannot enter a pool or retry on another credential node.
Uploads use the shared HTTP cancellation path through response completion.

## Assistant workspace

The assistant sidebar and mobile drawer include Machines. Both NyxAgent and legacy assistant
engines use these workspace views inside `AssistantShell`.

- `/assistant/automations` manages schedules and assistant webhooks; `setup`
  and `agent` preserve setup watches and agent filters. The shipped
  `/automations` URL redirects here with both parameters intact.
- `/assistant/machines` lists usable personal and organization machines, their
  connection and capability state, desktop access and settings. Its Saved
  logins tab is `/assistant/machines?tab=logins`.
- `/assistant/machines/new` and `/assistant/machines/pair` keep setup and
  pairing inside the assistant; `/assistant/machines/{id}/desktop` opens a
  standalone full-screen desktop.

Studio retains Nodes, generic node details and Developer → Triggers for webhook
secrets/replay. Machine settings are edited only in the assistant. Server tools,
setup APIs and notifications use `services::assistant_links::AssistantPage`
for browser links; API paths do not change. `settings_link` areas `automations`,
`machines` and `saved_logins` open these views, while `triggers` still opens the
developer page. Webhook prefill accepts both `automations` and the legacy
`triggers` area. All new pages use the assistant's shared authentication guard
and validated search parameters; backend human-only checks remain authoritative.

### Separated secure-browser cold start

Each separated Chromium process has a 45-second cold-start budget measured from
spawn, including managed extension installation, native-host hello and a first
harmless exchange. Repeated readiness calls do not renew this budget. A repair
relaunch gets its own 45-second budget; only one repair is attempted per admission.
Once the first exchange succeeds, native reconnect uses the existing 12-second
wait plus 4-second grace. User operations still have their existing 20-second
response deadline. Shared legacy readiness and alive-first repair are unchanged.
Stop/revocation and authority expiry continue to cancel startup; the server renews
active v2 authority every 10 seconds.

The startup `tabs` probe explicitly limits its page observation to 100 ms instead
of the extension's default 5 seconds. Cold probe attempts wait at most 1.5 seconds
and retry within the remaining spawn budget. A lost first probe closes its native
stream so the extension reconnects; a newer connection generation is preserved.
The native hello alone does not prove that the worker can answer its first probe.

Metadata-only `secure_browser_startup` events carry a random startup ID, fixed
phase and milliseconds since spawn: `spawned`, `package_observed`, `native_hello`,
`probe_sent`, `first_exchange`, or a timeout. Package observation polls bounded
filesystem metadata every 250 ms until installation is observed; it is not an
exact Chromium install timestamp. No paths, page data, nonces or credentials are
logged. The context e2e delays two concurrent fresh Chromium launches by 18 seconds,
drops each native host's first probe, and verifies recovery without a browser
relaunch inside the normal 40-second request deadline.
`NYXID_TEST_CONTEXT_COLD_REPAIR=1` additionally exhausts the
first process's budget and proves its single repair gets a fresh budget. The
fixture renews leases and uses the production 135-second request envelope only
for that explicit full-budget repair; other checks retain the 40-second deadline.
Shared checks and performance thresholds are unchanged.

## Validation and measurements

| Acceptance criterion | Automated coverage |
|---|---|
| NyxBot-led setup and no credential in chat | `machine_setup_tools_and_owner_cards_never_contain_registration_credentials`, pairing approve/deny races, atomic grant application, durable watch dedupe, actual change-stream wake benchmark; setup page tests cover review and live progress. |
| Owner commands, jobs, files, git, services and attachments | Production CLI through real loopback WS; command cancellation/output tests, anchored file operations, job-token reconnect/expiry tests, real smart-HTTP clone/fetch/pull/push plus service proxy fixture; screenshot attachment ownership/magic/turn limits and container file transfers. |
| Specialist grant and guest exclusion | `machine_specialist_permission_is_explicit_durable_and_revocable`, `machine_authority_owner_guest_org_membership_offline_and_capabilities`, MCP discovery/call authority matrix and live specialist gateway scope. |
| Computer use and recovery | Production-image test verifies page text and indexed clicks through AT-SPI, warm cua actions, four driver crash/restart cycles without capability loss, and namespace-sandboxed renderers without the unsupported-flag infobar. |
| Secure and developer browser paths | Extension tests cover stable refs, frame identity, bounded/paginated 500-row snapshots, protected-field refusal and deterministic CRX freshness. Container tests verify Pan-CJK and color emoji font coverage and headless Chromium rendering, trusted popup/tab/file-chooser activation, overlay refusal, secure and dev cross-origin forms, dev CDP/console/network/attachments, local-file and secure-profile denial, and saved-login refusal in the dev browser. |
| Automatic continuation and Stop | Backend tests exercise both upstream limits on the same bound session, 40-call windows with changed arguments/results, identical-sequence termination, text-only progress, atomic digest updates without raw data, retained context and diagnostic codes; quiet-stream Stop interrupts without waiting for a chunk. Container tests cancel a 30-second cua call, foreground command and gateway stream, fence late calls and prove the next turn works. |
| Owner takeover and hand-back | Durable controller race/recovery tests, exact revision fencing, owner takeover shell/file/computer lockout and wake note, browser WS authorization, cross-replica relay; frontend display-switcher tests, independent controller state and legacy row migration, mutual X11 authentication denial, both display streams and real container input, HTML5 drag-and-drop and hand-back tests. |
| Saved login sign-in and privacy | Actual HTTPS username/password/TOTP sign-in in container Chromium; force-installed extension, policy denial, origin/field mismatch, password pinning, copy refusal, OS/socket isolation, encoded-output scrubbing and secret sweeps; backend storage/grant/org/card/opt-in tests and Saved logins form tests. |
| Confirmation | `machine_confirmation_is_bound_to_parameters_and_consumed_once`, observation-versus-change classification and saved-login per-use confirmation. |
| Compatibility and all decisions | CLI/backend/frontend regression suites cover additive models, legacy capabilities and D1–D17 authority boundaries. |
| Namespace isolation and release artifacts | Agent children inherit NoNewPrivs and a namespace-denying seccomp filter; container tests assert syscall errors, git operation and renderer sandboxing. Actual UID/access probes distinguish container and separated shell-only installations from single-user commands; legacy nodes report unknown isolation. Frontend build tests enforce the canonical profile and server-version image tag. |
| Declared pools | Buffered same-API/AI failover tests, declaration and SDK-variable tests, live member-scope denial, and streamed-body refusal before polling or dispatch. |
| Assistant workspace | Production route-tree tests cover both engines, shell/mobile navigation and active state, parameter-preserving automation redirect and standalone desktop; machine settings/grants and shared server link outputs are tested. |
| Guided and verified updates | Human-route/card/grant tests; real change-stream update wake and expiry; per-attempt history/owner-transfer tests; idle admission fences; registry manifest hashing, failed-attestation/positive/negative cache tests, digest-only setup/migration commands, attestation/downgrade refusals; native rollback; disposable 0.40.0 Docker migration, cookie/identity/config retention, signed upgrade, mailbox isolation and real rollback. |
| Performance | Indexed lookup/query-count tests, actual CLI loopback timing, 100 MiB gateway/git comparison, desktop scenarios and change-stream wake measurement. Shared-runner CI uses generous sanity ceilings; explicit strict mode enforces product budgets on a quiet host. |

Measured on an Apple M2 / 16 GiB host, with the production Linux arm64 machine
image in Docker Desktop at 1280×800. The strict container benchmark ran without
concurrent builds or test suites. Browser and desktop figures below use cua
0.31.0 and the browser accessibility bus enabled.

| Backend measurement | Direct / budget | Through NyxID |
|---|---:|---:|
| Exec overhead over loopback WS, command runtime excluded | ≤ 50 ms p95 | **10.007 ms p50 / 30.445 ms p95** |
| In-process signed exec dispatch | 100 samples | **5.058 ms p50 / 7.217 ms p95** |
| 100 MiB download | 0.211 s / 473.00 MiB/s | **0.312 s / 320.51 MiB/s** |
| 12 MiB git clone | 0.982 s | **1.041 s** |
| Capability report → durable NyxBot wake | < 10 s | **30.22 ms** |

Exec uses 100 samples after 10 warmups through the actual CLI runtime. Gateway
and git measurements use local HTTPS fixtures with streamed bodies; the same
test verifies clone/fetch/pull/push. Direct runs first. Setup timing uses the
real change stream and excludes download, installation and human approval.
Backend benchmarks use the debug test binary on a shared development host;
another worktree's tests were running during this measurement.
MongoDB 8 runs as a single-member replica set with a 7 GiB container memory
limit and a 0.25 GiB WiredTiger cache. As in repository CI,
`minSnapshotHistoryWindowInSeconds=0` promptly releases dropped test snapshots.
Throughput comparisons include local scheduling and fixture overhead.

| Desktop scenario | Changed frames/s | Frame bytes/s |
|---|---:|---:|
| Idle | 0 | 0 |
| Typing | 29.57 | 264,806 |
| Scrolling | 30.14 | 2,293,306 |

Owner input-to-frame latency: **32.10 ms p50 / 37.09 ms p95**.
Takeover with a stalled cua action and a 5 MiB upload in flight: **0.80 ms**.
A 4 MiB file transfer round trip: **132.26 ms**. Native capture targets 30 Hz;
scrolling reverses every six actions to avoid an idle page boundary. JPEG dirty
rectangles avoid full-frame encoding for text changes and need no video decoder
startup; sequence checks recover dropped rectangles with a full frame.
The 2 MiB/s bandwidth budget refills continuously, with a bounded initial burst;
the five-second scrolling sample can therefore exceed the sustained rate.
It no longer stalls until a fixed one-second window rolls over.

The local fixture task navigates to a project form, fills its title, selects a
priority, saves, then verifies the persisted result. With accessibility working,
cua plus separate observations takes **18 calls / 15,003 ms**; the secure browser
tool takes **6 calls / 619 ms** for the same result (67% fewer calls, about 24×
less wall time). The browser path uses trusted OS input and verifies focus and
presentation readiness. These are local fixture timings, excluding model and
network latency. The production-image e2e prints both paths on every run.

| Warm cua action (10 samples) | 0.30.4 p50 / p95 ms | 0.31.0 with AX p50 / p95 ms |
|---|---:|---:|
| `click` | 45.48 / 1,041.23 | 53.89 / 822.12 |
| `type_text` | 1,106.14 / 1,114.48 | 1,111.98 / 1,125.03 |
| `get_window_state` | 474.06 / 489.93 | 543.24 / 617.62 |

The old image returned only one window-title element and logged an AT-SPI
connection warning. The repaired image returns **33 elements**, including page
text and interactive controls, without that warning. Its fuller AX observation
does more work; cua typing is not faster. The browser path supplies the task
speedup. Stop at the signed node boundary takes **0.55 ms** during cua,
**0.68 ms** during foreground exec and **0.81 ms** during a gateway stream;
the backend separately tests aborting a quiet upstream stream within one second.

The macOS driver reports Screen Recording and Accessibility permission both
missing on the validation host. Consequently macOS desktop fps, bandwidth and
input latency are **unmeasured**. Enable those OS permissions for the launching
app and rerun the documented desktop benchmark to close that validation gap;
macOS policy-generation and RAM-only capture-volume tests pass.

### Repeatable checks

Use Rust 1.100.1 and a replica-set MongoDB. Run backend chunks sequentially:

```sh
export CARGO_INCREMENTAL=0
export NYXID_TEST_DATABASE_URL='mongodb://127.0.0.1:27024/?directConnection=true'
cargo +1.100.1 test -j 1 -p nyxid --bin nyxid-server -- handlers:: --test-threads 2 --skip curation_concurrent_writers_and_shared_budget
cargo +1.100.1 test -j 1 -p nyxid --bin nyxid-server -- services:: --test-threads 2 --skip curation_concurrent_writers_and_shared_budget
cargo +1.100.1 test -j 1 -p nyxid --bin nyxid-server -- --skip handlers:: --skip services:: --skip curation_concurrent_writers_and_shared_budget --test-threads 2
cargo +1.100.1 test -j 1 -p nyxid-cli -p nyxid-machine -p nyxid-machine-updater
cargo +1.100.1 fmt --all -- --check
rustup run 1.100.1 rustfmt --edition 2024 --check cli/src/node/machine/runtime.rs
git diff --check
cargo +1.100.1 clippy -j 1 --workspace --all-targets -- -D warnings
```

In `frontend/`, run `npm run lint`, `npm test`, `npx tsc -b`, and `npm run build`.
Run `node --test cli/tests/machine_filler.test.mjs` from the repository root.
Shared-runner CI enforces correctness and generous timing sanity ceilings:
desktop activity must exceed **8 fps** (catching the former 5 fps path), and
input-to-frame p95 must stay below **500 ms**. The CI AX fixture allows a 5-second
AT-SPI walk and bounded observation retries when navigation or a partial tree
has not exposed its expected element; strict benchmark mode retains 1.2 seconds. Stop has a 5-second ceiling and
takeover a 2-second ceiling, both well below the deliberately stalled 30-second
action. Every run prints its timings. These are CI ceilings, not product targets.
Frontend animation tests use fake clocks; their deterministic timing assertions
remain unchanged. Throughput and exec budgets run only in ignored benchmarks.

Run each benchmark alone after builds/tests stop. Explicit strict mode enforces
D17's **≥15 fps / ≤100 ms p95**, **≤150 ms takeover**, **≤1 s Stop**, and
**<10 s setup wake** budgets on a quiet host:

```sh
export NYXID_MACHINE_STRICT_BENCHMARK=1
cargo +1.100.1 test -j 1 -p nyxid --bin nyxid-server -- machine_loopback_exec_performance --ignored --nocapture --test-threads 1
cargo +1.100.1 test -j 1 -p nyxid --bin nyxid-server -- machine_gateway_streaming_and_git_performance --ignored --nocapture --test-threads 1
cargo +1.100.1 test -j 1 -p nyxid --bin nyxid-server -- machine_setup_change_stream_wakes_thread_without_sweep --nocapture --test-threads 1
cargo +1.100.1 test -j 1 -p nyxid --bin nyxid-server -- machine_exec_dispatch_performance --ignored --nocapture --test-threads 1
docker build -f cli/Dockerfile.machine -t nyxid-node-machine:local .
docker build --build-arg MACHINE_IMAGE=nyxid-node-machine:local -f cli/tests/Dockerfile.machine -t nyxid-machine-e2e:local .
docker run --rm -e NYXID_MACHINE_STRICT_BENCHMARK=1 --shm-size=256m --security-opt seccomp=cli/resources/machine-container/seccomp.json nyxid-machine-e2e:local
```

The updater migration test is also repeatable:

```sh
MACHINE_IMAGE=nyxid-node-machine:local sh cli/tests/machine_updater_e2e.sh
```

It creates disposable 0.40.0-style containers and deletes its containers/volumes
on exit. A test-only Docker adapter substitutes the locally built, unpublished
image; production has no verification bypass. The production scratch acceptance test runs real TUF and image-attestation
verification, with no verification or temporary-filesystem mocks, both with the
documented tmpfs and with no `/tmp`. It also executes the frontend's migration
and companion commands and a watch-triggered replacement with the newly built
production updater (`UPDATER_PRODUCTION_IMAGE`, or a local `production-test`
build). An asserted transformation preserves every rendered flag verbatim,
substituting only the image token and optionally adding `--env GITHUB_TOKEN`:

```sh
npm ci --ignore-scripts --prefix frontend
node cli/tests/machine_updater_production.mjs
```

Use Node 24 or newer. CI requires and supplies `GITHUB_TOKEN` to the new updater
for both preflight and rendered-command checks to avoid shared-IP GitHub API
rate limits; it is sent only to the GitHub attestation API, never to the TUF
mirror or registry. The rendered owner commands need no token. The published
0.41.0 updater cannot use a token, so compatibility checks against that image
are an explicit local pre-release opt-in:

```sh
NYXID_TEST_PUBLISHED_UPDATER=1 node cli/tests/machine_updater_production.mjs
```

This additionally runs the migration, companion and watch replacement with
the published image and unchanged rendered commands. Without the opt-in, the
test prints `SKIP (opt-in): published 0.41.0 updater uses unauthenticated GitHub API`.
Test containers and volumes are removed on exit. The release acceptance check must also run
against the attested tagged release once published. Regular tests cover
attestation refusal, downgrade refusal, full configuration preservation, rollback
and native service recovery. The live TUF mirror test verifies signed metadata,
root rotation, target hashes and expiry independently.

The container test uses the production CLI, signed extension, native host and
pinned cua binary at 1280×800. Its output contains timings and frame byte counts;
it writes no screenshots by default. An optional `NYXID_TEST_SCREENSHOT_DIR` captures only the known, non-secret fixture pages for UI review, outside owner control. Idle means a settled page with an unfocused text
field. Typing and scrolling are continuous acknowledged input; scrolling
reverses every six actions to avoid measuring an idle page boundary. Alternating
scroll events then measure input-to-frame latency. Action counts accompany frame
counts.

The macOS benchmark requires a logged-in desktop, Google Chrome and Screen
Recording/Accessibility permission for the app launching the test:

```sh
NYXID_MACHINE_BENCH_CUA="$HOME/.nyxid-node/cua/cua-driver-rs-0.31.0-darwin-universal/cua-driver" \
  CARGO_INCREMENTAL=0 cargo +1.100.1 test -j 1 -p nyxid-cli --bin nyxid -- \
  macos_desktop_performance --ignored --nocapture --test-threads 1
```

For a named profile, set the driver path under `~/.nyxid-node/profiles/NAME/`
instead. Install computer support with `nyxid node machine enable --computer`
first if needed. The test opens an isolated 1280×800 Chrome window on the main
desktop, keeps captures in RAM, and prints the same scenario/fps/bytes/actions
table as the container plus input p50/p95. The streamed canvas follows the
screen size, capped at 1920×1200, so keep other windows idle during measurement.

### Rollout and container upgrades

On first creation, `nyxid node docker start --machine` pulls the official machine image for the CLI release and verifies its digest against the release workflow attestation before running either the separation probe or the machine. This requires access to GHCR, GitHub and Sigstore trust metadata. Start and restart of an existing container reuse its installed image and work offline. Locally built images can be run explicitly with Docker.

Upgrade the server and web UI before enabling new machine capabilities; legacy
nodes remain credential/SSH nodes until explicitly enabled. Setup reads the
server's release from `/api/v1/public/config` and pins the Docker image to that
exact tag. The web build serves `cli/resources/machine-container/seccomp.json`
as `/machine-seccomp.json` and rejects a different published profile. No
separately maintained frontend copy exists.

Assistant → Machines shows the node's installed version and the server's supported
release. The settings sheet offers an explicit human Update action, progress and
recovery instructions. `nyxid__machine_update` lets NyxBot or a specialist with a
machine grant request the same operation; it always raises an owner action card,
including for webhook runs. An ungranted specialist uses the existing permission
request to NyxBot. No tool response or transcript contains a setup token.

New setup and pairing reviews recommend **Update automatically when idle**, checked
by default: retaining browser/security fixes without interrupting work is safer
and easier than accumulating old images. This is explicit owner consent; existing
machines remain off until the owner enables it. Both server and node check that
there are no running jobs, active turns, desktop sessions or owner control before
an automatic upgrade. The owner receives update and outcome notifications.
Progress advances within the exact attempt from queued through verifying,
downloading and restarting; a delayed observation cannot move it backwards or
reopen connected, failed or rolled-back completion. Native updates may skip
phases. The existing idle and reconnect-watch rules still apply.

The official Docker setup command includes the optional shell-free
`nyxid-machine-updater` companion. It mounts the Docker socket and one private
update volume shared only with its labelled machine's supervisor. **The Docker
socket grants host-root authority**: this helper is trusted host software, not a
Docker security boundary. Its narrow production interface accepts only a validated
release version from a root-only mailbox, written after verification of a signed
NyxID upgrade request. It cannot accept an image name, arguments, environment or a
shell command. It resolves the fixed official repository's tag to a digest, verifies
GitHub artifact provenance for that digest from this repository's tagged Publish
Images workflow, and pulls that exact digest. Downgrades require a separately
owner-confirmed rollback request. Its read-only scratch image has no shell; the
controller's HTTPS client permits GitHub attestation/trust endpoints only, while
image traffic goes through the host Docker daemon to the official registry.
Both bootstrap and watch use an explicit `tuf/` datastore inside the private
0700 update volume, checked without following symlinks and serialized by the
controller lock. They require no writable system temporary directory. The
rendered migration and companion commands nevertheless include
`--tmpfs /tmp:rw,noexec,nosuid,size=16m` for compatibility with the published
0.41.0 helper while the 0.41.1 image is being published. Native `nyxid update`
retains authenticated TUF state in `$HOME/.nyxid/tuf-public` (override with
`NYXID_TUF_STATE_DIR`). The backend also verifies the suggested companion image
using its own private durable `NYXID_SERVER_TUF_STATE_DIR`, defaulting to
`$HOME/.nyxid/server-tuf` natively and `/var/lib/nyxid/tuf` in the backend image.
Compose retains that directory in `backend_tuf`; custom read-only deployments
must mount a private writable durable volume there, owned by the backend UID.
Missing permissions, corrupt state and rollback fail closed; no consumer resets
to an ephemeral datastore. See [release trust state](RELEASING.md#accepted-provenance-and-authenticated-time).

Preflight failures print only a fixed stage and reason, for example
`machine_update failed at verify_updater_image: trust_root_unavailable`.
`progress.code` retains `verify_updater_image:trust_root_unavailable`; Machines,
NyxBot and specialist update results/wakes include the code and recovery guidance.
Bootstrap prints exactly one failure line, matching the persisted classification.
Preflight checks distinguish unofficial images, `--rm`, changed/missing container
names, unknown versions, companion-name conflicts, mismatched update volumes and
downgrades. A Docker socket connection failure is distinguished from inspect 404;
other Docker API failures retain a generic code without response metadata.
Unknown node diagnostics are replaced by a fixed fallback, never relayed as
Docker metadata or upstream text. `verify VERSION` runs the companion's real
registry/TUF/provenance preflight without replacing a container.

The controller copies the inspected container configuration, including environment,
arguments, volumes (resolved anonymous volumes too), networks, seccomp/security
options, shared memory and restart policy. It retains the old container stopped
and renamed until the replacement is healthy **and** has authenticated to NyxID
on the target version. A failed replacement or pre-commit controller crash restores
the old container without deleting volumes. Completion is journaled before the
rollback copy is removed; recovery after commitment finishes cleanup without
replaying the request or reverting a successful update. Containers created with `--rm` must first be
recreated without that option: Docker would otherwise delete the rollback copy.
The updater never prints the inspected environment or node credentials.

The companion also keeps itself current. At startup and after a machine reaches
`connected` on release V, it verifies the official updater:V through the same
Sigstore/TUF path, pulls its digest, and copies its own inspected configuration
with only the image changed. An owner update request on an already-current
machine retries an older companion without restarting that machine. Companions
never downgrade, even during an owner-confirmed machine rollback.

Self-update keeps the predecessor alive as a rollback monitor. A durable journal
records the temporary successor before Docker creates it. The successor waits
for the controller lock, checks that its actual image matches the attested digest
and release recorded in the private journal, and writes a fenced heartbeat before
commit. Only the controller-lock holder processes machine requests. A separate
handoff lock serializes commit and timeout rollback; a pre-commit failure restores
the predecessor after a 60-second heartbeat deadline. Once committed, recovery completes the rename
and old-container removal rather than reverting it. Neither handoff nor rollback
deletes the shared update volume. The Docker socket, volume, read-only root,
`/tmp` tmpfs, capabilities, no-new-privileges, restart policy and labels survive.

Machines and `nyxid__machine_update` report the companion's version, digest and
pending/failed state separately from machine progress. Fixed diagnostics such as
`update_companion:attestation_invalid` or `update_companion:successor_unhealthy`
include retry guidance; a failed companion update does not hide a successful
machine update. Companions that predate self-update cannot acquire this behavior on their own.
Nodes with companion reporting (0.41.4+) detect a live mailbox without valid
`updater.json` as `legacy`; older node versions remain unknown. Machines shows
“Updater predates self-update. Replace it once” and a pinned, copyable host
command: `docker rm -f <name>-updater && <current companion command>`. It retains
the update volume and machine container. NyxBot and granted specialists offer
the guided step or run it on an owner-identified, different native Docker host
after inspecting both containers and applying the governing mode (automatic with a receipt in Full access; an owner card in Auto and Ask every time). The durable watch
wakes the thread when valid companion metadata arrives, without requiring a
machine restart, or reports an actionable timeout. Subsequent releases update the companion
automatically. The one-time migration command is unchanged.

An existing 0.40.0 container has no companion. Its machine page supplies one
prefilled command using its container name and the server release; the helper
inspects and preserves the actual volumes, so no re-pairing/token is needed.
NyxBot and granted specialists explain: open a terminal on the computer running
Docker, paste the command, and wait. A durable `machine_update` watch wakes the
same thread on reconnection, failure or expiry using the change stream and sweep
backstop. The resumed agent verifies the version, AX window state and browser
snapshot before continuing the task. Delayed watches retain the outcome of their
own attempt even when a subsequent update starts.

If the owner identifies another granted native/VM machine on the Docker host,
the agent can run migration there: a read-only metadata-only Docker inspection
must first find the target. The confirmation or Full access receipt names both machines, the inspected
container ID and target release. A container can never migrate itself. No host is
guessed. Once authorized, replacement is a durable controller operation: stopping
an assistant turn does not interrupt the controller's commit/rollback recovery.

Native setup installs an independent launchd/systemd update service. It downloads
the attested CLI release into a versioned directory, atomically changes the active
binary, restarts the node service and rolls back if it fails to reconnect within
180 seconds. Existing native nodes can install it with
`nyxid node machine-updater install` (use `--profile`, `--config` or `--system`
for a named profile, custom config directory or separated VM). Run as the node
supervisor user. On a separated Linux VM (`--separate-users`), when an activated
update pins a different extension ID or signed package hash than the installed
managed policy, the privileged updater stops the node service, clears previous
managed extension registrations from Chromium's Preferences and Secure
Preferences as the browser user, re-runs managed browser installation for the
new binary (preserving the existing update port, browser path, ACLs and profile
settings), and restarts the node service; rollback restores the previous
binary's browser installation the same way. If a root supervisor starts with
out-of-date managed policies (for example on a transition from an earlier
controller), it reconciles them before launching Chromium. If that repair
fails, the supervisor does not retry it until it restarts, and an extension ID
mismatch is reported as on unprivileged installs.

On unprivileged native installs (single-user Linux and macOS), the updater
cannot write root-owned managed policies. If an update changes the pinned
extension ID, the node refuses secure browser and saved-login requests fast with
`12413` (`reason: "browser_policy_extension_mismatch"`), publishes
`browser_policy_mismatch` in `MachineProfile`, logs a warning, and reports the
mismatch in `nyxid node machine status`; each includes the exact setup rerun
command for that install (including `--profile` and `--separate-users` when they
apply, and the updater-managed active binary when present). Rerunning setup
reuses the saved node identity, preserves the existing update port, browser path
and computer mode, reinstalls the managed policies for the active binary and
restarts the daemon. A supervisor-owned package hash and extension ID marker
refresh only the managed NyxID extension registrations on browser startup,
clearing previous NyxID filler extension IDs while preserving unrelated
extensions, profiles and cookies.

Existing official-container identity volumes automatically adopt the separate
`devbrowser` identity. On a separated Linux VM, rerun `nyxid node setup --machine
--computer --separate-users` against the existing profile to provision the new
developer user and browser D-Bus/display services; the saved node identity is
reused without pairing again.

On every Linux install, including separated VMs, command/file children apply
`PR_SET_NO_NEW_PRIVS` followed by their own seccomp filter: `unshare`, `setns`
and namespace-bearing `clone` return EPERM; `clone3` returns ENOSYS so libc can
fall back to ordinary `clone`. Browser and cua children retain the namespace
support required by Chromium's sandbox. This is defence in depth; use the
container or `--separate-users` for browser/agent OS-user isolation.

The pinned driver is `cua-driver-rs-v0.31.0`. Release archives were verified
against the actual GitHub assets and their `checksums.txt`; exact URLs and
SHA-256 pins are in `cli/resources/cua/release.json`. The signed extension's
source, CRX, version, ID and checksum are in `cli/resources/machine-browser/`;
CI checks deterministic packaging and its signature. No perception extension
is installed, and telemetry is disabled.

## Browser use, recovery and stopping

`nyx__machine_browser` is the preferred web tool. Its advertised `browser_tools`
capability remains stable across transient failures; older nodes without it receive
a guided-update result before dispatch, not a timeout. `snapshot` returns the URL,
title, headings, visible text and labelled interactive elements with document-bound
refs. `click`, `type`, `select`, `press`, `scroll`, `find`, `navigate`, `back`,
`forward`, `tabs`, `tabs_new`, `tabs_switch`, `tabs_close` and `wait` return the
updated compact snapshot in the same call. `back` and `forward` traverse session
history entries in frame 0 (including direct `navigate` entries as well as link
navigations), falling back to browser tab history on non-script pages, and return
a history-specific refusal (`no_back_history` or `no_forward_history`) with the
current snapshot rather than `browser_unavailable` when no entry exists on a
responsive tab. Navigation never replays an uncertain
click. Password, current-password, new-password and one-time-code input values
are excluded; `type` refuses those fields. Use `machine_fill_login` in the secure
browser instead. Snapshots include visible child frames (including cross-origin
frames), with frame-prefixed refs routed back to their owning document. Input
values remain excluded in every frame. `query` accepts a substring or a
`{text, role, label}` filter; `offset` pages elements and `scope` restricts the
snapshot to a ref's subtree. `more`, `next_offset`, and per-frame markers explain
truncation. Pages retain a bounded result budget even with hundreds of rows.

Click/type/select/press use trusted OS input: the extension hit-tests the target
with `elementFromPoint`, confirms both document and element keyboard focus
(`document.visibilityState === 'visible'`, `document.hasFocus()` and
`document.activeElement === element`), reports whether the target is a text-entry
field (`text_entry`), and checks presentation readiness, and maps its rectangle
through parent frames, browser UI and pixel scaling, and the supervisor sends
XTest (Linux) or native cua input (macOS). For `type` (and `press` on a
`text_entry` target), the supervisor always clicks the hit-tested target once
before sending keystrokes and re-verifies focus on the referenced element; if
focus does not land on the target, it refuses with `input_not_focused` instead
of typing outside the page. For `press` on non-text targets (such as buttons or
links), the supervisor never clicks the target to focus it and requires verified
focus before sending the key. For `select`, the extension resolves the target
option's index among enabled, visible options (skipping disabled options,
disabled `<optgroup>` descendants and hidden options), refuses disabled targets
with `invalid_option` without changing selection, and confirms after input that
the element's current value matches the requested enabled option and that both
`input` and `change` fired when the selection changed; otherwise it refuses
with `select_not_applied`.
Covered targets are refused. Actions still return a compact observation
in the same call, including after a popup or native file chooser. An explicit
`input_mode: "dom_fallback"` is available for compatibility and is labelled in
the result; it cannot provide user activation. Owner control and Stop fence every
input event. All text output passes through the machine redactor. Cua remains
available for other applications and browser fallback; its window observations
prioritize actionable elements and visible text within the tool-result budget.

The secure browser keeps DevTools and JavaScript URLs disabled. Never use DevTools
shortcuts there. A screenshot request in this profile returns 12424 before capture
because the page may display passwords and private account data. For a page that
needs no sign-in, navigate to the URL in the separate developer profile and
request a screenshot of the returned tab. The Computer tool is also available
when enabled and granted. Web development uses `browser: "dev"`, which adds `evaluate`
(JavaScript), `console`, `network` and `screenshot`. Screenshots become owner-only
attachments, not model input. The developer browser has no filler extension or
native-messaging access, and `fill_login` refuses it. The live desktop's
**Secure browser / Dev browser** switcher selects capture and owner input.
On Linux each view has its own Xvfb, window manager and 0600 Xauthority cookie;
neither browser user can authenticate to the other's display. Cua always observes
and controls the secure display; dev actions use the supervisor CDP pipe. Taking
control locks the selected browser and cancels command/file work (which could
otherwise interfere with either display). Hand back before switching views.

On Linux the developer browser runs as `devbrowser` (or `nyxdev-PROFILE` on a
separated VM), with its own 0700 profile. It cannot read the secure browser user's
0700 profile, cookies or home directory. Chromium's `--password-store=basic`
makes profile files sensitive: preserve that OS-user separation and protect
volume backups. Supervisor-owned managed policies block `file://`. Native Linux
uses bubblewrap to mount the developer policy over Chromium's policy directory
in a private user and mount namespace. In the official container, Docker's
AppArmor profile can deny those mounts. The supervisor instead launches Chromium
directly as `devbrowser`, retaining its own namespace/seccomp renderer sandbox.
Secure and dev policy files are root-owned, mode 0640, and readable only by the
`browser` and `devbrowser` groups respectively; neither browser can read the
other's policy or change either file. No extra capabilities, privileged mode or
AppArmor exception is needed. The developer user cannot read/write the secure
profile or node identity/credential directory, write `/workspace`, or reach the
saved-login native host (whose executable, manifest and socket are restricted to
the secure browser). Saved-login storage remains server-side. The agent's
namespace-denying filter and the secure browser's sandbox/policies are unchanged.
CDP uses only a supervisor-owned pipe; there is no TCP
DevTools endpoint and no job receives its descriptors. Agent commands and file
workers retain their own namespace/mount-denying seccomp filter. On macOS, Chrome
is the secure browser and Chrome Beta is the developer browser, with separate
managed-policy domains. Single-user machines retain the explicit warning that
commands run as the browser's user and may read its data; an isolated container
or separated VM is recommended. macOS Chrome and Chrome Beta share the same
physical desktop and OS user, so display/profile separation is not a security
boundary there; takeover locks both views. Single-user Linux starts a private
Xvfb for dev with its own cookie but the shared OS user can still read both
cookies; the same warning and recommendation apply.

Developer-browser setup, spawn, process and pipe failures return
`machine_browser_unavailable` (12413) with fixed, actionable guidance. The node
logs only the failure classification and available exit status, never child
stderr, URLs, cookies or page content. An unavailable browser is discarded so
the next call can launch a fresh process. Frame navigation retries must not
swallow transport failures or return an empty successful snapshot.

The container e2e runs with both the shipped seccomp profile and a stricter
mount-denying profile, emulating AppArmor on Docker Desktop. To reproduce:

```sh
python3 cli/tests/machine_mount_denied_profile.py cli/resources/machine-container/seccomp.json /tmp/nyxid-machine-deny-mount.json
docker run --rm --shm-size=256m --security-opt seccomp=/tmp/nyxid-machine-deny-mount.json nyxid-machine-e2e:local
MACHINE_IMAGE=nyxid-node-machine:local MACHINE_TEST_SECCOMP=/tmp/nyxid-machine-deny-mount.json sh cli/tests/machine_updater_e2e.sh
```

These checks retain all browser, frame, display, attachment and update-migration
assertions, including both renderer sandboxes and actual filesystem/socket
access attempts as `devbrowser`. PR and Publish Images runs use the same profiles.

The Linux image installs `at-spi2-core`, cleans container-local X11, `xauth`,
D-Bus/AT-SPI and Chromium temp leftovers at container start (when no process
from a previous container PID namespace can be alive), launches each Xvfb and
desktop helper in its own session, verifies both Xvfb displays with `xdpyinfo`
before starting the browser user's D-Bus/AT-SPI session, and enables Chromium
renderer accessibility. Its bus
address is provided only to Chromium and cua, never to agent commands. Running
the display and desktop helpers in independent sessions keeps Xvfb alive when
`tini -g` forwards `SIGTERM` on `docker stop`, allowing `nyxid` to close Secure
and Developer browsers cleanly and flush site storage within Docker's default
10-second stop timeout (see [Graceful Shutdown](NYXID_NODE.md#graceful-shutdown)).
Separated VM setup creates the same display/session services and orders the
supervisor unit after them with `KillMode=mixed`; install `xvfb`, `xauth`,
`openbox`, `dbus-x11`, `at-spi2-core`, `bubblewrap` and Chromium first. On single-user
Linux, install `at-spi2-core`, `dbus-x11`, `bubblewrap`, `xvfb`, `xauth` and `openbox`, and start the node from the logged-in
graphical D-Bus session (or `dbus-run-session -- nyxid node start` with DISPLAY
and XAUTHORITY set). macOS continues to use native AX. The container removes the
setuid Chromium helper and uses the namespace sandbox without the unsupported
`--disable-setuid-sandbox` flag.

Cua 0.31.0 stays warm between calls. `CUA_DRIVER_RS_UPDATE_CHECK=false` suppresses
per-start update checks/notices; `CUA_DRIVER_RS_TELEMETRY_ENABLED=false` disables
telemetry. A cancelled call drops and kills its driver process; the next turn
starts a fresh one with bounded exponential backoff, without a restart-count
lockout or withdrawing advertised capabilities. Results distinguish
`driver_restarting` (12414, with `retry_after_ms`),
`computer_permission_missing` (12415), `computer_tool_not_supported` (12416),
`display_unavailable` (12417), and `machine_turn_stopped` (12418).
NyxBot retries transient recovery itself, observing before repeating a changing
action whose result is uncertain. `machine_browser_unavailable` remains 12413.
Driver spawn, pipe write/read, EOF, malformed response, timeout and process-exit
failures share a typed transport-error path: discard the session, schedule
backoff and return 12414. Recognised permission, display and unsupported-tool
refusals retain their specific error codes and healthy session. Other tool errors
keep cua's explanation intact for runtime redaction and agent correction; neither
kind schedules a restart. JSON-RPC errors retain their typed refusal mapping.
Unit tests inject these failures, and the container crash loop checks recovery at
0, 10 and 100 ms after SIGKILL.

Explicit NyxAgent `tool_budget_exhausted` and `turn_timeout` failures continue the
same session automatically. The owner setting `max_auto_continuations` defaults
to 8, accepts 0–32, and is editable in NyxBot settings and the settings tool.
For each completed MCP call, NyxID stores only a rolling digest of the tool
name, canonical argument digest and result digest on the active turn. It resets
this accumulator for each continuation. Issued/completed counters exclude incomplete
windows from the loop check. A loop stops only when the whole
call/result sequence repeats and the reply text is unchanged; forty calls to
the same tool with different arguments are progress. Turn/window fencing and
atomic append protect concurrent and late completions; raw arguments/results
are never persisted by this check. Continuations keep one NyxID turn,
message, channel delivery and TriggerRun/budget, with only a small "Continuing
task…" note. Exhausting the bound preserves context and reports a specific
message; sanitized upstream error identifiers are stored on failed messages and
logged without upstream prose or credentials.

Chat Stop and desktop Stop persist a turn fence, abort the upstream stream and
send signed cancellation to the machine. Jobs, process groups and gateway streams
are cancelled; late results and new calls from that stopped turn are refused.
A standalone desktop Stop cancels all agent activity on its machine. A new turn
can use it normally. The live panel can collapse to machine/controller/action
status, remembers this per conversation and collapses when the turn ends; the
owner can still expand, fullscreen or pop out.

Command and browser isolation are separate capabilities. `commands_isolated`
is true only when the command uid differs from the daemon uid and a child with
the command's exact uid/gid/groups cannot read or traverse the node's config and
credential directories. Setup configuration alone is not proof. The shell badge
uses this verified field, while saved-login warnings use `browser_isolated`.
Older nodes with no command probe show **Isolation unknown: update to check**.
A non-isolated node shows one concise stored-credentials warning with Details;
the owner may still proceed.

Before displaying any Docker setup, migration or companion command, NyxID resolves
the updater tag for its own release through GHCR, hashes the manifest and verifies
the digest's GitHub Publish Images attestation through the shared CLI verifier.
Only `nyxid-machine-updater@sha256:…` is rendered or signed for agent-run migration.
Verification is single-flight, cached for one hour on success and thirty seconds
on transient failure. Failure shows **Verifying the updater image, try again
shortly**; there is no mutable-tag fallback. Reconnection and rollback still use
the durable update watch. The machine settings sheet labels the target **Latest**
and keeps its copy command and guided update action outside the collapsed
explanation.


### Secure browser recovery (0.41.1)

The signed MV3 extension registers startup and installation listeners before any
asynchronous work. Its native messaging port keeps the worker alive; disconnects
reconnect with 500 ms–4 s backoff without replaying a lost action. Only an inbound
native-host message resets the backoff: sending hello can precede an asynchronous
connection failure. Extension update
metadata uses the signed manifest's version. When the package hash or pinned
extension ID changes, an installed file differs from the embedded extension
package, or an installed package is missing, a helper running as the browser
user clears managed NyxID extension registrations (including any previous NyxID
filler extension ID) in Preferences and Secure Preferences and removes their
installed files before Chromium starts. Deleting files alone is insufficient:
Chromium retains the policy-installed registration and does not reinstall the
same version. Cookie stores, website storage, unrelated extensions and unrelated
settings are preserved.

The supervisor waits 12 seconds for the extension handshake per attempt and gives
a still-running browser another five seconds to reconnect before one automatic
repair/relaunch. Ordinary native-host reconnections preserve Chromium and its tabs.
When installed managed browser policies or the native-messaging host manifest
name a different extension ID than the running binary's pin, the supervisor
fails secure browser operations immediately with 12413 (`reason:
"browser_policy_extension_mismatch"`) and the exact setup command rather than
waiting on a failing handshake; persistent generic handshake failure returns
12413 with extension recovery guidance. Diagnostics contain fixed metadata only.
A process lock prevents a second supervisor from replacing the live socket, and
each browser launch clears foreign-host or malformed Chromium `Singleton*` locks
from its profile while holding that lock (preserving same-host locks for
Chromium to reclaim when dead or honor if still live).
`nyxid node machine status` reads the daemon's cached capabilities (with observation
time), checks installed managed browser policy pins read-only and checks OS file
access; it never starts Chromium/cua or binds sockets.

Machine-tool search shares service-tool word matching and ranks complete matches
first. Unsupported computer calls (12416) include a bounded `computer_tools` list
and direct the agent to `nyx__machine_browser` snapshot for page content or the dev
browser screenshot action for owner attachments. Persisted-profile container and
migration tests cover relaunch, clean-stop `localStorage` persistence, unclean
kill/start recovery, container restart, hash changes, missing packages,
saved-login filling and harmless status reads under both seccomp profiles.

### Per-agent capabilities (M1.2)

Machine assignments have separate shell, files, browser and computer permissions,
plus a developer-browser modifier. With capability editing enabled for the acting
person, new assignments start with all switches off. With the flag off, NyxBot's
live-ACL reachability and the existing specialist Grants picker create explicit
legacy snapshots so pairing and granting new machines keep working. Existing
access is also migrated to **Shared legacy** assignments. Enabling the flag keeps
these snapshots until edited; disabling it never widens explicit restrictions.
Shared files and browser sessions remain shared. These switches control tool
APIs: shell commands can still access their OS user's files, and full computer
control can operate applications through their UI. Choose browser-only access
when desktop control is unnecessary.

After all server replicas support authority v2, enable the default-off
`assistant:machine-capabilities` flag to edit access in an agent's settings.
Changes require a v2 node; old nodes continue their migrated legacy behavior.
`nyxid__machine_capabilities` reads effective grants and proposes changes with
an owner card for widening. Current grants are enforced even with the flag off.
NyxBot's machine permissions are explicit too. Organization execution retains
live acting-person membership checks and does not grant personal saved logins.

Local `machine.browser` is optional: absent inherits `machine.computer`, preserving
existing installs. `nyxid node machine enable --browser` enables it explicitly;
`--browser=false` or `machine disable --browser` disables it. Node setup also
accepts `--browser`. The node's local ceiling always wins. Computer access and
developer-browser access require a browser grant. Saved logins additionally
require their existing login grant and secure-browser confirmation checks.

V2 agent work carries signed context, revision and actual daemon runtime metadata
with an authority lease of at most 45 seconds, renewed every ten seconds. Every
new tool call automatically acquires live, runtime-bound authority from current
permissions and the connected node profile. Re-reading capabilities or
`machine_list` is observational; it does not refresh authority. A changed runtime
requires a fresh admission, never renewal or replay of the old runtime's lease.
Browserless `shared_legacy` shell/files machines remain supported; enabling a
browser or switching to separated mode is not a recovery step.

The node verifies the existing HMAC-signed request timestamp (whole seconds) and
expiry together. `authority_timing_v1` profiles support a bounded 5,000 ms
server/node clock difference: the timestamp represents its whole-second interval,
expiry must be no later than that interval's upper end plus 45,000 ms, and
validation uses node UTC plus 5,000 ms as conservative server time. The resulting
remaining duration becomes a monotonic deadline capped at 45 seconds. Uncertainty
is consumed from the usable duration (normally about 40 seconds), never added to
cancellation time. Chat, external grants and first-party owner job reads/cancel
use the same timing rule. Excess skew, overlong lifetime and expired authority
fail closed. Locks/persistence cannot activate an expired lease; successful
revision writes survive an expired activation. Renewal cannot revive a stopped
or expired lease, cross a grant revision change, or cross a runtime change.

Revocation commits a durable outbox and cancels local operations, background
process groups and service streams when delivered. Disconnected nodes stop work
by their last accepted local lease deadline. Completed external effects cannot
be undone. The API distinguishes these states:

- `execution_revocation_pending`: earlier work has not yet reached its proven
  expiry bound. Committed rows use first observation plus 45 seconds and a
  separate 2-second allowance for an already in-flight older replica renewal.
  Renewal reservation on updated replicas is transactionally fenced against
  both the assignment revision and current runtime.
- `delivery_pending`: revision/fence delivery still needs a real node ACK. It
  remains durable and retries even after execution expiry; expiry never claims
  ACK or clears this row.
- `quarantine_pending`: required browser cleanup still needs acknowledgement.
  Execution lease expiry cannot satisfy cleanup or unlock its browser context.
- `revocation_pending`: execution or cleanup remains pending. A timing-aware node
  may report false while `delivery_pending` stays true. Nodes without
  `authority_timing_v1` stay ACK-only and report upgrade guidance.

Rows written before deadline tracking have no trustworthy creation time. New
rows also start their window only after commit is visible, because enqueue time
can precede a slow commit while older replicas still see the old grant. The first
status read or dispatcher visit durably starts one conservative 47-second window;
subsequent reads do not restart it. Each pass first reads at most 128 committed
row IDs, then initializes only those observed rows with MongoDB's `$$NOW` plus
47 seconds. Status expiry comparison also uses MongoDB's `$$NOW`, so clock
differences between application replicas cannot shorten that window. Remaining
rows stay pending, and the API suppresses an expiry time for the entire machine
until every pending row has a deadline. The editor displays a neutral status
check while these bounded passes complete. An existing null or wrong-type
deadline stays pending with `revocation_deadline_invalid`, requiring operator
inspection. The editor refreshes pending status every three seconds on an active
page for at most one minute; idle/background polling stops. **Refresh machine
status** performs another observation without changing permissions.

Unsupported authority, revoked permissions and expired authority return distinct
`machine_authority_unsupported`, `machine_permission_revoked` and
`machine_authority_stale` errors (numeric definitions remain in `errors/mod.rs`).
Use the [node recovery procedure](NYXID_NODE.md#recovering-machine-authority)
for repeated stale-authority failures. Owner Stop and takeover remain independent.

V2 admission allows 128 active operation leases per node (local jobs are capped
at 64, default 4). Idle connections, expired leases and other nodes do not count;
there is no fleet-wide 500-lease limit. At saturation new work gets HTTP 429
`machine_authority_busy` and can retry after an operation completes. Existing
work, renewals and job cancellation continue. V1 work bypasses lease admission.

Permission modes use the display names Full access (`autopilot`), Auto (`nyxmode`)
and Ask every time (`ask_every_time`). Full access retains protected org-connection instruction cards and otherwise bypasses owner asks,
including pairing, capability widening, machine updates and saved-login fills,
and records the completed action automatically. Resource confirmation settings
apply in Auto and Ask every time. Grants, origin checks, protected fields,
owner-control lockout, node authority and update attestation remain required.

### NyxBot organization service use

The existing machine-exec card identifies exact declared organization connections
and states they may be used by this command for this job. Its refusal includes
ownership and personal-setup guidance for each unresolved declaration; a supported
catalog also supplies the card's hosted **Connect your own** action. The persisted job grant
binds command/arguments, job ID, key generation, connections/owners and their
credential/config authority. Every detached gateway request rechecks the live key,
membership, policy, job expiry and machine lease. Revocation or drift ends service
use. Dynamic HTTP payloads are authorized by this bounded command grant. Personal
detached jobs and independently authorized catalog/platform declarations retain
their existing authority semantics. Preferences are checked before the card; a
model declaration is not human target selection. See
[NyxBot execution](NYXBOT_SERVICE_EXECUTION.md).

Externally authorized Machine jobs use their existing source and machine
grants instead of NyxBot chat consent. Authorized Apps shows the saved OAuth
and Machine permission status, including which source or grant check blocks
Machine access. The owner starts initial approval or reauthorization from the
application and selects the Machines in NyxID’s signed consent flow. See the
[owner grant response](API.md#get-apiv1usersmeconsentsclient_idmachine-grant).

Signed gateway requests retain exact
service declarations, streaming and billing attribution, with live source,
grant, runtime and lease checks before dispatch.

## Organization instruction and the owner-card boundary

When `assistant:org-instruction-v1` is active, NyxBot and personal specialists must have trusted owner selection of each exact org connection this turn or one approved card for the bounded command and its declared service identities, including Full access. A selected declaration does not authorize another declaration or a pool sibling. Saved-login, destructive and machine policies remain independent. New jobs retain an instruction receipt for that job only; unproven legacy org jobs refuse and require a reviewed replacement command. See [service execution](NYXBOT_SERVICE_EXECUTION.md).

The existing owner-card trust boundary is unchanged: a signed-in owner UI decision or verified owner-channel reply (including `yes <code>`) is accepted. An agent driving the owner's signed-in browser can click an existing card. This rule does not add hardware presence, a separate decision principal, or a stronger card authentication protocol.


### Execution-permission review for service HTTP

Nodes advertising `machine_execution_approval_v1` can negotiate consolidated
permission review for an Assistant job's bounded service request. The process
keeps its HTTP connection open (at most the existing 120 seconds); approval
returns the actual response. Waiting timeout/disconnect sends nothing and cannot
be approved later. Fewer than 15 seconds of remaining approval time produces a
timeout-shaped response without a card. Old nodes keep existing service-approval
requests and blocking wait behavior, with no new-format proposals.

`X-NyxID-Approval-Mode: async` is the only background opt-in. With negotiated
support, the returned opaque handle can be read at the local job gateway's
`/_nyxid/approvals/{id}/status`, using that job's existing local token. The node
signs this readback; it never dispatches, and a finished/cancelled job cannot read
results. Idempotency-Key is an async dedupe locator only, not an opt-in; Prefer
retains its provider meaning. Approval cannot replay a command or extend a lease.
External Machine principals remain excluded. See [Execution permissions](EXECUTION_PERMISSIONS.md#machine-service-http-proposals-part-b2)
for source fences, retention, release/readiness and result-delivery cadence.
