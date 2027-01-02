# NyxID Architecture

This document describes the system architecture, component design, data flows, and security architecture of NyxID.

---

Credit allocations extend the existing `credit_grants`, `credit_schedules` and
frozen `credit_schedule_periods` financial identities. `billing::service_limits`
resolves disjoint catalog groups and enforces exact allocation-local counters;
`billing::summaries` streams current exact state without financial writes.
`credit_allocation_requests` stores actor-scoped UUID submission snapshots
(payload, resolved policy and recipient snapshot), with its unique `_id` as the
retry identity. `billing::submissions` freezes them before deterministic grant
insertion; these snapshots contain no separately spendable funds. Ordinary and
public/pool/managed admission commit all funding holds with usage rows; machine
admission stays in its owning lifecycle transaction. Indexed
`active_settlement.usage_row_id` lookups drain operation bridges on takeover.
See [exact accounting](BILLING_EXACT_ACCOUNTING.md#allocation-local-service-ceilings-and-reclaim)
for cap, reclaim, recovery and all-writer rollout constraints.

Catalog services own shared credentials, audience grants, endpoint policy, and
billing; providers supply authentication configuration and may back multiple
services. Provider linking and requirement mutations are serialized through the
service record. A small retirement guard keeps historical vendor credential
stores inaccessible. See [Service configuration and vendor retirement](SERVICE_CONFIGURATION.md).

NyxBot's assistant-only concrete execution gate is shared by MCP, raw proxy,
LLM gateway, native SSH/Oracle, and machine service requests. It preserves the
existing authority and billing boundaries while enforcing per-catalog personal
priority and organization consent. `assistant_service_execution` stores private
turn input admissions, owner selections, exact card bindings, bounded model-use
grants, model callback attempt correlation, job plans and outage evidence.
Its compound index covers owner/conversation/key/turn/kind; `expires_at` has an
absolute TTL index. Every read checks expiry (TTL deletion is asynchronous).
Turn/key fences make old rows unusable immediately; conversation deletion,
agent destruction and owner purge remove associated rows. Outages use one atomic
bounded 32-entry array per turn with 60-second entry expiry and credential/config
binding. Machine jobs persist their command-use grant on `machine_jobs` for their
existing bounded lifetime. No secret or payload is stored in these digests or
forwarded to providers. See [NyxBot service execution](NYXBOT_SERVICE_EXECUTION.md).

NyxBot model reporting reuses the journal-validated usage aggregation engine.
Meters persist trusted execution provenance in additive billed and free rollup
partitions; root identities and charging remain unchanged. Historical recovery
uses the metadata-only MongoDB view `usage_api_key_lineage` and bounded,
actor-bound credential, conversation, and audit evidence. The view projects no
credential material. Legacy free summaries without attribution remain explicit
uncovered residuals. All rollup writers must be upgraded to preserve provenance
for new usage. See [NyxBot model usage](BILLING_ANALYTICS.md#nyxbot-model-usage).

NyxBot phone/speech adapters extend the executable channel registry with typed
messaging, conversation and Custom LLM interfaces. Versioned capabilities derive
from that registry; persisted bindings separately compute live readiness.
`handlers/call_adapters.rs` handles HTTP DTOs and provider ingress, while
`services/call_channels` owns verification, guest admission, provider transport,
recovery and settlement. Calls reuse the specialist engine and existing tool
permissions. Instructions refresh between turns; FAQ reads use ordinary
credential-brokered tools. See [NyxBot service adapters](NYXBOT_SERVICE_ADAPTERS.md).

The metadata collections are `channel_adapter_bindings`,
`channel_adapter_accounts`, `channel_adapter_allocations`,
`channel_adapter_resource_claims`, `channel_adapter_sessions` and
`channel_adapter_events`. Credentials stay in the existing encrypted stores;
conversation text stays in normal assistant conversations/messages. Transactional
owner/binding/session fences order admission against disable and deletion.
Settlement reuses admitted billing meters and retains pending provider evidence
until cleanup completes. The default-off rollout requires all API replicas to
understand adapter-origin tool authority before activation.

Automation coordinator completion adds per-run provenance to existing turns,
events, confirmation cards, async operations and group followers. The scheduler
owns admission and final settlement; direct assignments use the metadata-only
`assistant_direct_handoffs` collection, indexed by owner/run and both conversation
roles, with absolute TTL at the run's retention boundary. Result enqueue and
receipt/follower retirement commit transactionally. Child lifecycle fences write
their own conversation, while cancellation retires the run and its descendants.
Personal erasure removes receipts by exact owner; conversation deletion removes
both parent and child roles after publishing any pending child failure. The
feature is default-off and requires fleet readiness only for new enrollment;
persisted work continues to drain after disabling it. See [NyxBot schedules](NYXBOT_SCHEDULES.md).

## Table of Contents

- [System Overview](#system-overview)
- [Component Architecture](#component-architecture)
- [Backend Layers](#backend-layers)
- [Frontend Architecture](#frontend-architecture)
- [Data Flow Diagrams](#data-flow-diagrams)
- [Database Schema](#database-schema)
- [Security Architecture](#security-architecture)
- [RBAC Model](#rbac-model)
- [Credential Broker](#credential-broker)
- [LLM Gateway](#llm-gateway)
- [Identity Propagation](#identity-propagation)
- [Delegated Access](#delegated-access)
- [Service Accounts](#service-accounts)
- [Transaction Approval](#transaction-approval)
- [Telegram New Channels](#telegram-new-channels)
- [Deployment Architecture](#deployment-architecture)

---

## System Overview

```
+---------------------------------------------------------------------+
|                          Client Layer                                 |
|                                                                      |
|  +------------------+    +------------------+    +-----------------+ |
|  | React 19 SPA     |    | OAuth Clients    |    | MCP Agents      | |
|  | (Browser)        |    | (Third-party)    |    | (rmcp SDK)      | |
|  +--------+---------+    +--------+---------+    +--------+--------+ |
|           |                       |                       |          |
+-----------+-----------------------+-----------------------+----------+
            |                       |                       |
            +--------> HTTPS <------+--------> HTTPS <------+
                        |
+---------------------------------------------------------------------+
|                         API Gateway Layer                             |
|                                                                      |
|  +---------------------------------------------------------------+  |
|  |                     Axum 0.8 (Rust)                            |  |
|  |                                                                |  |
|  |  +-----------+  +-------------+  +-----------+  +-----------+ |  |
|  |  | CORS      |  | Rate Limit  |  | Security  |  | Trace     | |  |
|  |  | Layer     |  | (Per-IP +   |  | Headers   |  | Layer     | |  |
|  |  |           |  |  Global)    |  | Middleware |  | (tower)   | |  |
|  |  +-----------+  +-------------+  +-----------+  +-----------+ |  |
|  |                                                                |  |
|  |  +-----------+  +-------------+  +-----------+  +-----------+ |  |
|  |  | Auth      |  | Body Size   |  | Cookie    |  | Error     | |  |
|  |  | Extractor |  | Limit (1MB) |  | Mgmt      |  | Handler   | |  |
|  |  +-----------+  +-------------+  +-----------+  +-----------+ |  |
|  +---------------------------------------------------------------+  |
|                                                                      |
+---------------------------------------------------------------------+
            |
+---------------------------------------------------------------------+
|                       Application Layer                              |
|                                                                      |
|  +-------------+  +-------------+  +-------------+  +------------+  |
|  | Auth        |  | OAuth/OIDC  |  | API Key     |  | Service    |  |
|  | Handlers    |  | Handlers    |  | Handlers    |  | Handlers   |  |
|  +------+------+  +------+------+  +------+------+  +-----+-----+  |
|         |                |                |               |          |
|  +------+------+  +------+------+  +------+------+  +-----+-----+  |
|  | auth_service|  | oauth_service|  | key_service |  | proxy_svc |  |
|  | token_svc   |  | mfa_service |  |             |  | audit_svc |  |
|  +------+------+  +------+------+  +------+------+  +-----+-----+  |
|         |                |                |               |          |
+---------------------------------------------------------------------+
            |
+---------------------------------------------------------------------+
|                       Infrastructure Layer                           |
|                                                                      |
|  +-----------------+  +------------------+  +---------------------+  |
|  | MongoDB Driver  |  | Crypto Module    |  | reqwest (HTTP)      |  |
|  | (mongodb-rs)    |  | (Argon2, RS256,  |  | (Proxy Client)      |  |
|  |                 |  |  AES-256-GCM)    |  |                     |  |
|  +---------+-------+  +------------------+  +---------------------+  |
|            |                                                         |
+---------------------------------------------------------------------+
             |
    +--------v---------+
    |  MongoDB 8.0     |
    |  (33 collections)|
    +------------------+
```

---

## Component Architecture

### CLI Tools

NyxID ships one CLI binary built from the Cargo workspace:

| Crate | Binary | Purpose |
|-------|--------|---------|
| `cli` | `nyxid` | User-facing CLI for managing services, API keys, catalog, nodes, approvals, SSH, MCP config, notifications, and more. Includes the `nyxid node` subcommand for on-premise credential node agent. Reads `$NYXID_ACCESS_TOKEN` for auth. |

The `nyxid` CLI communicates with the backend exclusively via the public REST API (`/api/v1/*`). It stores session tokens in a local file and supports both interactive login and API key authentication.

### Backend Components

The `nyxid-core` workspace crate owns the MongoDB models, shared redaction
types and HTTP error registry. The `nyxid` server crate owns handlers, services
and startup. It re-exports the core types at `crate::models` and
`crate::errors`. The database-backed MCP session store lives in the server
alongside its transaction and admission logic.

The Rust backend is organized into six distinct layers, each with clear responsibilities and dependencies flowing strictly downward.

#### 1. Entry Point (`main.rs`)

Responsibilities:
- Load environment variables via `dotenvy`
- Initialize structured logging with `tracing-subscriber`
- Validate configuration at startup (encryption key, required env vars)
- Create database connection pool
- Load RSA signing keys (auto-generate in dev mode)
- Create shared HTTP client (reqwest) for proxy connection reuse
- Build middleware stack (CORS, rate limiting, security headers, tracing)
- Bind TCP listener and start Axum server
- Spawn background task for per-IP rate limiter cleanup

#### 2. Middleware Layer (`mw/`)

| Module              | Responsibility                                        |
|---------------------|-------------------------------------------------------|
| `auth.rs`           | Extract `AuthUser` from Bearer token, session cookie, or API key header. Verify user/service account is active. Populate `acting_client_id` from delegated token `act.sub` claim. Service account tokens (`sa: true`) follow a dedicated verification path (active check + token revocation check). `reject_delegated_tokens` and `reject_service_account_tokens` middlewares enforce endpoint access control. Legacy access-token cookies are no longer accepted for browser auth. |
| `rate_limit.rs`     | Per-IP sliding window rate limiter with global token-bucket fallback. Background cleanup prevents memory growth. |
| `security_headers.rs` | Inject HSTS, CSP, X-Frame-Options, X-Content-Type-Options, Referrer-Policy, Permissions-Policy, X-XSS-Protection into every response. |

**Authentication Flow:**

```
Request arrives
    |
    v
1. Check Authorization: Bearer <token> header
   |-- Found? --> Verify JWT --> Extract user_id --> Check user is_active --> AuthUser
   |
2. Check nyx_session cookie
   |-- Found? --> Hash token --> Lookup session in DB --> Check not revoked/expired
   |             --> Check user is_active --> AuthUser
   |
3. Check x-api-key header
   |-- Found? --> Hash key --> Lookup api_key in DB --> Check is_active, not expired
   |             --> Load user --> Check user is_active --> AuthUser
   |
4. None found --> Reject with 401
```

Browser-based first-party auth is session-cookie-only. Mobile apps, OAuth clients, delegated access, and service accounts use bearer tokens rather than browser token cookies.

#### 3. Handler Layer (`handlers/`)

Handlers are thin HTTP boundary functions. They:
- Parse and validate request bodies/parameters
- Call service layer functions
- Format and return JSON responses
- Set cookies when needed (login, logout, refresh)
- Trigger audit log entries (non-blocking)

| Module        | Endpoints                                                       |
|---------------|-----------------------------------------------------------------|
| `auth.rs`     | register, login, logout, refresh, verify_email, forgot_password, reset_password |
| `users.rs`    | get_me, update_me                                               |
| `api_keys.rs` | list_keys, create_key, delete_key, rotate_key                   |
| `services.rs` | list_services, create_service, delete_service                   |
| `proxy.rs`    | proxy_request (UUID-based), proxy_request_by_slug (slug-based), list_proxy_services (discovery) |
| `managed_executions.rs` | Authenticated metadata reads for managed provider executions and personal wallet liabilities |
| `oauth.rs`    | authorize, token, userinfo                                      |
| `admin.rs`    | list_users, get_user, update_user, set_user_role, set_user_status, force_password_reset, delete_user, verify_user_email, list_user_sessions, revoke_user_sessions, list_audit_log, oauth client CRUD |
| `admin_roles.rs` | list_roles, create_role, get_role, update_role, delete_role, get_user_roles, assign_role, revoke_role |
| `admin_groups.rs` | list_groups, create_group, get_group, update_group, delete_group, get_members, add_member, remove_member, get_user_groups |
| `admin_service_accounts.rs` | create, list, get, update, delete service accounts, rotate_secret, revoke_tokens |
| `admin_helpers.rs` | require_admin, extract_ip, extract_user_agent (shared admin utilities) |
| `consent.rs`  | list_my_consents, revoke_my_consent                             |
| `health.rs`   | health_check                                                    |
| `mfa.rs`      | setup, verify_setup                                             |
| `providers.rs`| list, create, get, update, delete provider configs              |
| `user_tokens.rs` | list tokens, connect API key/OAuth, disconnect, refresh      |
| `service_requirements.rs` | list, add, remove service provider requirements      |
| `llm_gateway.rs` | llm_status, llm_proxy_request, gateway_request                  |
| `keys.rs`     | unified key CRUD: create (auto-provisions endpoint + key + service), list, get, delete |
| `catalog.rs`  | list catalog templates, get template by slug                    |
| `user_endpoints.rs` | list, update, delete user-managed target URLs              |
| `user_api_keys_external.rs` | list, update, delete user's external credentials |
| `user_services_handler.rs` | list, update, delete user's proxy routing config  |

#### 4. Service Layer (`services/`)

The service layer contains all business logic. Services receive database connections and domain objects -- they never interact with HTTP types.

Oracle pool lifecycle preserves the polymorphic `oracle_pools.user_id` owner.
`oracle_mutation_service` serializes Oracle writers through the existing pool
enrollment fence in MongoDB transactions; lifecycle versions reject stale
snapshots, and installation epochs invalidate credentials on ownership changes.
Transfer and deletion commit their hash-chained audit entries atomically.
Deletion retains a slug-reserving tombstone and a durable cleanup marker;
bounded background transactions remove credentials and login material and close
idle sessions while retaining task history under its existing TTL. This requires
transaction-capable MongoDB and a coordinated upgrade/drain of old replicas
before lifecycle operations are used. See [Oracle lifecycle](ORACLE_RELAY.md#pool-ownership-and-deletion-unreleased-1527-1542).

| Module              | Responsibility                                            |
|---------------------|-----------------------------------------------------------|
| `auth_service.rs`   | User registration (email uniqueness, password hashing), credential verification |
| `token_service.rs`  | Session creation, JWT token pair issuance, refresh token rotation with replay detection, MFA pending session management |
| `oauth_service.rs`  | OAuth client validation, redirect URI verification, scope validation, authorization code creation/exchange, PKCE S256 verification, ID token generation |
| `key_service.rs`    | API key creation (prefix + SHA-256 hash), listing, deletion (soft deactivation), rotation (atomic deactivate + recreate) |
| `proxy_service.rs`  | Downstream service resolution (by UUID and slug), credential decryption, request forwarding with credential injection (header/bearer/query/basic), header allowlist enforcement |
| `telnyx_platform_service.rs` | Shared HTTP/MCP runner for bounded text chat, validated provider usage, and dispatch authority tied to the funded request |
| `managed_execution_service.rs` | Durable admission, dispatch fencing, evidence persistence, settlement, cancellation, recovery, and execution visibility |
| `mfa_service.rs`    | TOTP secret generation with QR provisioning, code verification against encrypted secrets, recovery code management |
| `admin_user_service.rs` | Admin user CRUD (update profile, set role, set status), cascade user deletion across 8 collections, force password reset, manual email verification, session listing and bulk revocation |
| `role_service.rs`   | Role CRUD (slug uniqueness, system role protection), user role assignment/revocation, system role seeding at startup |
| `group_service.rs`  | Group CRUD (slug uniqueness), membership management (add/remove members via `group_ids` on User), user group queries |
| `consent_service.rs`| Consent creation, versioned replacement by user+client, user consent listing, transactional consent/refresh revocation |
| `incremental_consent_service.rs` | Add-only grant snapshots, exact-service ACL checks, revision/fingerprint conflict detection, and token issuance fencing against revocation |
| `service_account_service.rs` | Service account CRUD, client credentials authentication (SHA-256 secret verification, JWT issuance), secret rotation, bulk token revocation |
| `rbac_helpers.rs`   | Resolves effective RBAC for a user: direct roles + group-inherited roles, deduplication, permission aggregation |
| `audit_service.rs`  | Asynchronous audit log insertion (fire-and-forget via `tokio::spawn`), captures user, action, resource, IP, user-agent |
| `provider_service.rs` | Provider registry CRUD, slug uniqueness, encrypted OAuth credential storage |
| `user_token_service.rs` | User provider token lifecycle: API key storage, OAuth flow initiation/callback, token refresh with 5-min buffer, token retrieval with lazy refresh |
| `delegation_service.rs` | Resolves delegated provider credentials for proxy injection, batch provider queries (N+1 fix), required vs. optional enforcement |
| `identity_service.rs` | Builds identity propagation headers (CRLF-sanitized), generates short-lived RS256 identity assertion JWTs (60s TTL) |
| `llm_gateway_service.rs` | LLM gateway: provider slug resolution, model-to-provider routing, translator trait with Anthropic/Google AI/passthrough implementations |
| `token_exchange_service.rs` | RFC 8693 Token Exchange: client authentication, subject token validation, consent verification, delegation scope validation, delegated token issuance |
| `oauth_flow.rs`     | OAuth2 utilities: PKCE code verifier/challenge generation, token exchange with no-redirect HTTP client, token refresh |
| `unified_key_service.rs` | Orchestration: auto-provisions UserEndpoint + UserApiKey + UserService from catalog or custom input |
| `catalog_service.rs` | Read-only service catalog from DownstreamService collection for user-facing template selection |
| `user_endpoint_service.rs` | CRUD for user-managed target URLs (UserEndpoint collection) |
| `user_api_key_service.rs` | CRUD for user's external credentials (UserApiKey collection) |
| `user_service_service.rs` | CRUD for user's proxy routing config (UserService collection) |

#### 5. Crypto Layer (`crypto/`)

Pure cryptographic operations with no database or HTTP dependencies.

| Module        | Algorithms                                                  |
|---------------|-------------------------------------------------------------|
| `password.rs` | Argon2id (m=64MiB, t=3, p=4) via the `argon2` crate. OWASP-recommended parameters. Random salt per hash. |
| `jwt.rs`      | RS256 signing/verification via `jsonwebtoken`. 4096-bit RSA key pair. Auto-generation in dev mode with 0600 permissions. Access tokens, refresh tokens, and OIDC ID tokens. |
| `aes.rs`      | AES-256-GCM via `aes-gcm`. Random 96-bit nonce per encryption. Output format: `nonce(12) || ciphertext || tag(16)`. |
| `token.rs`    | Cryptographically random token generation. SHA-256 hashing for storage (plaintext never persisted). |

#### 6. Model Layer (`models/`)

MongoDB document definitions for each collection. Each module defines:
- `Document` struct with serialization/deserialization support
- Validation logic
- Index configuration for query optimization

Sensitive fields (password_hash, tokens) are annotated with `#[serde(skip_serializing)]` to prevent accidental serialization.

### Shared Application State

```rust
pub struct AppState {
    pub db: MongoClient,           // MongoDB connection pool
    pub config: AppConfig,         // Immutable configuration
    pub jwt_keys: JwtKeys,         // RSA key pair for JWT operations
    pub http_client: reqwest::Client, // Shared HTTP client for proxy
}
```

`AppState` is cloned (cheaply, via `Arc` internally) into each handler via Axum's `State` extractor.

---

## Frontend Architecture

```
frontend/src/
|
|-- main.tsx              Application entry point (React root + providers)
|-- router.tsx            TanStack Router configuration
|-- app.css               Global styles (Tailwind v4)
|
|-- lib/
|   |-- api-client.ts     Centralized fetch wrapper with auth token injection
|   `-- utils.ts          Utility functions (cn, classnames)
|
|-- stores/
|   `-- auth-store.ts     Zustand store for auth state (user, tokens, login/logout)
|
|-- types/
|   |-- api.ts            TypeScript types matching backend JSON schemas
|   `-- admin.ts          Admin-specific types (user list, sessions, actions)
|
|-- schemas/
|   |-- auth.ts           Zod schemas for login/register forms
|   |-- api-keys.ts       Zod schemas for API key forms
|   |-- services.ts       Zod schemas for service forms
|   `-- admin.ts          Zod schemas for admin user management forms
|
|-- hooks/
|   |-- use-auth.ts       React Query hooks for auth operations
|   |-- use-api-keys.ts   React Query hooks for API key CRUD
|   |-- use-services.ts   React Query hooks for service operations
|   `-- use-admin.ts      React Query hooks for admin user management
|
|-- components/
|   |-- ui/               16 shadcn/ui primitives (Button, Card, Dialog, etc.)
|   |-- auth/             Login form, register form, social login buttons,
|   |                     MFA setup dialog, MFA verify form
|   |-- dashboard/        Sidebar, header, API key table, API key create dialog,
|   |                     service card, connection grid
|   `-- layout/           Auth layout, dashboard layout
|
`-- pages/                Route page components
    |-- login.tsx
    |-- register.tsx
    |-- dashboard.tsx
    |-- keys.tsx              AI Services page (2 tabs: External Services, NyxID API Keys)
    |-- key-detail.tsx        Unified key detail (endpoint, key, service, routing)
    |-- ai-setup.tsx          AI setup quick prompts page
    |-- services.tsx          Admin-only service management
    |-- settings.tsx
    |-- admin-users.tsx       Admin user list (search, pagination, status badges)
    `-- admin-user-detail.tsx Admin user detail (edit, actions, sessions)
```

### Key Frontend Patterns

- **Server State:** TanStack Query manages all API data (caching, refetching, mutations)
- **Client State:** Zustand manages auth state that must persist across navigation
- **Form Handling:** React Hook Form with Zod resolvers for type-safe validation
- **Routing:** TanStack Router with file-based route definitions
- **Styling:** Tailwind CSS v4 with shadcn/ui component library (Radix primitives)

### SDK Packages (Top-Level)

```
sdk/oauth-core/   npm package @nyxids/oauth-core
sdk/oauth-react/  npm package @nyxids/oauth-react
```

- `oauth-core`: protocol and PKCE logic, callback exchange, token/session helpers.
- `oauth-react`: React provider/context/hooks built on top of `@nyxids/oauth-core`.
- [`crates/nyxid-client`](RUST_CLIENT.md): sign-in and caller checks for Rust servers that connect to NyxID. It has its own Cargo workspace and lock file.

---

## Data Flow Diagrams

### User Registration

```
Client                     Backend                           Database
  |                          |                                  |
  |  POST /auth/register     |                                  |
  |  {email, password}       |                                  |
  |------------------------->|                                  |
  |                          |  Validate email format           |
  |                          |  Validate password length        |
  |                          |                                  |
  |                          |  Find in users collection        |
  |                          |  WHERE email = ?                 |
  |                          |--------------------------------->|
  |                          |  (check uniqueness)              |
  |                          |<---------------------------------|
  |                          |                                  |
  |                          |  Argon2id hash(password)         |
  |                          |                                  |
  |                          |  InsertOne in users collection   |
  |                          |  {id, email, password_hash, ...} |
  |                          |--------------------------------->|
  |                          |<---------------------------------|
  |                          |                                  |
  |                          |  Async: InsertOne audit_log      |
  |                          |  {action=register}               |
  |                          |                       - - - - - >|
  |                          |                                  |
  |  200 {user_id, message}  |                                  |
  |<-------------------------|                                  |
```

### User Login (with MFA)

```
Client                     Backend                           Database
  |                          |                                  |
  |  POST /auth/login        |                                  |
  |  {email, password}       |                                  |
  |------------------------->|                                  |
  |                          |  Find in users collection        |
  |                          |  WHERE email = ?                 |
  |                          |--------------------------------->|
  |                          |<---------------------------------|
  |                          |                                  |
  |                          |  Argon2id verify(password, hash) |
  |                          |                                  |
  |                          |  Check user.mfa_enabled          |
  |                          |  mfa_enabled = true, no mfa_code |
  |                          |                                  |
  |                          |  Generate temp_token             |
  |                          |  Hash temp_token                 |
  |                          |  InsertOne in sessions           |
  |                          |  {mfa_pending}                   |
  |                          |--------------------------------->|
  |                          |<---------------------------------|
  |                          |                                  |
  |  403 {mfa_required,      |                                  |
  |   session_token}         |                                  |
  |<-------------------------|                                  |
  |                          |                                  |
  |  POST /auth/login        |                                  |
  |  {email, password,       |                                  |
  |   mfa_code: "123456"}    |                                  |
  |------------------------->|                                  |
  |                          |  Re-verify password              |
  |                          |  Decrypt MFA secret (AES-256)    |
  |                          |  Verify TOTP code                |
  |                          |                                  |
  |                          |  Create session                  |
  |                          |  Generate access JWT (RS256)     |
  |                          |  Generate refresh JWT (RS256)    |
  |                          |  Store refresh token hash        |
  |                          |--------------------------------->|
  |                          |<---------------------------------|
  |                          |                                  |
  |  200 {user_id,           |                                  |
  |   access_token,          |                                  |
  |   expires_in}            |                                  |
  |  Set-Cookie: nyx_session |                                  |
  |  Set-Cookie: nyx_access  |                                  |
  |  Set-Cookie: nyx_refresh |                                  |
  |<-------------------------|                                  |
```

### Token Refresh with Rotation

```
Client                     Backend                           Database
  |                          |                                  |
  |  POST /auth/refresh      |                                  |
  |  Cookie: nyx_refresh=JWT |                                  |
  |------------------------->|                                  |
  |                          |  Decode refresh JWT              |
  |                          |  Extract JTI                     |
  |                          |                                  |
  |                          |  Find in refresh_tokens          |
  |                          |  WHERE jti = ?                   |
  |                          |--------------------------------->|
  |                          |<---------------------------------|
  |                          |                                  |
  |                          |  Check: not revoked, not expired |
  |                          |                                  |
  |                          |  Mark old token as revoked       |
  |                          |  UpdateOne refresh_tokens        |
  |                          |  SET revoked=true,               |
  |                          |      replaced_by=new_id          |
  |                          |--------------------------------->|
  |                          |                                  |
  |                          |  Generate new access JWT         |
  |                          |  Generate new refresh JWT        |
  |                          |  InsertOne new refresh_token     |
  |                          |--------------------------------->|
  |                          |<---------------------------------|
  |                          |                                  |
  |  200 {access_token,      |                                  |
  |   expires_in}            |                                  |
  |  Set-Cookie: nyx_access  |                                  |
  |  Set-Cookie: nyx_refresh |                                  |
  |<-------------------------|                                  |
```

### OAuth Authorization Code Flow (PKCE)

```
Client App          User Browser         NyxID Backend        Database
    |                    |                     |                  |
    |  Redirect to       |                     |                  |
    |  /oauth/authorize  |                     |                  |
    |------------------->|                     |                  |
    |                    |  GET /oauth/authorize|                  |
    |                    |  ?response_type=code |                  |
    |                    |  &client_id=...      |                  |
    |                    |  &redirect_uri=...   |                  |
    |                    |  &code_challenge=... |                  |
    |                    |  &code_challenge_method=S256            |
    |                    |  &scope=openid       |                  |
    |                    |  &state=xyz          |                  |
    |                    |-------------------->|                  |
    |                    |                     |  Validate client |
    |                    |                     |  Validate URI    |
    |                    |                     |  Validate scopes |
    |                    |                     |  Generate code   |
    |                    |                     |  Hash + store    |
    |                    |                     |----------------->|
    |                    |                     |<-----------------|
    |                    |                     |                  |
    |                    |  200 {redirect_url}  |                  |
    |                    |  (with ?code=...     |                  |
    |                    |   &state=xyz)        |                  |
    |                    |<--------------------|                  |
    |                    |                     |                  |
    |  Callback with     |                     |                  |
    |  ?code=...&state=  |                     |                  |
    |<-------------------|                     |                  |
    |                    |                     |                  |
    |  POST /oauth/token                       |                  |
    |  {grant_type:authorization_code,         |                  |
    |   code, client_id, redirect_uri,         |                  |
    |   code_verifier}                         |                  |
    |----------------------------------------->|                  |
    |                                          |  Lookup code     |
    |                                          |  Verify PKCE:    |
    |                                          |  SHA256(verifier) |
    |                                          |  == challenge?   |
    |                                          |  Mark code used  |
    |                                          |  Generate tokens |
    |                                          |----------------->|
    |                                          |<-----------------|
    |                                          |                  |
    |  200 {access_token,                      |                  |
    |   refresh_token,                         |                  |
    |   id_token,                              |                  |
    |   token_type: Bearer}                    |                  |
    |<-----------------------------------------|                  |
```

### Proxy Request Flow

Two proxy URL formats are supported:
- **UUID-based:** `ANY /api/v1/proxy/{service_id}/{*path}` -- uses the service UUID directly
- **Slug-based:** `ANY /api/v1/proxy/s/{slug}/{*path}` -- resolves the slug to a service UUID via `proxy_service::resolve_service_by_slug()`, then delegates to the same shared `execute_proxy()` pipeline

Both routes share a single `execute_proxy()` function that handles the full proxy pipeline (credential resolution, identity propagation, delegation token injection, request forwarding). The proxy first attempts resolution via the new `UserService` path (checking `user_services` collection by slug + user_id), then falls back to the legacy `DownstreamService` + `UserProviderToken` path for backward compatibility with unmigrated users.

```
Client                     NyxID Backend                     Downstream
  |                          |                                Service
  |  ANY /api/v1/proxy/      |                                  |
  |  {service_id}/path       |                                  |
  |  -- or --                |                                  |
  |  ANY /api/v1/proxy/      |                                  |
  |  s/{slug}/path           |                                  |
  |------------------------->|                                  |
  |                          |  Authenticate user (AuthUser)    |
  |                          |                                  |
  |                          |  (If slug: resolve slug ->       |
  |                          |   service_id via DB lookup)      |
  |                          |                                  |
  |                          |  Lookup downstream_service       |
  |                          |  Check: is_active = true         |
  |                          |                                  |
  |                          |  Lookup user_service_connection  |
  |                          |  (per-user override?)            |
  |                          |                                  |
  |                          |  AES-256-GCM decrypt credential  |
  |                          |                                  |
  |                          |  Identity propagation:           |
  |                          |  - If mode=headers/both:         |
  |                          |    add X-NyxID-User-* headers    |
  |                          |  - If mode=jwt/both:             |
  |                          |    sign RS256 identity assertion |
  |                          |    add X-NyxID-Identity-Token    |
  |                          |                                  |
  |                          |  Credential delegation:          |
  |                          |  - Load service requirements     |
  |                          |  - Resolve user provider tokens  |
  |                          |  - Decrypt + inject each token   |
  |                          |                                  |
  |                          |  Build outbound request:         |
  |                          |  - URL: base_url + /path + ?query|
  |                          |  - Copy allowed headers only     |
  |                          |  - Inject service credential     |
  |                          |  - Inject identity headers       |
  |                          |  - Inject delegated credentials  |
  |                          |  - Forward body (up to 10MB)     |
  |                          |                                  |
  |                          |  reqwest::Client::request(...)   |
  |                          |--------------------------------->|
  |                          |<---------------------------------|
  |                          |                                  |
  |                          |  Convert response:               |
  |                          |  - Map status code               |
  |                          |  - Forward allowlisted headers   |
  |                          |  - Forward body                  |
  |                          |                                  |
  |  <downstream response>   |                                  |
  |<-------------------------|                                  |
```

---

## Database Schema

### Entity Relationship Overview

```
+---------------+        +-------------------+
|    users      |<-------| sessions          |
|               |<-------| api_keys          |
|               |<-------| mfa_factors       |
|               |<-------| audit_log         |
|               |<-------| user_service_conn |-------+
|               |<-------| notification_channels     |
+-------+-------+        +-------------------+       |
        |                                             |
        |    +-------------------+                    |
        +--->| oauth_clients     |                    |
        |    +-------------------+                    |
        |            |                                |
        |    +-------v-----------+                    |
        +--->| authorization_codes|                   |
        |    +-------------------+                    |
        |                                             |
        |    +-------------------+                    |
        +--->| refresh_tokens    |                    |
        |    +-------------------+                    |
        |                                             |
        |    +-------------------+                    |
        +--->| downstream_services|<------------------+
        |    +-------------------+
        |            |
        |            +-------->| service_endpoints          |
        |            +-------->| service_provider_requirements |
        |            +-------->| service_approval_configs   |
        |
        |    +-------------------+
        +--->| provider_configs  |
        |    +-------------------+
        |            |
        |    +-------v-------------------+
        +--->| user_provider_tokens      |
        |    | user_provider_credentials |
        |    +---------------------------+
        |
        |    +-------------------+
        +--->| roles             |<--+
        |    +-------------------+   |
        |    +-------------------+   |
        +--->| groups            |---+  (groups.role_ids -> roles)
        |    +-------------------+
        |
        +--->| consents          |
        +--->| oauth_states      |
        |
        |    +-------------------+
        +--->| service_accounts  |
        |    | service_account_tokens    |
        |    +-------------------+
        |
        |    +-------------------+
        +--->| nodes             |
        |    | node_service_bindings     |
        |    | node_registration_tokens  |
        |    +-------------------+
        |
        +--->| approval_requests |
        +--->| approval_grants   |
        +--->| mcp_sessions      |
        |
        |    +-------------------+
        +--->| user_endpoints    |  (streamlined services)
        +--->| user_api_keys     |  (external credentials)
        +--->| user_services     |  (proxy routing config)
```

### Collection Details

#### managed_executions

Stores the durable lifecycle of an admitted platform provider request: the actor
and personal payer, service and API-key identifiers, request/configuration
digests, billing snapshot, exact reservation ceiling, three meter-row links,
validated token usage, provider request ID, state, bounded pending reason, and
BSON timestamps. It stores no prompts, completions, or credential material.
The billing request ID is unique; additional indexes bound recovery walks and
actor/payer status reads. Pending liabilities have no TTL that could release
funding without evidence.

The initial Telnyx runner supports a restricted fixed-model text-chat pilot.
Funding and the input/output/cache meter rows commit together through existing
allowance, grant, wallet, and ledger machinery. Dispatch atomically marks the
execution and all three meter rows as forwarded. The worker retains its
credential and concurrency lease after caller disconnection; validated usage is
persisted before idempotent settlement. Reconciliation releases expired work
that was never dispatched and settles persisted evidence, while unknown
dispatched outcomes retain their holds. Ordinary forwarding requires a managed
proof for these services and cannot bypass admission. See
[Telnyx platform billing](TELNYX_PLATFORM_BILLING.md) for the contract and rollout.

#### Aurinko email coordination

The `aurinko` channel adapter extends the existing registry and relay. Its backend descriptor supplies registration fields, setup instructions, and capabilities to the platform catalog. It supports anchored text replies; initiated sends, edits, and channel media are unavailable. The separate `api-aurinko` AI Service uses ordinary owner-scoped catalog credentials and MCP discovery.

| Collection | Persisted coordination state |
|---|---|
| `channel_email_subscriptions` | Bot/account/subscription binding and signing-secret verification fingerprint |
| `channel_email_batches` | Notification digest and rotating progress offset, with a 31-day TTL |
| `channel_email_receipts` | Stable inbound UUID-v4 and durable completion marker |
| `channel_email_sends` | Irreversible send-attempt barrier and optional provider reply ID |

These documents use person/org `user_id` ownership, UUID-string identifiers, and BSON dates. Message content stays transient under ADR-013. Existing shared Mongo coordination serializes lifecycle and ingress work; only Aurinko opts into these hooks. A partial index enforces one active Aurinko bot per account without constraining existing platforms. Bot/owner cleanup removes email metadata; receipts and send barriers otherwise survive ordinary message-log expiry. See [Aurinko integration](AURINKO_INTEGRATION.md).

#### users

The core user identity collection. Password hash is nullable to support social-only accounts.

| Field                     | Type                   | Constraints     | Description                     |
|---------------------------|------------------------|-----------------|---------------------------------|
| `_id`                     | ObjectId               | PK              | MongoDB document ID             |
| `id`                      | UUID (string)          | NOT NULL, UNIQUE| User identifier                 |
| `email`                   | string                 | NOT NULL, UNIQUE| Email address                   |
| `password_hash`           | string                 | NULLABLE        | Argon2id PHC string             |
| `display_name`            | string                 | NULLABLE        | Display name                    |
| `avatar_url`              | string                 | NULLABLE        | Avatar image URL                |
| `email_verified`          | boolean                | NOT NULL, DEFAULT false | Email verification status |
| `email_verification_token`| string                 | NULLABLE        | Pending verification token      |
| `password_reset_token`    | string                 | NULLABLE        | Password reset token            |
| `password_reset_expires_at`| ISO 8601 date       | NULLABLE        | Reset token expiration          |
| `is_active`               | boolean                | NOT NULL, DEFAULT true  | Account active status    |
| `is_admin`                | boolean                | NOT NULL, DEFAULT false | Admin privilege flag     |
| `role_ids`                | array                  | NOT NULL, DEFAULT []    | Directly-assigned role IDs |
| `group_ids`               | array                  | NOT NULL, DEFAULT []    | Group membership IDs     |
| `mfa_enabled`             | boolean                | NOT NULL, DEFAULT false | MFA enabled flag         |
| `social_provider`         | string                 | NULLABLE        | Social login provider (`"github"` or `"google"`) |
| `social_provider_id`      | string                 | NULLABLE        | Provider-specific user ID       |
| `created_at`              | ISO 8601 date          | NOT NULL        | Account creation time           |
| `updated_at`              | ISO 8601 date          | NOT NULL        | Last profile update             |
| `last_login_at`           | ISO 8601 date          | NULLABLE        | Last successful login           |

**Indexes:** `email` (unique), `email_verification_token`, `password_reset_token`

#### sessions

Server-side session records. Token is stored as SHA-256 hash.

| Field           | Type          | Constraints     | Description                     |
|-----------------|---------------|-----------------|---------------------------------|
| `_id`           | ObjectId      | PK              | MongoDB document ID             |
| `id`            | UUID (string) | NOT NULL, UNIQUE| Session identifier              |
| `user_id`       | UUID (string) | NOT NULL        | Owner (-> users.id)             |
| `token_hash`    | string        | NOT NULL        | SHA-256 of session token        |
| `ip_address`    | string        | NULLABLE        | Client IP at creation           |
| `user_agent`    | string        | NULLABLE        | Client user-agent at creation   |
| `expires_at`    | ISO 8601 date | NOT NULL        | Session expiration              |
| `revoked`       | boolean       | NOT NULL, DEFAULT false | Revocation flag          |
| `created_at`    | ISO 8601 date | NOT NULL        | Session creation time           |
| `last_active_at`| ISO 8601 date | NOT NULL        | Last activity timestamp         |

**Indexes:** `token_hash`, `user_id`

#### oauth_clients

Registered OAuth/OIDC clients.

| Field               | Type          | Constraints     | Description                     |
|---------------------|---------------|-----------------|---------------------------------|
| `_id`               | ObjectId      | PK              | MongoDB document ID             |
| `id`                | UUID (string) | NOT NULL, UNIQUE| Client identifier               |
| `client_name`       | string        | NOT NULL        | Human-readable name             |
| `client_secret_hash`| string        | NOT NULL        | Hashed client secret            |
| `redirect_uris`     | array         | NOT NULL        | Array of allowed redirect URIs  |
| `allowed_scopes`    | string        | NOT NULL        | Space-separated allowed scopes  |
| `grant_types`       | string        | NOT NULL        | Allowed grant types             |
| `client_type`       | string        | NOT NULL, DEFAULT 'confidential' | confidential or public |
| `is_active`         | boolean       | NOT NULL, DEFAULT true | Active status             |
| `created_by`        | UUID (string) | NULLABLE        | Admin who created this client   |
| `created_at`        | ISO 8601 date | NOT NULL        | Creation timestamp              |
| `updated_at`        | ISO 8601 date | NOT NULL        | Last update timestamp           |

#### authorization_codes

Short-lived OIDC authorization codes (typically 60-second TTL).

| Field                  | Type          | Constraints     | Description                     |
|------------------------|---------------|-----------------|---------------------------------|
| `_id`                  | ObjectId      | PK              | MongoDB document ID             |
| `id`                   | UUID (string) | NOT NULL, UNIQUE| Code record identifier          |
| `code_hash`            | string        | NOT NULL        | SHA-256 of the authorization code|
| `client_id`            | UUID (string) | NOT NULL        | Client (-> oauth_clients.id)    |
| `user_id`              | UUID (string) | NOT NULL        | Authorizing user (-> users.id)  |
| `redirect_uri`         | string        | NOT NULL        | Redirect URI used in request    |
| `scope`                | string        | NOT NULL        | Granted scopes                  |
| `code_challenge`       | string        | NULLABLE        | PKCE code challenge             |
| `code_challenge_method`| string        | NULLABLE        | PKCE method (S256)              |
| `nonce`                | string        | NULLABLE        | OIDC nonce for ID token         |
| `incremental_consent`  | object        | NULLABLE        | Approved grant snapshot and versions for live validation at exchange; absent on ordinary codes |
| `expires_at`           | ISO 8601 date | NOT NULL        | Code expiration                 |
| `used`                 | boolean       | NOT NULL, DEFAULT false | Prevents code reuse      |
| `created_at`           | ISO 8601 date | NOT NULL        | Code creation timestamp         |

**Indexes:** `code_hash`

#### refresh_tokens

Refresh tokens with rotation chain tracking. The `replaced_by` field links to the successor token, enabling replay detection.

| Field         | Type          | Constraints       | Description                   |
|---------------|---------------|-------------------|-------------------------------|
| `_id`         | ObjectId      | PK                | MongoDB document ID           |
| `id`          | UUID (string) | NOT NULL, UNIQUE  | Token record identifier       |
| `jti`         | string        | NOT NULL, UNIQUE  | JWT ID                        |
| `client_id`   | UUID (string) | NOT NULL          | Issuing client                |
| `user_id`     | UUID (string) | NOT NULL          | Token owner                   |
| `session_id`  | UUID (string) | NULLABLE          | Associated session            |
| `expires_at`  | ISO 8601 date | NOT NULL          | Token expiration              |
| `revoked`     | boolean       | NOT NULL, DEFAULT false | Revocation flag         |
| `replaced_by` | UUID (string) | NULLABLE          | Successor token (rotation)    |
| `created_at`  | ISO 8601 date | NOT NULL          | Token creation timestamp      |

**Indexes:** `jti`, `session_id`

#### api_keys

User-scoped API keys. The full key is never stored; only the SHA-256 hash and a display prefix.

| Field         | Type          | Constraints       | Description                   |
|---------------|---------------|-------------------|-------------------------------|
| `_id`         | ObjectId      | PK                | MongoDB document ID           |
| `id`          | UUID (string) | NOT NULL, UNIQUE  | Key record identifier         |
| `user_id`     | UUID (string) | NOT NULL          | Key owner                     |
| `name`        | string        | NOT NULL          | Human-readable label          |
| `key_prefix`  | string        | NOT NULL          | Display prefix (e.g. nyx_k_xxx)|
| `key_hash`    | string        | NOT NULL, UNIQUE  | SHA-256 of full key           |
| `scopes`      | string        | NOT NULL, DEFAULT 'read' | Space-separated scopes |
| `last_used_at`| ISO 8601 date | NULLABLE          | Last usage timestamp          |
| `expires_at`  | ISO 8601 date | NULLABLE          | Optional expiration           |
| `is_active`   | boolean       | NOT NULL, DEFAULT true | Active status             |
| `created_at`  | ISO 8601 date | NOT NULL          | Creation timestamp            |

**Indexes:** `user_id`, `key_hash`

#### downstream_services

Registered services that NyxID can proxy requests to. Credentials are encrypted at rest.

| Field                  | Type          | Constraints     | Description                   |
|------------------------|---------------|-----------------|-------------------------------|
| `_id`                  | ObjectId      | PK              | MongoDB document ID           |
| `id`                   | UUID (string) | NOT NULL, UNIQUE| Service identifier            |
| `name`                 | string        | NOT NULL        | Display name                  |
| `slug`                 | string        | NOT NULL, UNIQUE| URL-safe identifier           |
| `description`          | string        | NULLABLE        | Service description           |
| `base_url`             | string        | NOT NULL        | Downstream base URL           |
| `auth_method`          | string        | NOT NULL        | header/bearer/query/basic     |
| `auth_key_name`        | string        | NOT NULL        | Header name or query param    |
| `credential_encrypted` | binary        | NOT NULL        | AES-256-GCM encrypted credential|
| `service_category`     | string        | NOT NULL        | `connection`, `internal`, or `provider` |
| `requires_user_credential` | boolean   | NOT NULL        | Whether users must supply credentials |
| `provider_config_id`   | UUID (string) | NULLABLE, SPARSE| Link to auto-seeded provider (LLM gateway) |
| `is_active`            | boolean       | NOT NULL, DEFAULT true | Active status           |
| `created_by`           | UUID (string) | NOT NULL        | Admin who created it          |
| `created_at`           | ISO 8601 date | NOT NULL        | Creation timestamp            |
| `updated_at`           | ISO 8601 date | NOT NULL        | Last update                   |

**Indexes:** `slug` (unique), `provider_config_id` (sparse, unique)

#### user_service_connections

Per-user credential overrides for downstream services. When a user has a connection, their credential is used instead of the service-level default.

| Field                  | Type         | Constraints     | Description                   |
|------------------------|--------------|-----------------|-------------------------------|
| `_id`                  | ObjectId     | PK              | MongoDB document ID           |
| `id`                   | UUID (string)| NOT NULL, UNIQUE| Connection identifier         |
| `user_id`              | UUID (string)| NOT NULL        | User                          |
| `service_id`           | UUID (string)| NOT NULL        | Downstream service            |
| `credential_encrypted` | binary       | NULLABLE        | AES-encrypted user credential |
| `is_active`            | boolean      | NOT NULL, DEFAULT true | Active status           |
| `created_at`           | ISO 8601 date| NOT NULL        | Connection creation           |
| `updated_at`           | ISO 8601 date| NOT NULL        | Last update                   |

**Indexes:** `(user_id, service_id)` UNIQUE

#### mfa_factors

TOTP multi-factor authentication factors. Secrets and recovery codes are encrypted.

| Field              | Type         | Constraints     | Description                   |
|--------------------|--------------|-----------------|-------------------------------|
| `_id`              | ObjectId     | PK              | MongoDB document ID           |
| `id`               | UUID (string)| NOT NULL, UNIQUE| Factor identifier             |
| `user_id`          | UUID (string)| NOT NULL        | User                          |
| `factor_type`      | string       | NOT NULL        | Factor type (totp)            |
| `secret_encrypted` | binary       | NULLABLE        | AES-encrypted TOTP secret     |
| `recovery_codes`   | array        | NULLABLE        | Hashed recovery codes         |
| `is_verified`      | boolean      | NOT NULL, DEFAULT false | Verified after first use|
| `is_active`        | boolean      | NOT NULL, DEFAULT true  | Active status           |
| `created_at`       | ISO 8601 date| NOT NULL        | Factor creation               |
| `updated_at`       | ISO 8601 date| NOT NULL        | Last update                   |

**Indexes:** `user_id`

#### audit_log

Append-only audit trail for security events. References to deleted users are retained.

| Field           | Type          | Constraints     | Description                   |
|-----------------|---------------|-----------------|-------------------------------|
| `_id`           | ObjectId      | PK              | MongoDB document ID           |
| `id`            | UUID (string) | NOT NULL, UNIQUE| Log entry identifier          |
| `user_id`       | UUID (string) | NULLABLE        | Acting user (retained on delete)|
| `action`        | string        | NOT NULL        | Action performed              |
| `resource_type` | string        | NOT NULL        | Resource category             |
| `resource_id`   | string        | NULLABLE        | Specific resource identifier  |
| `metadata`      | object        | NULLABLE        | Additional context            |
| `ip_address`    | string        | NULLABLE        | Client IP address             |
| `user_agent`    | string        | NULLABLE        | Client user-agent string      |
| `created_at`    | ISO 8601 date | NOT NULL        | Event timestamp               |

**Indexes:** `user_id`, `action`, `created_at`

#### provider_configs

Admin-managed registry of external providers (e.g., OpenAI, Anthropic, Google AI). OAuth client credentials are encrypted at rest.

| Field                    | Type          | Constraints     | Description                     |
|--------------------------|---------------|-----------------|---------------------------------|
| `_id`                    | UUID (string) | PK              | Provider identifier             |
| `slug`                   | string        | NOT NULL, UNIQUE| URL-safe identifier             |
| `name`                   | string        | NOT NULL        | Display name                    |
| `description`            | string        | NULLABLE        | Provider description            |
| `provider_type`          | string        | NOT NULL        | `oauth2` or `api_key`           |
| `authorization_url`      | string        | NULLABLE        | OAuth2 authorization endpoint   |
| `token_url`              | string        | NULLABLE        | OAuth2 token endpoint           |
| `revocation_url`         | string        | NULLABLE        | OAuth2 revocation endpoint      |
| `default_scopes`         | array         | NULLABLE        | Default OAuth2 scopes           |
| `client_id_encrypted`    | binary        | NULLABLE        | AES-encrypted OAuth client ID   |
| `client_secret_encrypted`| binary        | NULLABLE        | AES-encrypted OAuth client secret|
| `supports_pkce`          | boolean       | NOT NULL, DEFAULT false | PKCE support flag       |
| `api_key_instructions`   | string        | NULLABLE        | Instructions for API key setup  |
| `api_key_url`            | string        | NULLABLE        | URL to create API keys          |
| `icon_url`               | string        | NULLABLE        | Provider icon URL               |
| `documentation_url`      | string        | NULLABLE        | Provider documentation URL      |
| `is_active`              | boolean       | NOT NULL, DEFAULT true | Active status            |
| `created_by`             | UUID (string) | NOT NULL        | Admin who created it            |
| `created_at`             | ISO 8601 date | NOT NULL        | Creation timestamp              |
| `updated_at`             | ISO 8601 date | NOT NULL        | Last update                     |

**Indexes:** `slug` (unique)

#### user_provider_tokens

Per-user encrypted tokens for external providers. Supports both API keys and OAuth2 tokens with refresh lifecycle.

| Field                    | Type          | Constraints     | Description                     |
|--------------------------|---------------|-----------------|---------------------------------|
| `_id`                    | UUID (string) | PK              | Token record identifier         |
| `user_id`                | UUID (string) | NOT NULL        | Token owner                     |
| `provider_config_id`     | UUID (string) | NOT NULL        | Provider (-> provider_configs)  |
| `token_type`             | string        | NOT NULL        | `oauth2` or `api_key`           |
| `access_token_encrypted` | binary        | NULLABLE        | AES-encrypted OAuth access token|
| `refresh_token_encrypted`| binary        | NULLABLE        | AES-encrypted OAuth refresh token|
| `token_scopes`           | string        | NULLABLE        | Granted OAuth scopes            |
| `expires_at`             | ISO 8601 date | NULLABLE        | Token expiration                |
| `api_key_encrypted`      | binary        | NULLABLE        | AES-encrypted API key           |
| `status`                 | string        | NOT NULL        | active/expired/revoked/refresh_failed |
| `last_refreshed_at`      | ISO 8601 date | NULLABLE        | Last refresh timestamp          |
| `last_used_at`           | ISO 8601 date | NULLABLE        | Last usage timestamp            |
| `error_message`          | string        | NULLABLE        | Last error during refresh       |
| `label`                  | string        | NULLABLE        | User-provided label             |
| `created_at`             | ISO 8601 date | NOT NULL        | Connection timestamp            |
| `updated_at`             | ISO 8601 date | NOT NULL        | Last update                     |

**Indexes:** `(user_id, provider_config_id)` (unique)

#### service_provider_requirements

Defines which providers a downstream service needs credentials from. The proxy resolves these during request forwarding.

| Field                | Type          | Constraints     | Description                     |
|----------------------|---------------|-----------------|---------------------------------|
| `_id`                | UUID (string) | PK              | Requirement identifier          |
| `service_id`         | UUID (string) | NOT NULL        | Service (-> downstream_services)|
| `provider_config_id` | UUID (string) | NOT NULL        | Provider (-> provider_configs)  |
| `required`           | boolean       | NOT NULL        | Fail if user has no token       |
| `scopes`             | array         | NULLABLE        | Specific scopes needed          |
| `injection_method`   | string        | NOT NULL        | bearer/header/query             |
| `injection_key`      | string        | NULLABLE        | Header/param name for injection |
| `created_at`         | ISO 8601 date | NOT NULL        | Creation timestamp              |
| `updated_at`         | ISO 8601 date | NOT NULL        | Last update                     |

**Indexes:** `(service_id, provider_config_id)` (unique)

#### oauth_states

Temporary OAuth state records for provider OAuth flows. Used for CSRF protection and PKCE code verifier storage. Expired states are cleaned up by TTL.

| Field                | Type          | Constraints     | Description                     |
|----------------------|---------------|-----------------|---------------------------------|
| `_id`                | UUID (string) | PK              | State identifier                |
| `user_id`            | UUID (string) | NOT NULL        | User who initiated the flow     |
| `provider_config_id` | UUID (string) | NOT NULL        | Target provider                 |
| `code_verifier`      | string        | NULLABLE        | PKCE code verifier              |
| `expires_at`         | ISO 8601 date | NOT NULL        | State expiration                |
| `created_at`         | ISO 8601 date | NOT NULL        | Creation timestamp              |

**Indexes:** `expires_at` (TTL)

#### roles

Role definitions for RBAC. Roles have permission string tags and can be scoped to a specific OAuth client. System roles (`admin`, `user`) are seeded at startup and cannot be deleted or renamed.

| Field         | Type          | Constraints       | Description                   |
|---------------|---------------|-------------------|-------------------------------|
| `_id`         | UUID (string) | PK                | Role identifier               |
| `name`        | string        | NOT NULL          | Human-readable name           |
| `slug`        | string        | NOT NULL, UNIQUE  | URL-safe identifier           |
| `description` | string        | NULLABLE          | Role description              |
| `permissions` | array         | NOT NULL          | Permission string tags        |
| `is_default`  | boolean       | NOT NULL          | Auto-assigned to new users    |
| `is_system`   | boolean       | NOT NULL          | Protected from deletion/rename|
| `client_id`   | UUID (string) | NULLABLE          | Scoped to an OAuth client     |
| `created_at`  | ISO 8601 date | NOT NULL          | Creation timestamp            |
| `updated_at`  | ISO 8601 date | NOT NULL          | Last update                   |

**Indexes:** `slug` (unique)

#### feature flag definitions and settings

`feature_flag_definitions` stores runtime-created flags alongside the built-in
registry in `services/feature_flag_service.rs`. Each row has a UUID string `_id`,
unique `flag_key`, required `description`, `default_enabled`, immutable
`created_by` user ID, and BSON `created_at`. Built-ins take precedence over a
runtime definition with the same key.

`feature_flag_overrides` and `feature_flag_metadata` include an optional
`definition_id`: missing or null identifies a built-in, while a runtime flag
uses its definition UUID. Unique indexes include this identity so settings do
not carry across a built-in/runtime key reuse. Startup creates the replacement
indexes before removing the legacy indexes. See the
[deployment notes](API.md#feature-flag-roles-and-management) before a mixed-version
upgrade or rollback.

The protected, non-default `feature-flag-operator` and `feature-flag-admin`
system roles grant `nyxid:feature_flags:own:write` and
`nyxid:feature_flags:admin`, respectively. Handlers resolve current direct and
group assignments on every request. Operator writes require the immutable
creator ID; editable owner metadata does not affect permission. Platform
admins retain full access and platform operators retain read access.

#### groups

Group definitions for RBAC. Groups inherit roles, and all group members receive those roles. Groups can form hierarchies via `parent_group_id`.

| Field             | Type          | Constraints       | Description                   |
|-------------------|---------------|-------------------|-------------------------------|
| `_id`             | UUID (string) | PK                | Group identifier              |
| `name`            | string        | NOT NULL          | Human-readable name           |
| `slug`            | string        | NOT NULL, UNIQUE  | URL-safe identifier           |
| `description`     | string        | NULLABLE          | Group description             |
| `role_ids`        | array         | NOT NULL          | Role IDs inherited by members |
| `parent_group_id` | UUID (string) | NULLABLE          | Parent group (for hierarchy)  |
| `created_at`      | ISO 8601 date | NOT NULL          | Creation timestamp            |
| `updated_at`      | ISO 8601 date | NOT NULL          | Last update                   |

**Indexes:** `slug` (unique)

Users reference groups via `group_ids` array on the User document. Members are queried with `{"group_ids": "<group_id>"}`.

#### consents

OAuth consent records tracking which scopes a user has granted to each client application.

| Field        | Type          | Constraints       | Description                   |
|--------------|---------------|-------------------|-------------------------------|
| `_id`        | UUID (string) | PK                | Consent identifier            |
| `user_id`    | UUID (string) | NOT NULL          | User who granted consent      |
| `client_id`  | UUID (string) | NOT NULL          | OAuth client                  |
| `scopes`     | string        | NOT NULL          | Space-separated granted scopes|
| `revision`   | string        | NULLABLE          | Opaque version for compare-and-swap consent updates; legacy rows default to null |
| `issuance_fence` | string    | NULLABLE          | Written after incremental token insertion to serialize against transactional revocation; excluded from the grant fingerprint |
| `allow_all_services` | boolean | DEFAULT false | Explicit unrestricted service authority |
| `allowed_service_ids` | array | NULLABLE        | Exact granted UserService UUIDs |
| `granted_at` | ISO 8601 date | NOT NULL          | Consent grant timestamp       |
| `expires_at` | ISO 8601 date | NULLABLE          | Optional consent expiration   |

**Indexes:** `(user_id, client_id)` (unique)

Incremental consent snapshots bind the current revision and a fingerprint of the legacy grant fields, plus the selected binding's grant version when applicable. Routine broker token rotation changes only the rotation version. Consent updates compare the grant fields before replacing the row. Token issuance performs live checks and a consent write after refresh insertion. For an existing binding, the final consent write, previous refresh revocation, and binding pointer update share one transaction; a failed check cannot leave the handle pointing to a revoked replacement. See the [OAuth contract](site/shared/concepts/oauth-oidc.md#adding-service-access-incrementally) for persistent-grant versus access-token resource semantics and deployment requirements.

#### service_accounts

Non-human (machine-to-machine) identities that authenticate via OAuth2 Client Credentials Grant. Managed by admins.

| Field                    | Type          | Constraints       | Description                         |
|--------------------------|---------------|-------------------|-------------------------------------|
| `_id`                    | UUID (string) | PK                | Service account identifier (= `sub` in JWT) |
| `name`                   | string        | NOT NULL          | Human-readable name                 |
| `description`            | string        | NULLABLE          | What this service account does      |
| `client_id`              | string        | NOT NULL, UNIQUE  | OAuth2 client ID (`sa_` + 24 hex)   |
| `client_secret_hash`     | string        | NOT NULL          | SHA-256 hash of client secret       |
| `secret_prefix`          | string        | NOT NULL          | First 8 chars of secret for UI display |
| `role_ids`               | array         | NOT NULL          | Directly assigned role IDs          |
| `allowed_scopes`         | string        | NOT NULL          | Space-separated allowed scopes      |
| `is_active`              | boolean       | NOT NULL          | Whether the account can authenticate |
| `rate_limit_override`    | number        | NULLABLE          | Optional per-account rate limit     |
| `created_by`             | UUID (string) | NOT NULL          | Admin who created this account      |
| `owner_user_id`          | UUID (string) | NULLABLE          | Resource owner for approval/notification policy (falls back to `created_by` for legacy records) |
| `created_at`             | ISO 8601 date | NOT NULL          | Creation timestamp                  |
| `updated_at`             | ISO 8601 date | NOT NULL          | Last update                         |
| `last_authenticated_at`  | ISO 8601 date | NULLABLE          | Last successful authentication      |

**Indexes:** `client_id` (unique), `is_active`, `created_by`

#### service_account_tokens

Tracks JWT access tokens issued to service accounts for revocation support. Token records are auto-deleted via TTL index after expiry.

| Field                | Type          | Constraints       | Description                         |
|----------------------|---------------|-------------------|-------------------------------------|
| `_id`                | UUID (string) | PK                | Token record identifier             |
| `jti`                | string        | NOT NULL, UNIQUE  | JWT ID for revocation lookups       |
| `service_account_id` | UUID (string) | NOT NULL          | Owning service account              |
| `scope`              | string        | NOT NULL          | Space-separated granted scopes      |
| `expires_at`         | ISO 8601 date | NOT NULL          | Token expiration (TTL index target) |
| `revoked`            | boolean       | NOT NULL          | Whether the token has been revoked  |
| `created_at`         | ISO 8601 date | NOT NULL          | Token issuance timestamp            |

**Indexes:** `jti` (unique), `service_account_id`, `expires_at` (TTL: auto-delete expired records)

#### approval_requests

Tracks approval requests created when delegated or service account access requires user approval.

| Field                | Type          | Constraints       | Description                                   |
|----------------------|---------------|-------------------|-----------------------------------------------|
| `_id`                | UUID (string) | PK                | Approval request identifier                   |
| `user_id`            | UUID (string) | NOT NULL          | User who must approve                         |
| `service_id`         | UUID (string) | NOT NULL          | Target downstream service                     |
| `service_name`       | string        | NOT NULL          | Human-readable service name (denormalized)    |
| `service_slug`       | string        | NOT NULL          | Service slug (denormalized)                   |
| `requester_type`     | string        | NOT NULL          | `user`, `service_account`, or `delegated`     |
| `requester_id`       | UUID (string) | NOT NULL          | ID of the requester                           |
| `requester_label`    | string        |                   | Human-readable requester name                 |
| `operation_summary`  | string        | NOT NULL          | e.g. `proxy:POST /v1/chat/completions`        |
| `status`             | string        | NOT NULL          | `pending`, `approved`, `rejected`, `expired`  |
| `idempotency_key`    | string        | NOT NULL, UNIQUE  | SHA-256 of (user_id, service_id, requester)   |
| `notification_channel`| string       |                   | Channel used (e.g. `telegram`)                |
| `telegram_message_id`| i64           |                   | Telegram message ID for editing               |
| `telegram_chat_id`   | i64           |                   | Telegram chat ID for verification             |
| `expires_at`         | ISO 8601 date | NOT NULL          | Auto-reject deadline                          |
| `decided_at`         | ISO 8601 date |                   | When the decision was made                    |
| `decision_channel`   | string        |                   | Channel of decision (`telegram`, `web`)       |
| `created_at`         | ISO 8601 date | NOT NULL          | Request creation timestamp                    |

**Indexes:** `(user_id, status)`, `idempotency_key` (unique), `created_at` (TTL: 90 days)

#### approval_grants

Cached approval decisions that allow subsequent requests without re-prompting.

| Field                | Type          | Constraints       | Description                                   |
|----------------------|---------------|-------------------|-----------------------------------------------|
| `_id`                | UUID (string) | PK                | Grant identifier                              |
| `user_id`            | UUID (string) | NOT NULL          | User who granted approval                     |
| `service_id`         | UUID (string) | NOT NULL          | Target downstream service                     |
| `service_name`       | string        | NOT NULL          | Human-readable service name (denormalized)    |
| `requester_type`     | string        | NOT NULL          | `user`, `service_account`, or `delegated`     |
| `requester_id`       | UUID (string) | NOT NULL          | ID of the requester                           |
| `requester_label`    | string        |                   | Human-readable requester name                 |
| `approval_request_id`| UUID (string) | NOT NULL          | The request that created this grant           |
| `granted_at`         | ISO 8601 date | NOT NULL          | When the grant was created                    |
| `expires_at`         | ISO 8601 date | NOT NULL          | Grant expiration (user-configurable)          |
| `revoked`            | boolean       | NOT NULL          | Whether explicitly revoked                    |

**Indexes:** `(user_id, service_id, requester_type, requester_id)`, `expires_at` (TTL: auto-delete), `(user_id, granted_at)`

#### notification_channels

Per-user notification preferences and connected messaging accounts.

| Field                         | Type          | Constraints       | Description                                   |
|-------------------------------|---------------|-------------------|-----------------------------------------------|
| `_id`                         | UUID (string) | PK                | Channel config identifier                     |
| `user_id`                     | UUID (string) | NOT NULL, UNIQUE  | Owner user ID (one config per user)           |
| `telegram_chat_id`            | i64           |                   | Linked Telegram chat ID                       |
| `telegram_username`           | string        |                   | Linked Telegram username                      |
| `telegram_enabled`            | boolean       | NOT NULL          | Whether Telegram notifications are active     |
| `telegram_link_code`          | string        |                   | One-time link code (expires in 5 minutes)     |
| `telegram_link_code_expires_at`| ISO 8601 date|                   | Link code expiry                              |
| `approval_timeout_secs`       | u32           | NOT NULL          | Timeout before auto-reject (default: 30)      |
| `grant_expiry_days`           | u32           | NOT NULL          | Grant duration in days (default: 30)          |
| `approval_required`           | boolean       | NOT NULL          | Whether approval is enabled for this user     |
| `created_at`                  | ISO 8601 date | NOT NULL          | Record creation timestamp                     |
| `updated_at`                  | ISO 8601 date | NOT NULL          | Last update timestamp                         |

**Indexes:** `user_id` (unique), `telegram_link_code` (sparse), `telegram_chat_id` (sparse)

#### service_approval_configs

Per-user, per-service approval overrides.

| Field          | Type          | Constraints       | Description                                  |
|----------------|---------------|-------------------|----------------------------------------------|
| `_id`          | UUID (string) | PK                | Config identifier                            |
| `user_id`      | UUID (string) | NOT NULL          | Owner user ID                                |
| `service_id`   | UUID (string) | NOT NULL          | Target service ID                            |
| `require_approval` | boolean   | NOT NULL          | Whether approval is required for this service |
| `created_at`   | ISO 8601 date | NOT NULL          | Record creation timestamp                    |
| `updated_at`   | ISO 8601 date | NOT NULL          | Last update timestamp                        |

**Indexes:** `(user_id, service_id)` (unique)

#### service_endpoints

Registered API endpoints per downstream service (exposed as MCP tools).

| Field          | Type          | Constraints       | Description                                  |
|----------------|---------------|-------------------|----------------------------------------------|
| `_id`          | UUID (string) | PK                | Endpoint identifier                          |
| `service_id`   | UUID (string) | NOT NULL          | Parent service ID                            |
| `name`         | string        | NOT NULL          | Endpoint name (used as MCP tool suffix)      |
| `method`       | string        | NOT NULL          | HTTP method (GET, POST, etc.)                |
| `path`         | string        | NOT NULL          | URL path template                            |
| `description`  | string        |                   | Human-readable description                   |
| `parameters`   | object        |                   | JSON Schema for input parameters             |
| `is_active`    | boolean       | NOT NULL          | Whether endpoint is active                   |
| `created_at`   | ISO 8601 date | NOT NULL          | Record creation timestamp                    |
| `updated_at`   | ISO 8601 date | NOT NULL          | Last update timestamp                        |

**Indexes:** `(service_id, name)` (unique, partial: is_active=true)

#### nodes

Registered credential nodes (per user).

| Field                | Type          | Constraints       | Description                                  |
|----------------------|---------------|-------------------|----------------------------------------------|
| `_id`                | UUID (string) | PK                | Node identifier                              |
| `user_id`            | UUID (string) | NOT NULL          | Owner user ID                                |
| `name`               | string        | NOT NULL          | Node name (lowercase alphanumeric + hyphens) |
| `status`             | string        | NOT NULL          | online / offline / draining                  |
| `auth_token_hash`    | string        | NOT NULL          | SHA-256 hash of auth token                   |
| `signing_secret_hash`| string        | NOT NULL          | SHA-256 hash of HMAC signing secret          |
| `metadata`           | object        |                   | Agent version, OS, architecture, IP          |
| `metrics`            | object        |                   | Embedded NodeMetrics (requests, errors, latency) |
| `last_heartbeat_at`  | ISO 8601 date |                   | Last heartbeat pong received                 |
| `is_active`          | boolean       | NOT NULL          | Soft-delete flag                             |
| `created_at`         | ISO 8601 date | NOT NULL          | Record creation timestamp                    |
| `updated_at`         | ISO 8601 date | NOT NULL          | Last update timestamp                        |

**Indexes:** `(user_id, name)` (unique, partial: is_active=true), `auth_token_hash` (unique)

#### node_service_bindings

Service-to-node routing bindings.

| Field          | Type          | Constraints       | Description                                  |
|----------------|---------------|-------------------|----------------------------------------------|
| `_id`          | UUID (string) | PK                | Binding identifier                           |
| `node_id`      | UUID (string) | NOT NULL          | Bound node ID                                |
| `user_id`      | UUID (string) | NOT NULL          | Owner user ID                                |
| `service_id`   | UUID (string) | NOT NULL          | Bound service ID                             |
| `priority`     | i32           | NOT NULL          | Routing priority (lower = higher priority)   |
| `is_active`    | boolean       | NOT NULL          | Soft-delete flag                             |
| `created_at`   | ISO 8601 date | NOT NULL          | Record creation timestamp                    |
| `updated_at`   | ISO 8601 date | NOT NULL          | Last update timestamp                        |

**Indexes:** `(node_id, service_id)` (unique, partial: is_active=true), `(user_id, service_id)` (for route resolution)

#### node_registration_tokens

One-time tokens for node agent registration (auto-expire via TTL index).

| Field          | Type          | Constraints       | Description                                  |
|----------------|---------------|-------------------|----------------------------------------------|
| `_id`          | UUID (string) | PK                | Token identifier                             |
| `user_id`      | UUID (string) | NOT NULL          | Owner user ID                                |
| `name`         | string        | NOT NULL          | Name for the node being registered           |
| `token_hash`   | string        | NOT NULL          | SHA-256 hash of registration token           |
| `used`         | boolean       | NOT NULL          | Whether token has been consumed              |
| `expires_at`   | ISO 8601 date | NOT NULL          | Token expiry (TTL-indexed for auto-delete)   |
| `created_at`   | ISO 8601 date | NOT NULL          | Record creation timestamp                    |

**Indexes:** `token_hash` (unique), `expires_at` (TTL: 0 seconds)

#### user_provider_credentials

Per-user encrypted provider credentials (user-provided OAuth app credentials).

| Field                   | Type          | Constraints       | Description                                  |
|-------------------------|---------------|-------------------|----------------------------------------------|
| `_id`                   | UUID (string) | PK                | Credential identifier                        |
| `user_id`               | UUID (string) | NOT NULL          | Owner user ID                                |
| `provider_config_id`    | UUID (string) | NOT NULL          | Provider configuration ID                    |
| `client_id_encrypted`   | binary        | NOT NULL          | AES-256-GCM encrypted client ID              |
| `client_secret_encrypted`| binary       | NOT NULL          | AES-256-GCM encrypted client secret          |
| `is_active`             | boolean       | NOT NULL          | Soft-delete flag                             |
| `created_at`            | ISO 8601 date | NOT NULL          | Record creation timestamp                    |
| `updated_at`            | ISO 8601 date | NOT NULL          | Last update timestamp                        |

**Indexes:** `(user_id, provider_config_id)` (unique, partial: is_active=true)

#### mcp_sessions

MCP protocol session state for active tool sessions.

| Field          | Type          | Constraints       | Description                                  |
|----------------|---------------|-------------------|----------------------------------------------|
| `_id`          | UUID (string) | PK                | Session identifier                           |
| `user_id`      | UUID (string) | NOT NULL          | Owner user ID                                |
| `activated_services` | array  |                   | List of activated service IDs                |
| `created_at`   | ISO 8601 date | NOT NULL          | Session creation timestamp                   |
| `updated_at`   | ISO 8601 date | NOT NULL          | Last activity timestamp                      |

**Indexes:** `user_id`

---

## RBAC Model

NyxID implements a role-based access control (RBAC) model with group inheritance, similar to Keycloak's realm/client role system.

### Core Concepts

- **Roles** contain permission string tags (e.g., `users:read`, `content:write`)
- **Groups** inherit roles: all group members automatically receive the group's roles
- **Users** can have roles assigned directly or inherited via group membership
- **System roles** (`admin`, `user`) are seeded at startup and protected from deletion

### Role Types

| Type         | Description                                          | Example       |
|--------------|------------------------------------------------------|---------------|
| Realm role   | `client_id` is null; applies globally                | `admin`, `user` |
| Client role  | `client_id` set; scoped to a specific OAuth client   | `editor` for app X |

### Claims Pipeline

When a token is issued (via login or OAuth), RBAC claims are resolved and injected:

```
User Document
  |
  |-- user.role_ids --> Direct roles
  |-- user.group_ids --> Groups --> group.role_ids --> Inherited roles
  |
  v
rbac_helpers::resolve_user_rbac()
  |
  |-- Deduplicate roles (direct + inherited)
  |-- Collect all permissions from all effective roles
  |-- Return { role_slugs, group_slugs, permissions }
  |
  v
token_service / oauth_service
  |
  |-- If "roles" scope requested:
  |     Add "roles": [...slugs], "permissions": [...perms] to JWT
  |-- If "groups" scope requested:
  |     Add "groups": [...slugs] to JWT
```

The `roles` and `groups` scopes control whether RBAC claims appear in access tokens, ID tokens, and the UserInfo response. The introspection endpoint also returns these claims when present on the token.

---

## Credential Broker

The credential broker enables NyxID to act as a centralized token vault for external service providers. The system has two credential paths: the new streamlined path (preferred) and the legacy path (kept for backward compatibility).

### Streamlined Path (New)

Users manage credentials through a unified API (`/api/v1/keys`) that auto-provisions three records:

```
User provides key              Catalog provides defaults
(or custom endpoint)           (DownstreamService)
     |                              |
     v                              v
+---------------------+    +-------------------+
| unified_key_service  |--->| catalog_service   |
| (orchestration)     |    | (read-only)       |
+----------+----------+    +-------------------+
           |
           +--> UserEndpoint   (target URL)
           +--> UserApiKey     (encrypted credential)
           +--> UserService    (proxy routing config + optional node_id)
```

### Legacy Path (Migration)

The original provider registry is retained for backward compatibility:

```
Admin creates                  Users connect
provider config                their credentials
     |                              |
     v                              v
+----------------+          +--------------------+
| provider_configs|<---------| user_provider_tokens|
| (OpenAI, etc.) |          | (encrypted keys/   |
|                |          |  OAuth tokens)     |
+-------+--------+          +---------+----------+
        |                             |
        v                             v
+-------------------+    +---------------------+
| service_provider_ |    | delegation_service  |
| requirements      |    | (resolve + inject)  |
| (per-service)     |    +---------------------+
+-------------------+
```

Proxy resolution checks the new `UserService` path first, then falls back to the legacy path for unmigrated users.

### Credential Delegation Flow

When a proxied request is made to a service with provider requirements:

1. **Load requirements** -- Query `service_provider_requirements` for the target service
2. **Batch fetch providers** -- Single query to `provider_configs` (N+1 prevention)
3. **Resolve user tokens** -- For each requirement, fetch the user's active token via `user_token_service::get_active_token()` (triggers lazy OAuth refresh)
4. **Required vs. optional** -- Required providers without tokens cause a 400 error; optional providers are silently skipped
5. **Inject credentials** -- Each resolved token is injected into the outbound request using the configured method (bearer/header/query)

### Token Refresh Lifecycle

OAuth2 tokens are refreshed lazily during proxy requests:

- **Buffer window:** 5 minutes before expiry
- **No-redirect client:** Token exchange uses a dedicated `reqwest::Client` with `redirect::Policy::none()` to prevent SSRF via redirect
- **Error truncation:** Error bodies from providers are truncated to 200 characters before storage
- **Status tracking:** Failed refreshes update status to `refresh_failed` with an error message
- **Memory protection:** Decrypted tokens use the `zeroize` crate for secure memory cleanup

### Supported Providers

NyxID supports two provider authentication models:

| Provider Type | Connection Method | Examples                          |
|---------------|-------------------|-----------------------------------|
| `api_key`     | User enters key   | OpenAI, Anthropic, Mistral, Cohere|
| `oauth2`      | OAuth2 flow       | Google AI (Vertex), Azure OpenAI  |

---

## LLM Gateway

The LLM Gateway extends NyxID's credential broker and proxy infrastructure to provide unified access to multiple LLM providers. Users connect their credentials once, and NyxID handles routing, credential injection, and format translation.

### Auto-Seeding

At startup, `provider_service::seed_default_llm_services()` idempotently creates a `DownstreamService` and `ServiceProviderRequirement` for each of the 6 supported LLM providers:

| Provider Slug | Service Slug | Base URL | Auth Method |
|---------------|-------------|----------|-------------|
| `openai` | `llm-openai` | `https://api.openai.com/v1` | Bearer |
| `openai-codex` | `llm-openai-codex` | `https://chatgpt.com/backend-api/codex` | Device OAuth bearer |
| `anthropic` | `llm-anthropic` | `https://api.anthropic.com/v1` | Header (`x-api-key`) |
| `google-ai` | `llm-google-ai` | `https://generativelanguage.googleapis.com/v1beta` | Header (`x-goog-api-key`) |
| `mistral` | `llm-mistral` | `https://api.mistral.ai/v1` | Bearer |
| `cohere` | `llm-cohere` | `https://api.cohere.com/v2` | Bearer |

Each auto-seeded service has `provider_config_id` set to link it back to its provider configuration. Seeding is idempotent: existing services are not duplicated on restart.

### Architecture

```
Client
  |
  |  POST /api/v1/llm/gateway/v1/chat/completions
  |  {"model": "claude-sonnet-4-5-20250929", ...}
  |
  v
+---------------------------------------------------------------+
| LLM Gateway Handler (llm_gateway.rs)                          |
|                                                                |
|  1. Extract "model" from request body                          |
|  2. resolve_provider_for_model() -> "anthropic"                |
|  3. resolve_provider_slug_with_fallback() -> check user token  |
|  4. resolve_llm_service_by_slug() -> DownstreamService         |
|  5. get_translator("anthropic") -> AnthropicTranslator         |
|  6. translate_request() -> Anthropic format                    |
|  7. proxy_service::forward_request() -> send to Anthropic      |
|  8. translate_response() -> OpenAI format                      |
+---------------------------------------------------------------+
  |
  v
Anthropic API (https://api.anthropic.com/v1/messages)
```

### Translation Layer

The gateway prepares the protocol request separately for each entry point.
The model-routed gateway preserves the original bytes for passthrough models.
The provider-specific proxy forwards native requests, forcing
`stream_options.include_usage` for streaming Chat Completions on OpenAI,
DeepSeek and xAI. An explicit `true` preserves the input bytes. Both entries
use the subscription transport for nonempty ChatGPT requests.

The original caller input remains available for preflight and approval.
Execution permissions use the prepared path, body and header policy. A scoped
provider path rewrite can change which stream options apply on the wire.
The handler retains authorization, billing, final dispatch checks and stream
cancellation. The protocol selects the response translator for model-routed
requests and preserves redirects.

The gateway uses a `LlmTranslator` trait to handle format differences between providers:

| Provider | Translator | Needs Translation | Gateway Base URL Override |
|----------|-----------|-------------------|--------------------------|
| OpenAI, Mistral, Cohere | `PassthroughTranslator` | No | No |
| ChatGPT subscription | `ChatgptTranslator` | Yes | Yes (`/backend-api/codex`) |
| Anthropic | `AnthropicTranslator` | Yes | No |
| Google AI | `GoogleAiTranslator` | No | Yes (`/v1beta/openai`) |

**ChatGPT subscription** sends Responses requests to `/responses` with
`instructions`, `store: false`, `stream: true` and an SSE accept header.
The server derives `ChatGPT-Account-Id` from the access token's
`https://api.openai.com/auth` claim when present. This routing hint grants
no authority. Personal turns use the selected connection's bearer and the
ordinary proxy refresh lease. When the token endpoint omits `expires_in`,
the access token's `exp` supplies the refresh deadline.

**Anthropic translation** converts between OpenAI and Anthropic formats:
- Request: extracts `system` messages, maps `stop` to `stop_sequences`, changes path `chat/completions` to `messages`, adds `anthropic-version` header
- Response: maps `content[].text` to `choices[].message.content`, maps `stop_reason` to `finish_reason`, converts usage fields, wraps in OpenAI envelope

### Model-to-Provider Routing

The gateway determines the target provider from the model name using prefix matching:

| Model Prefix | Provider |
|-------------|----------|
| `gpt-*`, `o1-*`, `o3-*`, `o4-*`, `chatgpt-*` | `openai` (falls back to `openai-codex`) |
| `claude-*` | `anthropic` |
| `gemini-*` | `google-ai` |
| `mistral-*`, `codestral-*`, `pixtral-*`, `ministral-*`, `open-mistral-*` | `mistral` |
| `command-*`, `embed-*`, `rerank-*` | `cohere` |

For OpenAI models, the gateway prefers the `openai` provider (API key) and falls back to `openai-codex` (OAuth token) if the user has not connected an OpenAI API key.

### New Files

| File | Description |
|------|-------------|
| `backend/src/services/llm_gateway_service.rs` | Gateway logic: slug resolution, model mapping, translator trait and implementations |
| `backend/src/handlers/llm_gateway.rs` | HTTP handlers for `/api/v1/llm/*` routes |
| `frontend/src/hooks/use-llm-gateway.ts` | TanStack Query hook for LLM status |
| `frontend/src/components/dashboard/llm-ready-badge.tsx` | "Ready to Use" badge with proxy URL popover |
| `frontend/src/components/dashboard/gateway-info-card.tsx` | Gateway info card on providers page |
| `frontend/src/components/shared/copyable-field.tsx` | Copyable text field component |

---

## Identity Propagation

Identity propagation allows downstream services to know which NyxID user is making the request, without the downstream service needing to integrate with NyxID's auth system.

### Propagation Modes

| Mode      | Headers Added                                | JWT Added | Use Case                          |
|-----------|----------------------------------------------|-----------|-----------------------------------|
| `none`    | --                                           | No        | Default. Service handles its own auth. |
| `headers` | `X-NyxID-User-Id`, `X-NyxID-User-Email`, `X-NyxID-User-Name` | No | Simple identity forwarding (trusted network). |
| `jwt`     | `X-NyxID-Identity-Token`                     | Yes       | Cryptographically verified identity. |
| `both`    | All of the above                             | Yes       | Headers for convenience, JWT for verification. |

Which identity claims are included is controlled per-service:
- `identity_include_user_id` -- includes `X-NyxID-User-Id`
- `identity_include_email` -- includes `X-NyxID-User-Email` and `email` in JWT
- `identity_include_name` -- includes `X-NyxID-User-Name` and `name` in JWT
- `identity_include_principal` -- catalog-only opt-in to [caller kind and agent identifiers](SECURITY.md#principal-claims), default false
- `identity_include_client` -- catalog-only opt-in to the OAuth app ID for a person, default false. It applies only when `identity_include_principal` is on.

### Identity Assertion JWT

When `identity_propagation_mode` is `jwt` or `both`, NyxID generates a short-lived RS256-signed JWT:

| Claim            | Type    | Description                                    |
|------------------|---------|------------------------------------------------|
| `sub`            | string  | User or service account subject |
| `principal_kind` | string | Optional `person`, `agent` or `service_account` |
| `client_id` | string | OAuth app ID for a `person` using the app's access token. Only the service's own destination receives it when both [catalog settings](SECURITY.md#principal-claims) are on. |
| `api_key_id`, `owner_sub`, `org_id`, `agent_id` | string | [Optional agent identifiers and bindings](SECURITY.md#principal-claims) |
| `iss`            | string  | NyxID JWT issuer                               |
| `aud`            | string  | Service's `identity_jwt_audience` or `base_url`|
| `exp`            | integer | Expiration (now + 60 seconds)                  |
| `iat`            | integer | Issued at                                      |
| `jti`            | string  | Unique token ID                                |
| `email`          | string  | User email (if `identity_include_email`)       |
| `name`           | string  | Display name (if `identity_include_name`)      |
| `nyx_service_id` | string  | Catalog service ID at its own destination, else the connection ID ([rule](SECURITY.md#identity-assertion-destination)) |

Downstream services verify the JWT using NyxID's JWKS endpoint (`/.well-known/jwks.json`).

### Security Considerations

- **CRLF injection prevention:** All identity header values pass through `sanitize_header_value()` which strips CR (`\r`), LF (`\n`), and NUL (`\0`) characters
- **Short token lifetime:** Identity JWTs expire in 60 seconds to minimize replay window
- **Per-service audience:** The `aud` claim is scoped to the target service, preventing token reuse across services

---

## Delegated Access

Delegated access allows downstream services to make NyxID API calls (LLM gateway, proxy) on behalf of authenticated users. This is essential for MCP-proxied services that need to call back to NyxID's LLM gateway.

### Two Paths to Delegated Access

| Path | When to Use | How It Works | Token TTL |
|------|-------------|--------------|-----------|
| **MCP Injection** | Downstream services called via NyxID's MCP proxy or REST proxy. Service does NOT need to be an OIDC client. | NyxID generates a delegation token and injects it as `X-NyxID-Delegation-Token` when proxying the request. | 5 minutes |
| **Token Exchange (RFC 8693)** | OIDC-linked services that need server-to-server calls outside of MCP context. | Service exchanges the user's access token for a delegation token via `POST /oauth/token`. | 5 minutes |

Both paths produce the same artifact: a standard NyxID JWT with `sub=user_id`, `act.sub=service_id`, `delegated=true`, and constrained scopes.

### Token Refresh for Long-Running Workflows

Delegation tokens can be refreshed via `POST /api/v1/delegation/refresh` before they expire. This is critical for agentic/long-running LLM workflows where a downstream service needs to make multiple API calls over an extended period.

- The refresh endpoint only accepts delegated tokens (rejects regular user tokens)
- Issues a new token with fresh 5-minute TTL, same `act.sub` and scope
- Validates the user is still active before issuing the new token
- Validates the user still has active consent for the acting client (consent-on-refresh); revoking consent immediately blocks future refreshes
- Audit-logged as `delegation_token_refreshed`

### Delegated Token Flow (Token Exchange)

```
Downstream Service                    NyxID                          LLM Provider
       |                               |                                |
       |  1. POST /oauth/token         |                                |
       |     grant_type=token_exchange  |                                |
       |     client_id + client_secret  |                                |
       |     subject_token=<user's AT>  |                                |
       |----------------------------->>|                                |
       |                               |  2. Validate client creds      |
       |                               |  3. Validate subject_token     |
       |                               |  4. Check consent              |
       |                               |  5. Issue delegated token      |
       |  <<----------------------------|                                |
       |  delegated_access_token        |                                |
       |                               |                                |
       |  6. POST /api/v1/llm/gateway/v1/chat/completions              |
       |     Authorization: Bearer <delegated_access_token>             |
       |----------------------------->>|                                |
       |                               |  7. Extract user from token    |
       |                               |  8. Resolve user's provider    |
       |                               |     credentials                |
       |                               |  9. Forward with credentials   |
       |                               |----------------------------->>|
       |                               |  <<----------------------------|
       |  <<----------------------------|                                |
       |  LLM response                 |                                |
```

### MCP Delegation Token Injection Flow

```
User (MCP Client)    NyxID                    Downstream Service      NyxID LLM Gateway
       |              |                              |                       |
       | tools/call   |                              |                       |
       |------------->|                              |                       |
       |              | Generate delegation token    |                       |
       |              | (sub=user, act=svc, 5m TTL)  |                       |
       |              |                              |                       |
       |              | Proxy tool call + headers:   |                       |
       |              |  X-NyxID-User-Id             |                       |
       |              |  X-NyxID-Identity-Token      |                       |
       |              |  X-NyxID-Delegation-Token    |                       |
       |              |----------------------------->|                       |
       |              |                              |                       |
       |              |                              | Call LLM gateway      |
       |              |                              | Bearer: <deleg_token> |
       |              |                              |---------------------->|
       |              |                              |                       |
       |              |                              | <--- LLM response ----|
       |              | <--- Tool result ------------|                       |
       | <-- Result --|                              |                       |
```

### Scope Enforcement

Delegated tokens are restricted to proxy and LLM gateway endpoints. All other endpoints reject delegated tokens via the `reject_delegated_tokens` middleware layer applied to the protected route group in `routes.rs`.

| Route Group                      | Delegated Token | Direct Token |
|----------------------------------|-----------------|--------------|
| `/api/v1/llm/*`                 | Allowed         | Allowed      |
| `/api/v1/proxy/{id}/{*path}`    | Allowed         | Allowed      |
| `/api/v1/proxy/s/{slug}/{*path}`| Allowed         | Allowed      |
| `/api/v1/proxy/services`        | Allowed         | Allowed      |
| `/api/v1/delegation/refresh`    | Allowed         | Blocked (403)|
| `/api/v1/auth/*`                | Blocked         | Allowed      |
| `/api/v1/users/*`               | Blocked         | Allowed      |
| `/api/v1/admin/*`               | Blocked         | Allowed      |
| `/api/v1/services/*`            | Blocked         | Allowed      |
| All other `/api/v1/*`           | Blocked         | Allowed      |

### Key Implementation Files

| File | Responsibility |
|------|---------------|
| `services/token_exchange_service.rs` | RFC 8693 token exchange: client auth, subject token validation, consent check, scope validation, explicit connected-service catalog authority attenuation, and delegated token issuance/refresh |
| `services/catalog_delegation_service.rs` | Online `jti`-anchored catalog grants, explicit `All`/restricted authority validation, live client/consent checks, and catalog-token revocation |
| `crypto/jwt.rs` | `generate_delegated_access_token()` -- creates JWTs with `act` and `delegated` claims; `ActorClaim` struct |
| `mw/auth.rs` | `AuthUser.acting_client_id` field; `require_direct_auth()` method; `reject_delegated_tokens` middleware |
| `handlers/oauth.rs` | Token exchange grant type handler in `token()` |
| `handlers/delegation.rs` | `POST /api/v1/delegation/refresh` -- delegation token refresh endpoint |
| `services/mcp_service.rs` | Delegation token injection during MCP tool execution |
| `handlers/proxy.rs` | Delegation token injection during REST proxy requests |
| `models/oauth_client.rs` | `delegation_scopes` field on `OauthClient` |
| `models/downstream_service.rs` | `inject_delegation_token` and `delegation_token_scope` fields |

---

## Service Accounts

Service accounts are non-human (machine-to-machine) identities that authenticate programmatically via OAuth2 Client Credentials Grant. They are stored in a dedicated `service_accounts` collection (separate from `users`) and managed by admins.

### Authentication Flow

```
Service Account                    NyxID
     |                               |
     | POST /oauth/token             |
     | grant_type=client_credentials |
     | client_id=sa_...              |
     | client_secret=sas_...         |
     |------------------------------>|
     |                               | Lookup by client_id
     |                               | Verify SHA-256(secret) matches hash
     |                               | Check is_active = true
     |                               | Validate requested scopes
     |                               | Issue JWT with sa: true claim
     |                               | Record token in service_account_tokens
     |                               |
     | <-- { access_token, ... } ----|
     |                               |
     | ANY /api/v1/proxy/...         |
     | Authorization: Bearer <token> |
     |------------------------------>|
     |                               | Verify JWT
     |                               | Check sa: true -> SA auth path
     |                               | Verify SA is_active
     |                               | Check token not revoked (by JTI)
     |                               | Build AuthUser (is_service_account=true)
     |                               |
     | <-- Proxied response ---------|
```

### JWT Claims

Service account JWTs differ from user JWTs:

| Claim        | User Token       | Service Account Token       |
|--------------|------------------|-----------------------------|
| `sub`        | User UUID        | Service account UUID        |
| `sa`         | absent           | `true`                      |
| `sid`        | Session ID       | absent (no sessions)        |
| `roles`      | Role slugs       | absent (checked at request time) |
| `groups`     | Group slugs      | absent (no group membership)|
| `act`        | Present if delegated | absent (acts on own behalf) |
| `token_type` | `"access"`       | `"access"`                  |

### Endpoint Access Control

The `reject_service_account_tokens` middleware restricts which endpoints service accounts can access:

| Route Group                      | Service Account | Direct User Token |
|----------------------------------|-----------------|-------------------|
| `/api/v1/proxy/{id}/{*path}`    | Allowed         | Allowed           |
| `/api/v1/proxy/s/{slug}/{*path}`| Allowed         | Allowed           |
| `/api/v1/proxy/services`        | Allowed         | Allowed           |
| `/api/v1/llm/*`                 | Allowed         | Allowed           |
| `/api/v1/connections/*`         | Allowed         | Allowed           |
| `/api/v1/providers/*`           | Allowed         | Allowed           |
| `/api/v1/delegation/*`          | Allowed         | Allowed           |
| `/api/v1/auth/*`                | Blocked (403)   | Allowed           |
| `/api/v1/users/*`               | Blocked (403)   | Allowed           |
| `/api/v1/sessions/*`            | Blocked (403)   | Allowed           |
| `/api/v1/api-keys/*`            | Blocked (403)   | Allowed           |
| `/api/v1/admin/*`               | Blocked (403)   | Allowed           |
| `/api/v1/services/*`            | Blocked (403)   | Allowed           |
| `/api/v1/mcp/*`                 | Blocked (403)   | Allowed           |

### Key Implementation Files

| File | Responsibility |
|------|---------------|
| `models/service_account.rs` | `ServiceAccount` document model, `COLLECTION_NAME` constant |
| `models/service_account_token.rs` | `ServiceAccountToken` document model for revocation tracking |
| `services/service_account_service.rs` | CRUD, client credentials authentication, secret rotation, token revocation |
| `handlers/admin_service_accounts.rs` | Admin API handlers for service account management |
| `handlers/oauth.rs` | `client_credentials` grant type handling in `token()` |
| `crypto/jwt.rs` | `generate_service_account_token()`, `sa` claim on `Claims` struct |
| `mw/auth.rs` | `is_service_account` field on `AuthUser`, SA verification branch, `reject_service_account_tokens` middleware |
| `config.rs` | `sa_token_ttl_secs` configuration (default: 3600s) |

---

## Security Architecture

### Defense in Depth

NyxID applies multiple layers of security controls:

```
Layer 1: Network
  |-- TLS termination (reverse proxy)
  |-- CORS restricted to single origin
  |-- Rate limiting (per-IP + global)
  |
Layer 2: Transport
  |-- HSTS with preload
  |-- Secure cookie flags
  |-- 1 MB body size limit
  |
Layer 3: Application
  |-- Input validation on all endpoints
  |-- SSRF protection for proxy URLs
  |-- PKCE required for all OAuth flows
  |-- MFA support (TOTP)
  |-- Session revocation on logout
  |
Layer 4: Data
  |-- Argon2id password hashing
  |-- AES-256-GCM encryption at rest
  |-- SHA-256 token hashing (plaintext never stored)
  |-- RS256 JWT signatures
  |-- Sensitive fields skipped in serialization
  |
Layer 5: Monitoring
  |-- Structured audit logging
  |-- Error logging (server errors at ERROR, client at WARN)
  |-- Internal details never exposed in API responses
```

### Password Security

- **Algorithm:** Argon2id (the recommended variant per OWASP)
- **Parameters:** m=64MiB, t=3 iterations, p=4 parallelism
- **Salt:** Random per-hash via `SaltString::generate(OsRng)`
- **Storage:** PHC-formatted string including algorithm, params, salt, and hash
- **Max Length:** 128 characters (prevents Argon2 DoS via extremely long passwords)

### Token Security

| Token Type      | Generation             | Storage              | Lifetime        |
|-----------------|------------------------|----------------------|-----------------|
| Session token   | `generate_random_token`| SHA-256 hash in DB   | 30 days         |
| Access JWT      | RS256 signed           | Client-side only     | 15 min (default)|
| Refresh JWT     | RS256 signed           | JTI hash in DB       | 7 days (default)|
| Authorization code | Random + hash       | SHA-256 hash in DB   | ~60 seconds     |
| API key         | Random with prefix     | SHA-256 hash in DB   | Configurable    |

### Encryption at Rest

The following data is encrypted with AES-256-GCM before database storage:

- Downstream service credentials (`downstream_services.credential_encrypted`)
- Per-user service credentials (`user_service_connections.credential_encrypted`)
- Social login: provider identity stored on the `users` document (`social_provider`, `social_provider_id`); no tokens are persisted
- MFA TOTP secrets (`mfa_factors.secret_encrypted`)
- Provider OAuth client credentials (`provider_configs.client_id_encrypted`, `client_secret_encrypted`)
- User provider tokens (`user_provider_tokens.access_token_encrypted`, `refresh_token_encrypted`, `api_key_encrypted`)

The encryption key is provided via the `ENCRYPTION_KEY` environment variable (64 hex characters = 32 bytes). A random 96-bit nonce is generated per encryption operation. The stored format is `nonce(12) || ciphertext || tag(16)`.

### Request Header Security

Every HTTP response includes the following security headers:

| Header                       | Value                                              | Purpose                    |
|------------------------------|----------------------------------------------------|----------------------------|
| `Strict-Transport-Security`  | `max-age=31536000; includeSubDomains; preload`     | Enforce HTTPS              |
| `X-Content-Type-Options`     | `nosniff`                                          | Prevent MIME sniffing      |
| `X-Frame-Options`            | `DENY`                                             | Prevent clickjacking       |
| `Content-Security-Policy`    | `default-src 'none'; frame-ancestors 'none'`       | Restrict resource loading  |
| `Referrer-Policy`            | `strict-origin-when-cross-origin`                  | Control referrer leakage   |
| `Permissions-Policy`         | `camera=(), microphone=(), geolocation=(), interest-cohort=()` | Restrict browser APIs |
| `X-XSS-Protection`          | `1; mode=block`                                    | Legacy XSS protection      |

### SSRF Protection

When registering a downstream service, the `base_url` is validated against:

- **Scheme check:** Must be `http://` or `https://`
- **Hostname blocklist:** `localhost`, `127.0.0.1`, `0.0.0.0`, `[::1]`, `metadata.google.internal`
- **Private IP ranges:** 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 169.254.0.0/16, loopback

### Proxy Header Security

The proxy layer uses a strict allowlist for forwarded headers. Only the following headers are copied from the client request to the downstream service:

- `content-type`
- `accept`
- `accept-language`
- `accept-encoding`
- `content-length`
- `user-agent`
- `x-request-id`
- `x-correlation-id`

All other headers (including `Authorization`, `Cookie`, and custom headers) are stripped to prevent credential leakage.

---

## MCP Integration

NyxID implements lazy/dynamic tool loading for the Model Context Protocol (MCP) server to optimize performance and reduce memory usage.

### Session-Based Tool Activation

Instead of loading all 80+ tools at session startup, NyxID uses a three-phase approach:

```
Initialize Session
    |
    v
Load Built-In Meta-Tools (core shown)
    |-- nyx__search_tools
    |-- nyx__discover_services
    |-- nyx__list_connected_services
    |-- nyx__connect_service
    |-- nyx__call_tool
    |
    v
LLM Calls Connect/Call
    |
    v
Activate Invoked Service Tools
    |
    v
Send notifications/tools/list_changed
    |
    v
Client Auto-Refreshes Tool List
```

### Tool Activation State

The MCP proxy maintains session-based activation state in `McpSessionStore`:

- **Initial state**: Built-in meta-tools only; no per-service tools are activated
- **On `nyx__search_tools` call**: Search all connected tools without activating services
- **On `nyx__list_connected_services` call**: Enumerate connected services without activating tools
- **On `nyx__connect_service` call**: That service's tools are activated
- **On `nyx__call_tool` call**: The invoked tool's service is activated
- **On `nyx__discover_services` call**: Browse unconnected services only (does NOT activate tools)
- **Maximum activated services**: 20 per session (bounded to prevent memory issues)

### Dynamic Tool Loading Flow

1. **Session initialization** -- MCP server creates a new session and loads built-in meta-tools only
2. **Search phase** -- LLM calls `nyx__search_tools` with a query (e.g., "payment processing")
3. **Invocation** -- LLM calls `nyx__call_tool` with a search result
4. **Activation** -- Server activates the invoked tool's service and adds it to session state
5. **Notification** -- Server sends `notifications/tools/list_changed` to the client
6. **Client refresh** -- Client (Cursor, Claude Code) re-fetches the full tool list via `tools/list`
7. **Direct invocation** -- LLM can now call the activated per-service tools directly

### Meta-Tools

| Tool Name | Purpose | Tool Activation |
|-----------|---------|-----------------|
| `nyx__search_tools` | Search connected service tools by keyword | NO - search-only |
| `nyx__discover_services` | Browse services that are not connected | NO - browse-only |
| `nyx__list_connected_services` | Enumerate connected services and availability | NO - browse-only |
| `nyx__connect_service` | Connect to a specific service and activate its tools | YES - activates the service |
| `nyx__call_tool` | Invoke a connected tool by name | YES - activates the invoked service |

### REST API Compatibility

The REST endpoint `/api/v1/mcp/config` is the stable caller-specific operation catalog for non-MCP consumers. It and MCP `tools/list` share the same canonical loader, including service and node scope filtering. For user-managed rows, the published `service_id` is the exact `UserService.id`; endpoint identities are stable opaque values and are never reconstructed by consumers. The catalog publishes a canonical SHA-256 content digest and typed, non-sensitive diagnostics. Authorization exclusions are non-enumerable.

---

## Transaction Approval

### Overview

The approval system adds push-based transaction approval to NyxID. When a downstream service is accessed through the proxy or LLM gateway using any non-session authentication method (API keys, delegated tokens, service accounts, or access tokens), NyxID can require explicit user approval before forwarding the request.

**Key properties:**
- **Blocking:** Proxy and LLM gateway requests hold the HTTP connection open until the user approves, rejects, or the timeout expires. If approved, the downstream response is returned directly -- no retry needed. If rejected or timed out, a `403 Forbidden` error is returned.
- **Auth-method aware:** An `AuthMethod` enum (`Session`, `ApiKey`, `Delegated`, `ServiceAccount`, `AccessToken`) on `AuthUser` determines whether approval is required. Only `Session` (direct browser access) bypasses approval; all programmatic access methods trigger it when enabled.
- **Cached grants:** Once approved, access is granted for a configurable period (default 30 days) without re-prompting
- **Extensible:** Notification delivery is behind an abstraction layer so Telegram, mobile push, and future channels share a common interface
- **Secure:** Idempotency keys, replay prevention, constant-time webhook verification, cryptographically bound approval context

### Approval Flow

```
API Key / SA / Delegated Caller         NyxID Proxy            NyxID Backend           Telegram
         |                                  |                       |                      |
         |-- POST /proxy/s/openai/v1/... -->|                       |                      |
         |                                  |-- resolve_proxy_target |                      |
         |                                  |-- check_approval ----->|                      |
         |                                  |   (no grant found)     |                      |
         |                                  |                        |-- create_approval_request
         |                                  |                        |-- sendMessage ------->|
         |                                  |                        |   (inline keyboard)   |
         |                                  |-- wait_for_decision -->|                      |
         |                                  |   (polls DB every 1s) |                      |
         |           (HTTP connection held open)                     |      User clicks     |
         |                                  |                        |      [Approve]       |
         |                                  |                        |<-- callback_query ----|
         |                                  |                        |-- verify webhook secret
         |                                  |                        |-- process_decision("approved")
         |                                  |                        |-- create ApprovalGrant
         |                                  |                        |-- editMessageText --->|
         |                                  |                        |   "Approved"          |
         |                                  |   (decision found)     |                      |
         |                                  |-- forward_request ---> downstream service     |
         |<-- 200 response -----------------|                       |                      |
```

The proxy holds the HTTP connection open and polls the `approval_requests` collection every 1 second until the request status changes from `"pending"` to `"approved"`, `"rejected"`, or `"expired"`, or until the user-configured timeout expires. If approved, execution continues and the downstream response is returned. If rejected, expired, or timed out, a `403 Forbidden` error is returned.

A status polling endpoint (`GET /api/v1/approvals/requests/{id}/status`) is also available for callers that prefer async workflows or need to monitor approval status from a separate connection.

### Components

| Component                  | File                                       | Responsibility                                    |
|----------------------------|--------------------------------------------|---------------------------------------------------|
| `approval_service`         | `services/approval_service.rs`             | Core orchestrator: check, create, process, expire |
| `notification_service`     | `services/notification_service.rs`         | Channel abstraction (currently Telegram only)     |
| `telegram_service`         | `services/telegram_service.rs`             | Telegram Bot API client (raw HTTP via reqwest)    |
| `telegram_poller`          | `services/telegram_poller.rs`              | `getUpdates` long polling loop + shared update dispatch |
| `approvals` handler        | `handlers/approvals.rs`                   | History, grants, decide, status polling           |
| `notifications` handler    | `handlers/notifications.rs`               | Settings CRUD, Telegram link/disconnect           |
| `webhooks` handler         | `handlers/webhooks.rs`                    | Telegram webhook: verify secret + delegate to poller |

### Telegram Integration

NyxID communicates with the Telegram Bot API using raw `reqwest` HTTP calls (no teloxide dependency). The Telegram bot:

1. **Sends approval messages** with Approve/Reject inline keyboard buttons
2. **Receives callback queries** when users press buttons
3. **Receives `/start` commands** for account linking
4. **Edits messages** to show the decision result after approval/rejection/expiry

Callback data format: `a:<uuid_no_hyphens>` (approve) or `r:<uuid_no_hyphens>` (reject), using 34 chars total (within Telegram's 64-byte limit).

**Delivery modes:**

| Mode | Activation | How it works |
|------|-----------|--------------|
| **Webhook** | `TELEGRAM_WEBHOOK_URL` + `TELEGRAM_WEBHOOK_SECRET` are set | Backend calls `setWebhook` at startup; Telegram pushes updates to `POST /api/v1/webhooks/telegram`. The handler verifies the secret and delegates to `telegram_poller::process_update()`. |
| **Long polling** | Only `TELEGRAM_BOT_TOKEN` is set (no webhook URL) | Backend calls `deleteWebhook` at startup, then spawns a background Tokio task that calls `getUpdates` in a loop (30-second timeout, 5-second backoff on errors). Updates are dispatched to the same `process_update()` function. |

Both modes share the same update processing logic in `telegram_poller.rs`. Long polling is intended for local development where a public HTTPS URL is not available.

### Background Tasks

A background task runs every `APPROVAL_EXPIRY_INTERVAL_SECS` (default: 5) seconds to:
1. Find all `approval_requests` where `status == "pending"` and `expires_at < now`
2. Batch-update their status to `"expired"`
3. Edit Telegram messages to show "Expired" (best-effort)

### Integration Points

The approval check is integrated into:
- **Proxy handler** (`handlers/proxy.rs`): Checked after resolving the proxy target, before forwarding
- **LLM gateway** (`handlers/llm_gateway.rs`): Same pattern for both provider-specific and gateway endpoints

Approval is triggered for **all non-session authentication methods** (API keys, delegated tokens, service accounts, access tokens) when the resource owner has `approval_required` enabled. Direct browser sessions bypass approval. For service account traffic, the effective resource owner is `service_accounts.owner_user_id` (or `created_by` for legacy records). The `AuthMethod` enum on `AuthUser` (`Session`, `ApiKey`, `Delegated`, `ServiceAccount`, `AccessToken`) determines the code path:

- `Session` -- Direct browser access, approval skipped
- `ApiKey` -- User's API key, approval required
- `Delegated` -- Delegated access token (from token exchange or MCP injection), approval required
- `ServiceAccount` -- Service account client credentials, approval required
- `AccessToken` -- Access token cookie (non-session), approval required

---

## Telegram New Channels

`telegram-new` adds manager-assisted bot creation alongside the existing manual-token `telegram` adapter. After connection, it uses the same [channel relay](CHANNEL_BOT_RELAY.md), conversation routing, and asynchronous replies. It does not change the general onboarding wizard.

The `telegram_new` handler delegates creation and Telegram consent to `telegram_new_service`, administrator configuration to `telegram_new_admin`, and token acquisition and connection recovery to `telegram_new_connect`. `telegram_new_api` bounds and sanitizes Telegram API responses. Credentials use the existing envelope encryption; the manager is configured through admin platform credentials.

Two collections hold setup metadata: `telegram_bot_requests` stores actor/destination bindings, hashed challenges, revisions, and request expiry; `telegram_managed_bot_events` stores immutable creation provenance and subsequent management revisions. Neither stores ordinary chat content or raw updates. The registration transaction checks shared Telegram identity and owner quota, inserts the pending `ChannelBot`, consumes creation provenance, and transitions the request to provisioning. Durable pending state and renewable per-bot leases support retries without duplicate registration. Observed management changes suspend both incoming messages and outgoing replies.

The manager registry retains the default `telegram-new` credential and stores
additional installations under `telegram-new/{manager_bot_id}`. Each has separate
context-bound encrypted credentials, webhook secret, observed identity and
configuration lease. Child creation and recovery select the issuing manager.

BotFather help uses `platform_help_libraries` for mutable drafts and publication
pointers, `platform_help_revisions` for immutable published snapshots, and
`platform_help_assignments` for profile-to-library selection. The help service
validates bounded public content, fences current administrators in transactions,
and uses optimistic versions to reject stale updates. Missing assignments use a
seeded shared library; a turn pins its first revision so publishing or rollback
cannot change a response halfway through delivery.

`channel_reply_plan` renders bounded provider parts before sending.
`channel_text_deliveries` records the logical delivery identity, owner, content
fingerprint and each part's pending/sending/sent/failed state without storing the
message body. Confirmed parts are not replayed; ambiguous provider outcomes stop
resubmission. The personal-erasure worker deletes these journals by exact owner.
Direct Telegram input extraction preserves forwarded/quoted content as reference data.
Current relay-sourced gateway delivery supplies plain text, original-message
eligibility and own/quoted file handles, losing forward-origin names, quoted text
and hidden link URLs (accepted demo limitation; see the CMA follow-up plan);
only verified original messages can exercise pairing or action-card controls.
Forwarded files use the existing owner-bound attachment roots and encrypted
chunks, committed with the assistant turn.

See [Telegram New](TELEGRAM_NEW.md) for the state machine, administrator steps, MongoDB and rollout requirements, and staging checks that must pass before customer enablement.

---

## Assistant images and skill review

Tool-returned images remain encrypted assistant attachments. The NyxAgent
worker sends retained images from the active turn in at most two optional
continuation rounds when the deployment advertises image input. The content
route checks the live turn, conversation key, owner, retention and organization
access before returning pixels. Image-round failure preserves the completed
answer; budget and time continuations keep their existing text-only input.

Source images use the shared `nyx__resource_get` runtime and provider adapters,
starting with published Notion page and block-child reads. The short-lived
`assistant_resources` collection binds opaque refs to owner, conversation,
turn, agent, key and audience, plus immutable source identity and revision;
it stores no file URL or credential. Redemption replays the authorized source
read and commits validated bytes through the existing encrypted attachment
transaction. An exact approved continuation receives a fresh current-turn ref
only after rechecking the original pending intent and expiry. See
[Source resources](chat/10-source-resources.md).

Generated Sandbox delivery is a separate, default-off owner Web lane. Its
async watch retains main's background execution authority and cancellation
fences. `generated_artifacts` verifies bounded responses and file containers on
blocking CPU workers, then materializes encrypted assistant attachments with
memory reservations acquired before transactions. The new
`async_service_operation_artifacts`, `assistant_artifact_deliveries` and
`generated_artifact_content_series` collections hold pending bytes, original
reply associations and content revisions. Each has a `purge_after` TTL index and
joins conversation deletion and personal erasure. Live retention can shorten,
but never extend, an attachment's immutable expiry cap. The encrypted-record
registry includes pending bytes and generated attachment AAD; its changed digest
requires a new generation for existing operator walks. See the
[encrypted field inventory](security/ENCRYPTED_FIELD_INVENTORY.md).

See [Uploads](chat/10-uploads.md) and [NyxAgent engine](chat/08-nyxagent-engine.md).

Skill permission decisions use an outbox embedded in
`assistant_acknowledgements`. The owner decision and its notification marker
commit together. `assistant_skill_notifications` fences a stable destination
and event identity, rotates due retries, and retains inaccessible decisions
with bounded authority backoff. NyxBot consumes the marker in the transaction
that admits a turn containing that notification. Allowing a skill request is advisory; attaching the
skill still requires the separate owner action card.

`assistant_authored_draft_claims` stores a fingerprint generation and the
original proposal, conversation, key and turn identities.
`assistant_skill_authoring_claims` serializes identical drafts across threads,
recovers interrupted preparation under its original live authority, and fences
card creation against stale generations. Package preparation stays outside
MongoDB transactions. Claims contain identifiers rather than proposal bodies,
have owner/agent lookup indexes, and are removed on owner or agent deletion.
Specialist destruction also disables learning and cancels outstanding runs
transactionally; late analysis cannot persist a proposal or advance its cursor.
See [Agent learning](AGENT_LEARNING.md) and [Agent skills](AGENT_SKILLS.md),
including the required coordinated backend rollout for the outbox and claims.

---

## Deployment Architecture

### Development

```
+-------------+     +------------------+     +------------------+
|  Vite Dev   |     |  cargo run       |     |  Docker Compose  |
|  Server     |---->|  (Axum backend)  |---->|  MongoDB 8.0     |
|  :3000      |     |  :3001           |     |  :27017          |
+-------------+     +------------------+     +------------------+
                                              |  Mailpit         |
                                              |  SMTP :1025      |
                                              |  Web  :8025      |
                                              +------------------+
```

### Production

```
+-------------------+     +------------------+     +------------------+
|  CDN / Static     |     |  Reverse Proxy   |     |  NyxID Backend   |
|  Hosting          |     |  (nginx/Caddy)   |     |  (Axum binary)   |
|  (React build)    |     |  TLS termination |---->|  :3001            |
+-------------------+     |  X-Forwarded-For |     +--------+---------+
                          +------------------+              |
                                                     +------v---------+
                                                     |  MongoDB 8.0    |
                                                     |  (managed/Atlas)|
                                                     +-----------------+
```

Production requirements:
- TLS termination at the reverse proxy
- `X-Forwarded-For` header set by the reverse proxy for accurate IP-based rate limiting
- Pre-generated RSA key pair mounted into the container/host
- Managed MongoDB with TLS connections (MongoDB Atlas or self-hosted)
- `ENVIRONMENT=production` to enforce strict startup validation
- Separate `ENCRYPTION_KEY` from development (never reuse)

## Complete channel reply delivery

The reply handlers authorize one logical reply and use `channel_reply_plan`
with `channel_text` to preflight platform-specific parts before dispatch.
Ordinary and native thread delivery send the plan sequentially and use
`channel_reply_delivery` to record each outcome. The synchronous success
receipt covers the entire plan.

`channel_reply_deliveries` stores logical reply UUIDs, bot/owner/inbound IDs,
expected part counts, completion and part outcomes with platform/outbound IDs
and numeric failure codes. It stores no message bodies or credentials, in
accordance with ADR-013. A 30-day TTL bounds retention; bot/inbound and outbound
indexes support receipt correlation. Each part is marked uncertain before a
provider call, then accepted only after validation and outbound persistence.
There is no persisted message queue or automatic replay. See
[Complete IM replies](CHANNEL_COMPLETE_REPLIES.md) for the API and rollout
contract.

## Composer dictation and platform voice authority

Private-thread audio uses a live conversation/key/agent binding to authorize
platform inference independently of specialist tool grants. Platform credential
ACLs and operation restrictions remain mandatory; BYOK uses the exact granted
connection. Platform audio is funded by the acting person's existing billing
account.

`handlers/assistant_voice/dictation.rs` provides bounded browser WebSocket ingress
to `services/voice/dictation.rs`, which owns the fixed OpenAI transcription
session, authorization refresh, concurrency slot, funding and final drain.
Dictation reuses `assistant_voice_sessions` with an additive, default-false
`dictation` discriminator and durable confirmed-duration checkpoints. Recovery
settles those checkpoints without reopening capture; conversational attach and
control paths reject dictation sessions. No audio recording is stored. See the
[voice architecture and transport contract](chat/11-voice.md).

## Agent Key voice service

A human owner publishes an ordinary UserService bound to one personal Bot through
server-owned `source=nyxbot_voice` and `source_id=Bot UUID`. The board Key receives
that exact connection through existing service scope. The explicit service route
`/api/v1/proxy/nyxbot-voice/{service_id}` authenticates that Key, checks the binding
and invokes the existing Voice application. Browser routes keep their original
first-party human authentication. No generic proxy target execution kind,
MCP/Exact Service branch or device-source execution framework is introduced.

VoiceSession binds the parent Key, actual login child, Bot and connection.
Admission and runtime revalidate current permissions; revoked devices cannot
continue audio or submit work. Accepted Bot tasks retain their existing lifetime
independent of the call and use the Bot's own tool grants. Explicit Stop remains
the cancellation operation. Speech notifications share the authorized call and
are data, never permission or owner action-card decisions. Existing Voice usage
and settlement own billing. See [Agent Key voice service](chat/12-agent-key-voice.md).

## Native channel mention admission

`channel_native_mentions` interprets bounded, authenticated Telegram and
Lark/Feishu addressing facts. The receiving `NyxbotChannel` and live chat settings
select the linked agent; display labels never resolve an agent or grant identity.
Bot actors require an exact native mention in an existing enabled group and
retain guest authority through execution, thread following and delayed delivery.

`channel_bot_turn_service` atomically spends the existing `nyxbot_threads`
chat/topic allowance and the owner's `assistant_group_handoffs` hourly window.
The `nyxbot_events` claim fences duplicate execution and human budget resets;
only admitted human messages refill the chat allowance. These are metadata-only
additions to existing collections. The gateway policy is capability negotiated
at management time, and existing connections reconcile without participant
OAuth. See [the relay contract](CHANNEL_BOT_RELAY.md) for admission, compatibility
and the required reader-before-writer rollout.

### CMA prepaid allocation billing

The unique active `cma` catalog service owns a `sandbox_billing_settings` row
keyed by its UUID, containing the admin-selected producer account and revision.
The dedicated authority row lets authentication and cohort exclusion run without
reading paid catalog/price data. Settings changes and chained audit commit
atomically; every money/evidence transaction touches the same revision to fence
revocation. Selected accounts are platform-protected. No CMA environment pin is
used. The existing immutable rate-card price source is unchanged.

The trusted CMA producer obtains quotes and finite resource reservations, then
pushes retained allocation evidence to the billing service. `sandbox_rate_cards`
stores immutable, audited effective-dated prices; a deploy-time seed installs the
approved first version without enabling billing. Admin writes and admissions
share a transaction fence. `sandbox_billing_quotes`, `sandbox_billing_windows`,
`sandbox_billing_cursors` and `sandbox_billing_evidence` retain provider bindings,
idempotent receipts and ordered evidence checkpoints. A window creates a usage
row only for each metric with a nonzero quantity; those rows and their funding
holds commit atomically. Evidence/cursor finalization is transactional;
the existing settlement journal and Lago reconciler handle recovery and emission.
Version-specific provider codes retain the original tariff for delayed usage.
See [CMA billing](CMA_BILLING.md) for the producer and admin contracts.
