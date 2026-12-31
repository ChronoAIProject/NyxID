# NyxID engineering documentation index

Use this index from the [root agent guide](../AGENTS.md). Start with the row
that matches the change and read the linked contract before editing. Follow
links for each boundary the change crosses. [Local setup](SETUP.md),
[codebase conventions and testing](DEVELOPER_GUIDE.md), and
[contributing](../CONTRIBUTING.md) cover day-to-day development.

## Contracts by subsystem

| When working on | Read |
| --- | --- |
| Rust callers managing NyxID resources, creation retries and OpenAPI client generation | [Rust management API client](RUST_API.md) |
| HTTP request or response shapes, routes and error codes | [API reference](API.md), [route registration](../backend/src/routes.rs), [error registry](../nyxid-core/src/errors/mod.rs). When changing a documented management handler, [regenerate](RUST_API.md#when-the-server-changes) `crates/nyxid-api/src/wire.rs`. |
| Startup, feature flags, rolling upgrades and releases | [Environment reference](ENV.md), [release and graceful drain](DEPLOYMENT.md), [fleet readiness](SECURITY_ROLLOUT_READINESS.md), [binary release integrity](RELEASING.md) |
| Private Prometheus metrics, MongoDB client timing and worker health | [Listener and metric contract](SERVICE_MONITORING.md#listener-and-metric-contract) |
| Collection models, encryption, export or erasure | [MongoDB conventions](DEVELOPER_GUIDE.md#mongodb-patterns), [encryption architecture](ENCRYPTION_ARCHITECTURE.md), [encrypted fields](security/ENCRYPTED_FIELD_INVENTORY.md), [erasure inventory](security/PERSONAL_ERASURE_INVENTORY.md), [account data export](ACCOUNT_DATA_EXPORT.md) |
| Authentication, sessions, MFA, OAuth/OIDC and delegated tokens | [Security](SECURITY.md), [OIDC](OIDC.md), [Domain migration](DOMAIN_MIGRATION.md), [OAuth authority rollout](security/OAUTH_AUTHORITY_ROLLOUT.md), [MCP delegation](MCP_DELEGATION_FLOW.md), [Codex connection](CODEX_CONNECTION.md) |
| CLI, web or mobile sign-in and scoped key delivery | [Device login protocol](DEVICE_LOGIN_PROTOCOL.md), [Agent Key issuance](API_KEY_ISSUANCE.md), [CLI command definitions](../cli/src/cli.rs), [OAuth client SDK](../sdk/oauth-core/README.md), [Rust client for servers](RUST_CLIENT.md) |
| Headless-device provisioning and binding | [Device-code binding](device-code-binding.md) |
| Organizations, scoped keys, approvals and execution permissions | [Organization model](ORG_MODEL.md), [Agent Isolation](AGENT_ISOLATION.md), [Operation scopes](AGENT_OPERATION_SCOPES.md), [Approval authority](GRANULAR_APPROVALS_DESIGN.md#current-execution-authority-binding), [Execution permissions](EXECUTION_PERMISSIONS.md), [Personal supervisor write reviews](chat/09-nyxbot-orchestrator.md#personal-supervisor-ledger-write-review-2605) |
| Global approval defaults, operation classification and mixed-version rollout | [Global approval contract](GRANULAR_APPROVALS_DESIGN.md#current-global-default-contract), [Assistant model-call exemption](AGENT_ISOLATION.md#global-approval-and-assistant-thinking), [Approval storage and rollout](SECURITY_ROLLOUT_READINESS.md#required-approval-and-delivery) |
| Connected services, provider credentials, routing and lifecycle | [AI Services architecture](AI_SERVICES_ARCHITECTURE.md), [Service configuration](SERVICE_CONFIGURATION.md), [Service pools](SERVICE_POOLS.md), [Streaming proxy](PROXY_STREAMING_ARCHITECTURE.md), [Concurrency limits](SERVICE_CONCURRENCY_LIMITS.md) |
| Catalog discovery, overlays, platform credentials and inference | [API discovery](API_DISCOVERY.md), [Platform keys and inference](PLATFORM_KEYS_AND_INFERENCE.md), [Platform models and tariffs](PLATFORM_MODELS.md), [Catalog Manager](CATALOG_MANAGER.md), [Catalog service accounts and curation](SERVICE_ACCOUNTS.md), [Tools](TOOLS.md) |
| MCP programs, tool signatures, approvals and replay | [MCP code mode](MCP_CODE_MODE.md), [code mode proofs](CODE_MODE_PROOFS.md) |
| Hosted service or bot setup, connection lifecycle events | [Hosted connections and webhooks](API.md#third-party-connector-integration), [Bot connect links](API.md#post-apiv1channel-connect-links), [Assistant personal setup](NYXBOT_SERVICE_EXECUTION.md#protected-organization-use-and-connecting-a-personal-account) |
| Credential nodes, WebSocket and SSH routing | [Node proxy architecture](NODE_PROXY_ARCHITECTURE.md), [Node protocol](NODE_PROXY_PROTOCOL.md), [Node operation](NYXID_NODE.md), [WS frame injection](WS_FRAME_INJECTION.md), [SSH node-key auth](SSH_NODE_KEY_AUTH.md), [Remote SSH exec](SSH_REMOTE_EXEC.md) |
| Machine nodes, owner control, browser and saved-login authority | [Machine nodes](MACHINE_NODES.md), [Machine contexts](MACHINE_AGENT_ISOLATION.md) |
| Usage, allowances, credits, wallet or invoices | [Billing operations](BILLING_OPERATIONS.md), [Exact accounting](BILLING_EXACT_ACCOUNTING.md), [Usage and Lago](USAGE_BILLING_LAGO_SPEC.md), [Lago setup](LAGO_SETUP.md), [Billing analytics](BILLING_ANALYTICS.md), [CMA billing](CMA_BILLING.md) |
| Assistant turns, messages, actions, uploads, voice and avatars | [Chat spec index](chat/README.md), [NyxAgent engine](chat/08-nyxagent-engine.md), [Assistant UI](chat/05-frontend-ui.md), [Uploads](chat/10-uploads.md), [Agent avatars](chat/13-agent-avatars.md) |
| NyxBot, specialists, collaboration and organization connections | [NyxBot orchestrator](chat/09-nyxbot-orchestrator.md), [First run](NYXBOT_FIRST_RUN.md), [Notifications](chat/12-notifications.md), [Service execution](NYXBOT_SERVICE_EXECUTION.md), [Organization specialists](ORG_AGENTS.md), [Shared agents and groups](chat/12-shared-agents-and-groups.md) |
| CMA Sandbox and Agent management, personal Sandbox linking and proxy admission | [CMA management scope](API.md#nyxbot-cma-sandbox-management-scope), [CMA proxy admission and refusals](chat/12-cma-sessions.md#refusal-reference) |
| Channel setup, events, media and provider delivery | [Channel bot relay](CHANNEL_BOT_RELAY.md), [Channel event gateway](CHANNEL_EVENT_GATEWAY.md), [Guest access](CHANNEL_BOT_GUEST_ACCESS_SPEC.md), [Thread follow](CHANNEL_THREAD_FOLLOW_GATEWAY_CONTRACT.md), [Complete replies](CHANNEL_COMPLETE_REPLIES.md), [Saved reply delivery](TELEGRAM_NEW.md#full-saved-reply-delivery), [Platform BotFather](PLATFORM_BOTFATHER.md), [Aurinko email](AURINKO_INTEGRATION.md), [Meta channels](META_CHANNELS.md) |
| Webhook triggers, schedules and automation execution | [Trigger API](API.md#inbound-triggers), [NyxBot schedules](NYXBOT_SCHEDULES.md) |
| OpenClaw and agent plugin packaging | [OpenClaw integration](OPENCLAW_INTEGRATION.md), [Plugin maintenance](PLUGINS.md) |
| Retired built-in browser Oracle behavior or compatibility | [Oracle retirement and historical design](ORACLE_RELAY.md) |
| Web and mobile UI, locale catalogs or telemetry | [Design system](../DESIGN.md), [Frontend conventions](DEVELOPER_GUIDE.md#frontend-conventions), [Localization](MULTILINGUAL.md), [Mobile integration](MOBILE_APP_INTEGRATION.md), [Telemetry](TELEMETRY.md), [Crash reporting](CRASH_REPORTING.md) |

## Maintaining engineering docs

- Use the section that owns the contract. Put request and response shapes in the API reference, variable names and defaults in the environment reference, and internal authority, invariants, and compatibility in the relevant module spec. A new subsystem can add a spec under `docs/` and an entry above.
- Review the spec alongside the implementation in the same PR. Keep supported legacy readers, wire shapes, rollout gates and rollback constraints with the behavior they protect. Use a code path or a commit to justify retiring a rule. Keep historical proposals and review evidence in their existing documents.
- Claude Code imports only `AGENTS.md` from `CLAUDE.md`. Keep the subsystem specs as ordinary links that the agent opens on demand.
- Open each changed relative link from its containing file and confirm the target heading in the rendered Markdown. Search for links to moved or renamed sections, and walk the path from both agent entry points to the relevant contract. Keep a legacy pointer when code or historical documents still cite a former rule.
- Runtime bundles include [the CMA worker guide](assistant/CMA_WORKER_GUIDE.md), [the channel setup guide](assistant/CHANNEL_SETUP_GUIDE.md), [the AI Agent playbook](AI_AGENT_PLAYBOOK.md), and [the voice service template](examples/nyxbot-voice-service.template.json). Edit these only when the task calls for it. Pages under `docs/site/` ship with the frontend and must be listed in the [docs manifest](../frontend/src/features/docs/manifest.ts).
- Run the owning checks if you edit [the personal erasure inventory](security/PERSONAL_ERASURE_INVENTORY.md), [the encrypted field inventory](security/ENCRYPTED_FIELD_INVENTORY.md), [operation scopes](AGENT_OPERATION_SCOPES.md), [account data export](ACCOUNT_DATA_EXPORT.md), or [activity history compatibility](chat/activity-history-compat.md). Record the exact commands, their results, and the affected spec sections in the PR.

## Former numbered rules

Use this map when source comments or historical documents cite `CLAUDE.md §N`
or a numbered rule in the former root guide. Current behavior lives in the linked
contracts.

| Former rule | Current entry point |
| --- | --- |
| 1. MongoDB Model Conventions | [MongoDB patterns](DEVELOPER_GUIDE.md#mongodb-patterns) |
| 2. Layer Architecture | [Layered architecture](DEVELOPER_GUIDE.md#layered-architecture) |
| 3. Error Handling | [Error handling patterns](DEVELOPER_GUIDE.md#error-handling-patterns), [error registry](../nyxid-core/src/errors/mod.rs) |
| 4. Frontend Patterns | [Frontend conventions](DEVELOPER_GUIDE.md#frontend-conventions), [localization](MULTILINGUAL.md) |
| 5. Security | [Security](SECURITY.md), [contracts by subsystem](#contracts-by-subsystem) |
| 5a. Vendor URN Namespace | [Vendor URNs](OIDC.md#vendor-urn-namespace) |
| 6. Node Proxy Conventions | [Proxy architecture](NODE_PROXY_ARCHITECTURE.md), [WebSocket auth frames](WS_FRAME_INJECTION.md), [SSH node keys](SSH_NODE_KEY_AUTH.md), [Certificate-mode SSH host-key pinning](site/cli/guides/ssh-node.md#cert-mode-manage-host-key-pins), [Host-key pin commands](site/cli/reference/node.md#node-ssh-cert-host-key-local-cert-mode-host-pins), [Machine nodes](MACHINE_NODES.md) |
| 7. OpenClaw Integration | [OpenClaw](OPENCLAW_INTEGRATION.md) |
| 8. Streamlined Services Architecture | [AI Services](AI_SERVICES_ARCHITECTURE.md) |
| 9. Agent Isolation | [Agent Isolation](AGENT_ISOLATION.md) |
| 10. Catalog Metadata and Endpoint Discovery | [API discovery](API_DISCOVERY.md) |
| 10a. Catalog Skill Curation | [Service accounts](SERVICE_ACCOUNTS.md), [API curation contract](API.md#catalog-skill-curation) |
| 11. Oracle Relay | [Retirement and history](ORACLE_RELAY.md) |
| 12. Auth Device-Code Login | [Device login protocol](DEVICE_LOGIN_PROTOCOL.md) |
| 13. Hosted Connect Links | [Hosted setup API](API.md#third-party-connector-integration), [Assistant personal setup](NYXBOT_SERVICE_EXECUTION.md#protected-organization-use-and-connecting-a-personal-account) |
| 13a. Bot Connection Links | [Bot connect links](API.md#post-apiv1channel-connect-links) |
| 14. Connection Webhooks and Triggers | [Connection lifecycle webhooks](API.md#connection-lifecycle-webhooks), [Inbound triggers](API.md#inbound-triggers), [Automations](NYXBOT_SCHEDULES.md) |
| 15. Agent Key Login | [Agent Key login](DEVICE_LOGIN_PROTOCOL.md#agent-key-login), [Agent Key issuance](API_KEY_ISSUANCE.md) |
| 16. Agent Plugins | [Plugin maintenance](PLUGINS.md) |
