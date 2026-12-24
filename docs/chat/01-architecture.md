# Assistant Chat Architecture

## System boundary

The authenticated browser uses `/api/v1/assistant`. NyxID selects an active
platform-managed service by slug and derives identity from the verified
session. NyxAgent uses `llm-nyx` and Direct uses `chrono-llm-public`.
The general downstream proxy remains separate.

## Default NyxAgent engine

New-draft precedence is NyxAgent (`assistant:nyxagent-engine`, default on), then
Direct (`experimental:direct-chat-engine`, default off). When both are disabled,
new chats are unavailable. The browser never sends retired transcript IDs to
either engine. There is no runtime fallback. See [NyxAgent engine](08-nyxagent-engine.md)
for its complete contract. NyxID owns durable conversations, ordered text messages,
an active-turn fence, and encrypted per-person Agent Keys. Detached workers own
upstream SSE and survive browser disconnect; Stop explicitly cancels upstream.
All failed turns discard the upstream context binding. A new session receives a
bounded transcript recap, so NyxAgent's memory-storage restarts preserve readable
history without replaying an uncertain tool operation.

## Authentication boundary

All stateful assistant routes are nested beneath `/api/v1/assistant` in the human-only router. A verified `AuthUser` is required, and the router rejects:

- API-key credentials;
- service-account tokens;
- delegated tokens; and
- relay tokens.

The handlers derive ownership from the authenticated user.

`GET /api/v1/assistant/actions` is intentionally different. It is a public, static composition manifest mounted outside the authenticated assistant router. It contains no user or runtime secret data. See [Actions registry](06-actions-registry.md).

The route placement and rejection layers are authoritative: `backend/src/routes.rs:build_router`, `backend/src/mw/auth.rs:reject_api_key_tokens`, `reject_service_account_tokens`, `reject_delegated_tokens`, and `reject_relay_tokens`.

## Experimental stateless Direct engine

The implemented Direct engine is an internal-testing surface described in the
[Direct Chrono-LLM spec](direct-chronollm-spec.md). Its browser calls use
`POST /api/v1/assistant/direct/completions`; model and skill choices come from
the flag-gated metadata routes. NyxID validates a closed text-only request,
prepends its server-owned base prompt and optional curated skill, forces
streaming with usage reporting, and forwards `chat/completions` to the
admin-managed `chrono-llm-public` row.

Direct conversations have `direct-*` identifiers used only by the frontend
engine router. They have no server-side list, history, state, or delete
resource. Reload, logout, or a verified identity change clears them. They do
not support tools, actions, approvals, task controls, attachments,
or cross-engine fallback.
