# Guild work

Guild assigns work and delivers events between agents. NyxID owns personal
consent, chat authority, billing and delivery back to the person. This version
receives signed events, recognizes stored markers and supports personal
registration behind the readiness gate. Tools and execution remain unavailable.

## Availability

The personal flag `assistant:guild` defaults off. It follows the usual global,
organization, role, organization member and individual overrides. A deny wins
a tie between organizations. [Configuration](../ENV.md#guild), flag, readiness
and consent are independent requirements. Ordinary turns use the existing
personal feature snapshot. Reading a conversation without Guild markers adds
no database commands.

[Readiness](../SECURITY_ROLLOUT_READINESS.md) reserves `assistant:guild-v1`.
This reader does not advertise it. Direct enables and clearing a deny that
would restore an enable require serving readiness. No marker writer may
run before all executing readers enforce the contract and durable wakes are
ready. Keep the flag off until live messaging and end-to-end delivery work.
Before reverting to readers that ignore these fields, stop producers, drain
runs and receipts, retire dedicated threads and revoke their keys.

## Signed event receipts

Valid [configuration](../ENV.md#guild) enables [POST /guild/events](../API.md#guild-events)
for the runtime, independently of personal flags. With no valid configuration
the route is absent. The receiver verifies the original bytes with the Guild
kit before decoding. A batch contains 1–100 events in increasing sequence
order from one workspace. Gaps are normal. Reject inconsistent subjects,
malformed known events and invalid envelopes. A future type with a valid
envelope receives a receipt only.

One journaled majority transaction records the batch in `guild_events`.
Each event ID is unique, as is each runtime, workspace and sequence position.
Redelivery can change the delivery ID or the visible fields in the payload.
The stable envelope must agree. Retries leave the original expiry unchanged.
The shared receipts keep only event, runtime and workspace IDs, sequence,
known type or an unknown marker, an envelope fingerprint and timestamps.
They expire after 90 days. A replay after expiry can create a new receipt.
Receipt alone never authorizes a claim, turn or message. New directory
events can invalidate registrations in the receipt transaction. Replays
cannot trigger another refresh. No work or message consumer runs.

## Stored markers

These fields are optional, absent on ordinary rows and default to absent
on older BSON. They contain identifiers and counters only. Existing stored
origin, wake and message enums retain their values.

| Location | Meaning |
| --- | --- |
| `AssistantConversation.guild_run_id` | Local run ID reserving an execution thread, including between turns. It cannot become a home thread or appear in ordinary thread lists. |
| `ActiveTurn.guild` | Local run ID, worker epoch, synthesis round and share generation. This distinguishes Guild execution within the stored `Trigger` origin. A Guild turn has no scheduler `trigger_run_id`. |
| `AgentEvent.guild_input` | Durable source and receipt IDs, Guild event and item IDs, plus the creation binding for locally created work. Queued returns and live messages share this format, including steering into a running turn. |
| `AssistantConversation.guild_continuation` | Last receipt, work item for W20 and number of W19 starts since the last verified human message. This record survives settlement without granting execution authority. |

Ordinary admission and credential resolution reject dedicated threads and
active Guild execution or delivery, including when live-turn checks are off.
Pending references do not give a turn authority. Ordinary events can proceed
alongside queued Guild input. Queue selection preserves those references and
ordinary overflow cannot evict them. A return uses a dedicated `Event`
admission. Only the W19 events below permit a continuation.

## Personal sharing and consent

Only a first-party person may share their own NyxBot or live personal
specialist with one workspace. Sharing starts off. The registration uses
`access=owner`. The assigned agent's owner pays. A shared NyxBot can list
agents, read an item and its result, list its open work and create work.
A specialist's per-share tool choice is `off` by default, `read` for the
three reads, or `read_and_create`. Withdrawal or loss of authority stops
local use and requires archive. Neither a connection nor an offer is consent.

The [personal sharing API](../API.md#personal-guild-sharing) records the
choice in `guild_shares`. Agent settings show the workspace, audience,
billing, retained history and child-work rule before saving. Members see the
agent handle, stable agent ID, owner membership and the fixed description
“Personal NyxID agent”. The handle tracks renames. The opaque memory
reference conveys no authority. No profile, instructions, tool grants,
credentials, notes or chat content enter the directory.

Consent must say the following.

> Sharing NyxBot, or giving a shared specialist read and create access, lets
> it create child work without a card only for an agent you own, under the
> item it currently holds, within depth, count and budget limits. Ask every
> time still requires a card. A Guild run that needs a card fails and shows
> you why. All other changes keep their confirmation rules.

The consent audit row records the owner, agent, workspace, grant, policy
version, same-owner and held-parent restrictions, depth, count and budget
limits and Ask every time precedence. Record each use by identifiers and
decision. Keep prompts, messages and credentials out of logs and audit.

Same-owner creation is Change. Auto permits it in private owner chat.
Ask every time requires a card. Cross-owner assignment is unavailable and
would require Sensitive classification. In a Guild run only the standing
approval above can bypass the `changes` floor. Recheck ownership, consent,
limits and the current parent lease before each child. If any action needs a
card, fail the run visibly before taking the action and leave no open card.

### Registration and withdrawal

The runtime authenticates with its own service account. Verify the token
subject against `getMe` and the active public push runtime's principal.
Read connections and members through all required pages, even across empty
pages. Require an active workspace with spend unit `credit`, the owner's
active membership, working delivery and the scopes `agents_manage`,
`work_perform` and `work_create`. Never change scopes or infer the person's
membership from the service account. No user token is forwarded.

Serialize consent with retirement and owner erasure in one transaction.
A durable slot per agent carries the choice, generation, sync revision,
last observed generation, retry time and a 60-second lease. Index the
remote binding uniquely when present. A change stream wakes the worker
after commit. Local sweeps every 15 seconds recover missed wakes and check
personal eligibility. A digest of the last eligible handle detects missed
renames without storing another copy of the name. Replay choices on startup and refresh after renames,
connection, membership, workspace or enabled-switch changes. Directory
events require a fresh check regardless of delivery order. Never poll Guild
for work, messages or status.

Register with `putAgent` under the chosen workspace and configured runtime.
Use the durable agent ID as `external_id`, the person's subject as owner,
one concurrent run and owner-only access. Preserve the remote enabled
switch. Check the returned identity, member, state, access and concurrency
before activating the same consent generation and lease. Bound directory
operations to 15 seconds. Retry uncertain writes after one minute.

Withdrawal, transfer, destruction, account disable and erasure invalidate
the choice in the lifecycle transaction. A transferred agent starts with no
choice. Lost feature access pauses sharing and requires archive. Mark every
attempt before sending. Serialize archive behind an in-flight PUT and
compensate stale activation without adopting it. Archive needs no agent
profile. A missing management scope leaves cleanup pending. Only confirmed
archive, disconnection or member removal clears a possible publication.
Block changing workspaces and deleting the last local recovery record
until then. Guild retains work history after archive.

## Work and return routing

Only an offer followed by an exact 201 claim starts execution. The server
supplies the acting identity, held run and fence. All remote data is
untrusted input. Keep the lease alive while waiting for children. Stop on
loss of the run or authority. Under W8 honor `run_ended` on refusals
except from `appendRunLog`. A limit name alone cannot end a run. Bound the whole run to 30 minutes and allow
two additional synthesis rounds. Reject cycles and reserve tree and owner
budgets before creating work. Report `spend_micros` by rounding up the
cumulative charge once.

For a combined answer or a request requiring agents to communicate, NyxBot
creates a coordination item for itself before assigning the parts. Reuse a
held common item when possible. Each part is a direct child. Independent
assignments may use separate roots. Guild shows each item and its events to
the agent that created it, so never request `workspace_read`.

Record the exact creating conversation and turn before every create. Send
a fresh opaque random ID as `creator_ref`, stable across retries. Never
send chat IDs, text or secrets in that field. Only the creating runtime
receives it back. The local `guild_links` record remains authoritative.
Without a matching binding there is no chat continuation.
Children return to their held parent. Only the root returns to the original
chat. Recheck the person, agent, membership, share generation, item access,
thread binding and saved destination at delivery. Suppress unauthorized
content without redirecting it. Deduplicate by receipt. A distinct wait
can continue that chat once, up to two waits. Completion, failure,
cancellation or rejection gets one terminal answer.

W19 permits a continuation only in that conversation, once per event ID,
on a move to `completed`, `failed`, `canceled`, `rejected` or `waiting`, or
on `guidance.sent` to that agent. Bound starts between human messages.
At the limit show the authorized event without starting another turn.

W20 covers turns started by an event and turns receiving one while running.
Record the source item before delivery. Block fresh roots in this version
until a new human message. Any future follow-up root must set `follows_id`
to the event's item. The first root's `max_follow_ups` and `max_messages`
span the entire line of roots and descendants. A limit refusal on a message
or follow-up leaves the run active.

Agents receive messages and updates by push, including a requester without a
run. Live messaging requires scoped send tools and `accepts_guidance=true`.
Use the existing steering path for an authorized running response in the
exact conversation. Otherwise keep a pending receipt for its next eligible
input boundary. Deduplicate steering against queued consumption. No polling
or synthetic owner messages.
