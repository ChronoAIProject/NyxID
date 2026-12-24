# Assistant Chat

NyxAgent verified against NxyAgent commit `58f647e4` (2026-09-17); retained
Aevatar console and SDK contract verified at `e7ba2e6eb` (2026-08-25).

This directory is the canonical specification for the browser assistant chat surface. It describes the contract implemented by NyxID's `/api/v1/assistant/**` routes, the React assistant client, and the upstream chat endpoints those routes call. New chats default to NyxAgent behind the default-on `assistant:nyxagent-engine` flag. With that flag off, the default-off Direct Chrono-LLM flag takes precedence over the retained Aevatar typed actor. Existing conversation IDs retain their engine.

Each verified upstream contract wins over prose. If the deployed or pinned upstream contract and these documents disagree, fix the code or fix the document; never preserve two competing contracts.

## Reading order

1. [Architecture](01-architecture.md) defines default NyxAgent, retained typed `NyxIdChat`, flag-gated stateless Direct, legacy history-only compatibility, ownership, authentication, and the Aevatar cutover gate.
2. [Wire contract](02-wire-contract.md) specifies every browser call for all implemented engines, strict bodies, legacy read/delete resources, actor `/state`, fences, and retries.
3. [NyxAgent engine](08-nyxagent-engine.md) is the normative request, persistence, credential, recovery, and Stop contract, verified against NxyAgent `58f647e4`.
   - [Model policy](14-model-policy.md) defines model choices and Auto routes.
   - [NyxBot orchestrator](09-nyxbot-orchestrator.md): three existing permission modes, personal-first service priority and explicit organization-use confirmation, an orchestrator with persistent, key-scoped specialists that ask it for permission for work it assigned (a specialist you talk to directly handles the request itself and reports missing access to you), and NyxBot as the agent behind channel bots through the Agent Event Gateway (0.31.0).
   - [Notifications](12-notifications.md): per-person background updates, unread markers, optional mobile push and read-only NyxBot digests, behind `assistant:notifications`.
   - [Activity history compatibility](activity-history-compat.md): tolerant client metadata, duplicate-retry presentation, and strict decision boundaries.
   - [Owner CLI and invocation API](09-owner-cli-api.md): first-party owner commands, durable recovery, exact cancellation, authentication boundaries, and rollout requirements.
   - [Source resources and image display](10-source-resources.md): shared image references, the first Notion source adapter, authorized file retrieval, display/inspection intents and attachment commit fences.
4. [Direct Chrono-LLM spec](direct-chronollm-spec.md) is the detailed v3.2 contract implemented by the default-off `experimental:direct-chat-engine` surface.
5. [Endpoint selector addendum](direct-chronollm-endpoints-addendum.md) is a proposed spec v4 follow-up. Its consolidated flag, typed endpoint configuration, `chat-config` API, and gear panel are not implemented by the current branch.
6. [Stream protocol](03-stream-protocol.md) specifies SSE decoding, typed identity adoption, actor-projection convergence, terminal settlement, and transcript boundaries.
7. [Action cards](04-action-cards.md) specifies the v4 action envelope and `service.connect` lifecycle.
8. [Frontend UI](05-frontend-ui.md) specifies rendering, composer, navigation, loading, error, and accessibility behavior.
9. [Actions registry](06-actions-registry.md) specifies the public action manifest consumed by Aevatar composition.
10. [Testing and gaps](07-testing-and-gaps.md) identifies executable coverage, fault-injection controls, and current operational gaps.
11. [Mock scenario interception](mock-scenario-intercept-spec.md) preserves the design record of the superseded scripted-flow interceptor; assistant mocks now live at the HTTP boundary.
12. [Mock scenario implementation plan](mock-scenario-intercept-plan.md) preserves the superseded implementation record and its review findings.
13. [Smooth text streaming](smooth-streaming.md) specifies the implemented text-reveal pipeline: the PR #1390 pacing controller, stable-prefix Markdown split and streaming caret, plus boundary-safe cuts and adaptive cadence spreading. It consolidates and supersedes the earlier exploratory plan and its adversarial review.

## Scope

The assistant chat surface is the authenticated browser experience at
`/assistant`. A human session calls NyxID. New draft precedence is NyxAgent
(default on) > Direct (default off) > Aevatar. NyxID stores NyxAgent transcripts
in MongoDB and authenticates to the catalog `llm-nyx` row with an encrypted,
system-managed Agent Key. NyxAgent owns replaceable live context; a browser
reload never resends the user message. Existing `nyxid-chat-*` and `chatc-*` IDs
retain the Aevatar reader; `direct-*` stays in the enabled Direct surface.
No engine is a runtime fallback for another engine's failure.
Existing `chatc-*` rows are historical read/delete compatibility, never an
alternate send, stream, recovery, or control path.

This set does not specify:

- Channel bots, inbound channel events, or asynchronous channel replies. Those are separate webhook and relay surfaces under `/api/v1/channel-*`; see `docs/CHANNEL_BOT_RELAY.md` and `docs/CHANNEL_EVENT_GATEWAY.md`.
- Phone, SMS and external speech connections to NyxBot specialists. See [NyxBot service adapters](../NYXBOT_SERVICE_ADAPTERS.md) for Telnyx, Twilio and ElevenLabs setup, capabilities, guest authority and billing.
- The general downstream proxy at `/api/v1/proxy/**`, including node-routed and WebSocket proxy streaming. See `docs/PROXY_STREAMING_ARCHITECTURE.md` and `docs/NODE_PROXY_ARCHITECTURE.md`.
- The older standalone chatbot products described by `docs/NYXID_CHATBOT_SPEC.md` and `docs/CHATBOT_3RD_PARTY_INTEGRATION_SPEC.md`.
- Oracle browser-worker pools. See `docs/ORACLE_RELAY.md`.

The assistant backend uses shared proxy machinery for identity and delegation injection, but that implementation reuse does not make the assistant a user-selected proxy route. The platform-managed service row, server-derived identity scope, chat-specific body reconstruction, and human-only route policy are part of this contract.

## Source map

The normative implementation anchors are:

- `backend/src/handlers/assistant_nyxagent.rs`, `services/assistant_nyxagent.rs`, and `services/assistant_agent_credential_service.rs`: NyxAgent adapter, durable transcript, recovery, and encrypted credential lifecycle.
- `frontend/src/lib/assistant/nyxagent-transport.ts` and `hooks/use-assistant-nyxagent.ts`: server-backed history, turn subscription, and reload polling.
- `backend/src/routes.rs`: route placement and authentication policy.
- `backend/src/handlers/assistant.rs`: upstream selection, history multiplexing, request forwarding, and response normalization.
- `backend/src/handlers/assistant_direct.rs`: direct-route flag enforcement, strict body rebuild, rate-limit lifetime, and Chrono-LLM forwarding.
- `backend/src/services/assistant_direct.rs`: direct request grammar, models, prompts, and curated skills.
- `backend/src/services/assistant_service.rs`: identifier validation, exact upstream paths, and typed command parsing/reconstruction.
- `backend/src/handlers/assistant_actions.rs`: public v4 action manifest.
- `backend/src/handlers/proxy.rs`: platform identity, delegation-token, and Authorization injection.
- `frontend/src/lib/assistant/assistant-http.ts`: cookie-authenticated assistant HTTP, attributed 401 handling, HTTP fixture seam, and wire-log capture.
- `frontend/src/lib/assistant/chat-api.ts`: typed command bodies and canonical SSE response access.
- `frontend/src/lib/assistant/sse-frame-normalizer.ts`: incremental SSE framing and backend-frame normalization.
- `frontend/src/lib/assistant/runtime-event-semantics.ts`: console-compatible runtime event accumulation plus NyxID media artifacts.
- `frontend/src/lib/assistant/chat-actor-state.ts`: actor-fact decoding and versioned projection reduction.
- `frontend/src/lib/assistant/chat-history-decoders.ts`: strict index and wrapped transcript decoding.
- `frontend/src/lib/assistant/chat-stream-orchestrator.ts`: identity adoption, deadlines, watchdog, stream settlement, and state refresh.
- `frontend/src/hooks/use-assistant-chat.ts`: per-conversation session ownership, switching, history restore, and controls.
- `frontend/src/components/assistant/chat-message.tsx`: canonical message composition and tail following.
- `frontend/src/lib/assistant/direct-transport.ts` and `frontend/src/hooks/use-assistant-direct.ts`: the memory-only Direct seam.
- `frontend/src/lib/assistant/conversation-ids.ts`: legacy, typed, Direct, and NyxAgent prefix routing.
- `frontend/src/components/assistant/**`: visible behavior and accessibility semantics.
- `frontend/e2e/**` and assistant unit tests: executable browser and transport contracts.

NyxAgent claims and quoted source lines are recorded in
[08-nyxagent-engine.md](08-nyxagent-engine.md). Retained actor claims are verified
against Aevatar commit `e7ba2e6eb`. Its primary anchors are the console's chat page/API, SSE normalizer, runtime
event accumulator, actor-state reducer, history decoders, and the typed actor's
`NyxIdChatSseWriter`, `NyxIdChatProjectionSession`, and
`NyxIdChatCompletionAguiFrameBuilder`.

- [10 — Assistant uploads](10-uploads.md): owner document/image uploads, extraction, thread scope, image protocol compatibility and retention.
- [11 — Realtime voice](11-voice.md): approved provider architecture, spoken confirmation, duration billing and rollout; Phase 2 implements the default-off foundations without media or voice UI.
- [14 — Workspace assignments](14-guild.md) covers personal sharing, isolated execution, return routing and the readiness gate.
- [13 — Agent avatars](13-agent-avatars.md): the configurable face kit, honest process reactions, shared web/native rendering, voice ripple banners, deterministic export and the `assistant:avatars` rollout.
- [12 — Automatic CMA session cards](12-cma-sessions.md): active sessions discovered automatically, minimise/maximise controls, read-only Agent events v2 observation, account ownership, reconnect behavior, and connection requirements.
- [12 — Shared agents and multi-person groups](12-shared-agents-and-groups.md): sharing personal specialists with people or organizations, private recipient chats, and multi-person collaboration groups, behind the default-off `assistant:shared-agents` flag and fleet readiness.
