# Environment Variables

All configuration is loaded from environment variables. A `.env` file is supported via `dotenvy`. Copy `.env.example` as a starting template.

For deployment-specific guidance on these variables, see [DEPLOYMENT.md](DEPLOYMENT.md).

---

## Required

| Variable | Description | Example |
|----------|-------------|---------|
| `DATABASE_URL` | MongoDB connection string | `mongodb://localhost:27017/nyxid?replicaSet=nyxid-rs&directConnection=true` |
| `NYXID_BOOTSTRAP_DATABASE_URL` | Read-only MongoDB connection used for key-lifecycle admission before application initialization. Configure a principal limited to lifecycle singleton, proof, collection-identity and replica-set identity reads. Set this variable for enrolled databases. Before enrollment, admission uses one indexed read on the existing application connection. | `mongodb://bootstrap@localhost:27017/nyxid?authSource=admin&readPreference=primary` |
| `NYXID_ROTATION_PROPOSAL_FILE` | Optional restricted JSON file containing the proposed secondary key. A full-admin preparation reads it by proposal UUID. See [Rolling and closing an enrolled rotation](security/KEY_LIFECYCLE.md#rolling-and-closing-an-enrolled-rotation). | `/run/secrets/nyxid-rotation.json` |
| `NYXID_DEPLOYMENT_REVISION` | Exact release revision admitted by the enrolled key lifecycle. Enrolled startup and one-shot commands refuse when it is absent or differs from the recorded scope. | `release-2026-11-26` |
| `ENCRYPTION_KEY` | 32-byte hex AES-256 key (64 hex chars); required for `local`, optional legacy/local fallback with KMS | Output of `openssl rand -hex 32` |

## Initial admin setup

`NYXID_ADMIN_SETUP_SECRET` enables one-time HTTP setup on an empty database. Generate a random value with `openssl rand -hex 32` and send it as the bearer token to `POST /api/v1/auth/setup`. An unset or blank value disables this endpoint in every environment. Remove the value from configuration after setup.

## Encryption

| Variable | Default | Description |
|----------|---------|-------------|
| `ENCRYPTION_KEY_PREVIOUS` | *(none)* | Previous encryption key for zero-downtime key rotation (64 hex chars). Set this to the old `ENCRYPTION_KEY` value when rotating keys. With envelope encryption, KEK rotation only re-wraps per-record DEK blobs (via `rewrap()`) without re-encrypting data. One previous key supported at a time; finish re-wrapping before rotating again. See [SECURITY.md](SECURITY.md#key-rotation) for the full procedure and `/health` decrypt counters. |
| `KEY_PROVIDER` | `local` | Key provider backend: `local` (default), `aws-kms` (requires `--features aws-kms`), `gcp-kms` (requires `--features gcp-kms`) |

### AWS KMS (optional, requires `--features aws-kms`)

Uses the standard AWS credential chain: environment variables, `~/.aws/credentials`, or IAM role (ECS/EC2/EKS IRSA). `AWS_REGION` or `AWS_DEFAULT_REGION` must also be set.

| Variable | Description |
|----------|-------------|
| `AWS_KMS_KEY_ARN` | Full ARN of AWS KMS key (required when `KEY_PROVIDER=aws-kms`) |
| `AWS_KMS_KEY_ARN_PREVIOUS` | Previous AWS KMS key ARN for rotation |
| `AWS_ACCESS_KEY_ID` | AWS access key (or use IAM role) |
| `AWS_SECRET_ACCESS_KEY` | AWS secret key (or use IAM role) |
| `AWS_REGION` | AWS region (e.g. `us-east-1`) |

### GCP Cloud KMS (optional, requires `--features gcp-kms`)

Uses GCP Application Default Credentials: `GOOGLE_APPLICATION_CREDENTIALS` env var, `gcloud auth application-default login`, or GCE/GKE metadata server. The service account needs the "Cloud KMS CryptoKey Encrypter/Decrypter" role.

| Variable | Description |
|----------|-------------|
| `GCP_KMS_KEY_NAME` | Full GCP KMS key resource name (required when `KEY_PROVIDER=gcp-kms`) |
| `GCP_KMS_KEY_NAME_PREVIOUS` | Previous GCP KMS key name for rotation |
| `GOOGLE_APPLICATION_CREDENTIALS` | Path to service account JSON file |

See [KMS_MIGRATION_GUIDE.md](KMS_MIGRATION_GUIDE.md) and [KMS_OPERATIONS_GUIDE.md](KMS_OPERATIONS_GUIDE.md) for migration and operational procedures.

## Server

| Variable | Default | Description |
|----------|---------|-------------|
| `PORT` | `3001` | HTTP listen port |
| `SHUTDOWN_DRAIN_TIMEOUT_SECS` | `25` | Process shutdown budget after SIGTERM/ctrl-c; the default fits Kubernetes' default 30-second grace period without configuration. Requests, response streams and admitted background work drain while both listeners serve. Reserves the smaller of five seconds or 10% of the budget for fenced settlement, release and audit. `0` preserves immediate shutdown, including the existing bounded Discord cancellation. See [Rolling deploys and graceful drain](DEPLOYMENT.md#rolling-deploys-and-graceful-drain). |
| `BASE_URL` | `http://localhost:3001` | Canonical backend base URL (default JWT issuer/audience); configured HTTPS enables HSTS without subdomain/preload commitments, independent of forwarded request headers. |
| `CHRONO_PROBE_URL` | *(unset)* | Optional trusted internal chrono-probe HTTP(S) origin; connected-service monitoring also requires the default-off `services:monitoring` flag for the acting person. Unset or invalid configuration returns `monitoring_not_configured` (404). No path, credentials, query or fragment. See [Service monitoring](SERVICE_MONITORING.md). |
| `INVOCATION_DIAGNOSTICS_ENABLED` | `false` | Startup-only opt-in for automatic failure diagnostic handles; requires `CHRONO_PROBE_URL`. Only ordinary unconstrained access-token callers and downstream 5xx/eligible transport failures qualify. Off performs no diagnostic database write or response decoration. Redemption still checks the live `services:monitoring` flag. |
| `BASE_URL_ALIASES` | *(empty)* | Comma-separated HTTPS API origins accepted during migration; no paths, credentials, query or fragment. Adds JWT issuer/audience verification overlap and equivalent resource, DPoP, webhook and hosted-asset origins. Canonical URLs use `BASE_URL`. For discovery and registration see [Domain migration](DOMAIN_MIGRATION.md#4-verify-and-release-clients-gradually). |
| `FRONTEND_URL` | `http://localhost:3000` | Canonical frontend origin for CORS and consented web pageview URL construction. A non-origin value suppresses pageview export. |
| `FRONTEND_URL_ALIASES` | *(empty)* | Comma-separated HTTPS frontend origins additionally trusted by CORS and non-isolated browser flows. Isolated browser sessions, CSRF, approvals and voice trust only `FRONTEND_URL`; isolated social `return_to` accepts that origin and accepted API origins. Does not add JWT issuers/audiences. |
| `COOKIE_DOMAIN` | *(unset)* | Domain for first-party auth cookies; unset means host-only cookies. |
| `BROWSER_COOKIE_NAMESPACE` | *(unset)* | Optional prefix for this deployment's browser authentication and transaction cookies. Use 1–32 lowercase ASCII letters, digits or hyphens, starting with a letter. An empty or invalid setting stops startup. For example, `staging` selects `staging_nyx_session` or `__Host-staging_nyx_session` in isolated mode. Leave production unset to keep existing names and connector behavior. Setting a namespace also enables [web connection recovery](API.md#get-apiv1providerscallback). See [rollout and migration](SECURITY.md#cookie-security). |
| `COOKIE_DOMAIN_ALIASES` | *(empty)* | Comma-separated DNS cookie domains (optional leading dot). On first-party auth responses, the longest matching configured alias replaces `COOKIE_DOMAIN`. Uses Host, or a single `X-Forwarded-Host` only from a peer in `TRUSTED_PROXY_IPS`. Never derives a cookie domain from an arbitrary host. |
| `ENVIRONMENT` | `development` | `development`, `staging`, `production` |

Alias lists are opt-in, limited to 32 entries each, and reject malformed or empty
entries. HTTPS origins may have one trailing slash, which is removed. Cookie
domains must be DNS names, without ports, paths, wildcards or attributes. An empty
list preserves existing behavior. Configure only domains you control; see
[Domain migration](DOMAIN_MIGRATION.md) for rollout and retirement ordering.

### Browser SSO and cookie cutover

| Variable | Default | Description |
|---|---|---|
| `BROWSER_COOKIE_ISOLATION` | `false` | Opt in to host-only browser cookies on a fresh database. Serving startup persists the cutover; its durable marker keeps isolation active after this flag is removed. Requires HTTPS. |
| `BROWSER_LEGACY_COOKIE_DOMAINS` | *(unset)* | Historical cookie domains on the browser host for expiration headers only. |
| `SSO_RESTRICTED_CLIENT_ID` | *(unset)* | Activate an operator-provisioned restricted browser client on the issuer. |
| `SSO_UPSTREAM_ISSUER` | *(unset)* | Exact HTTPS issuer for a relying-party deployment. |
| `SSO_UPSTREAM_BROWSER_ORIGIN` | *(unset)* | Upstream HTTPS browser origin for top-level authorization. |
| `SSO_CLIENT_ID` | *(unset)* | Relying-party client ID from the issuer operator. |
| `SSO_CLIENT_SECRET` | *(unset)* | Server-only relying-party secret. |
| `SSO_STATUS_MAX_AGE_SECS` | `300` | Maximum positive grant-status age, from 1 to 300 seconds. |
| `SSO_UPSTREAM_CA_FILE` | *(unset)* | Additional trusted CA PEM bundle for the relying party. |

See [Browser SSO operations](BROWSER_SSO_OPERATIONS.md) for client setup, enrollment, browser-host routing, cutover, and rollback.

### Frontend nginx policy

| Variable | Default | Description |
|---|---|---|
| `BACKEND_URL` | `http://backend:3001` | Internal HTTP(S) upstream origin, without path/credentials/query/fragment. |
| `NYXID_PUBLIC_ORIGIN` | `http://localhost:8080` | Trusted public frontend origin. HTTPS enables HSTS; production Compose passes `FRONTEND_URL`. |
| `NYXID_BROWSER_CONNECT_ORIGINS` | *(empty)* | At most 16 space-separated HTTP(S) origins for custom runtime API destinations (analytics uses the authenticated same-origin relay); matching WS(S) origins are derived. Origin values are validated, never substituted as CSP/nginx fragments. |
| `NYXID_PUBLIC_PAGE_HITS` | `false` | Set to exactly `true` on the frontend to use the [anonymous hit format](TELEMETRY.md#anonymous-public-page-hits) for qualifying published HTML requests in the existing access log. All values besides `true` retain ordinary access logging for every request. |

See [Production browser policy](BROWSER_SECURITY_POLICY.md) for response-specific
CSP, supported resources, split credential routing and the production harness.

### Public template catalog origins

The frontend build accepts `VITE_WEBSITE_TEMPLATE_APP_ORIGIN` and
`VITE_WEBSITE_TEMPLATE_API_ORIGIN` as Docker build arguments or Vite environment
values. They configure the public landing's app and API destinations together;
both unset hides that section. See [catalog listing and launch](SKILL_TEMPLATES.md#listing-and-launch-fence)
for origin validation, anonymous fetch bounds, CORS and cache behavior. Add the
public site's exact origin to the backend's existing `CORS_ALLOWED_ORIGINS`.
The dev image workflow supplies both build arguments as `https://staging.nyxid.ai`
for the frontend image; staging serves the app and public catalog API on that origin.

## Request-bound resource reads

| Variable | Default | Description |
|---|---|---|
| `NYXID_RESOURCE_REQUEST_PROOF_ENABLED` | `false` | Emit and introspect exact GET/HEAD proofs for an owner's live personal NyxBot turn after existing proxy admission. Requires a registered confidential resource client, JWT identity propagation and current AutoAllow policy. No guest, specialist, org-agent, node, mutation or deferred-command authority is enabled. |

This is an additive transport using the server-owned `X-NyxID-Resource-Request`
header. It does not replace `X-NyxID-Identity-Token` or make an ordinary identity
JWT a bearer credential. Keep this flag off until every resource-server replica
implements the exact-request verifier, and every NyxID replica implements the
authenticated `resource_request` introspection path. Register the confidential
client in the catalog's `introspection_client_ids`, enable the resource verifier
(`CHRONO_NYXID_RESOURCE_REQUEST_ENABLED` for CMA), and only then enable this flag
on NyxID. Verify with isolated read fixtures before admitting live traffic. For
rollback, disable NyxID issuance first and allow the 60-second proof lifetime to
expire before removing resource verification support. No runtime restart or
sandbox change is required by this feature. See [Agent Isolation](AGENT_ISOLATION.md#request-bound-nyxbot-resource-reads).

Deploying the provider still needs a verified drain of existing proxy streams
and NyxBot turns. SIGTERM/ctrl-c starts the backend drain described below;
configure the platform termination grace period to cover it. An early kill
still ends active turns as `turn_lost`, without automatic replay. The disabled
feature flag does not protect admitted work from a process replacement.

`GET /ready` is unauthenticated and uses only process state. It returns 503
while draining or during [lease-controlled withdrawal](DEPLOYMENT.md#mongodb-pool-saturation)
and 200 otherwise. Use it for traffic readiness. `GET /health` retains its
existing liveness response, including 200 throughout the drain.

## Private worker metrics

| Variable | Default | Description |
| --- | --- | --- |
| `METRICS_BIND_ADDR` | *(unset, disabled)* | Optional, independent Prometheus listener serving only `/metrics`; an unset value reserves no port. Numeric IP:port required (IPv6 in brackets); empty/malformed config and bind failures abort startup. Use `0.0.0.0:9091` in Kubernetes with monitoring-namespace-only NetworkPolicy. No HTTP authentication. Never publish this port through a public Service, ingress, HTTPRoute or NyxID proxy. Port 0 is supported for isolated tests; production discovery must use a fixed port matching Pod annotations. |

Scrapes read process-local worker, NyxAgent capacity, NyxAgent phase, MongoDB client and HTTP request metrics.
The [listener and metric contract](SERVICE_MONITORING.md#listener-and-metric-contract)
defines the families, labels, cardinality limits and restart behavior.

## Cluster coordination

NyxID uses MongoDB for shared ownership, leases, replay checks, rate windows,
capacity slots, and MCP notifications. The internal HTTP listener forwards only
operations that must reach a process-owned node WebSocket. Do not route this
listener through a public Service, ingress, or load balancer.

| Variable | Default | Description |
|----------|---------|-------------|
| `INSTANCE_NAME` | `POD_NAME`, `HOSTNAME`, or `nyxid-backend` | Process label; any value is supported, including shared names or generated Deployment pod names. Generation IDs separately fence ownership and leases. No readiness naming convention is required. |
| `SECURITY_ROLLOUT_REPLICAS` | *(empty)* | Optional comma-separated diagnostic roster, still parsed/published for old binaries. Absent, missing, duplicate or differing names never refuse this binary. A matching roster with drained=true makes first recording immediate; otherwise support settles for 90 seconds. No configuration is required. See [security readiness](SECURITY_ROLLOUT_READINESS.md). |
| `SECURITY_ROLLOUT_DRAINED` | `false` | Optional legacy diagnostic assertion, still published for old binaries. False/absent is advisory here and does not block serving, flag enables, publication or automatic activation. True plus a clean roster enables immediate recording. This does not change independent data-migration drain requirements. |
| `INTERNAL_BIND_ADDR` | `127.0.0.1:3002` | Bind address for the private authenticated listener. Multi-replica deployments must bind it to a peer-reachable interface, such as `0.0.0.0:3002` inside a pod network. |
| `INTERNAL_ADVERTISE_URL` | `POD_IP`, detected local IP, `HOSTNAME`, then `127.0.0.1` | Peer-reachable base URL stored in ownership records. NyxID detects a local routable IP when `POD_IP` is unset and `INTERNAL_BIND_ADDR` is non-loopback. Every generated URL uses the port from `INTERNAL_BIND_ADDR`. Set this variable to override detection with an internal pod IP or private DNS URL. Never set the public ingress URL. |
| `INTERNAL_DISPATCH_HMAC_KEY` | legacy derivation from `ENCRYPTION_KEY`, then JWT PEM | Optional 32-byte hex override (64 hex characters) used during legacy HMAC preparation. A configured `HMAC_KEYSET_PATH` is authoritative after adoption. All replicas must retain the same final domain key; changing an override against a durable pin fails startup. |
| `INTERNAL_AUTH_MAX_SKEW_SECS` | `30` | Maximum clock skew accepted by the internal request signature verifier. |
| `INTERNAL_NONCE_TTL_SECS` | `120` | MongoDB replay-record lifetime for internal request nonces. This must exceed twice `INTERNAL_AUTH_MAX_SKEW_SECS`. |
| `INTERNAL_DUPLEX_HANDSHAKE_TIMEOUT_SECS` | `5` | Maximum time an authenticated internal WebSocket may wait before sending its signed opening envelope. |
| `NODE_OWNER_LEASE_TTL_SECS` | `90` | Lifetime of a node socket owner record without renewal. |
| `NODE_OWNER_LEASE_RENEW_SECS` | `30` | Renewal interval for node socket owner records. Keep this below `NODE_OWNER_LEASE_TTL_SECS`. |
| `CLUSTER_LEASE_TTL_SECS` | `30` | Default lifetime for MongoDB leases, including OAuth refresh claims and Telegram polling leadership. |
| `CLUSTER_LEASE_RENEW_SECS` | `10` | Default renewal interval for renewable cluster leases. Keep this below `CLUSTER_LEASE_TTL_SECS`. |
| `CLUSTER_SLOT_TTL_SECS` | `30` | Lifetime of a global WebSocket or SSH capacity slot without renewal. |
| `CLUSTER_SLOT_RENEW_SECS` | `10` | Renewal interval for occupied capacity slots. Losing renewal cancels the associated session. |
| `MCP_NOTIFICATION_POLL_INTERVAL_MS` | `250` | Poll interval used by an SSE holder to read its durable MongoDB notification outbox. |
| `MCP_NOTIFICATION_TTL_SECS` | `86400` | Retention period for delivered or abandoned MCP outbox notifications. |

Kubernetes also injects `POD_NAME` and `POD_IP` through the downward API. The
manifest copies `POD_NAME` to `INSTANCE_NAME` and builds
`INTERNAL_ADVERTISE_URL` from `POD_IP`. Platforms without downward API support
can omit `POD_IP` and `INTERNAL_ADVERTISE_URL` when `INTERNAL_BIND_ADDR` uses a
peer-reachable interface. NyxID then discovers the local IP selected by the
host route. If route detection fails, NyxID falls back to `HOSTNAME` and then
`127.0.0.1`.

## Assistant Diagnostics

### Upload ingress

Assistant uploads add no environment variables. Every reverse proxy, CDN and
ingress in front of NyxID must allow request bodies of at least **21 MiB** on
`POST /api/v1/assistant/nyxagent/{conversations|groups}/{id}/attachments`.
For nginx, set `client_max_body_size 21m;` in the existing location handling those
paths, preserving its upstream configuration. NyxID itself accepts at most
20 MiB per file and ten files per message, with 30 upload attempts per owner per
minute across replicas. Larger files return HTTP 400; rate excess returns HTTP
429. An earlier HTTP 413 can indicate a lower ingress body limit.

Each replica admits four uploads and runs two isolated parser workers. Extraction
has an eight-second worker deadline plus document/image expansion limits.
Retention is configured at **Admin → Upload retention**, stored in MongoDB and
refreshed across replicas every five seconds; it has no environment variable.
Defaults are 24 hours for unsent files, 30 days for sent images/documents and the
conversation lifetime for tool images. Admins can also delete images after their
first turn settles. Reads enforce the current policy immediately; cleanup is a
bounded, leased background sweep. This controls only NyxID's copy, not NyxAgent
sessions or model-provider copies. Upgrade all replicas before changing policy;
startup removes the old attachment TTL index. See [retention](chat/10-uploads.md#retention)
for bounds and lifecycle details, and [Assistant uploads: ingress and operator limits](chat/10-uploads.md#ingress-and-operator-limits)
for the complete limits, failure behavior and deployment contract.

### Workspaces

[Setup requests](API.md#workspace-setup-requests) are off by default.
Set `GUILD_REQUEST_CLIENT_ID` to a reserved `nyxid-workspaces-` client
distinct from the page and private answer clients. Configure Guild to
list this client in `GUILD_NYXID_REQUEST_CLIENTS` for approved requests only.
Missing, invalid or duplicate values disable the request routes. Set
`GUILD_REQUEST_OPERATOR_ROLE`
to the same platform role slug as `GUILD_NYXID_OPERATOR_ROLE` in Guild.
Guild checks it when creating a public runtime or rotating its secret. Use 1–64
ASCII letters, digits, hyphens or underscores. If missing or invalid, the
introspection role list stays empty. This setting is independent of
`GUILD_ERASURE_OPERATOR_ROLE`.

Private chat answers are off by default. Set `GUILD_ANSWER_CLIENT_ID` to
a distinct reserved `nyxid-workspaces-` client only after all replicas
support confirmed answers and Guild has the confirmation check. Add that
client to Guild’s NyxID clients and confirming clients. Keep it out of the
people clients. Both sides use the existing confidential introspector.
Removing the setting stops issuing and accepting these tokens.

The [Workspaces page](chat/14-guild.md#assistant-workspaces) uses the HTTPS
base URL in `GUILD_CONFIG_PATH`. Set `GUILD_WORKSPACES_CLIENT_ID` to a dedicated
identifier in the reserved `nyxid-workspaces-` namespace (1–64 ASCII letters,
digits, underscores or hyphens after the prefix). Add it to both the receiver's
client and people lists. Set `GUILD_INTROSPECTION_CLIENT_ID` to the receiver's
separate confidential OAuth registration. The reserved identifier has no OAuth
registration. The receiver lists the configured service account subject for both
service and directory access. Use the same settings across replicas.

Set the optional environment variable `GUILD_CMA_RUNTIME_ID` to the Guild
runtime ID of the [personal CMA agent](chat/14-guild.md#personal-cma-agents)
deployment (`rtm_` followed by a lowercase ULID). Use the same value on all
replicas. Keep it separate from the NyxID worker's `runtime_id` in the JSON
file. If the setting is missing, invalid or matches that worker, linking,
renewing and connecting CMA return 503 `cma_not_available`. Owners can still
stop work or unlink agents.

To enable workspace review during account deletion and the administrator
queue, set `GUILD_ERASURE_OPERATOR_ROLE` to the exact
operator role slug configured at the receiver (1–64 ASCII letters,
digits, underscores or hyphens). Assign it only to authorized administrators.
An absent or invalid role leaves account deletion unchanged. It disables
workspace reviews, actions, receipt additions, administrator endpoints
and cleanup of completed workspace decisions. No operator credential
goes in the configuration. Deploy all servers before enabling this role.
Remove the setting before rollback. Older servers ignore the optional
receipt fields and deletion choices. Check the backlog after reactivation.

Point the runtime only at a receiver supporting the [pinned workspace
contract](chat/14-guild.md#availability). Verify the deployed commit on
each receiver before enabling publication. The draft number alone does
not establish support for model labels or name-only skills.
Missing or invalid settings hide the page. The worker uses `GUILD_CONFIG_PATH`
independently.
It points to a mounted JSON secret file read once at startup, at most 16 KiB.
Use one object with unique field names and string values.

| Field | Value |
| --- | --- |
| `url` | Absolute HTTPS base URL without credentials, query or fragment |
| `runtime_id` | Workspace runtime identifier (`rtm_` and a lowercase ULID) |
| `service_account_id` | NyxID service account OAuth client ID (`sa_` and 24 lowercase hex digits) |
| `service_account_secret` | Corresponding client secret (`sas_` and 64 lowercase hex digits) |
| `signing_secret` | Push signing secret (`whsec_` and standard base64 for 24–64 bytes) |
| `previous_signing_secret` | Optional previous push signing secret in the same format during rotation |
| `runner_client_id` | Optional public OAuth client ID for the computer runner (1–128 ASCII letters, digits, dots, underscores or hyphens). Use a separate registered public client, outside the reserved page namespace. |

Add `runner_client_id` only after every serving replica runs a version that
understands it. Older parsers reject unknown fields and disable the integration.
Without it, computer setup is hidden on the page and in chat. The runner uses
the same `url`, which must be reachable from users' computers, and the NyxID
issuer named in that client's tokens. Neither address may require a secret.

Unset leaves Workspaces unavailable without an error. An unreadable, missing,
oversized, incomplete or malformed file disables Workspaces for this process.
Startup and sign-in continue. The error identifies only the invalid field,
or `GUILD_CONFIG_PATH` for file and structural errors. Never log paths,
values or parser diagnostics. Configuration alone grants no access.
[Withdraw shares](chat/14-guild.md#registration-and-withdrawal) and wait for
archive before removing this setting. Outstanding shares produce one startup
warning with a count and continue to block erasure.

### Engine and diagnostics

The default NyxAgent assistant introduces **no environment variable**. Its catalog
slug `llm-nyx` and default-on feature flag `assistant:nyxagent-engine` are code-level
configuration. The catalog row provides the upstream base URL. Readiness reports
its required authentication settings; see [NyxAgent engine](chat/08-nyxagent-engine.md).
Existing encryption-provider settings protect its per-conversation assistant credentials. Chat acknowledgements and access modes
introduce no environment variables; permissions are stored per conversation.

The standalone remote credential accept routes are backend-served. In split
frontend/backend deployments, reverse proxies must route
`/nodes/{node_id}/credentials/pending/{pending_id}/accept`,
`/nodes/credentials/pending/{pending_id}/fan-out/accept`, and
`/credential-accept/assets/*` to the backend. Frontend callers build the
absolute accept URL from `runtime-config.api_base_url`; see
[RELEASE_INTEGRITY.md](RELEASE_INTEGRITY.md#standalone-accept-page).

## Database

| Variable | Default | Description |
|----------|---------|-------------|
| `DATABASE_MAX_CONNECTIONS` | `10` | Connection pool max size |
| `DATABASE_STALL_RESTART_ENABLED` | `true` | Enables [lease-controlled withdrawal and restart](DEPLOYMENT.md#mongodb-pool-saturation). With `false`, probes and diagnostic logs continue without lease acquisition, admission changes or restarts. |
| `NYXID_TEST_DATABASE_URL` | unset; probes `127.0.0.1:27018`, then `127.0.0.1:27017` | Backend test-only MongoDB URI; authoritative when set, nonblank and pinned for the test process. An unusable override fails instead of falling back. The harness creates/drops isolated per-test databases; transaction tests require a writable replica set or mongos. |

## Billing Meter and Lago Sink

NyxID writes a durable `usage_meter` ledger, can push finalized rows into Lago, and keeps wallet and entitlement state fresh with signed Lago webhooks plus the periodic reconcile sweep as a backstop.

| Variable | Default | Description |
|----------|---------|-------------|
| `BILLING_ALLOCATIONS_ENABLED` | `false` | Authoring capability for exact credit allocations, service/group ceilings and reclaim during holds. Enable only after upgrading every API replica and billing worker; see the allocation rollout contract below. Does not disable enforcement on existing allocations. Recipient schedules additionally require `billing:recipient-schedules-v1` fleet readiness. |
| `BILLING_ENABLED` | `false` | Enables platform usage capture and the prepaid wallet charging gate. When Lago is configured, owner wallets are provisioned idempotently on startup backfill, wallet access, registration best-effort, and first proxy use. |
| `BILLING_SANDBOX_USAGE_INGEST_ENABLED` | `false` | Enables raw Sandbox custody and receipt reads. Requires a producer namespace. |
| `BILLING_SANDBOX_USAGE_PRODUCER_NAMESPACE` | *(unset)* | Exact namespace allowed for the configured Sandbox producer. Owner issuers use `JWT_ISSUER`. |
| `BILLING_SANDBOX_USAGE_DEBIT_ENABLED` | `false` | Enables prospective Sandbox charges. First [publish a policy](CMA_BILLING.md#publishing-a-usage-policy) and wait for it to take effect. Startup requires ingest, a producer namespace, billing, a positive reconciliation interval, a configured Lago client and `BILLING_FAIL_CLOSED=false`. If a debit check against the database or Lago fails, the server starts with debit paused. The worker leaves events untouched and retries the full check at least one second after each failure. Charges resume automatically when all checks pass. See [fleet activation, first epoch cutoff and rollback preflight](CMA_BILLING.md#rollout-and-remaining-launch-work). Turn debit off on every server before downgrading. The first financial application establishes the permanent compatibility floor. |
| `LAGO_API_URL` | *(empty)* | Lago API URL for the P2 sink. May include or omit `/api/v1`. |
| `LAGO_API_KEY` | *(empty)* | Lago API bearer key for NyxID-to-Lago calls; redacted from config debug output. |
| `LAGO_PLAN_CODE` | `starter` | Lago plan code used by owner wallet provisioning/backfill when creating the owner's subscription. |
| `LAGO_PAYMENT_PROVIDER_CODE` | *(empty)* | Links newly provisioned customers to a payment provider for Lago-managed checkout. Leave unset when provisioning a Stripe purchase wallet. Legacy checkout requires a linked provider. |
| `BILLING_STRIPE_PURCHASES` | *(empty)* | Untaxed prepayment settings as JSON: `mode`, `account_id`, `portal_configuration_id`, `offer_version`, `unit_amount_minor`, `maximum_subtotal_minor`. Unknown keys (including purchase-tax settings) are invalid. Enrollment is per wallet. See [Stripe-owned credit purchases](BILLING_OPERATIONS.md#stripe-owned-credit-purchases). |
| `BILLING_STRIPE_CHECKOUT_BUYER_DETAILS` | `false` | Optional Flow B company/UEN and tax-ID collection on newly created orders. Stored per-order parameter versions govern recovery. Upgrade every replica before enabling and obtain separately authorized live Stripe Sandbox form/receipt evidence. See [buyer details in Checkout](BILLING_OPERATIONS.md#optional-buyer-details-in-checkout). |
| `BILLING_AUTO_SG_GST_TAX_ASSIGNMENT` | `false` | Enables prospective Singapore usage-tax readiness and conditional customer assignment. Unresolved country policy blocks new wallet-funded usage and quotes; benefit-only funding and admitted settlement retain their contracts. See [country readiness](BILLING_OPERATIONS.md#prospective-singapore-country-tax-readiness). |
| `BILLING_AUTO_SG_GST_TAX_CODE` | *(empty)* | Explicit existing Lago tax code authorized for conditional assignment. Independent of invoice-presentation `BILLING_SG_GST_TAX_CODES`. |
| `BILLING_AUTO_SG_GST_EXPECTED_RATE_PERCENT` | *(empty)* | Positive exact decimal percentage, at most 12 fractional digits; must match the live tax definition and conditional provider guard. |
| `BILLING_AUTO_SG_GST_SELLER_ENTITY_CODES` | *(empty)* | Comma-separated allowlist of Singapore GST seller billing-entity codes. Missing/invalid policy remains unresolved with zero assignment. |
| `LAGO_CUSTOMER_TAX_ASSIGNMENT_API_KEY` | *(empty)* | Dedicated Lago bearer credential for the conditional extension, redacted from configuration debug output. |
| `LAGO_CUSTOMER_TAX_ASSIGNMENT_SECRET` | *(empty)* | At least 32-byte secret for `X-NyxID-Customer-Tax-Assignment-Key`, separate from the Lago bearer credential; redacted from configuration debug output. |
| `NYXID_BILLING_STRIPE_TEST_ENDPOINT` | *(unset)* | Isolated synthetic-provider testing only: debug builds with `ENVIRONMENT=development` accept an explicit `http://127.0.0.1:<nonzero-port>/v1/` URL without userinfo, query or fragment. Other supplied values and all release/production overrides are rejected. Unset uses the pinned public Stripe API. |
| `BILLING_STRIPE_PURCHASE_KEY` | *(empty)* | Stripe API credential for the configured account and mode. |
| `BILLING_STRIPE_PURCHASE_WEBHOOK_SECRET` | *(empty)* | Endpoint signing secret for `/api/v1/webhooks/stripe-billing`. |
| `BILLING_STRIPE_PURCHASE_PREVIOUS_WEBHOOK_SECRET` | *(empty)* | Retiring signing secret during a Stripe webhook secret rotation. |
| `BILLING_LAGO_EXTERNAL_PURCHASE_SECRET` | *(empty)* | Shared secret for the Lago external purchase extension in addition to Lago API authentication. |
| `LAGO_WEBHOOK_SECRET` | *(empty)* | Lago webhook verification secret for `POST /api/v1/webhooks/lago`; redacted from config debug output. Required to accept Lago-originated wallet/subscription updates. |
| `BILLING_RECONCILE_INTERVAL_SECS` | `300` | Reconcile sweep interval. Set `0` to disable event push/reconcile sweeps. |
| `BILLING_RATE_CACHE_TTL_SECS` | `900` | Maximum age of read-only price and per-owner tax profiles used for reservation sizing. A missing or older rate rejects a billable request before forwarding. The reconcile sweep mirrors the Lago plan's standard charges into the cache each cycle (and once at startup), so the default works when the sweep is enabled; raise it only when `BILLING_RECONCILE_INTERVAL_SECS=0`. |
| `BILLING_RESERVATION_ABANDON_SECS` | `600` | Grace before never-forwarded reserved rows are marked `abandoned`. |
| `BILLING_DEFAULT_OVERDRAFT_CAP_CREDITS` | `0` | Default overdraft cap copied to newly provisioned wallets unless an admin sets the global default on `/admin/billing` (Settings), which then wins. Existing wallets keep their cap. The shared-store reservation gate enforces the wallet's cap atomically. |
| `BILLING_FAIL_CLOSED` | `false` | Incident kill switch. When `BILLING_ENABLED=true`, rejects billable forwarding even when Lago is healthy; when billing is disabled it has no effect. |
| `BILLING_RESALE_ENABLED` | `false` | Explicit opt-in for the dormant catalog resale layer. Resale still also requires `ServiceBilling.resale_billable=true` and final `CredentialClass::NyxidManagedMaster`. |

Raw Sandbox usage requires the explicit
[raw schema migration](CMA_BILLING.md#raw-usage-evidence). It installs the
stream owner index and completes the historical owner backfill before it
publishes the readiness marker.

Platform-key access and lane pricing add no environment variables. The existing
`PLATFORM_SERVICE_RATE_LIMIT_PER_SECOND` / `PLATFORM_SERVICE_RATE_LIMIT_BURST`
gate applies to all final platform-key traffic, including provider-linked services.
Restricted grants are checked against the live catalog on every execution.

`billing.byok_pricing` and `billing.platform_key_pricing` select independent prices
by final credential class. With either lane present, a missing lane is free and a
synced matching lane supersedes legacy platform pricing. Pending/failed matching
lanes use legacy pricing until synchronization succeeds. No lanes keeps legacy
behavior. `NoAuth` has no lane charge. The existing billing feature flag, wallet
rollout, Lago configuration and reconcile interval still govern charging and sync.
Each lane owns `platform_svc_{slug}_byok` or `platform_svc_{slug}_pk` on
`LAGO_PLAN_CODE`; clearing persists cleanup until both charge and cache are removed.
Resale is unchanged and independently gated by `BILLING_RESALE_ENABLED`.
See [platform keys and inference](PLATFORM_KEYS_AND_INFERENCE.md).

### Merchant tax configuration and bills

Lago owns taxes; NyxID reads a per-owner `billing_tax_profiles` cache containing
resolved charge/plan/customer/billing-entity rates. `BILLING_RATE_CACHE_TTL_SECS`
also controls tax freshness; no additional environment variable is required.
Provisioning, customer/subscription notifications, plan/price invalidation and
the bounded reconcile sweep keep it current. A missing/stale profile triggers
one inline refresh with a five-second total provider timeout outside admission
transactions. Failed attempts are persisted and suppress inline retries for 30 seconds,
including cold profiles. Provisioning, webhook and reconcile refreshes bypass this
backoff. After a failed refresh, wallet-funded
admission fails closed. Fully allowance/grant-funded admission needs no profile.
Verified empty taxes mean zero tax; failure-only cache records never do.
For duplicate plan charges sharing a metric, NyxID conservatively uses the
highest summed tax rate; provider refresh reconciles the difference. Percentage rates use exact decimal parsing
with up to 12 fractional digits, matching `Credits` precision; negative,
malformed or more precise rates fail closed rather than being rounded silently.

Wallet holds and settlement include tax on the pre-tax wallet share; Lago events
retain only pre-tax quantities. Half-up settlement and upward admission rounding
use exact picocredits. Provider fee/tax cent rounding is trued up by existing
`external:lago` refresh adjustments. Top-up invoices remain untaxed; grants and
allowances never reach Lago and are not taxed.

Deploy all replicas **before** ops assign customer taxes. Existing rows without
tax fields settle pre-tax; there is no backfill or tax migration fence.
[Billing operations](BILLING_OPERATIONS.md) documents manual merchant organization
flag overrides, precedence and personal-vs-org resolution, and the customer-level
Singapore GST / overseas 0% procedure. The personal Billing page reads Lago's
current bill and finalized subscription invoices through `/billing/bill` and
`/billing/invoices`; both APIs also accept an authorized `owner_id`.

### Billing flag matrix

`BILLING_ENABLED`, `BILLING_RESALE_ENABLED`, and `BILLING_FAIL_CLOSED` are independent. `BILLING_ENABLED` controls platform metering, wallet provisioning, and the reservation gate; it does not implicitly enable catalog resale. `BILLING_RESALE_ENABLED` controls only the resale ledger layer, and `BILLING_FAIL_CLOSED` is consulted only when `BILLING_ENABLED=true`.

| `BILLING_ENABLED` | `BILLING_RESALE_ENABLED` | `BILLING_FAIL_CLOSED` | Effective behavior |
|---|---|---|---|
| `false` | `false` | `false` | Billing is dark: no platform or resale `usage_meter` rows and no wallet gate. |
| `false` | `false` | `true` | Same as above; the fail-closed switch is inactive while billing is disabled. |
| `false` | `true` | `false` | Resale shadow capture only for an eligible NyxID-managed credential. There is no wallet provisioning or reservation gate. |
| `false` | `true` | `true` | Same resale shadow-capture mode; the fail-closed switch remains inactive. |
| `true` | `false` | `false` | Platform metering and wallet reservation are active; catalog resale is off. |
| `true` | `true` | `false` | Platform metering and eligible catalog resale are both active and cross the same durable settlement boundary. |
| `true` | `false` | `true` | Billable forwarding is stopped with a billing-provider error. Use only as an incident kill switch. |
| `true` | `true` | `true` | Same stop behavior; no platform or resale request is forwarded. |

The Lago client is configured only when both `LAGO_API_URL` and `LAGO_API_KEY` are non-empty. With `BILLING_ENABLED=true`, `BILLING_FAIL_CLOSED=false`, and no Lago client, existing chargeable wallets degrade to unreserved meter-only capture and missing wallets cannot be auto-provisioned. `LAGO_WEBHOOK_SECRET` is independent of outbound client configuration: it authenticates inbound `/api/v1/webhooks/lago` calls and must be set to accept wallet or entitlement updates. `LAGO_PLAN_CODE` selects the subscription created during provisioning; `BILLING_RECONCILE_INTERVAL_SECS=0` disables both usage push and settlement recovery sweeps.

Admins may set an exact `credits_per_unit` price in a catalog service's `billing.platform_pricing` block. NyxID owns those prices and synchronizes a stable `platform_svc_{slug}` sum metric plus its standard charge onto `LAGO_PLAN_CODE`. Lago plan updates always round-trip the complete plan and every existing charge because `PUT /plans/{code}` replaces the charge array; existing charge ids and unrelated pricing must never be omitted. The saved row records `pending`, `synced`, or `failed`; failed and pending updates are retried by the reconcile sweep. Traffic switches to the service-specific metric only after synchronization succeeds, so a partial Lago update cannot silently apply a stale local price. Clearing a price immediately restores the legacy metric and persists a cleanup marker until the NyxID charge is removed and the local rate-cache row is marked `retired_at` (retained for historical usage pricing). Catalog services without `platform_pricing` continue using the legacy plan-authored platform metric and rate.

Credit benefits use five base financial/policy collections. A separate `credit_allocation_requests` collection stores durable actor-scoped request snapshots for retry-safe issuance; it does not hold funds. `credit_grants` stores one attributable row per recipient. `credit_schedules` stores recurring credit policy, and `credit_schedule_periods` stores derived calendar walk progress. Recipient schedules retain durable individual anchors in `credit_schedule_recipients`; `credit_schedule_recipient_scans` stores disposable discovery progress. `usage_allowances` stores recurring free-unit definitions. `usage_allowance_periods` stores each owner's consumption and reservations for a UTC window. Platform admins manage grants, schedules, and allowances under `/api/v1/admin/credits`. Operators may read those admin endpoints. Operators with the Credits Manager role may issue and reclaim one-time allocations; schedules and allowance writes remain admin-only. Flagged users read active balances from `GET /api/v1/billing/grants` and `GET /api/v1/billing/allowances`. An authorized organization member may pass `owner_id` to read the organization's benefits. Wallet mutations remain restricted to organization admins.

All three benefits support four recipient kinds: `all_users` (all active person and organization wallets), `selected_users` with `target_user_ids` (specific person or organization wallets), `org_members` with `target_org_ids` (the personal wallets of active people with non-revoked membership in the selected organizations, including viewers), and `groups` with `target_group_ids` (active people's direct `User.group_ids` membership, without parent/child expansion). Organization-member and group-member benefits never fund an organization wallet. Select the organization under `selected_users` to fund its shared wallet instead. Exactly the matching list must be non-empty; all other lists must be empty. Each selected list accepts 1–500 unique ids; organizations must be active organization users and groups must exist. New org/group one-shot expansion is capped at 100,000 resolved recipients before any grants are written; use a schedule for larger populations. Overlapping organizations or groups produce one benefit per person. A kind change in a partial update must supply the matching list; omitted previous lists are cleared.

One-shot grants snapshot recipients at issuance and retain the selected organization/group ids as provenance. Calendar schedule periods freeze the kind and all target lists at claim time, then walk active recipients by user `_id`: organization memberships and users must have been created by the claim timestamp; group recipients use the user creation cutoff. Person signup and successful human sign-in catch up matching open calendar periods. Organization and group joins catch up open periods that target the committed membership. The ordinary worker or admin seeding opens each period. Membership revocation and user deactivation ahead of the cursor take effect while walking. Direct group membership has no join timestamp, so changes to an existing person's groups can affect calendar pages still ahead of the cursor; this is a policy/signup snapshot, not a historical copy of group membership. Recipient schedules continuously enroll eligible owners and renew from their individual UTC anchors. Signup, sign-in and qualifying joins can issue due recipient credits before worker discovery. See [recipient schedules and calendar catch-up](BILLING_EXACT_ACCOUNTING.md#recipient-credit-schedules). Allowances use live active organization membership and direct groups for both displayed balances and funding. Removal immediately prevents new matching, but existing `usage_allowance_periods` and already-admitted reservation settlement remain intact. An organization `owner_id` never matches either member kind.

The new provenance vectors default to empty when absent. This is an additive wire/storage change for upgraded replicas; older replicas cannot deserialize the new enum values. Upgrade all readers and writers before enabling the new target kinds, and migrate every persisted new-kind row before rolling back to older binaries.

An "all users" one-shot grant snapshots active person and organization owners at issuance. A calendar schedule takes that snapshot when it claims the UTC period, and a person who signs up or signs in later can receive that opened period's grant immediately. An "all users" allowance applies dynamically as each owner spends. A scheduled grant's UUID v5 `_id` is derived from the schedule ID, the period start, and the recipient ID. That `_id` is the disbursement identity. Period progress and leases do not decide whether NyxID paid a recipient. Retries converge on the same ordinary grant and the existing `grant-issued:{grant_id}` ledger key. Schedule catch-up uses the current window without backfilling elapsed credits. Only the worker and explicit admin seeding can open a calendar period. A paused calendar schedule finishes an open period but opens no later period; a paused recipient schedule issues nothing until resumed.

One-shot issuance journals at most 50 recipients inline to bound a platform-wide request. Scheduled walks use the reconcile sweep's recipient budget. Unjournaled grants remain unspendable until recovery confirms their issuance entries. Credit schedules use `BILLING_RECONCILE_INTERVAL_SECS`; they add no environment variable.

Credit allocation policies use the existing grant identity and exact Decimal128 credit fields. `BILLING_ALLOCATIONS_ENABLED=true` exposes authoring capability through `GET /api/v1/admin/credits/allocations/summary`. New clients use the dedicated `/allocations` and `/allocations/schedules` mutations so an older server returns an error instead of ignoring service ceilings. Upgrade and drain ALL old API replicas and billing workers before enabling the flag. This is an operator assertion, not automatic worker-version attestation. Turning it off later stops new authoring but does not remove existing ceilings or pending reclaim fences; never restart an older binary while such rows exist. The legacy revoke endpoint retains immediate-only behavior with the flag off and rejects held allocations without marking a pending request. Financial enforcement and recovery always honor persisted policies, regardless of this authoring flag.

Funding order is free allowance units, exact promotional grant credits (soonest expiry first), then exact wallet credits. The reservation gate holds estimated allowance units and grant value, but settlement applies actual metric quantity and releases any excess hold. Grant reservations admitted before expiry remain valid; otherwise expiry is checked at the instant of reservation. Calendar schedule and allowance daily windows start at 00:00 UTC, weekly windows at Monday 00:00 UTC, monthly windows on the first day at 00:00 UTC, and one-time allowances never reset. Recipient schedule windows instead follow each owner's anchor. Only the wallet-funded fraction of a finalized usage row is pushed to Lago. Fully benefit-funded rows are acknowledged locally, and Lago drift comparison sums that same wallet-funded decimal quantity, preventing grants or allowances from becoming a second invoice charge.

Purchased credits expire 365 days after the Lago wallet transaction settles. Lago v1.50 exposes a wallet-level `expiration_at`, but that expires the entire wallet at one instant and cannot represent independently rolling purchases, so NyxID performs FIFO per-purchase expiry from traceable `remaining_credit_amount` values (with a conservative legacy wallet-balance fallback) and debits Lago with `voided_credits`. A durable operation embedded in `billing_wallet` holds expiring credits out of availability, recovers a provider debit by its unique operation name after a crash, reads back the exact Lago balance, updates top-up history, and confirms every `topup_expired` ledger entry before clearing. The existing reconcile interval drives grant expiry and purchased-credit expiry; no new environment variable is required. Keep `BILLING_RECONCILE_INTERVAL_SECS` non-zero in production.

The intended production configuration is `BILLING_ENABLED=true`, `BILLING_FAIL_CLOSED=false`, both Lago client variables set, `LAGO_WEBHOOK_SECRET` set, a non-zero reconcile interval, and fresh rate-cache rows for every enabled metric. Set `BILLING_RESALE_ENABLED=true` only when catalog resale is intentionally offered. A rollout may use the resale-only shadow mode to inspect ledger quantities, but it does not enforce funding and must not be represented as charging.

Billing policy for public and relay paths:

- Public proxy (`/public/s/{slug}`) is block-not-meter. It has no `AuthUser`, API key, or wallet owner, so enabled anonymous endpoints cannot be combined with `ServiceBilling.resale_billable=true`; writes and runtime reads reject that shape with `AnonymousIncompatibleBilling` (`11304`) before forwarding.
- Public MCP (`/public/mcp`) is discovery-only. `tools/list` may describe safe anonymous endpoints, but `tools/call` returns `"Public MCP tool execution is not supported"` and never forwards traffic.
- Oracle relay (`/api/v1/oracle`) is explicitly exempt. Tasks run on user-supplied browser worker capacity; NyxID does not supply downstream model credentials, tokens, or paid compute on that path. If NyxID-hosted Oracle workers or NyxID-paid model capacity are introduced later, they must attach a `BillingRouteContext` before dispatch.

X channel billing also uses these controls. With `BILLING_ENABLED=true`, configure the `api-twitter` shared-OAuth request price (`billing.byok_pricing`), enable the billing feature flag for the intended owners, and configure X Activity webhook credentials. Billable channels require webhooks and stop before legacy DM polling. Successful account verification reads, delivered DM events, and individual outgoing DM requests use the existing funding and ledger paths. See [X channel billing](CHANNEL_BOT_RELAY.md#nyxid-channel-billing) for pricing, recovery and unknown-outcome reservations. Subscription cleanup for failed and deleted X channels retries every 60 seconds when `CHANNEL_POLL_INTERVAL_SECS=0`, including when customer billing is disabled.

Configure Lago to send webhooks to `<BASE_URL>/api/v1/webhooks/lago` with the same shared secret as `LAGO_WEBHOOK_SECRET`. NyxID verifies `X-Lago-Signature` over the raw request body before processing and uses `X-Lago-Unique-Key` only as metadata. Wallet events refresh the local wallet balance from Lago and clear accounted `pending_lago_debits`; subscription or entitlement events invalidate the local billing decision marker. The reconcile sweep remains enabled for missed or delayed webhooks unless `BILLING_RECONCILE_INTERVAL_SECS=0`.

`POST /api/v1/billing/wallet` provisions the owner in Lago and creates a local `billing_wallet` cache idempotently. For a Stripe-enrolled wallet, `POST /api/v1/billing/topup` opens Stripe Checkout for the quoted credit quantity. After Stripe confirms the payment, NyxID settles that quantity in Lago and verifies the balance. Legacy wallets obtain their hosted checkout through Lago's `POST /api/v1/wallet_transactions/{lago_id}/payment_url`. Personal owners manage their own wallets. Organization wallet management requires org admin access.

Before enabling paid top-ups for users, run a deployed sandbox verification:

```bash
nyxid billing verify-topup-flow --amount-credits 20 --open
```

The verifier defaults to 20 whole credits. See the [Add credits contract](BILLING_UI_GLOSSARY.md#4-add-credits-dialog) for purchase limits and replay behavior. Complete the Stripe sandbox checkout opened by the command. The verifier passes only when the reconciled wallet balance increases by exactly the paid amount and the checkout response is Stripe-backed.

Human operators can inspect defaults with `nyxid admin billing config show`,
prices with `nyxid admin billing service show <slug>` and
`nyxid admin billing rates --service <slug>`, and integrity with
`nyxid admin billing ledger verify --all`. Funding through
`nyxid admin credits grant issue` and managed execution reads through
`nyxid billing executions list|show` are covered in the
[native billing reference](../skills/nyxid/references/billing.md).

## JWT

Access, relay and service-account lifetimes accept integer seconds from 1 to
86,400. Stateful refresh accepts positive, representable integer seconds. Empty
variables use defaults and numeric values are trimmed; invalid values fail startup.
See [Token lifecycle security](SECURITY.md#credential-lifetime-configuration-and-explicit-client-logout).

| Variable | Default | Description |
|----------|---------|-------------|
| `JWT_PRIVATE_KEY_PATH` | `keys/private.pem` | Path to RSA private key PEM file |
| `JWT_PUBLIC_KEY_PATH` | `keys/public.pem` | Path to RSA public key PEM file |
| `JWT_ISSUER` | `BASE_URL` | Default token and discovery issuer. Pin during migration. Verification accepts this value, `BASE_URL` and `BASE_URL_ALIASES`. Client and catalog choices override it for client tokens and identity assertions. |
| `ISSUER_URL` | *(empty)* | One new HTTPS origin of this API that announces itself as issuer. Apps that use it get tokens naming it; all other addresses keep `JWT_ISSUER`. Also accepted like an entry of `BASE_URL_ALIASES`. Must differ from `BASE_URL` and must be an address no app has used before. New catalog services sign identity assertions with it. See [Domain migration](DOMAIN_MIGRATION.md#4-verify-and-release-clients-gradually). |
| `JWT_AUDIENCE` | `BASE_URL` | Default audience for NyxID access, refresh, delegated, service-account and relay access tokens. Client access audiences follow the chosen issuer if this value equals `JWT_ISSUER`. Verification accepts this value, `BASE_URL` and API aliases. ID-token client audiences and dedicated relay reply/callback audiences stay fixed. |
| `JWT_ACCESS_TTL_SECS` | `900` (15 min) | Access token lifetime in seconds |
| `JWT_REFRESH_TTL_SECS` | `604800` (7 days) | Rolling refresh-token lifetime; restarts on rotation. First-party account refreshes also require an unexpired session (see below) |
| `JWT_RELAY_REPLY_TTL_SECS` | `1800` (30 min) | Lifetime of the per-callback reply token issued with channel-relay inbound callbacks (see [CHANNEL_BOT_RELAY.md](CHANNEL_BOT_RELAY.md#reply-token)). Tokens authorize one send, scoped to one inbound message + conversation + agent. Repeated attachment downloads do not consume the send; edits require the consumed send token. |
| `JWT_RELAY_CALLBACK_TTL_SECS` | `300` (5 min) | Lifetime of the signed channel-relay callback JWT sent in `X-NyxID-Callback-Token`. |
| `JWT_RELAY_ACCESS_TTL_SECS` | `300` (5 min) | Lifetime of the `X-NyxID-User-Token` relay access token shipped to a bot callback URL. Kept short (vs. the 900s general access token) because it is a first-party bearer credential that leaves NyxID's trust boundary. It is usable only on proxy/LLM surfaces (rejected elsewhere), inherits the originating agent key's service/node allowlist, and is invalidated when that agent key is revoked. |
| `JWT_ASSISTANT_FORWARD_TTL_SECS` | `300` (5 min) | Legacy configuration retained for compatibility. Only rejection tests construct this retired token. |
| `SA_TOKEN_TTL_SECS` | `3600` (1 hour) | Service account token lifetime in seconds |

First-party account sessions have a **fixed 30-day absolute lifetime** from login
(`token_service::SESSION_TTL_SECS`, not an environment variable). Refresh rotation
updates `last_active_at` and issues a new refresh token with a fresh rolling TTL;
it does **not** extend the session's `expires_at`. Legacy first-party refresh tokens
without a session binding receive a single fixed 30-day anchor at their first
migration refresh. Neither ordinary activity nor `nyxid session refresh` bypasses
this cap. `nyxid session status|list --output json` exposes `session_expires_at`
and `refresh_expires_at`; status/list warn within three days of the absolute
expiry. For unattended work, authorize `nyxid login --agent-key` with suitable
scopes and key expiry: these credentials do not refresh, but remain subject to
the key's expiry, revocation and live permissions.

`POST /api/v1/auth/refresh` adds identifier-free `details.reason` values:
`refresh_expired`, `refresh_reused`, `refresh_revoked`, `refresh_not_found`,
`session_expired`, `session_revoked`, and `session_unavailable`. Status, error key,
numeric code and message are unchanged. `session_unavailable` includes a parent
removed by TTL cleanup; without its row the server cannot distinguish expiry
from removal. Other authentication failures retain their existing generic reason.
During rolling upgrades, clients must tolerate older replicas without these
specific reasons and avoid treating "expired or revoked" as confirmed expiry.

In development mode, RSA keys are auto-generated if the files do not exist. In production, you must provide pre-generated keys:

```bash
openssl genrsa -out keys/private.pem 4096
openssl rsa -in keys/private.pem -pubout -out keys/public.pem
chmod 600 keys/private.pem
```

## OAuth Broker Bindings (Optional, V2 hardening)

Header-forwarded mTLS for certificate-bound broker access tokens (RFC 8705 §3). DPoP support (RFC 9449), AAD-bound encryption, chain-follow retry, RFC 7662 introspection, and revocation webhooks need no environment configuration. Two broker hardening gates are default-off for compatibility while existing broker clients adopt sender constraints and admin provisioning. These env values are startup defaults only: platform admins can override or clear them at runtime through Admin → OAuth Clients → Broker Rollout Policy (`GET/PATCH /api/v1/admin/settings/broker`). A MongoDB override wins over the env default until it is reset to `null`; with no override and no env var, behavior remains default-off. The process that handles an admin update refreshes immediately. Other backend replicas refresh when their worker starts, then every five seconds. The snapshot has a 15-second maximum age (three refresh intervals), tolerating two missed polls. Fresh snapshots and gates already required by a stale snapshot add no per-request database commands. Consulting a stale permissive gate performs one inline policy read: success refreshes the snapshot using the read's start time; failure returns retryable `OAuthAuthorityUnavailable` (12900, HTTP 503), never a policy denial. Concurrent callers may each perform one read; later callers reuse the refreshed snapshot. The replica logs one error on becoming stale and one info on recovery. Authorization-code exchange loads the client before any policy refresh or code consumption. Non-broker clients and admin-provisioned, sender-constrained broker clients need no policy read, even with a stale snapshot. An unavailable policy read leaves the code usable for retry when an unknown gate affects that exchange. Administrative settings/client metadata continue to show the last observed settings.

CAE notification intents commit with revocation; receiver outages never block or roll back the revoke. The worker rebuilds the signed body from identifiers, pins validated public destination addresses with proxies and redirects disabled, retries demonstrably unsent failures and explicit rate-limit rejections with bounded backoff, and parks ambiguous sends as uncertain because the receiver contract does not guarantee deduplication. Delivered audit intents and CAE intents without a configured webhook are deleted; delivered CAE receipts and failed/uncertain effects expire after 30 days (plus MongoDB TTL cleanup delay), while outstanding work has no expiry. Integrity shows bounded counts by kind/state and the oldest outstanding age; failed/uncertain transitions emit one error log when acknowledged.

> **Revision resets:** One lower-revision read is ignored without renewing freshness. The same lower revision on two consecutive successful, non-overlapping reads confirms a store reset, which is logged at warn with both revisions. After a document deletion or revision reset, a healthy replica follows the stored state within two refresh intervals, without a restart. A failed read or an intervening current/newer revision clears the reset candidate. Once a reset is confirmed, responses from reads started before the confirming read are ignored regardless of their revision. Otherwise higher revisions still win regardless of arrival order.

| Variable | Default | Description |
|----------|---------|-------------|
| `MTLS_CLIENT_CERT_HEADER` | *(empty)* | HTTP header name carrying the URL-encoded client certificate PEM forwarded by an upstream mTLS-terminating reverse proxy. When set AND a broker token-exchange call (`POST /oauth/token` with `subject_token_type=urn:nyxid:params:oauth:token-type:binding-id`) carries that header, NyxID parses the cert, computes its SHA-256 thumbprint over the DER, and binds the issued access_token to it via the `cnf.x5t#S256` claim. The `mw/auth.rs` middleware then requires the same cert header on every API call using that token and rejects with 401 on mismatch. **OFF BY DEFAULT.** Operators MUST set this AND configure their proxy to strip the header from external requests before forwarding — otherwise an attacker can inject the header and forge a binding. Common values: `X-Client-Cert` (nginx with `proxy_set_header X-Client-Cert $ssl_client_escaped_cert;`), `x-amzn-mtls-clientcert` (AWS ALB), `x-forwarded-client-cert` (Envoy). DPoP (sent by the client itself, no proxy trust required) takes precedence when both headers are present. |
| `BROKER_REQUIRE_SENDER_CONSTRAINT` | `false` | Startup default for sender-constraint enforcement. When the effective value is `false`, legacy unpinned broker bindings continue to exchange as bearer-compatible credentials, while new bindings are pinned if the client presents DPoP or trusted mTLS during authorization-code exchange. When the effective value is `true`, NyxID refuses to mint an unpinned broker binding and refuses to exchange any existing unpinned binding. Flip only after broker clients send DPoP or trusted mTLS on both authorization-code and broker token-exchange calls. Runtime DB override wins over this env value. |
| `BROKER_REQUIRE_ADMIN_CAPABILITY` | `false` | Startup default for admin-provisioned broker capability. When the effective value is `false`, the legacy `urn:nyxid:scope:broker_binding` scope trigger and authenticated developer-app self-service `broker_capability_enabled=true` remain accepted for compatibility. When the effective value is `true`, broker capability requires the admin-managed `OAuthClient.broker_capability_enabled` flag: anonymous DCR broker scope requests are rejected, developer-app create/update can set the flag only for platform admins, and broker detection ignores the scope trigger. Ops migration: have a platform admin set `broker_capability_enabled=true` for the broker client through Admin → OAuth Clients (or `PATCH /api/v1/admin/oauth-clients/{client_id}`), verify it no longer depends on the scope trigger, then flip the runtime broker setting. Runtime DB override wins over this env value. |

## Rate Limiting

| Variable | Default | Description |
|----------|---------|-------------|
| `RATE_LIMIT_PER_SECOND` | `10` | Cluster-wide sustained request rate |
| `RATE_LIMIT_BURST` | `30` | Cluster-wide burst capacity and default per-IP limit |
| `RATE_LIMIT_PER_IP_PER_SECOND` | `RATE_LIMIT_BURST` | Maximum requests per client IP in each fixed one-second window. Accepts a positive `u32`. Unset, invalid or zero values use the configured burst capacity. |
| `PLATFORM_SERVICE_RATE_LIMIT_PER_SECOND` | `0` | Sustained requests/second per user for each platform-credentialed service. Defaults to `0` (disabled): enabling a cap on a shared credential is a deliberate operator decision taken after observing real traffic, so it never arrives with a deploy. |
| `PLATFORM_SERVICE_RATE_LIMIT_BURST` | `10` | Burst capacity per user for each platform-credentialed service. |
| `PLATFORM_REQUIRE_OPERATION_POLICY` | `false` | Initially false. The first true process observation persists a sticky platform-policy cutover marker before serving. Actor-addressed master credentials then require durable activation and live observed support; roster/drain declarations are advisory, with this env true locally and on every live generation, plus explicit policies on the conservative inventory of active master-capable catalog rows. Missing policy blocks readiness; an explicit empty policy is distinct and denies all operations. Expired siblings or changing this env to false do not undo cutover. See [activation and maintenance recovery](SECURITY_ROLLOUT_READINESS.md). Server-chosen surfaces retain their separate policy contract. |
| `TRUSTED_PROXY_IPS` | *(empty)* | Comma-separated reverse-proxy IPv4/IPv6 addresses or CIDR ranges. Bare addresses mean `/32` (IPv4) or `/128` (IPv6); IPv4-mapped IPv6 addresses are normalized to IPv4. **Only list proxies configured to overwrite client-supplied forwarded headers.** From an allowlisted peer, resolution prefers `CF-Connecting-IP`, then scans `X-Forwarded-For` right-to-left while skipping trusted proxy hops, then uses `X-Real-IP`, then the TCP peer. `CF-Connecting-IP` is the primary Cloudflare path because it does not depend on a complete proxy-hop list. The XFF fallback requires every hop to be listed, including Cloudflare's published IPv4 and IPv6 ranges when Cloudflare is in front; otherwise the rightmost unlisted Cloudflare edge becomes the apparent client and rate-limit key. Audit IPs (including login, MCP and node WebSocket requests) and strict public/device-login paths use the TCP peer when it is untrusted or the allowlist is empty. Only the global limiter retains its legacy XFF-first behavior while this setting is empty. Invalid entries are dropped with a warning. Until this is set behind an internal ingress, requester IP and country are unavailable and strict public per-IP buckets can collapse to the ingress peer. |
| `RATE_LIMIT_EXEMPT_IPS` | *(empty)* | Comma-separated client IPv4/IPv6 addresses or CIDRs exempt from the general per-IP and cluster-wide global request budgets. Matching requests consume neither budget and are admitted even when the global budget is exhausted. Invalid entries are dropped with a warning. This does not exempt authentication, account, API-key/agent, platform-service, public-proxy, device/login, or other dedicated protocol limits, nor connection capacity limits. |

Raising `RATE_LIMIT_BURST` also raises the per-IP limit while `RATE_LIMIT_PER_IP_PER_SECOND` is unset. Older servers ignore `RATE_LIMIT_PER_IP_PER_SECOND`, so set it together with a higher burst only once every server runs a version that supports it.

Deploy the resolver code before changing `TRUSTED_PROXY_IPS`. With an empty allowlist, audit entries behind ingress record the ingress peer. Setting the variable is the activation step: Cloudflare client attribution becomes verified, auth-device request/poll/preview limits key by the actual client, and the global limiter stops accepting forwarded headers from peers outside the allowlist.

`TRUSTED_PROXY_IPS` authenticates forwarding hops; it never grants a rate-limit
exemption by itself. To exempt an operator-controlled client, set
`RATE_LIMIT_EXEMPT_IPS=192.0.2.25,2001:db8:1234::/48` with that client's actual
addresses. Behind ingress, also configure `TRUSTED_PROXY_IPS` with the sanitized
forwarding hops. Do not use a shared ingress/NAT address as a client exemption
unless every client represented by that address is intended to be exempt.

Exemptions always use the TCP peer trust boundary, even when the general bucket
key still uses legacy forwarded-header behavior with `TRUSTED_PROXY_IPS` empty.
An untrusted peer cannot claim an exempt address in a forwarding header. A
trusted proxy must supply a usable client header: missing/malformed headers do
not fall back to exempting the proxy itself, and malformed intervening XFF hops
are not skipped to find an exempt prefix. Missing peer information never becomes
an exempt loopback address. IPv4-mapped IPv6 addresses normalize to IPv4.

Before enabling trusted proxy attribution in production:

1. Verify the ingress overwrites or strips all client-supplied `CF-Connecting-IP`, `X-Forwarded-For`, `X-Real-IP`, and `CF-IPCountry` headers.
2. Prefer the narrow actual ingress CIDR over broad private ranges. The example `10.0.0.0/8,172.16.0.0/12,192.168.0.0/16` is a starting point only when the ingress network cannot yet be narrowed.
3. Add every proxy hop needed by the XFF fallback. When Cloudflare is in front, include its current published IPv4 and IPv6 ranges as well as the private ingress range. Keep those ranges synchronized with Cloudflare. `CF-Connecting-IP` remains the preferred path because it is independent of this complete-hop requirement.
4. Confirm the origin cannot be reached around Cloudflare. If direct-to-origin traffic is possible, ensure it cannot reach an allowlisted ingress peer.
5. After enabling, initiate a device login while sending a forged `CF-Connecting-IP`, then confirm `/auth/device/preview` does not echo the forged address. Repeat with forged `X-Forwarded-For`, `X-Real-IP`, and `CF-IPCountry` values before treating requester attribution as verified.

For richer requester recognition, enable Cloudflare's **Add visitor location headers**
managed transform in the Cloudflare dashboard. NyxID reads `CF-IPCity`, `CF-Region`,
`CF-IPContinent`, and `CF-Timezone` only when the origin peer matches
`TRUSTED_PROXY_IPS`, under the same trust gate as `CF-IPCountry`. It intentionally
does not retain Cloudflare latitude, longitude, postal-code, or metro-code headers;
city and region are sufficient for a sign-in recognition check without storing more
precise location data. If the transform is disabled or a particular header is absent,
the approval screen degrades cleanly to country-only attribution. The ingress header
overwrite/strip checklist above still applies to every enabled location header.

## CLI Remote Pairing (Optional)

The `nyxid` CLI's wizard-style commands (e.g. `nyxid service add`, `nyxid api-key create`, `nyxid node register-token`) can hand off to a browser on another device via a short pairing code. Codes are 8 Crockford characters (~2^40 space) and live for 15 minutes; the backend keys the stored hash with an HMAC so a MongoDB snapshot alone cannot brute-force them offline.

| Variable | Default | Description |
|----------|---------|-------------|
| `CLI_PAIRING_HMAC_KEY` | legacy derivation from `ENCRYPTION_KEY`, then JWT PEM | Optional 32-byte hex override (64 hex chars) for pairing-code HMAC during legacy preparation. Replicas must share the same final domain key. A configured `HMAC_KEYSET_PATH` takes precedence; adopt the existing value before changing AES/JWT sources. |

### Key selection rules

When `HMAC_KEYSET_PATH` is configured, its pinned CLI-pairing value is authoritative. Without that file, legacy preparation picks the key using the first match:

1. `CLI_PAIRING_HMAC_KEY` if set (must be 64 hex chars).
2. Derived from `ENCRYPTION_KEY` via HMAC-SHA256 with domain-separated label `nyxid:cli-pairing-code-hmac-v1`. Stable across restarts and workers that share `ENCRYPTION_KEY`. This is the expected path for the local AES provider.
3. Derived from the **JWT private key** file contents via HMAC-SHA256 with a distinct domain-separated label (`...-hmac-v1:jwt`). Lets `KEY_PROVIDER=aws-kms` or `gcp-kms` deployments boot without requiring operators to configure `CLI_PAIRING_HMAC_KEY` up front — and because the same JWT PEM is deployed to every worker, this derivation is stable across a cluster (no sticky-session footgun).

If all three sources are missing, the backend refuses to start with a clear error message pointing at this section. In practice that branch is unreachable because the JWT private key is already required at startup.

### Explicit overrides and rotation

Explicit overrides can establish independent keys for a new deployment. On an existing deployment preserve the exact final domain keys. Independent adoption decouples their lifetime from AES/JWT sources; replacing a key with a different override is not a supported rotation protocol and fails the consistency pin.

Legacy derivation couples pairing and other domains to encryption/JWT sources. Adopt the unchanged independent keyset before rotating those sources; the durable consistency pin rejects accidental domain changes. See [key lifecycle preparation](security/KEY_LIFECYCLE.md).

## Independent HMAC keyset and JWT overlap

| Variable | Default | Description |
|----------|---------|-------------|
| `HMAC_KEYSET_PATH` | unset; unchanged legacy derivation with consistency check | Local JSON file, at most 4096 bytes, `version: 1`, with exactly six 64-hex fields: `cli_pairing`, `auth_device`, `audit_chain`, `assistant_action`, `billing_ledger`, `internal_dispatch`. Unix group/other permissions are rejected. Blank configuration is treated as unset. Authoritative when configured; no fallback on unreadable/malformed files. A majority-durable commitment pin rejects replacement. Export the existing final keys before JWT/AES source rotation using [the ordered preparation runbook](security/KEY_LIFECYCLE.md). This preserves keys; it is not arbitrary HMAC-key rotation. |
| `JWT_RETAINED_PUBLIC_KEY_PATHS` | empty | Comma-separated list of at most sixteen retained RSA public PEM paths; whitespace around entries and empty entries are removed. Active/retained RSA keys must be at least 3072 bits, the active pair must match, and duplicate key IDs (including the active key) fail startup. Verification requires RS256 and a known `kid`; JWKS publishes active and retained keys. Stage all readers before activating a new signer and retain verifiers through required token lifetimes/JWKS caches. External Machine-provider trust roots stay separate. |

## Product analytics and vendor erasure

The [operational analytics counters](TELEMETRY.md#operational-analytics-monitoring)
use the existing private `METRICS_BIND_ADDR` listener. No vendor key is needed
for HTTP product metrics. The analytics-enabled gauge describes the optional
relay separately. Keep the listener private and use a distinct Prometheus
scrape job for each deployment.

The production frontend's [anonymous public page-hit report](TELEMETRY.md#anonymous-public-page-hits)
uses the frontend nginx log and generated label inventory. It requires
`NYXID_PUBLIC_PAGE_HITS=true` on the frontend and is independent of the
PostHog destination.

| Variable | Default | Semantics |
|---|---|---|
| `NYXID_TELEMETRY_DSN` | unset | Backend PostHog ingestion key/project configuration. A configured destination never grants account/device permission; absent/false consent and pre-login events fail closed. |
| `NYXID_TELEMETRY_HOST` | `https://us.i.posthog.com` | Backend ingestion base URL for an explicit `NYXID_TELEMETRY_DSN`; self-hosters can override it. The built-in share-back destination uses its compiled host. The default does not establish a hosted deployment's location or contracts. |
| `NYXID_SHARE_ANALYTICS` | off | Enables the compiled analytics destination when no nonblank `NYXID_TELEMETRY_DSN` is supplied. An explicit DSN takes precedence. Consented web pageviews sent to the shared project include the hostname from the deployment's configured `FRONTEND_URL`. All dispatch permission gates still apply. |
| `NYXID_TELEMETRY_ERASURE_DESTINATIONS` | unset; empty inventory | JSON array of up to sixteen current/historical project APIs. Each object has only `id`, `api_host`, `project_id`, `personal_api_key`. `id` is 1–64 ASCII letters/digits/`-`/`_`, unique and not `unresolved`; `api_host` is an HTTPS origin without userinfo, path, query or fragment; `project_id` is 1–20 digits; the nonempty personal API key is at most 1024 bytes. Invalid configuration fails startup. Keys stay in runtime configuration; durable destination identities cannot be rebound to another project. Missing credentials leave erasure awaiting operator action; an empty list does not prove there is no historical vendor data. |

The erasure credential is a project API credential, not the ingestion DSN. Preserve historical destination coverage and verify vendor processing; queue/HTTP acceptance is not deletion completion. See [TELEMETRY.md](TELEMETRY.md) for account/device controls, withdrawal, dispatch reconciliation and manual erasure evidence. `DO_NOT_TRACK` and `NYXID_TELEMETRY=off` further deny CLI events; `NYXID_TELEMETRY=on` does not grant consent.

## Audit Log Hash Chain (Optional)

The pre-chain diagnostic counts rows with no `seq` field. At one snapshot
it counts the index entries matching `seq: null` and subtracts the matches
with a present sequence. If the snapshot expires or is unavailable, it
counts rows with an absent sequence directly. Both paths exclude explicit
nulls. Each manual check and each automatic run reads a fresh count.
Additional audit chunks in the same automatic run share that count.

Broker binding/consent revocations, administrator user creation, profile/role/status changes, password resets, email verification and session revocation, role and group creation/update/deletion and membership changes, and administrator invite creation/note edits/deactivation commit metadata-only audit intents with their source writes; the relay chains each stable event UUID once. Administrator profile edits retain the prior audit facts, including submitted display names and email values; avatar URLs retain origin/path while query strings, fragments and credential-bearing userinfo are removed. Required metadata is bounded to 16 KiB before mutation commits. Required audit strings retain byte-for-byte values up to their UTF-8 byte cap (identifiers/IP/key name 256, User-Agent 1,024, email/display name 512, sanitized avatar URL 4,096), including a visible `...[truncated]` suffix when shortened; request validation and stored account values are unchanged. Invite creation retains the code identifier and usage limit but redacts the redeemable code as credential material; freeform notes remain excluded from audit metadata. Old replicas retain their existing behavior, and rollback parks intents until a compatible worker returns.

Role assignment to all users, role deletion and group deletion are synchronous atomic operations. The tested operating envelope is at most 20,000 matching users (about 5 KiB each), 1,000 matching groups and 25 concurrent user updates per second across 1,000 users, with a 2 GiB WiredTiger cache and the default 60-second transaction lifetime. This is an operational recommendation, not a new API limit or a latency guarantee. Above that size or write load, use a maintenance window that pauses user mutations, or assign explicit user-id batches of at most 1,000 through the existing bulk API (each batch is a separately audited action); role and group deletion have no chunked mode. Retry a definite database-error response only after reducing contention: the transaction leaves no partial memberships or audit intent. Sustained contention at 100 updates/sec completed in local testing but caused hundreds of retries; it is outside the recommended live-write envelope.

NyxID audit-log rows created after this feature is enabled are tamper-evident. Each chained row carries `seq`, `prev_hash`, and `entry_hash`; `entry_hash` is an HMAC-SHA256 over a canonical encoding of the row content and the previous row's hash. The HMAC key stays in process memory and is never written to MongoDB, so a database-only attacker cannot recompute a valid chain after editing, deleting, inserting, or reordering chained rows.

| Variable | Default | Description |
|----------|---------|-------------|
| `AUDIT_CHAIN_HMAC_KEY` | *(derived from `ENCRYPTION_KEY`, then JWT private key)* | Explicit 32-byte HMAC key (64 hex chars) for audit-log hash chaining. Generate with `openssl rand -hex 32`. Existing explicit override for the audit domain. Preserve the exact existing key; replacing it invalidates retained chains and persisted fingerprints. Use independent keyset adoption before JWT/encryption source rotation. |

### Key selection rules

When `HMAC_KEYSET_PATH` is configured, its pinned audit value is authoritative. Without that file, legacy preparation picks the audit key using the first match:

1. `AUDIT_CHAIN_HMAC_KEY` if set (must be 64 hex chars).
2. Derived from `ENCRYPTION_KEY` via HMAC-SHA256 with the domain-separated `audit-chain` label.
3. Derived from the JWT private key file contents with the same domain-separated label.

Legacy rows without `seq` are not backfilled. The verifier reports them as `pre_chain_count` rather than claiming historical integrity. This v1 chain does not detect tail truncation: deleting the newest N rows leaves a valid shorter chain until `(head_seq, head_hash)` is anchored outside MongoDB.

## Billing Ledger Hash Chain (Optional)

Money-moving billing events (charged usage settlements, provider-confirmed top-up checkouts, paid credits landing on a wallet, grant issuance/consumption/expiry/revocation, and purchased-credit expiry) are journaled to the append-only `billing_ledger` collection with the same hash-chain construction as the audit log. The operational billing rows stay mutable by design; the ledger is what makes their money-moving history tamper-evident. Grant issuance is not spendable until its deduplicated ledger row is durable; consumption keeps its resource settlement lock until journal confirmation; issuance and terminal-event markers are retried by reconciliation. Purchased-credit expiry similarly retains its wallet operation until all per-purchase ledger rows exist. Verify via `GET /api/v1/admin/billing-ledger/verify`.

| Variable | Default | Description |
|----------|---------|-------------|
| `BILLING_LEDGER_HMAC_KEY` | *(derived from `ENCRYPTION_KEY`, then JWT private key)* | Explicit 32-byte HMAC key (64 hex chars) for billing-ledger hash chaining. Same key-selection rules as `AUDIT_CHAIN_HMAC_KEY`, with the domain-separated `billing-ledger` label, so the two chains never share a key even when both derive from `ENCRYPTION_KEY`. |

Ledger appends are best-effort relative to billing itself: a ledger write failure is logged and never fails or rolls back a settlement or top-up.

### Automatic verification

Both chains are re-verified automatically by a background sweep that walks the chain in rolling 10,000-entry chunks from a persisted cursor, wrapping back to seq 1 after passing the head so old regions are continuously re-covered. Any break is written to the per-chain `chain_verify_status` document (shown on the admin Integrity page), logged at error level every run until it clears, and the billing sweep additionally cross-checks the head anchor. `GET /api/v1/admin/chain-verification` returns the latest state; `POST /api/v1/admin/chain-verification/run` runs one chunk immediately.

Automatic runs share a renewable lease. Each starts with one chunk per chain.
The audit walk may continue for up to 64 chunks in total, pausing half a
second between chunks. It starts no extra work after three minutes or half
the interval, whichever comes first, or while at least half the configured
connection pool is in use. Drain, lease loss, a break or reaching the head
ends the walk after the current chunk. The Integrity page shows the last
full pass and the verified audit prefix relative to the observed head.

| Variable | Default | Description |
|----------|---------|-------------|
| `CHAIN_VERIFY_INTERVAL_SECS` | `3600` | Interval between automatic chain-verification runs and billing account-reconciliation passes. `0` disables both automatic runners (manual verify endpoints still work). |


Unlike the audit chain, the billing ledger detects tail truncation: the reconcile sweep anchors the ledger head `(seq, head_hash)` into the audit chain (event `billing_ledger_head_anchored`) whenever it advances, and the verify endpoint cross-checks the newest anchor against the surviving head. Deleting ledger tail entries past an anchor reports `tail_truncated`; hiding it would additionally require truncating the audit chain back past the anchor, destroying unrelated audit history. Each anchor is also written to the server log (`billing ledger head anchored`), so shipped logs form an external anchor outside MongoDB. Entries newer than the latest anchor (up to one reconcile interval, `BILLING_RECONCILE_INTERVAL_SECS`) remain inside the undetectable window.

## Social Login (Optional)

| Variable | Description |
|----------|-------------|
| `GOOGLE_CLIENT_ID` | Google OAuth client ID |
| `GOOGLE_CLIENT_SECRET` | Google OAuth secret |
| `GITHUB_CLIENT_ID` | GitHub OAuth client ID |
| `GITHUB_CLIENT_SECRET` | GitHub OAuth secret |

### Apple Sign In

Requires all four values. Create a Services ID and key at the [Apple Developer portal](https://developer.apple.com/account/resources/identifiers/list/serviceId).

| Variable | Description |
|----------|-------------|
| `APPLE_CLIENT_ID` | Apple Services ID (e.g. `com.example.nyxid`) |
| `APPLE_TEAM_ID` | Apple Developer Team ID |
| `APPLE_KEY_ID` | Apple Sign In key ID |
| `APPLE_PRIVATE_KEY_PATH` | Path to Apple `.p8` private key file |

## Telegram / Approval System (Optional)

| Variable | Default | Description |
|----------|---------|-------------|
| `TELEGRAM_BOT_TOKEN` | | Telegram Bot API token (from @BotFather) |
| `TELEGRAM_WEBHOOK_SECRET` | | Secret for verifying Telegram webhook callbacks |
| `TELEGRAM_WEBHOOK_URL` | | Public URL for Telegram webhooks (e.g. `https://auth.nyxid.dev/api/v1/webhooks/telegram`). Omit to use long polling mode. |
| `TELEGRAM_BOT_USERNAME` | | Bot username without @ (for link instructions) |
| `OPENAI_APPS_CHALLENGE_TOKEN` | | OpenAI plugin-portal domain verification token, served as plain text at `/.well-known/openai-apps-challenge` on the MCP host. Unset = 404 |
| `APPROVAL_EXPIRY_INTERVAL_SECS` | `5` | Interval between approval expiry sweeps (seconds) |

The approval system works without Telegram -- users can always approve/reject via the web UI. Telegram delivery requires `TELEGRAM_BOT_TOKEN`.

A missing global preference means approval is **Off**; owners choose **Writes only** or **All requests** in settings. This default has no environment toggle, and notification availability never suspends required approval. Storage, migration and rolling-upgrade behavior are described in [security rollout readiness](SECURITY_ROLLOUT_READINESS.md#required-approval-and-delivery).

**Telegram delivery modes:** When `TELEGRAM_WEBHOOK_URL` (and `TELEGRAM_WEBHOOK_SECRET`) are set, the backend registers a webhook with Telegram at startup. When only `TELEGRAM_BOT_TOKEN` is set (no webhook URL), the backend automatically falls back to `getUpdates` long polling -- ideal for local development without ngrok or tunnels.

## Hosted Connect Links

| Variable | Default | Description |
|----------|---------|-------------|
| `CONNECT_LINK_EXPIRY_SWEEP_INTERVAL_SECS` | `60` | Interval between sweeps that claim overdue app-bound connect links and dispatch `connect_link.expired`. Effective deadlines include the pinned OAuth/device finalization grace. This interval also controls recovery of interrupted [inbound trigger webhook deliveries](API.md#public-ingress). A value of `0` disables these sweeps. Query-time expiry remains active. |

The same interval schedules an independent [bot-link recovery and delivery sweep](CHANNEL_BOT_RELAY.md#tracked-bot-connection-links). Setting it to `0` disables background recovery for both link types; request-time reconciliation remains available. Bot links add no environment variable.

## Device Login Code Compatibility

| Variable | Default | Description |
|----------|---------|-------------|
| `AUTH_DEVICE_EIGHT_CHAR_CODES` | `true` | Issue eight-character public codes for installed app compatibility. All backend readers and writers must support the shared public-code namespace. Set `false` to restore prefixed v2 issuance during rollback. Legacy account requests always use eight characters. |
| `STAGING_QR_PRODUCTION_PUBLIC_KEY_PATH` | unset | On the staging API, path to the PEM containing the active production JWT **public** key. Enables verification of production approvals for staging device logins. See [staging QR rollout](DEVICE_LOGIN_PROTOCOL.md#production-ios-approvals-for-staging). |

When upgrading servers that predate public-code reservations, explicitly deploy
with this flag off, drain older servers, then enable it across the upgraded fleet.
Turning it off stops new eight-character v2 issuance but does not make older
binaries able to read outstanding v2 codes. Keep the compatibility readers during
rollback. See [ADR-015](ADR-015-auth-device-login.md) for the rollout order.

## Agent Key Login

| Variable | Default | Description |
|----------|---------|-------------|
| `AGENT_KEY_LOGIN_SWEEP_INTERVAL_SECS` | `60` | Sweep expired Agent Key login exchanges and revoke undelivered child credentials. Freshly created keys in abandoned exchanges are removed. `0` disables the sweep; poll/preview expiry cleanup remains active. Requests last 10 minutes and approval opens a 60-second delivery window. Requires transaction-capable MongoDB. |

## OAuth Token Refresh (Optional)

| Variable | Default | Description |
|----------|---------|-------------|
| `OAUTH_REFRESH_SWEEP_INTERVAL_SECS` | `600` (10 min) | Interval between proactive OAuth refresh sweeps. Also deletes channel-started `pending_auth` connections older than one hour. `0` disables both tasks (lazy proxy-time refresh still applies). |
| `CONNECTION_EXPIRY_NOTIFICATIONS` | `true` | Sends a one-time notification when an OAuth connection changes from healthy to unusable. Audit events are always recorded. |
| `OAUTH_REFRESH_SWEEP_WINDOW_SECS` | `900` (15 min) | How far ahead the sweep looks for expiring access tokens. Keep larger than the proxy-time 5-minute refresh buffer so the sweep wins for idle services. |

The backend refreshes OAuth access tokens two ways: **lazily** at proxy time (whenever a request arrives within 5 minutes of expiry) and **proactively** via this background sweep. The sweep keeps multi-connection OAuth access tokens (Google / Lark / GitHub BYO etc.) warm even for services that aren't proxied often, and surfaces a dead refresh token as `status: "failed"` promptly instead of on the user's next proxy attempt.

The sweep only refreshes the short-lived **access** token. It does **not** extend **refresh**-token lifetime, so it cannot prevent these re-auth causes:

- A Google OAuth app left in **"Testing"** publishing status expires its refresh tokens after 7 days regardless. Publish the app (Google Cloud Console → OAuth consent screen → Publish) to fix.
- A connection authorized before refresh tokens were issued (no `access_type=offline` consent) has no refresh token to use. Re-add the connection once to obtain one.

## HTTP Event Gateway

| Variable | Default | Description |
|----------|---------|-------------|
| `CHANNEL_EVENT_RATE_LIMIT_PER_SECOND` | `100` | Sustained event rate allowed per conversation across the cluster. |
| `CHANNEL_EVENT_RATE_LIMIT_BURST` | `200` | Per-conversation MongoDB token-bucket capacity. |
| `CHANNEL_EVENT_DEDUP_TTL_SECS` | `300` | TTL for successful channel and non-webhook trigger event IDs in the shared dedup collection. |

## Trigger Ingress

| Variable | Default | Description |
|----------|---------|-------------|
| `TRIGGER_RATE_LIMIT_PER_SECOND` | `10` | Sustained public ingress rate allowed per trigger. |
| `TRIGGER_RATE_LIMIT_BURST` | `20` | Per-trigger token bucket capacity. |
| `TRIGGER_PAYLOAD_MAX_BYTES` | `262144` | Maximum raw trigger request body size. |
| `TRIGGER_DELIVERY_RETENTION_HOURS` | `72` | Hours to retain encrypted webhook-target envelopes for durable dedup and replay. `0` disables payload storage/replay while metadata remains bounded to 72 hours. |
| `AUTOMATION_CONTINUATION_V2_ENABLED` | `false` | Enroll new assistant automation runs using `automation:coordinator-completion-v2` serving readiness. Recorded activation tolerates supported roster warnings; hard-unready runs use legacy behavior; disabling preserves enrolled work. No migration/startup mode. Inspect `GET /api/v1/admin/automation-continuations/readiness` (admin/operator). Disable and drain all v2 work before binary downgrade; see [Automations](NYXBOT_SCHEDULES.md#coordinator-completion-v2). |

Webhook-target dedup uses durable delivery records. Agent and notification targets use fenced claims in the shared MongoDB coordination collection. `CHANNEL_EVENT_DEDUP_TTL_SECS` controls how long a successful event ID remains deduplicated.

## Mobile Push Notifications (Optional)

| Variable | Default | Description |
|----------|---------|-------------|
| `FCM_SERVICE_ACCOUNT_PATH` | | Path to Firebase service account JSON file |
| `APNS_KEY_PATH` | | Path to APNs `.p8` private key file |
| `APNS_KEY_ID` | | APNs Key ID (from Apple Developer portal) |
| `APNS_TEAM_ID` | | APNs Team ID (from Apple Developer portal) |
| `APNS_TOPIC` | | APNs topic / iOS app bundle ID (e.g. `dev.nyxid.app`) |
| `APNS_SANDBOX` | `true` in dev, `false` in prod | Use APNs sandbox environment |

FCM and APNs are independent -- configure either or both. Push notifications are sent in parallel alongside Telegram. Invalid device tokens are automatically cleaned up when the push service reports them as unregistered.

## Verified Mobile Login Links (Optional)

Android uses the existing [Android App Links](#android-app-links) identity settings
below. iOS uses the existing `APNS_TEAM_ID` and `APNS_TOPIC` to serve
`/.well-known/apple-app-site-association`; the APNs push private key is not
required for that file.

The additive `app_verification_uri` in device-login responses requires an HTTPS
origin-only `BASE_URL`, a different `FRONTEND_URL` origin (scheme, host and port),
and a configured Apple (nonblank team + topic) or Android app-link identity.
Identity configuration alone does not verify that external associations work.
Its `/login/device?user_code=…` fallback redirects to the configured frontend
approval page; the backend returns 404 for a same-origin target to avoid a loop.
HTTP local development retains the ordinary web verification QR without a tap target. See the
[mobile app-link runbook](../mobile/docs/APP_LINKS.md) for rollout and device checks.

## SMTP (Registration verification)

| Variable | Description |
|----------|-------------|
| `SMTP_HOST` | SMTP server hostname |
| `SMTP_PORT` | SMTP server port, defaults to `587`. Port `465` uses implicit TLS. Other ports require STARTTLS, except port `1025` in development for Mailpit. |
| `SMTP_USERNAME` | SMTP authentication username |
| `SMTP_PASSWORD` | SMTP authentication password |
| `SMTP_FROM_ADDRESS` | Sender address for outbound email |

Set `SMTP_HOST` and `SMTP_FROM_ADDRESS` to enable password signup verification mail when `AUTO_VERIFY_EMAIL=false`. Set both credential variables if the relay requires authentication. The development Mailpit listener on port `1025` uses plaintext SMTP without credentials. Mailpit's Docker Compose inbox is at `http://localhost:8025`. Set `FRONTEND_URL` to the Studio origin reachable from the recipient's browser. Verification delivery is best effort and delivery failures are logged without the recipient or token. Password-reset delivery is an operator integration.

## Credential Nodes (Optional)

| Variable | Default | Description |
|----------|---------|-------------|
| `NODE_HEARTBEAT_INTERVAL_SECS` | `30` | Heartbeat ping interval to connected nodes |
| `NODE_HEARTBEAT_TIMEOUT_SECS` | `90` | Mark node offline after N seconds without heartbeat |
| `NODE_PROXY_TIMEOUT_SECS` | `30` | Timeout for proxy requests routed through nodes |
| `NODE_REGISTRATION_TOKEN_TTL_SECS` | `3600` | Registration token validity (1 hour) |
| `NODE_MAX_PER_USER` | `10` | Maximum nodes per user |
| `NODE_MAX_WS_CONNECTIONS` | `100` | Maximum concurrent node WebSocket connections per replica. This protects each process's file descriptors and memory. |
| `NODE_MAX_STREAM_DURATION_SECS` | `300` | Maximum duration for streaming proxy responses |
| `NODE_HMAC_SIGNING_ENABLED` | `true` | Enable HMAC request signing for node proxy requests |

## Proxy (Optional)

AWS SigV4 response caching is process-local. `CLOUD_RESPONSE_CACHE_TTL_SECS` defaults to `0`, which skips cache key computation and response capture. With a positive TTL, only complete 2xx responses up to `CLOUD_RESPONSE_CACHE_MAX_ENTRY_BYTES` (default 1 MiB) are cached. Known larger bodies bypass capture. If a body crosses the limit while reading, the proxy forwards the prefix and streams the remainder uncached. `CLOUD_RESPONSE_CACHE_MAX_ENTRIES` defaults to 256.

| Variable | Default | Description |
|----------|---------|-------------|
| `PROXY_MAX_BODY_SIZE` | `104857600` | Maximum request body size for authenticated proxy, MCP and channel-event routes in bytes (100 MiB). Direct and node-routed proxy requests share this raw-body cap; upgraded node agents advertise their capacity, while legacy agents are limited to 11 MiB because their WebSocket frame cap predates capacity negotiation. |
| `LLM_MAX_BODY_SIZE` | `10485760` | Maximum request body size for `/api/v1/llm/*` provider and gateway routes in bytes (10 MiB). |
| `PUBLIC_PROXY_MAX_BODY_SIZE` | `1048576` | Maximum request body size for anonymous public proxy and public MCP routes in bytes (1 MiB). |
| `PUBLIC_PROXY_RATE_LIMIT_PER_MINUTE` | `60` | Dedicated per-IP rate limit for `/public/s/{slug}/{path}` anonymous proxy requests. Honors `TRUSTED_PROXY_IPS` before trusting forwarded client IP headers. |
| `PUBLIC_MCP_RATE_LIMIT_PER_MINUTE` | `30` | Dedicated per-IP rate limit for `POST /public/mcp` anonymous MCP discovery requests. Honors `TRUSTED_PROXY_IPS` before trusting forwarded client IP headers. |
| `NYXID_PROXY_ALLOW_DEV_LOOPBACK` | `false` | Allow direct proxy connections to loopback for local development. Startup rejects this setting in production. |
| `PROXY_STREAM_IDLE_TIMEOUT_SECS` | `60` | Terminate a streamed proxy response if no chunk arrives within N seconds. For public HTTP proxy requests the same budget applies separately to forwarding through receipt of headers (504 on timeout) and to each pending upstream read. |
| `WS_PASSTHROUGH_MAX_CONNECTIONS` | `200` | Maximum concurrent WebSocket passthrough connections across the cluster. MongoDB capacity slots enforce the global cap. |

The ordinary direct HTTP proxy pool expires connections after 30 seconds of inactivity.
This limit applies only to idle connections. Each new HTTP or WebSocket connection resolves
and checks every downstream address before dialing. Literal IPs are checked at request selection.
Ordinary buffered HTTP requests follow up to five redirects on the same scheme, host and port.
A cross-origin redirect or a redirect for a one-shot upload comes back to the caller with its
Location. Operation-scoped calls keep their single-destination contract.

A platform Admin can approve a catalog-owned private destination. Check the service ID and its
base URL in the catalog, then run `nyxid admin catalog private-destination <service-id>`, or
send `{"approve_private_destination":true}` to `PUT /api/v1/services/{id}`. To revoke it,
add `--revoke` or send `false`. Approval covers that exact base URL. A change to the base
requires a fresh approval. Loopback also requires the development opt-in. The audit event
records the row ID and approval state.

On the first upgraded startup, NyxID approves eligible active catalog rows with private or
loopback IP literals, single-label names, or names ending in `.svc`, `.cluster.local`,
`.internal` or `.local`. When a public-looking name resolves privately, the server logs
the service ID and returns `Direct proxy destination is not permitted`. Check the row and
approve its catalog base if appropriate. User-chosen private endpoints use a credential node.
Node transfer and deletion release route bindings. A direct request after release checks its
destination when used. The Codex translator uses its fixed ChatGPT origin and the deployment's
configured forward proxy.

Other forwarding surfaces remain intentionally fixed and bounded: assistant direct/chat
requests are capped at 256 KiB, SSH exec JSON requests at 64 KiB, and Oracle consumer
and worker payloads at 16 MiB. Ordinary API JSON extractors retain the app-wide 1 MiB cap.
All manual forwarding limits return the structured `request_body_too_large` error (HTTP
413, code 11700) and state the effective byte limit.

## Archive draft compatibility

| Variable | Default | Description |
|---|---|---|
| `ZOHO_LARK_TRANSFER_PRERELEASE_DRAINED` | `false` | Acknowledge that older unreleased archive draft writers have stopped before proving matching historical transfer rows. Empty ledgers and resources with no matching legacy rows need no acknowledgement. This does not resolve ambiguous history or authorize another upload. See [Archive one Zoho Mail attachment in Lark Drive](API_DISCOVERY.md#archive-one-zoho-mail-attachment-in-lark-drive). |

## SSH Tunneling (Optional)

| Variable | Default | Description |
|----------|---------|-------------|
| `SSH_MAX_SESSIONS_PER_USER` | `4` | Maximum concurrent SSH tunnels, browser terminals, and exec operations per authenticated user across the cluster. MongoDB capacity slots enforce the cap. |
| `SSH_CONNECT_TIMEOUT_SECS` | `10` | Timeout for connecting to the downstream SSH target |
| `SSH_MAX_TUNNEL_DURATION_SECS` | `3600` | Maximum duration for a single SSH tunnel before forced close |

## Registration Gate

Invitation codes are controlled by the global `auth:invitation-code` feature flag under Admin > Feature Flags. It defaults to enabled; disable it for public registration. `INVITE_CODE_REQUIRED` is no longer read.

Signup reserves capacity for five minutes. The next reservation attempt for that
code atomically reclaims expired pending signups; no background sweep is needed
to make capacity available. Admin responses subtract expired reservations using
database time without rewriting the stored count; live reservations still hold
capacity. Redemption and account creation commit together. An
expired reservation may finish if it has not been reclaimed; after reclaim the
old signup cannot create an account. Session failures after account creation do
not refund a committed use. Legacy usages and counters are retained; only new
reservations carry the identity needed for automatic reclaim. During rollout,
old replicas retain their previous crash-compensation behavior. Rolling back
keeps the rows readable but suspends reclaim until an upgraded replica handles
the code again.


| Variable | Default | Description |
|----------|---------|-------------|
| `EMAIL_AUTH_ENABLED` | `false` | Show the email/password auth UI on `/login` and `/register` and accept `POST /api/v1/auth/register`. Defaults to **false**. Existing accounts, including prepared reviewer accounts, can use `/login?enable_email=true` to display the existing email/password login form without enabling email registration. This query parameter only controls form visibility; normal password, MFA and session checks apply. The self-host quickstart in `README.md` writes this to `true` automatically. The login API is never gated. Accepts: `true`/`1`/`yes`/`on` → enabled; anything else → disabled. |
| `AUTO_VERIFY_EMAIL` | `false` | Development convenience for new email/password registrations. Mark password signups verified at creation and skip generating a verification token and sending registration verification mail. |

## Channel Bot Relay

Channel relay is a first-class metadata-only gateway under ADR-013. See [CHANNEL_BOT_RELAY.md](CHANNEL_BOT_RELAY.md).

| Variable | Default | Description |
|----------|---------|-------------|
| `CHANNEL_RELAY_EDIT_RATE_LIMIT_PER_SECOND` | `10` | Rate limit per resolved outbound message for edits |
| `CHANNEL_RELAY_EDIT_RATE_LIMIT_BURST` | `20` | Burst capacity for edits per outbound message |
| `CHANNEL_RELAY_INITIATE_RATE_LIMIT_PER_SECOND` | `1` | Shared per-conversation proactive send rate, checked before authentication; deliberately lower than replies because unsolicited messages are a spam surface |
| `CHANNEL_RELAY_INITIATE_RATE_LIMIT_BURST` | `5` | Burst capacity for proactive sends, including retries/idempotent replays |
| `CHANNEL_MEDIA_MAX_BYTES` | `20971520` (20 MiB) | Maximum bytes per inbound download or outbound attachment; enforced while reading. Only `/channel-relay/send`, `/reply` and `/thread-reply` accept JSON up to `ceil(cap / 3) * 4 + 65536` bytes for base64; `/reply` and `/thread-reply` accept at least 2 MiB. |
| `CHANNEL_RELAY_CALLBACK_TIMEOUT_SECS` | `30` | HTTP timeout for agent callback requests |
| `CHANNEL_RELAY_MAX_BOTS_PER_USER` | `5` | Maximum bots per user across all platforms |
| `CHANNEL_RELAY_MESSAGE_TTL_DAYS` | `30` | TTL for `channel_messages` auto-cleanup |
| `CHANNEL_POLL_INTERVAL_SECS` | `30` | Interval for the generic channel poll sweep; `0` disables it. Only polling adapters participate. X has a 60-second minimum per bot; provider backoff and MongoDB leases can defer the next poll. Webhook channels are unaffected. |

## Oracle Relay

See [ORACLE_RELAY.md](ORACLE_RELAY.md) for the full design.

| Variable | Default | Description |
|----------|---------|-------------|
| `ORACLE_TASK_RETENTION_DAYS` | `30` | Days to retain terminal oracle tasks (prompt + response bodies) before MongoDB TTL expiry. Queued/dispatched tasks are never auto-expired. |

## Logging

| Variable | Default | Description |
|----------|---------|-------------|
| `RUST_LOG` | `nyxid=info,tower_http=info` | Tracing filter string |

### Drive and Workspace automatic editor activation

Drive and Workspace editor routing activates automatically at startup for recognized seeded catalogs. Startup preserves customized policies, maps, and provider requirements. Incomplete reconciliation of an exact legacy default returns HTTP 503/code 12300, `workspace_destinations_not_activated`; inspect the server's reconciliation warnings and service configuration. There is no activation environment variable. Before starting this release, verify all backend readers and participating/failover nodes support target routing and HTTP signature v2. See [Google Workspace OAuth](GOOGLE_WORKSPACE_OAUTH.md) for rollout, Google API prerequisites, and approval drift.


## Service-history database topology

All service-instance writes require transactions. Startup rejects standalone MongoDB before indexes or migrations. Use MongoDB 8 on a replica set or mongos. Bundled Compose creates authenticated `nyxid-rs` with a persistent internal keyfile and a primary-election initializer; backend startup waits for it. Local host connections to Compose use `directConnection=true`; external databases must use their actual replica-set/mongos URI. Existing data volumes require a coordinated backup and maintenance migration; see [SERVICE_HISTORY.md](SERVICE_HISTORY.md#mongodb-deployment-prerequisite). There is no new history environment variable or TTL.

### Exact billing cutover (0.34.0)

`BILLING_EXACT_CUTOVER_DRAINED=true` is a one-time operator acknowledgement
required before the background task migrates existing wallets/grants. Pending
cutover returns 503 for billed admission and pauses money sweeps; the server and
nonbilling traffic continue serving. Drain all old billed requests and stop
pre-v2 servers/reconcilers first. The acknowledgement and
migration completion are durable; new replicas/restarts resume without the flag.
Fresh databases need no acknowledgement. Do not restart old writers after
cutover. See [Exact accounting](BILLING_EXACT_ACCOUNTING.md#d5-cutover-and-operations).

### Machine node process environments

The backend's official updater-image verifier retains authenticated TUF rollback
floors separately from node credentials. `NYXID_SERVER_TUF_STATE_DIR` selects an
absolute private durable directory; native default is `$HOME/.nyxid/server-tuf`
(`%USERPROFILE%` on Windows). The backend image sets `/var/lib/nyxid/tuf` and
production Compose mounts the named `backend_tuf` volume there. Provision the
directory mode0700 owned by the backend UID, under trusted parent directories.
With a read-only root filesystem mount only that private durable directory
writable. Keep it across restarts/upgrades; do not restore an older copy or use
ephemeral storage. Permission, configuration and authenticated-state failures
disable verified updater guidance without accepting an unverified image tag.
The native CLI's distinct override is `NYXID_TUF_STATE_DIR`; the Docker companion
uses the private update volume's `tuf/` directory. See [RELEASING.md](RELEASING.md#accepted-provenance-and-authenticated-time).

Machine execution itself adds no backend credential environment variables;
the updater-image verifier uses the trust-storage setting described above.
The machine container reads `NYXID_NODE_TOKEN` only during first registration (omit it for
pairing), and `NYXID_NODE_URL` selects the existing node WebSocket endpoint.
The entrypoint removes the registration token before starting the daemon.
`NYXID_PROFILE` keeps the existing CLI profile convention.

The supervisor sets `CUA_DRIVER_RS_TELEMETRY_ENABLED=false` for every cua child.
`DISPLAY`/`XAUTHORITY` are passed only to browser/cua children, never command
children. `NYXID_BROWSER_SOCKET` identifies the protected native-messaging
socket inside the managed browser process; it contains no credential and is
not inherited by agent commands.

Every machine command receives a fresh local `NYXID_GATEWAY_TOKEN` and
`NYXID_GATEWAY_URL=http://127.0.0.1:<ephemeral-port>`. The token is job-bound,
redacted from output, and expires at completion. Granted SDK services also get
`OPENAI_BASE_URL`/`OPENAI_API_KEY`, `ANTHROPIC_BASE_URL`/`ANTHROPIC_API_KEY`, or
`XAI_BASE_URL`/`XAI_API_KEY`, with the local token in place of a provider key.
Git receives gateway URL rewrites and headers through process-only
`GIT_CONFIG_COUNT`, `GIT_CONFIG_KEY_n`, `GIT_CONFIG_VALUE_n`. Nothing writes
these settings to a global or repository config. No NyxID or provider
credential is inherited or copied to the command environment. See
[MACHINE_NODES.md](MACHINE_NODES.md).

## Contextual encryption writer cutover

| Variable | Default | Startup semantics |
|---|---|---|
| `CONTEXTUAL_RECORD_WRITES` | `false` | Accepts exactly `true`/`false` or `1`/`0`; other values fail startup. Enabling requires `CONTEXTUAL_RECORD_WRITERS_DRAINED=true` or `1`. Converted writers use supported legacy storage while off and contextual storage while on; configured-header writes require activation. |
| `CONTEXTUAL_RECORD_WRITERS_DRAINED` | no acknowledgement | Startup-only operator assertion, read when contextual writes are enabled. Exactly `true` or `1` permits activation; absent/other values reject activation. It does not discover, stop or fence old binaries. |
| `ALLOW_LEGACY_RECORD_READS` | `true` | Accepts exactly `true`/`false` or `1`/`0`; other values fail startup. Disabling requires contextual writes on. It controls converted adapters, not every raw crypto call or backup dependency. |

`ALLOW_LEGACY_RECORD_READS`
controls legacy decoding in converted contextual-encryption field adapters.
Converted Node, MFA, saved-login, provider credential and connector continuation adapters consume it. Set `false` only after
an authenticated migration/readiness pass and coordinated old-reader/writer
drain. A mutable database version marker cannot re-enable legacy decoding when
this trusted setting is false. This switch does not retire unconverted fields,
old provider keys or backups. No production cutover has been performed by the
remediation work.

### Reader-first procedure

`CONTEXTUAL_RECORD_WRITES` defaults to `false`. Converted encrypted-field writers preserve the exact legacy encrypted format
and omit contextual version markers during reader staging. Node registration,
rotation, transfer and managed activation use that compatibility path. All configured default-header writes require writer cutover and never fall back to new plaintext storage. Static startup catalog seeds keep their compatible plaintext form while contextual writes are off and use record-bound encrypted storage when they are on.
Existing legacy readers remain available through `ALLOW_LEGACY_RECORD_READS=true`.

Startup validates both settings together. The supported modes are:

| `ALLOW_LEGACY_RECORD_READS` | `CONTEXTUAL_RECORD_WRITES` | Mode |
| --- | --- | --- |
| `true` | `false` | Compatible reader staging (the default). |
| `true` | `true` | Contextual writes and migration; drained acknowledgement required. |
| `false` | `true` | Strict readers; drained acknowledgement and completed authenticated inventory readiness required. |
| `false` | `false` | Rejected at startup: compatible writers would create ciphertext this process cannot read. |

The startup mode check does not establish migration readiness or cloud key-version
retirement evidence. Those require the authenticated final inventory checks.

Activating `CONTEXTUAL_RECORD_WRITES=true` requires the explicit startup
acknowledgement `CONTEXTUAL_RECORD_WRITERS_DRAINED=true`. Deploy compatible readers
with writes off, stop and drain all old application/background/CLI writers, verify
that no old binary will restart, then activate on the compatible fleet. This is an
operator-controlled drained cutover, not automatic mixed-version enforcement or a
zero-downtime guarantee. Once any v3 value exists, rollback to an old reader is
unsupported. Roll back only to a v3-compatible binary while retaining its keys.
After authenticated migration readiness across every field adapter, separately
turn legacy reads off. Old backups and historical KMS key versions retain their
own decryption requirements; the currently configured KMS resource can still
serve historical versions. See [the explicit migration API procedure](SECURITY.md#encrypted-record-migration). Verify the retained rows after every serving replica upgrades.


### CMA covered creation evidence

`CMA_CREATION_OUTCOME_EPOCH` is unset by default. When set to the current 32-digit lowercase hexadecimal CMA coverage epoch, NyxID commits the slot and its separate covered upstream idempotency key in the same transaction before first dispatch of a new slot-allocating CMA request. The key and exact wire fingerprint remain immutable across retries and across later flag changes. Existing legacy creation identities retain their original recovery behavior.

Set this epoch when enabling **New Sandbox** on the workspace agent form. A covered key lets NyxID ask CMA for durable evidence and settle the reservation promptly after a failed or cancelled creation. With the variable unset the form still works. A failure alone can leave an allocated Sandbox, so an unproven reservation continues to occupy the place and the form shows a warning.

The covered key names the CMA deployment by its creation target: the lowercase SHA-256 hex digest of the three fields `nyxid-cma-creation-target-v1`, the catalog service ID and the catalog `base_url`, each preceded by its byte length as a 4-byte big-endian integer. CMA derives the same value for its own deployment. A change of the identity policy, the operation policy or other catalog metadata keeps the target, so NyxID can still read the outcome of an earlier creation and settle it. A new service ID or address is a new target and fences those reads. Sending a saved creation again and cancelling it still compare the complete catalog execution fingerprint. The key itself proves the target it was made for, and no further field is saved. A key made for the complete fingerprint keeps that comparison.

Activate this writer only after every eligible NyxID and CMA reader/writer supports the covered identity, CMA's creation-outcome lookup and terminal settlement are enabled, and its coverage epoch and creation target match the catalog service. Wait until the configured first covered UTC day. Disable the environment setting to stop new covered writes while retaining recovery of existing covered requests. The reservation recovery worker and owner cancellation use the original saved identity and never release unknown outcomes from operation status or inventory absence.

### CMA Sandbox prepaid admission

`experimental:cma-sandbox-billing` is the sole CMA admission rollout control.
The admin feature flag defaults to false and resolves global, matching organization,
then personal overrides. Enabling new quotes/windows also
requires `BILLING_ENABLED=true`, `BILLING_FAIL_CLOSED=false`, a configured Lago
client, exact-accounting readiness, the owner's existing billing rollout and
subscription entitlement, and a synchronized effective CMA rate card.
CMA billing has no dedicated environment configuration. The unique active `cma`
catalog service owns its Sandbox billing settings. A platform admin selects its
authorized General-purpose producer service account on the service edit page;
the issued token and live account must both allow `billing:sandbox:write`.
Missing or ambiguous service/producer settings fail closed. Producer changes are
transactionally audited and the selected account becomes platform-protected.

Receipt recovery and evidence finalization remain available to the configured
producer when new admission is disabled. Keep its authority and the existing
billing reconciler available to drain admitted liability. Deployment seeds the
approved #2151 rates once without enabling billing. Admin Billing Settings can
publish immutable future rate versions without redeployment. No new wallet is
introduced. Upgrade all API readers and billing workers before enabling the
three Sandbox metrics; old enum readers are unsafe
once those units have been persisted. See [CMA billing](CMA_BILLING.md).

### PDF vision renderer

`NYXID_PDF_RENDERER` optionally supplies an absolute path to `pdftoppm` for native
development. The backend image installs Poppler for both supported Linux
architectures and defaults to `/usr/bin/pdftoppm`. The runtime
`assistant:pdf-vision` feature flag controls fallback; see
[uploads](chat/10-uploads.md#scanned-pdf-pages) for bounds and rollout.


## Android App Links

`ANDROID_APP_PACKAGE` is the Android application id (for example `fun.chronoai.nyxid`). `ANDROID_APP_SHA256_CERT_FINGERPRINTS` is a comma-separated list of SHA-256 signing-certificate fingerprints, each exactly 32 colon-delimited hexadecimal bytes (`AA:BB:…`). Empty or whitespace-only comma-separated segments are ignored; surrounding whitespace is trimmed and fingerprints are normalized to uppercase and deduplicated. Malformed nonempty values fail startup, consistent with other validated configuration. Missing either value makes `GET /.well-known/assetlinks.json` return 404. With both configured, it returns standard Digital Asset Links JSON with `application/json` and `Cache-Control: public, max-age=300`. These values are public identity metadata.

Use the Play App Signing certificate for store-installed apps; include the upload/release certificate only for builds directly installed with that certificate. Deploy the file on every selected association origin before enabling the profile-local `DEV_ANDROID_HTTPS_APP_LINKS=true` or `PROD_ANDROID_HTTPS_APP_LINKS=true` mobile build opt-in. Defaults preserve the existing OneLink filter. Before Android 12, verification can fail for all hosts when any host is unverified. Mobile `DEV_NATIVE_LINK_HOSTS` and `PROD_NATIVE_LINK_HOSTS` select `api` (default) or `api+frontend`; the latter also requires that active profile's explicit `*_FRONTEND_URL`, never a fallback from the other profile or legal URL. The shared path manifest is `shared/native-app-links.json`. See [business-link configuration](../mobile/docs/APP_LINKS.md#business-links-on-frontend-hosts) and [native integration and verification](../mobile/docs/NATIVE_INTEGRATION.md).

`MOBILE_APP_RETURN_SCHEMES` is an optional comma-separated allowlist of custom RFC 3986 URL schemes used by NyxID mobile builds for service OAuth returns. `nyxid` is always accepted implicitly. Empty segments are ignored; values are trimmed, normalized to lowercase and deduplicated, and must be non-web mobile schemes; reserved web, file, script, browser, and device schemes (including `exp` and uppercase inputs such as `HTTPS`) are rejected after normalization. A malformed nonempty value fails backend startup. Set the same value on every replica when a build uses a custom `APP_SCHEME`; otherwise leave it empty and the app uses `nyxid://services/oauth-return`. Service OAuth accepts only the exact lowercase `<scheme>://services/oauth-return` destination; sent or stored uppercase URIs are rejected.

`MOBILE_SOCIAL_REDIRECT_URIS` lists additional exact mobile account sign-in destinations, separated by commas. The released app's `nyxid://auth/social/callback` works by default. Configure a custom app's complete `<scheme>://auth/social/callback` URI on every replica before distribution. In development an explicitly listed Expo URI may use `exp://<host>:<port>/--/auth/social/callback`. Production refuses Expo returns. Malformed configuration fails at startup.

### Platform admin MFA rollout

Set `ADMIN_MFA_ENFORCEMENT` to `off`, `audit`, or `enforce` on every API
replica. `off` is the default. In `audit`, the administration guards admit
existing authorized requests and record unverified privileged access.
In `enforce`, guarded platform actions require MFA enrollment and a verified
first-party session. Read and write paths that also admit ordinary owner
authority may continue using that authority.

Deploy the enrollment banner, verify enrollment and account recovery for
each active privileged user, and exercise the assessed administration paths
before setting `enforce`. Check audit events across the fleet before cutover.


### Legacy email verification cutoff

New email verification tokens expire after 24 hours. An optional RFC 3339
`AUTH_VERIFICATION_LEGACY_CUTOFF_AT` timestamp sets the end of redemption
for legacy verification tokens without an expiration. An empty value keeps
those tokens redeemable. Confirm that affected users have a verification or
operator-assisted recovery path before setting the cutoff. Password reset and
email verification use separate five-per-minute source IP limits with the
existing `TRUSTED_PROXY_IPS` configuration.

## Crash diagnostics

See [CRASH_REPORTING.md](CRASH_REPORTING.md) for owner acceptance, project
settings and readiness required before activation. All diagnostics defaults off.

| Variable | Default | Purpose |
| --- | --- | --- |
| `CRASH_REPORTS_SENTRY_DSN_WEB` | empty | Optional HTTPS Sentry web project DSN; invalid values fail startup. |
| `CRASH_REPORTS_SENTRY_DSN_MOBILE` | empty | Optional separate mobile project DSN; no vendor SDK on clients. |
| `CRASH_REPORTS_RETENTION_DAYS` | `30` | Local retention, integer 1–30; empty or whitespace uses the default. |
| `CRASH_REPORTS_EXPORT_INTERVAL_SECS` | `10` | Export batch cadence, 0 disables worker, maximum 86400; empty or whitespace uses the default. |
| `CRASH_ARTIFACTS_SENTRY_AUTH_TOKEN` | empty | Build-only symbol upload token; never VITE-prefixed or in runtime image. |
| `CRASH_ARTIFACTS_SENTRY_ORG` | empty | Build-only Sentry organization. |
| `CRASH_ARTIFACTS_SENTRY_PROJECT_WEB` | empty | Build-only web artifact project. |
| `CRASH_ARTIFACTS_SENTRY_PROJECT_MOBILE` | empty | Build-only mobile artifact project. |
| `NYXID_CRASH_ARTIFACT_ID` | generated per mobile build | UUID embedded in `extra.crashArtifactId`; no authority or secret. |

Docker accepts optional BuildKit secret `crash_artifacts_sentry`, a JSON object
containing the auth-token, organization and web-project variables. Configuring
only part of the required upload settings fails the build. Runtime export and
build upload credentials are independent. Vendor projects must have retention
≤30 days, IP storage prevention and server-side scrubbing on, separate projects,
and owner acceptance of local-link deletion plus vendor expiry.

`CRASH_REPORTS_EXPORT_INTERVAL_SECS=0` disables crash export even with configured
DSNs: new rows have export status `disabled`, existing pending rows are not
worked and TTL-expire, and ingestion health displays “Export disabled”. Web
private maps are retained only when upload is configured or
`CRASH_ARTIFACTS_RETAIN=1`; all builds remove public maps and assert no public
`sourceMappingURL`. The frontend image publication workflow passes optional
GitHub secret `CRASH_ARTIFACTS_SENTRY` as BuildKit `crash_artifacts_sentry`.
Missing/empty secrets perform no upload or uploader dependency installation.
### Organization credit funding

`experimental:org-credit-funding` defaults off. Enable it only after the
`billing:org-credit-funding-v1` capability is serving across the full fleet.
Grant and schedule authoring requires the same readiness before persisting
`allow_org_transfer=true`. Existing grants and schedules remain opt-out.

`LAGO_WALLET_TRANSFER_CAPABILITY=disabled|v1` defaults to disabled. The v1
setting requires the pinned provider extension, including atomic purchased
transfer and explicit purchase-lot expiry support. Wallet transfer submission
returns code 13600 (`credit_transfer_unsupported`) on the default provider.
Keep the upgraded readers, workers and provider available until outstanding
operations settle and retained transfer purchase lots can continue to expire.

Linked funding allows multiple pending member offers but only one active or paused sponsor per organization and one live offer per donor/organization pair. Each party may pause independently.

### Invoice SGD presentation

- `BILLING_FX_MAX_AGE_DAYS` (default `90`): technical maximum age in days of an
  eligible USD/SGD rate relative to the invoice UTC issuing date. Invalid values
  fail startup configuration parsing. Automatic
  snapshots wait until issuing date + one day + the constant three-day
  `FX_SNAPSHOT_GRACE_DAYS`; rates created at or after that cutoff are excluded.
- `BILLING_SG_GST_TAX_CODES` (default `sg_gst_9`): comma-separated applied invoice
  tax codes eligible for SGD presentation when their tax amount is positive.
  This does not assign taxes or infer exemptions from a customer's tax ID.
- `BILLING_SG_ENTITY_CODES` (default empty): optional comma-separated Lago
  `billing_entity_code` allowlist. Empty skips entity-code narrowing.
- `LAGO_FILE_ORIGIN_ALLOWLIST` (default empty): additional trusted PDF origins
  as absolute HTTP(S) URLs. Exact scheme/host/port comparison also allows the
  `LAGO_API_URL` origin. Explicitly list the storage origin for Lago ActiveStorage
  redirects to S3/GCS; no storage origin is discovered automatically. At most
  three manual redirects validate each exact origin (including scheme) before
  contact, sharing one 15-second deadline. Requests send no credentials/cookies;
  URLs, Locations and query strings are never logged.

See [the governing FX and PDF policy](BILLING_OPERATIONS.md#sgd-equivalent-summary-and-exchange-rates).
