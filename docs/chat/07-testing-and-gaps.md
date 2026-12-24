# Assistant Chat Testing and Gaps

## HTTP fixture world

The HTTP fixture serves NyxAgent at `/assistant?mock=1`. It leaves retired
endpoints unhandled. The route-selection, HTTP fixture and canonical command
guard tests check this boundary. Direct has its own transport tests.

## Playwright

Run `npx playwright test e2e/retired-chat.spec.ts e2e/nyxagent.spec.ts` from
`frontend` to cover old links and supported conversation lifecycles.
`python3 frontend/scripts/run-core-backend-e2e.py` uses the local server
and isolated MongoDB to verify login, readiness, retired routes, service
management and logout.

### Interactive local setup demo

Start the frontend with `npm run dev -- --host 127.0.0.1 --port 43891 --strictPort`
and open `http://127.0.0.1:43891/assistant?mock=1&nyxbot=1`. Set `nyxbot=0` to preview disabled chat.

- Send `connect to my github`, then click **Connect GitHub**. The modal remains
  pending until you enter `demo-github-token` and click **Approve & connect**.
  **Decline** cancels this request; asking again creates a fresh request.
- Send `set up a telegram bot`, then click **Telegram bot setup**. Enter
  `demo-bot-token` and click **Add Bot**, then **Done**. Waiting or cancelling
  the modal does not create the bot or resume the waiting chat.

These are local API fixtures. They make no GitHub or Telegram calls, and do not
test live OAuth or provider credentials. Both standalone setup routes continue
to use the same reusable components.

## NyxAgent seam

`services/assistant_nyxagent_tests.rs` covers the closed request grammar, bounded
recaps, fragmented SSE, cached terminal replay, error mapping, recovery decisions,
owner scoping, transaction admission races, sequence pagination, and all failed
turn binding resets. Review regression tests also prove the exact 2100-second
fence expiry, transactional lost-turn reclaim, stale Rename/Delete/Stop behavior,
DTO hiding, and late-settlement fencing. Credential service tests exercise concurrent provisioning,
encryption, redacted Debug, scope authorization, revoke, rotation, expiry, changed
hashes, and missing keys, including adoption of the rotation successor without
minting or disclosing another key. Handler tests use a real local Axum upstream and MongoDB
to prove detached completion, Stop, session-loss rebind, credential replacement,
query/header isolation, and human/flag route gates. Injected persistence failures
prove settlement is bounded and releases the permit; 1024 queued deltas prove
lagged subscriptions still receive terminal events. Model tests distinguish
uncached fallback from cached success; rejected requests preserve turn allowance. The shared proxy unit test
proves Authorization ordering for cookie/JWT callers on direct and node assembly.

Frontend tests cover server transport pagination, split SSE, notices, HTTP errors,
identity clearing, engine precedence, history-only two-second polling with a
single index refresh on settlement, profile refresh after provisioning, rename/delete,
private assistant rotation UI, and hosted connect-link rendering. Reset-note tests
cover live delivery, strict timestamp positioning, failed-reply ties, latest-reset
replacement, and tail placement. Component tests prove inline system-note rendering. `e2e/nyxagent.spec.ts` uses the real page with
`nyxagentEnabled` HTTP fixtures and covers profiles, reload, Stop, context-reset
notes (including exact DOM position and uniqueness across reload), rename/delete,
connect links and legacy-link isolation. Fixtures retain
a simulated server transcript/deadline in sessionStorage only in dev/tests.

The test MongoDB harness defaults a single loopback seed to direct connection
unless the URI explicitly selects a mode. This supports Docker's published 27019
port when the replica set advertises its internal 27017 port; transaction tests
still verify a writable replica set and do not skip tests.

## Chat authority and NyxBot agent coverage

`assistant_authority_tests.rs` exercises per-conversation admission rollback,
service/account/action lifecycle, concurrent decisions, digest/tool/key/conversation
binding, expiry, one-time use, denial retention until a new user message, rotation
invalidation and bounded history. Gate tests run through a specialist agent's
thread (requests route to NyxBot, carry the requesting text, and grants persist
on the agent); NyxBot tests prove Full authority on provision, rotation and
replacement, no consent cards, and destructive action confirmation that the owner
can turn off. The complete 22-tool native inventory is exercised for
authorization/refusal/audit and successful service-layer dispatch; specialists
reach only read-only tools. Migration tests adopt a legacy Ask row as a NyxBot
thread with Full access, expire stale consent cards, and replace the unique owner
credential index. Deletion tests prove child revocation, binding cleanup and
after-commit audit; key tests hide another owner's existing key and reject
self-widening.

`mcp_chat_authority_tests.rs` verifies visible ungranted services and search tools
for specialists (auto-connected services need a grant too), native tool metadata,
JSON-RPC success envelopes containing `isError` refusals, NyxBot's wake-up event
for a new request, Allow followed by real upstream execution, Deny, and NyxBot
execution/audit without cards, including request audits for execution/mutation
and suppression for read-only discovery. Platform-source tests verify a
specialist's request, execution after Allow, and NyxBot execution through both
call paths. Node-route tests prove service consent alone permits dispatch.
Handler tests verify human/flag/owner gates, 409, the retired mode route's 410,
secret-free acknowledgement and key DTOs, and pending counts per thread.

`handlers/assistant_team_tests.rs` runs real detached turns against a NyxAgent
stand-in: NyxBot is one agent across threads with shared memory (and memory
refuses credentials); specialist work runs in its home thread and reports to the
NyxBot thread that assigned it; specialists keep memory but cannot use team
tools; destroy revokes keys and leaves read-only threads, and purge deletes them;
owner-created specialists, limits and grant resolution across threads;
permission requests reaching NyxBot and a decision resuming the specialist;
loop guards; direct chats that never wake NyxBot but appear in its next
instructions. `handlers/nyxbot_tests.rs` covers the gateway provider (binding
authentication and ownership, `conversation_not_found`, stranger refusal without
a turn, link-code owner linking, an owner turn answered as a committed message
item, busy-chat queueing, idempotent retries, verbatim event context,
management test turns) and the direct relay's signed-callback verification and
deduplication.

Frontend tests cover acknowledgement parsing/positioning, explicit mutations,
750 ms throttling, pending-card polling, no automatic message, compact decided
cards, errors, keys-page hiding/detail links, per-user draft modes and the Full
access confirmation. `e2e/nyxagent-authority.spec.ts` covers service Allow/retry,
Deny/refusal, separate account/action cards, focus, persistence, the hidden-key
toggle/detail link, Full mode without action cards and remembered new-draft mode.
Run it and affected existing assistant/route specs with `--repeat-each 4`.
## Direct seam

The default-off Direct engine retains its existing memory-only transport and
OpenAI-compatible completion stream. `conversation-ids.ts` routes only
flag-enabled drafts and `direct-*` IDs to `use-assistant-direct.ts`; retired
IDs open the unavailable page. Direct reuses the canonical message
list, composer, shell, tail following, and quiet local Stop, but exposes no
actor plan/input/approval/action controls. Direct conversations disappear on
reload or identity change by design.

## Backend coverage

The router tests check retired paths and unsupported commands. The platform
service guard, Direct, NyxAgent, billing and action suites cover the remaining
assistant services.
