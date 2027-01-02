# Connected-service monitoring

For API product-operation and analytics delivery monitoring, see the
[private metrics contract](TELEMETRY.md#operational-analytics-monitoring).

The Monitoring card on `/keys/{id}` reads and manages one exact UserService
through fixed NyxID routes. chrono-probe owns configuration, check resolution,
latest check results, and discovered paths. NyxID stores no monitoring
configuration or raw check results and runs no status ingestion job. Successful
REST, LLM and MCP invocations do not contact monitoring. Eligible failed
invocations can add the bounded diagnostic evidence described below.

## Deployment

The `services:monitoring` feature flag is default off. Enable it for the acting
person through the existing global, organization or user overrides. Resolution
includes live organization membership overrides, matching `/users/me` and the
frontend flag mechanism. When off, all five routes return the same generic
404 `not_found` before service lookup, authorization details, callback-token
minting or chrono-probe traffic. The frontend hides Monitoring and sends no
monitoring request while the flag is off.

Set the backend's optional `CHRONO_PROBE_URL` to the internal HTTP(S) origin of
chrono-probe, for example `http://chrono-probe:8080`. Use a trusted private
network for HTTP, or HTTPS where the network is not trusted. The origin must
have no path, userinfo, query, or fragment. Redirects and ambient HTTP proxies
are disabled. When the flag is on, an unset or invalid origin returns 404
`monitoring_not_configured` (13301) on every monitoring route. The frontend hides
the section after this read and does not poll or retry it. A configured but
unreachable or failing chrono-probe instead returns 503 `monitoring_unavailable`
(13300), retaining the “Monitoring is unavailable” message. These conditions
affect only Monitoring.

Deploy a chrono-probe version implementing
[chrono-probe #8](https://github.com/ChronoAIProject/chrono-probe/issues/8)
([PR #9](https://github.com/ChronoAIProject/chrono-probe/pull/9)). The existing
owner config and on-demand probe endpoints alone are insufficient: exact
status reads and draft validation must also exist. This integration uses that
PR's `interval_ms` / `stale_at` status contract. For the unified latest result and
saved-path behavior, also deploy [PR #12](https://github.com/ChronoAIProject/chrono-probe/pull/12)
before this frontend update. It never uses the full-inventory `/status` endpoint
or a platform probe key.

Agent Key-scoped invocation diagnostics additionally require
[chrono-probe #16](https://github.com/ChronoAIProject/chrono-probe/issues/16),
which preserves `X-API-Key` through exact-service authorization and the caller
probe. Deploy that companion change before enabling Agent Key redemption from
NyxID #2241; human bearer diagnostics remain compatible with older probe
deployments.

chrono-probe must be configured to call this NyxID installation for identity,
service inventory, and exact proxy execution. Its existing authorizer reads
`GET /api/v1/users/me` and `GET /api/v1/keys` with a human callback token.
Agent Key caller probes read only `GET /api/v1/keys` with the same Agent Key.

## Routes and permissions

All five routes require a first-party human browser session or first-party
account access token. Third-party OAuth clients, Agent Keys, service accounts,
relay credentials, and delegated tokens are refused. There is no new generic
proxy or MCP management tool.

| NyxID route | chrono-probe route | Authority |
| --- | --- | --- |
| `GET /api/v1/keys/{id}/monitoring` | `GET /api/v1/monitoring/services/{id}/status`; managers also read `/config` | Exact owner or allowed org admin/member |
| `PUT /api/v1/keys/{id}/monitoring` | `PUT /api/v1/monitoring/services/{id}/config` | Owner or allowed org admin |
| `DELETE /api/v1/keys/{id}/monitoring?revision=N` | `DELETE /api/v1/monitoring/services/{id}/config?revision=N` | Owner or allowed org admin |
| `POST /api/v1/keys/{id}/monitoring/validate` | `POST /api/v1/monitoring/services/{id}/config/validate` | Manager with execution authority |
| `POST /api/v1/keys/{id}/monitoring/probe` | `POST /api/v1/monitoring/services/{id}/probes` | Owner or allowed org admin/member with execution authority |

`{id}` is a UserService UUID. A slug is never accepted or joined, even when
personal and organization services share it. Viewers, scoped-out members, and
members blocked by the service's admin-only policy cannot read or check.
Inactive or non-HTTP services cannot run checks.

The server issues an internal delegated JWT with the caller's user ID,
`act.sub=chrono-probe`, a 30-second lifetime, and `account:read`. Only explicit
checks add `proxy`, after checking the caller's REST execution authority. The
exact target service allowlist and existing node/resource restrictions are
retained. A source session is bound for live revocation checks. No callback
token reaches the browser, logs, or audit metadata.

The existing `account:read` contract lets trusted chrono-probe read caller
account metadata and inventory for its authorizer; the service allowlist
constrains proxy execution, not all account metadata reads. The new Monitoring
responses project only the requested service's public result and, for managers,
its editable owner configuration. No platform inventory is returned.

## Payloads and behavior

Save sends the upstream revision and the complete owner check configuration:

```json
{
  "revision": 7,
  "health": { "path": "healthz", "expect_status": [200], "body_contains": "ok" },
  "readiness": null
}
```

Draft validation uses the same `health`/`readiness` shape without `revision`.
The browser validates safe service-relative GET paths, 1–8 unique HTTP status
codes, and an optional body substring of at most 1,024 UTF-8 bytes. chrono-probe
performs authoritative validation and owns all health recipes. Readiness is
explicit owner configuration. Draft tests execute only the submitted checks;
they do not save configuration, discover fallback paths, or publish scheduler
state. At least one draft check must be configured.

Save and clear preserve upstream revision conflicts as HTTP 409. The UI asks
the user to reload rather than silently overwriting another editor's changes.
Clear removes owner overrides; a built-in or discovered health check can take
over. It does not disable monitoring.

Page load and Refresh perform scoped GETs only. Status shows the latest completed check
for each assertion, whether initiated manually or by the scheduler. Check now publishes
its result in chrono-probe's existing status store; the UI reloads the authoritative
status and renders one Health/Readiness summary, including after browser refresh.
Saved owner paths and expectations remain visible before a first observation. A check
that has not run remains unknown, and no duration or HTTP status is fabricated.

chrono-probe orders observations by their check timestamp and fences obsolete owner
configuration revisions. Saving or clearing configuration invalidates old evidence.
Evidence expires at `stale_at`; stale, missing, invalid-time, and `no_health_path`
evidence never renders a current healthy/unhealthy badge. Readiness without configured
checks is labeled Not configured only when that is known.

Test draft remains temporary and does not publish a latest result. Its evidence expires
after 60 seconds. NyxID stores no monitoring history or backend cache. Latest observations
remain in chrono-probe's in-process store across browser refreshes, but are rebuilt after
probe process restart; deploy a single probe replica as in its supplied manifests.
There is no status polling. A local 10-second display timer only ages badges and makes
no network request.

### Mobile connection details

On iOS and Android, the Overview of an HTTP connection shows the same exact-service
monitoring status. Refresh reads status, and Check now reloads the published
observation. A missing readiness observation is Unknown. Only an explicit
`not_configured` result displays Not configured. The card is hidden when
`services:monitoring` is off or the server returns `monitoring_not_configured`.

The app uses the server's `can_probe` and `can_manage` capabilities to offer
manual checks, draft tests, saving and clearing owner configuration. Before
these actions it rechecks account and connection authority. Save and clear use
the revision displayed when the user began editing or confirmed the clear.
After a save fails, the recovery read preserves the draft while it loads and
if it fails. After a successful recovery read, the user must cancel the old
draft and reopen the editor to review the latest saved values before saving.
Draft test evidence stays in the current view for up to 60 seconds.

On the same connection's Advanced tab, the app opens the exact connection in
NyxID Web to manage routing, endpoints, request headers and special connection
settings. The app rechecks access before opening Web, labels read-only access,
and opens Overview for platform-managed connections. Returning to the app
refreshes connection details.

## Bounds and errors

Requests have a 16 KiB JSON body limit. Upstream responses are bounded to
64 KiB; connections time out in 3 seconds and the whole monitoring read or
individual operation in 20 seconds. Check now and Test draft share an existing
MongoDB-backed actor token bucket (one token per 10 seconds, burst three) and
one cluster-wide execution slot per UserService. Capacity loss cancels the
upstream request. These coordination records contain no monitoring state.

Upstream bodies and transport diagnostics are never returned. Invalid
configuration maps to 400, authorization to 403 (not a NyxID session logout),
revision conflicts to 409, and throttling to 429 with Retry-After. Upstream
outages, incompatible responses, identity mismatches, oversized responses and
timeouts return `monitoring_unavailable` (503). Audits contain only action,
actor, exact UserService ID, optional revision, and existing request metadata;
never body substrings, response bodies, or tokens.

## Automatic failure diagnostics

Automatic handle issuance is disabled by default, even when `CHRONO_PROBE_URL`
is configured. Operators must explicitly set
`INVOCATION_DIAGNOSTICS_ENABLED=true` and restart the API process to enable it.
Issuance reads only that startup configuration snapshot, with no feature-flag
database lookup on the invocation path. Redemption separately revalidates the
live `services:monitoring` flag for the acting person before probing.

For a rolling deployment, upgrade **every API replica** before enabling
`INVOCATION_DIAGNOSTICS_ENABLED`: a handle issued by one replica can be redeemed
on any replica. Enable the flag only after all replicas support issuance and
redemption. Before rolling back, unset the flag on **every replica** and restart
those processes so they stop issuing handles; allow the 60-second handle lifetime
to elapse before rolling back any replica.
If diagnostics is already enabled for access-token callers, an older replica
cannot deserialize or replay the newer `observation: "agent"` result; allow the
60-second handle lifetime to elapse before completing a mixed-version rollback.

Before enabling, verify that the **deployed** chrono-probe returns an explicit
boolean `reachable` for each completed health/readiness check from
chrono-probe's `POST /api/v1/monitoring/services/{user_service_id}/probes`. A healthy reachable
check must include `"reachable": true`. Source compatibility alone does not
verify the deployed version. NyxID requires `health.reachable == true` for a
caller observation; a missing field leaves the diagnostic assessment `unknown`.
Keep diagnostics disabled until this deployment check passes.

When enabled and configured, downstream 5xx responses and eligible transport or
broker failures from REST proxy, provider LLM, LLM gateway and MCP service-tool
calls can carry a short-lived opaque diagnostic handle. Downstream 4xx
responses, including authentication, validation, missing-resource and throttling
responses, do not qualify. Ordinary, unconstrained access-token callers and
eligible `ApiKeyPurpose::General` Agent Keys, including non-guest live NyxBot
conversation keys, can receive handles. Guest turns are excluded. Scheduled,
permission-bound, `PublicNyxbot`, `SharedEntryTransport`, session,
service-account, delegated and relay callers receive no handle, make no
diagnostic database write and add no MCP diagnostic content. The original
request does not run a probe. It returns its original
status and body after one bounded MongoDB insert, preserving
application headers and appending `Cache-Control: no-store` without replacing
downstream cache directives; if handle issuance cannot finish within 250ms, the
original error is returned without a handle. Local input, scope, approval,
capacity, billing and cancellation errors do not issue handles. Transport or
broker failures qualify only after execution resolved an exact UserService.
Responses whose stream already started cannot be decorated. Within each server
process, repeated eligible failures for the same caller identity and exact
UserService are suppressed for ten seconds after the first handle is issued.
Suppressed failures retain their original response without a handle and perform
no diagnostic database write. The bounded in-memory table never stores paths,
request data, response data, credentials or raw handles.

REST and LLM failures use these NyxID-owned response headers:

```text
X-NyxID-Diagnostic-Handle: nyx_diag_<opaque 256-bit value>
X-NyxID-Diagnostic-Expires-In: 60
Cache-Control: no-store
```

These header names are NyxID-owned; matching downstream headers are stripped
even when NyxID does not issue a handle.

MCP errors retain their original content first and add the same handle under
`structuredContent.nyxid_invocation_diagnostic` and a separate text content
block. The progress digest is computed from the original tool result before
adding either diagnostic field, for both JSON and SSE responses, so random
handles do not weaken the continuation loop guard. The handle contains no
UserService ID, path, token, request body or routing data. NyxID stores only its
SHA-256 hash. The record expires after 60 seconds and binds the original actor,
authentication class, parent API-key identity, child Agent Key login credential
when present, acting or OAuth client and exact execution-selected UserService,
including a concrete pool member.

Clients may explicitly redeem the handle once with the current NyxID identity:

```http
POST /api/v1/monitoring/invocation-diagnostics
Authorization: Bearer <current NyxID credential>
Content-Type: application/json

{"handle":"nyx_diag_..."}
```

MCP callers redeem inside the same authenticated request context with
`nyx__diagnose_invocation`, passing only the opaque `handle`. The native tool
retains request-local credential material only for that call and never exposes
it in tool arguments, results, logs or persisted MCP sessions.

Agent Key callers may instead use `X-API-Key: <current Agent Key>`. NyxID also
accepts a Bearer-form Agent Key at ingress, then forwards the already classified
credential to chrono-probe as `X-API-Key`; this avoids asking chrono-probe to
guess whether an opaque Bearer value is a human token or an Agent Key.

The handle stays in the body so access logs and route metrics do not capture it.
NyxID requires the same bound identity, then rechecks the current parent and
child credential, API-key purpose and execution scope, service allowlist, live
ownership or organization/shared-agent access, resource ACL, active HTTP
service state and exact UserService. Conversation keys must retain the same
live turn authority. The caller-scoped proxy request reuses the normal Agent Key
execution path, which enforces node allowlists, credential bindings and
assistant operation scopes again. A mismatch, expiry or revoked access returns
the same not-found result and does not reveal which check failed.

An ordinary access token can run a caller-scoped probe using only the bearer on
the redemption request. chrono-probe receives that full bearer credential and
must never log or persist it, including in request, error or tracing logs.
Configure access-log and observability redaction at the probe and every
intermediary hop. DPoP- and mTLS-bound tokens cannot be replayed by the probe:
they receive no new handle, and redemption of an existing handle returns
`observation: unknown` and `outcome: non_delegable` without forwarding the
token. An eligible `ApiKeyPurpose::General` Agent Key,
including a live bot/conversation key, can run the same exact-service check with
its current Agent Key authority and returns `observation: agent` when evidence
is attributable. Unsupported API-key purposes and other non-delegable identities
do not receive new handles. If a previously eligible identity becomes
non-delegable before redemption, the existing handle completes with
`observation: unknown` and `outcome: non_delegable`. No path falls back to an
owner, operator or system monitoring key. There is no cached status fallback
because the shared latest-status result is not bound to the current caller.

Redemption atomically claims `pending` work before any probe. Concurrent
redemptions cannot start a second probe; a completed result is retry-readable
for transport recovery without probing again. A worker crash leaves the claim
running until the handle expires rather than risking a duplicate probe. If the
failed request's service-concurrency lease is still active, redemption returns
`409 diagnostic_not_ready` with `Retry-After: 1` and leaves the handle pending.
A client may retry that diagnostic once, but must not automatically retry the
failed business request.

When `services:monitoring` is enabled for the acting person, a bounded
`GET /api/v1/monitoring/services/{id}/status` first establishes that a known
health path exists. Its cached health result is not evidence. Without a known
recipe, NyxID reports `no_health_path`; otherwise it makes at most one
`POST /api/v1/monitoring/services/{id}/probes`. The exact service ID comes only
from the server-side handle record. No business path or draft expectation is
sent.

The explicit probe work, including feature and ACL reads, rate admission, both
upstream requests and response reads, has a three-second budget. Redirects and
ambient HTTP proxies remain disabled, and responses retain the existing 64KiB
bound. A MongoDB token bucket permits one probe per acting person and exact
service per ten seconds across replicas and across that person's Agent Keys.
This owner-and-service key is intentional: minting multiple Agent Keys must not
bypass the probe budget. A process permits at most 32 concurrent probe futures.
chrono-probe callbacks and services on the configured monitoring origin are
excluded from recursive diagnostics.
Caller-scoped chrono-probe proxy requests carry the reserved
`X-NyxID-Invocation-Diagnostic-Probe: 1` marker. NyxID removes it before
downstream forwarding and suppresses handle issuance for that request, including
raw Agent Key callbacks that do not have the `chrono-probe` acting-client ID.
The marker is advisory and grants no execution authority. If the normal proxy
policy would require approval, NyxID refuses that diagnostic probe before
creating an approval request or sending a notification; the diagnostic remains
bounded unknown/unavailable evidence instead of leaving a pending prompt.

The existing probe API does not atomically pin the preflight configuration. If
an owner clears a recipe between the status read and probe, chrono-probe can
still discover candidate paths. NyxID rejects evidence whose returned health
path differs from the preflight path, but cannot undo upstream discovery.

Successful redemption returns only bounded enums:

```json
{"observation":"caller","assessment":"operation_specific_likely","outcome":"completed"}
```

An attributable General Agent Key uses the same finite result shape with
`"observation":"agent"`. This proves only that the current exact Agent Key
authority reached the selected service's health/readiness path. It does not
prove human-owner reachability or that the original business operation was
valid or authorized.

The projection never contains paths, raw bodies, free-text reasons, hostnames,
tokens, keys or internal errors.

| Live caller evidence | `assessment` |
| --- | --- |
| Reachable and healthy; readiness ready or absent | `operation_specific_likely` |
| Healthy; fresh reachable readiness assertion failed | `dependency_unavailable` |
| Reachable; health assertion failed | `health_assertion_failed` |
| Probe reports broker error | `broker_error` |
| Probe reports selected node offline | `node_offline` |
| Probe reports transport timeout | `timeout` |
| Missing/stale/mismatched/incomplete check evidence | `unknown` |

Monitoring timeout, outage, throttling and missing health paths also retain
`observation: unknown`, `assessment: unknown`. Their `outcome` is respectively
`timeout`, `unavailable`, `rate_limited` or `no_health_path`. The original
invocation error always remains authoritative. A healthy check suggests an
operation/path/input/permission-specific failure; it does not establish that
the operation is valid or authorized. Eligible errors include `AppError::Internal`,
which can originate inside NyxID. A healthy probe and
`operation_specific_likely` never rule out a NyxID-side fault. An unhealthy check
does not erase that operation's error.

Operational log counter `service_invocation_diagnostics_total` is emitted only
when a handle is freshly completed and has finite outcome, observation and
assessment labels. The same projection uses canonical
`monitoring.invocation_diagnostic` product telemetry under existing consent
gates. Actual probe attempts write `service_invocation_diagnostic` audit rows
with actor, exact UserService UUID and the bounded projection. Raw check results,
paths, handles and tokens are never written to audit or telemetry.

## Background worker health

Each NyxID process configured with `METRICS_BIND_ADDR` exports its five worker
observations through a dedicated private `GET /metrics` listener. The platform
collector discovers and scrapes **each Pod IP**, writes to VictoriaMetrics, and
supplies vmalert/Alertmanager.
chrono-probe continues blackbox `/health`, readiness and credential-proxy checks;
it does not discover NyxID Pods or translate the internal JSON response.
Independent MongoDB, NyxAgent and CMA checks remain necessary. Public health,
readiness and dependency-readiness semantics are unchanged; a metrics failure
never changes business readiness.

### Listener and metric contract

`METRICS_BIND_ADDR` is unset by default, so no metrics listener starts and no
metrics port is reserved. Set `127.0.0.1:9091` for local inspection or
`0.0.0.0:9091` in Kubernetes so another Pod can scrape it. Explicit values must
be a numeric IP and port; empty/malformed values fail startup, as does a bind
failure. Local backends sharing a host must use distinct metrics ports when
enabled. Port 0 is supported for isolated tests; discovery requires a fixed port.
This listener serves only `/metrics`, never dispatch or business routes.
The public and internal routers do not expose `/metrics`. Responses use
`text/plain; version=0.0.4; charset=utf-8` and `Cache-Control: no-store`.

There is no HTTP authentication. Keep the port private and restrict ingress to
the collector's monitoring namespace using NetworkPolicy. Never add it to a
public Service, LoadBalancer, NodePort, HTTPRoute, ingress or NyxID proxy service.
Do not open `INTERNAL_BIND_ADDR` to monitoring: that listener also hosts sensitive
replica-dispatch routes. Runtime listener errors are logged; alert on scrape
failure/no data independently. Metrics stay available during intentional drain
and are closed when the server scope exits, within the existing shutdown budget.
Scrapes are not admitted work and cannot delay worker drain.

| Gauge | Labels | Meaning |
| --- | --- | --- |
| `nyxid_job_enabled` | `worker` | 1 when configured enabled, otherwise 0. Disabled series are present, not absent. |
| `nyxid_job_state` | `worker,state` | One-hot state: `starting`, `live`, `failed`, `stale`, `disabled`. All five states are always exported; old states become 0. |
| `nyxid_job_heartbeat_timestamp_seconds` | `worker` | Last real worker observation, Unix seconds. |
| `nyxid_job_last_success_timestamp_seconds` | `worker` | Last completed successful pass, including an empty scan. |
| `nyxid_job_last_failure_timestamp_seconds` | `worker` | Last failure, retained after recovery. |
| `nyxid_draining` | none | 1 only while this process intentionally drains. |

The application label is `worker`: vmagent owns the target label `job`, so
its default `honor_labels: false` would rename an application `job` label to
`exported_job`. Setting `honor_labels: true` on shared chrono-cd discovery permits
label spoofing and gives `job` different meanings on `up` and application series.
The `worker` label also matches CMA's `cma_worker_*{worker=…}` convention.

The fixed worker names are `turn_sweep`, `schedules`, `channel_polls`,
`billing_reconcile`, `chain_verify`. The worker and drain gauges produce 46 samples per process. No owner,
user/run ID, URL, token, error text or request ID is a label. The collector adds
Pod/environment identity. Unobserved timestamps are **0**, never scrape time.
Restart resets process-local observations: enabled jobs start as `starting`,
disabled ones as `disabled`, and all timestamps reset to 0.

The listener also exports twelve process-local NyxAgent counter series. Each
family starts at zero for the four engine attempt origins: `chat` (user, group
and orchestrator), `trigger`, `channel` and `event`.

| Counter | Meaning |
| --- | --- |
| `nyxid_assistant_capacity_refusals_total{origin}` | One per proven HTTP 503 `capacity_exceeded` response to an engine turn start, including attempts that later succeed. |
| `nyxid_assistant_capacity_exhausted_total{origin}` | One per committed turn failure when its admission retry window expires after a proven refusal. The engine also retries `draining` and `session_busy` within this window. |
| `nyxid_assistant_capacity_wait_seconds_total{origin}` | Monotonic time spent in backoff following a 503 `capacity_exceeded`, including partial sleeps interrupted by Stop or handoff. |

Alert on any exhaustion with
`sum by (origin) (increase(nyxid_assistant_capacity_exhausted_total[5m])) > 0`.
For mean backoff per capacity refusal, divide the summed rate of wait seconds
by the summed rate of refusals over the same window and origins.

On Linux with glibc, the listener also exports the gauge
`nyxid_allocator_bytes{state}`. `in_use` is memory that the process has
allocated and not freed. `retained` is memory that it freed and the allocator
keeps for reuse. Read both beside the resident set size: growth in `retained`
is not a leak. Other platforms export no such series.

**NyxAgent phase timing.** The private listener exports the classic histogram
`nyxid_assistant_phase_seconds{phase}` with the 88 fixed phases below. Each
process starts at zero and exports 1,760 samples, including cumulative buckets
with inclusive bounds of 0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.2, 0.3, 0.5,
1, 2, 3, 4, 5, 10, 30, 60 and `+Inf` seconds, plus `_sum` and `_count`.
Labels carry no model, user, turn or content. Check scrape coverage per replica.

| Phase | Interval |
| --- | --- |
| `turn_auth` | Successful AuthUser extraction on the matched turns POST. Precedes handler timing. Failed authentication contributes no sample. |
| `turn_total` | Handler entry through the first successful terminal event observed by the original POST subscriber, even when there is no text. |
| `turn_request` | Handler checks, body and permit preparation. Includes workspace question answers that start no turn and never reach `turn_total`. |
| `turn_policy`, `turn_claim`, `turn_handoff` | Shared turn start: policy and restart metadata, durable claim, then credentials, replay and worker launch. |
| `turn_worker` | Owner driver entry through settlement and heartbeat shutdown, independent of SSE delivery. |
| `turn_finalize`, `turn_settlement` | Post-execution cleanup and notices, then the complete-turn operation including persistence and terminal publication. |
| `turn_queue` | Owner eligibility checks and capacity wait, including the immediate-start case. |
| `engine_attempt`, `engine_outcome` | Owner authority and attempt preparation before inner execution, then failure classification, fallback and result handling on return. |
| `engine_execution` | Inner engine execution, including preparation, dispatch attempts, stream handling and continuation work. |
| `engine_context`, `engine_notes`, `engine_guidance`, `engine_input` | Consecutive preparation steps: model and context, team and channel notes, instruction construction, then session, attachments and initial request preparation. |
| `engine_stream` | Accepted engine headers through stream consumption, before any reconnect or final bookkeeping. Includes remote work. |
| `mcp_initialize` | Authenticated NyxAgent thread handshake, including the key and binding checks. May also occur on a credential recheck outside a turn. |
| `mcp_list`, `mcp_call` | One authenticated assistant MCP POST for tool discovery or invocation, including body, auth and session through response construction. Counts discovery even without tool execution. |
| `mcp_auth`, `mcp_session` | Authentication and session resolution for both MCP methods. |
| `mcp_catalog`, `mcp_grants` | Operation catalog load and its nested owner grants and providers. |
| `mcp_platform`, `mcp_connections`, `mcp_endpoints`, `mcp_assembly` | Per catalog pass: platform visibility, personal and shared services, stored endpoints, then assembly. Restricted scope may require a second pass. |
| `mcp_spec_fetch`, `mcp_spec_parse` | Per mounted spec lookup including cache hits, then per actual parse and endpoint conversion on initialization. Nested in assembly. |
| `mcp_filter`, `mcp_definitions`, `mcp_schema`, `mcp_encode` | Discovery filters and personal catalog, activated and native tool definitions and eligibility, attachment schemas, then annotations and JSON response. |
| `mcp_call_prepare`, `mcp_dispatch`, `mcp_result` | Inner invocation checks and activity, dispatch including upstream work, then activity and result handling when reached. The parent `mcp_call` also covers rate limiting, the flag read before preparation and voice text processing after result handling. |
| `model_auth`, `model_to_headers` | Recorded proxy authentication, then exchange start through downstream headers. The latter already contains admission and send. |
| `connection_resolution`, `credential_load`, `execution_permission`, `model_admission_other` | Proxy resolution, nested credential work, execution permission and the exchange diagnostic's millisecond admission remainder. Credential and funding timings are not subtracted twice. |
| `model_route`, `model_request_prepare` | Exchange start through resolved execution entry, then request checks, body, operation and permission preparation until assistant admission. |
| `model_approval`, `model_identity` | From the end of assistant admission through approval and pool checks, then forwarding identity, delegation and billing context until billing admission. |
| `model_dispatch_prepare`, `model_mark_forwarded` | From billing admission exit until the direct send marker, including revalidation and proof. The nested forwarding write is measured only for metered calls. |
| `model_accept`, `model_relay`, `model_settle` | Successful non-setup SSE acceptance, separately spawned usage relay through exit, and its nested metered settlement intent when reached. Relay time includes upstream reads and consumer backpressure. |
| `turn_admission` | POST turns handler entry after authentication through successful turn start. |
| `first_event`, `engine_accepted`, `first_text` | Same start through the original SSE subscriber's first event, first accepted status and first nonblank `block.delta`, respectively, before yielding the corresponding frame. |
| `accepted_to_text`, `text_to_terminal` | Observed acceptance to first text, then first text to a successful terminal event. |
| `engine_prepare` | Shared turn execution entry to first engine dispatch. |
| `engine_headers` | Each successful engine dispatch through response headers, including final send checks. |
| `engine_text`, `engine_output_write` | From that response's headers to the execution's first nonempty decoded text (may include whitespace), and time awaiting its first-output write. |
| `model_admission` | Direct proxy exchange start after authentication to the forwarding marker. |
| `assistant_check`, `billing_admission`, `funding_transaction`, `assistant_revalidation` | Time in each recorded proxy admission operation. Funding runs inside billing. Skipped operations contribute no sample. |
| `model_headers` | Forwarding marker through downstream response headers, including final send checks. |
| `model_final_revalidate`, `model_dispatch_permit` | Final egress guard revalidation and execution permit before-send check inside `model_headers`, when present. |
| `model_http_headers` | Sum of HTTP client executions through response headers, including redirects. Includes transport and upstream waiting. This does not measure provider TTFT. |
| `model_send_other` | Per-call remainder of `model_headers` after the three intervals above, including other local checks, redirect processing, scheduling and post-header bookkeeping. Omitted without an HTTP execution. |
| `billing_rollout`, `billing_wallet`, `billing_meter` | Inside billing admission, rollout resolution, wallet load or provisioning, and idempotency lookups or unfunded meter open. |
| `billing_entitlements`, `billing_rates`, `billing_period`, `billing_tax` | Lago entitlement call, layer estimation, enrolled usage period check and tax freshness check. Cache hits count when the check runs. |
| `billing_wallet_wait`, `billing_funding_prepare`, `billing_retry` | Local wallet queue acquisition, benefit and session preparation before each transaction, and outer retry budget or driver backoff. Driver backoff also belongs to `funding_transaction`. |
| `model_output`, `model_text` | Model response headers to receipt of the chunk completing the first semantic output (including supported reasoning or tool deltas) and first nonblank text delta, respectively. Includes local acceptance work and waits before reading the chunk. |
| `model_complete` | Completion of the model observation inside the SSE relay, before billing settlement. |
| `model_output_write`, `model_text_relay` | Time awaiting the first semantic output write, and time from receipt of the first text chunk through successful enqueue to the relay. These overlap when the same chunk triggers both. |

On the tool path, human approval waits contribute to `mcp_dispatch` and
`mcp_call`. On the model path, a wait during execution permission checks
falls inside `execution_permission` and `model_request_prepare`. A wait at
the later approval check falls inside `model_approval`. Both contribute to
`model_admission` and `model_to_headers` for qualifying calls.

For personal subscriptions that stream through the direct proxy, wall time
and MongoDB activity share the LLM gateway's post-authentication start.
`model_route` includes connection resolution even when the gateway builds
a new request for an exact personal connection.

For successful direct model calls, follow `model_route`, `model_request_prepare`,
`assistant_check`, `model_approval`, `model_identity`, `billing_admission` and
`model_dispatch_prepare` in order within `model_admission`. Older diagnostics
such as connection resolution, revalidation and the admission remainder
overlap this sequence. Check trace and sample populations before comparison.

Use `turn_total` for completed server turns and `first_text` for the first
visible text milestone. Their populations can differ. The worker, engine and
relay run concurrently with delivery. Cluster sums of phase durations do not
reconstruct a turn. Follow the turn trace for agent startup, cross-service
gaps, retries and overlapping calls. In particular a pre-model discovery
request belongs inside the agent input wait. It is not a model-selected tool
call. Do not add its elapsed time to the enclosing wait.

For individual turns, use the [turn trace reader](TURN_TRACE.md#model-and-tool-calls-before-first-text)
to separate model callbacks and MCP calls before first text from whole-turn
counts, and to distinguish card creation, reuse, waiting and failures. The
phase histogram has no per-call identifiers or ordinals.

The original POST excludes replay, network transit to the client and rendering.
Disconnected or failed turns contribute only milestones reached. Engine execution
can continue after disconnect and covers other origins too. Proxy measurements
cover successful assistant model SSE responses on the direct path, excluding
setup, pool and node responses. One turn may trigger multiple calls.
Each forwarding marker resets the send breakdown. Redirect hops within that
attempt accumulate into one observation. Only a qualifying response publishes
these details. Cancellation or failure before headers adds no sample. The
existing exchange diagnostic includes completed execution count and optional
HTTP, validation and permit microseconds for same-request comparisons.
Compare counts and distributions separately. Adding or subtracting
percentiles cannot isolate a stage.

For one deployment, use the same environment selector throughout. These queries
give p95 seconds by phase and the fraction of observed first texts within three
seconds. Check the first-text count against admissions separately for missing text.

```promql
histogram_quantile(0.95,
  sum by (phase, le) (rate(nyxid_assistant_phase_seconds_bucket[5m]))
)
```

```promql
sum(rate(nyxid_assistant_phase_seconds_bucket{phase="first_text",le="3"}[5m]))
  / sum(rate(nyxid_assistant_phase_seconds_count{phase="first_text"}[5m]))
```

**MongoDB client activity.** These measurements cover the backend's main
MongoDB client, including workers and startup. Use the collector's Pod and
environment labels. Application labels never include hosts, database names,
filters, replies, errors, IDs or credentials.

| Family | Type | Meaning |
| --- | --- | --- |
| `nyxid_mongodb_command_duration_seconds{collection,command,outcome}` | Histogram | Driver send-to-reply time per completed attempt. Retries count separately. Network time is included. Server selection and connection checkout are separate. |
| `nyxid_mongodb_commands_total{collection,command,outcome}` | Counter | Same count as the corresponding command histogram. |
| `nyxid_background_mongodb_commands_total{worker,command}` | Counter | Completed background command attempts, including failures and retries. |
| `nyxid_mongodb_connection_checkout_duration_seconds{outcome}` | Histogram | Time to acquire a connection or fail, including opening a new connection. |
| `nyxid_mongodb_connection_checkout_failures_total` | Counter | Failed checkouts. |
| `nyxid_mongodb_connections_in_use` | Gauge | Checked-out connections summed across monitored pools. |
| `nyxid_assistant_phase_mongodb_commands{phase}` | Histogram | Completed command attempts per observed phase. |
| `nyxid_assistant_phase_mongodb_duration_seconds{phase}` | Histogram | Sum of those attempts' durations per observed phase. |

`outcome` is driver command or checkout `success` or `error`. A successful
command can still contain a write error. Command series appear on first use.
The [fixed lists](../backend/src/services/job_health/mongo.rs) allow 20 collection
and 11 command labels including `other`. Unknown or missing values map to
`other`, including commands without a namespace. Separate `getMore` when
investigating latency because change streams can wait for new data.

The private listener also exports a subset of those attempts by
[background worker](../backend/src/services/job_health/mongo/background.rs).
The fixed enum permits at most 64 worker names. Related maintenance tasks
share a name. Commands count once under the innermost worker, including in
nested assistant phases. Tracked children inherit the worker unless they
enter a more specific scope. Listener waits and the work they wake can have
different labels. Foreground operations outside these scopes contribute
only to the existing metrics. Scrapes read process counters from memory.
The background family adds at most 704 series, with no collection or outcome
label.

For the original command families there are at most 440 command combinations (17 samples each) and 2,254 fixed
samples. Time buckets in milliseconds are 1, 2, 5, 10, 15, 25, 50, 100, 200,
500, 1000, 2500 and 5000, exported in seconds. Command count buckets are 0,
1, 2, 4, 8, 16, 32, 64, 128, 256 and 512. All include `+Inf`.

The 74 MongoDB phase labels match the wall clocks except for
`turn_total`, `first_event`, `engine_accepted`, `first_text`, `accepted_to_text`,
`text_to_terminal`, `engine_text`, `engine_output_write`, `model_admission_other`,
`model_http_headers`, `model_send_other`, `model_output`, `model_text`,
and `model_text_relay`. A measured interval without
commands contributes zero. No sample is emitted for a skipped interval.
Admission, successful headers and their model breakdown use the qualifying
milestones above. `turn_auth` records only successful authentication.
MCP attribution requires verified thread initialization or successful
ordinary chat authentication. Other scoped work records elapsed time on
exit, including early errors and cancellation. Public and unrelated requests do
not enter the discovery scope. Special report-only lists skip catalog stages.
Repeated model resolution and guard operations accumulate per qualifying
exchange. MCP catalog passes and spec lookups are individual samples.

For an isolated completed ordinary chat, compare command sums for
`turn_auth`, `turn_admission`, `turn_worker`, `mcp_initialize`, `mcp_list`, `mcp_call`,
`model_auth`, `model_to_headers`, `model_accept` and `model_relay` across
replicas. Check sample counts against the trace first. Do not include
their children again. This covers the instrumented tasks, not a global
database total. Detached maintenance, independent checkpoint writers,
unobserved middleware and unrelated requests cannot be assigned to that
turn by a process histogram.

Attribution counts driver completions in the scoped task, including failed
commands and futures polled together. The stop watcher runs in its own
MongoDB scope, so its reads count toward client totals and stay out of
worker, queue and engine phases. Independently spawned work contributes
only to client metrics unless it enters its own phase scope. Concurrent
commands can overlap, so cumulative time can exceed wall time. Compare with
`nyxid_assistant_phase_seconds` separately. Do not sum parent and child
phases or infer server execution plans from these client measurements.

Compare p95 milliseconds for successful reads across Pods, then check mean
commands per observed phase. Select one environment in both queries.

```promql
1000 * histogram_quantile(0.95,
  sum by (pod, collection, command, le) (
    rate(nyxid_mongodb_command_duration_seconds_bucket{command=~"find|aggregate",outcome="success"}[5m])
  )
)
```

```promql
sum by (pod, phase) (rate(nyxid_assistant_phase_mongodb_commands_sum[5m]))
  / sum by (pod, phase) (rate(nyxid_assistant_phase_mongodb_commands_count[5m]))
```

The listener exposes ten scalar HTTP metrics and one classic histogram for
requests admitted to the public and API routers. Each observed `{route,service}`
pair produces all ten scalar samples and 17 histogram samples, even before
the first response.
A process restart clears all pairs and counters.

| Family | Type | Meaning |
| --- | --- | --- |
| `nyxid_http_requests_in_flight` | Gauge | Requests whose handler is running or whose response body is still open, including SSE streams. |
| `nyxid_http_request_body_bytes_in_flight` | Gauge | Bytes the shared request-body reader has read for requests still in flight. |
| `nyxid_http_request_body_bytes_total` | Counter | Bytes read through the shared reader, including partial reads. |
| `nyxid_http_large_request_bodies_total` | Counter | Bodies for which the shared reader has read at least 1 MiB (1,048,576 bytes), counted once when they reach the threshold. |
| `nyxid_http_requests_total` | Counter | Requests counted at admission, including requests still in flight. |
| `nyxid_http_responses_total` | Counter | Responses counted once when headers are ready, including empty and streaming responses. |
| `nyxid_http_client_errors_total` | Counter | Responses with HTTP status 400–499, including 429. |
| `nyxid_http_too_many_requests_total` | Counter | HTTP 429 responses, including local limits and upstream 429s passed through to the caller. This is a subset of 4xx. |
| `nyxid_http_server_errors_total` | Counter | Responses with HTTP status 500–599, including upstream errors returned to the caller. |
| `nyxid_http_response_header_microseconds_total` | Counter | Cumulative time from admission to response headers, in microseconds. |
| `nyxid_http_response_header_seconds` | Histogram | Time from admission to response headers in seconds, observed once per response alongside the cumulative microsecond counter. |

`route` is the matched template (for example, `/api/v1/proxy/s/{slug}/{*path}`)
or `<unmatched>`. `service` is the decoded slug or validated service UUID from
the HTTP request trace, or the empty string when the trace has no service.
Each process keeps up to 900 exact pairs. Further pairs share
`service="_other"` for their route, with room for 99 such pairs and one
final `route="_other",service="_other"` pair. Existing pairs keep their counters.
Each scalar family has at most 1,000 samples per process.

The histogram exports cumulative `_bucket` samples with inclusive `le` bounds
of 0.005, 0.01, 0.025, 0.05, 0.1, 0.2, 0.3, 0.5, 1, 2, 5, 10, 30, 60 and
`+Inf` seconds. The `+Inf` bucket equals `_count`. The `_sum` reuses the
cumulative microsecond counter converted to seconds. Each response updates one
bin and the scrape accumulates the bins. At the label cap, each process exports
at most 27,000 HTTP samples per scrape. Check collector limits and scrape time
before rollout. During a mixed-version rollout, only upgraded replicas export
the histogram and both 4xx counters. Verify coverage before reporting fleet
percentages or quantiles.

These operational counters stay on the private listener. They require no
client changes or analytics permission and send no events to PostHog.
Cancellation or panic before a response leaves the response counters unchanged.
Body streaming time, later stream errors and network transit are outside
the response measurements.

For a single deployment, use the same environment filter on each selector.
The following queries report the five-minute mean time to headers in
milliseconds and the percentage of responses with 5xx status by route.
Treat a zero response rate as no data.

```promql
sum by (route) (rate(nyxid_http_response_header_microseconds_total[5m]))
  / sum by (route) (rate(nyxid_http_responses_total[5m])) / 1000
```

```promql
100 * sum by (route) (rate(nyxid_http_server_errors_total[5m]))
  / sum by (route) (rate(nyxid_http_responses_total[5m]))
```

For the 4xx or 429 percentage, replace `nyxid_http_server_errors_total` in
the numerator with `nyxid_http_client_errors_total` or
`nyxid_http_too_many_requests_total` respectively. Do not add 429 to 4xx.

Estimate p95 time to response headers in milliseconds by merging the bucket
rates across replicas before computing the quantile. Keep `le` in the grouping.
Use 0.50 or 0.99 for p50 or p99. No observations means no data. Quantiles in
the overflow bucket report the highest finite bound (60 seconds).

```promql
1000 * histogram_quantile(0.95,
  sum by (route, le) (rate(nyxid_http_response_header_seconds_bucket[5m]))
)
```

The shared reader accounts for data frames as they arrive, including a frame
that triggers its byte limit. A request rejected on Content-Length before the
first read contributes zero bytes. Both gauges release their contribution on
response-body completion, error or drop, or if the handler is cancelled or
panics. Body bytes measure input read by unfinished requests. Allocator usage,
response buffers and handlers that bypass the shared reader are outside this
measurement.

JSON and the worker gauges use the same `Jobs::snapshot()` and monotonic 60-second stale
rule. Scrapes only read memory: no MongoDB, downstream calls, tasks or timestamp
updates. Scheduled waits emit genuine worker heartbeats every 15 seconds;
active passes require real progress checkpoints. Intentional deadline-bounded
waits retain their original deadlines. Heartbeat does not mean a successful pass.
A billing lease contender can stay live without advancing success. Failed
substeps and chain-verification failures remain failures until recovery; a
subsequent scrape cannot recover them or conceal a stopped worker. Drain does
not rewrite job state and cannot suppress a different replica's alert.

`GET /internal/v1/health/jobs` remains on `INTERNAL_BIND_ADDR` for manual
troubleshooting with its unchanged JSON contract: `draining`, `jobs`, and per-job
`status`, `heartbeat_at`, `last_success_at`, `last_failure_at`. Times there are
RFC 3339 or null. It is not the primary collection chain.

### Platform discovery and access

For a chrono-cd-managed NyxID backend, merge this into the **existing** backend
service spec (preserve all its other fields):

```json
{
  "env": {"METRICS_BIND_ADDR": "0.0.0.0:9091"},
  "metrics": {"port": 9091, "path": "/metrics"}
}
```

chrono-cd renders a private container port, monitoring-namespace ingress rule,
and the following **Pod template** metadata. Do not add the metrics label to
the Deployment's immutable selector:

```yaml
labels:
  chrono-cd.chrono-ai.fun/metrics: "true"
annotations:
  chrono-cd.chrono-ai.fun/metrics-port: "9091"
  chrono-cd.chrono-ai.fun/metrics-path: /metrics
```

The renderer is owned by ChronoAIProject/chrono-cd:
`internal/render/workload.go` (`Deployment`, `ServiceNetworkPolicy`),
`internal/render/render.go` (discovery keys), `docs/protocol/api.md` (app spec),
and `deploy/k8s/configmap.yaml` (`CHRONO_CD_MONITORING_NAMESPACE`, default
`monitoring`). NetworkPolicies are additive: inspect every policy selecting
these Pods to ensure no broader ingress rule opens 9091.

The effective NyxID production/staging app spec and platform vmagent scrape
configuration are external deployment state. The deployment owner applies the
stored backend spec. The monitoring owner verifies that Pod discovery selects
the actual namespace, NetworkPolicy/CNI enforcement restricts access, and the
effective scrape interval is 10–15 seconds with a timeout of at most 3 seconds.
Save the effective vmagent config and active-target response as evidence;
annotation presence alone does not establish collection.

Use Kubernetes Pod discovery with one target per `PodIP:9091`, preserving
`cluster`, `namespace`, `pod`, `instance`, environment and service identity.
Deduplicate overlapping discovery jobs by target identity; do not collapse
separate Pods into a load-balanced business URL or one series. Relabel only the
named metrics container port, otherwise one Pod with several declared ports
can be scraped repeatedly after address rewriting.

### Queries and missing-data rules

Replace `<nyxid_selector>` in every application and `up` selector below with
the collector's verified NyxID target labels after onboarding. Preserve
`cluster`, `namespace`, `pod` and `instance` through recording rules. Inventory
uses kube-state-metrics' actual `namespace` and `pod` labels; replace
`<nyxid_namespace>` with the deployed namespace. Alertmanager routing, receivers
and a timed failure-to-human notification drill are separate from per-Pod
collection verification. With 15-second scrape and evaluation intervals, use
`for: 15s` for failed/stale and verify notification latency in that drill.

Current failed/stale, suppressed only for the same draining replica:

```promql
(nyxid_job_state{<nyxid_selector>,state=~"failed|stale"} == 1)
  and on(cluster, namespace, pod, instance, worker)
    (nyxid_job_enabled{<nyxid_selector>} == 1)
  and on(cluster, namespace, pod, instance)
    (nyxid_draining{<nyxid_selector>} == 0)
```

A failure recovered between scrapes remains visible for two minutes. Use
`for: 0s` or `15s` for this rule, assuming normal NTP clock synchronization.
A historical nonzero failure timestamp alone does not keep an alert firing:

```promql
(nyxid_job_last_failure_timestamp_seconds{<nyxid_selector>} > 0)
  and (time() - nyxid_job_last_failure_timestamp_seconds{<nyxid_selector>} < 120)
  and on(cluster, namespace, pod, instance, worker)
    (nyxid_job_enabled{<nyxid_selector>} == 1)
  and on(cluster, namespace, pod, instance)
    (nyxid_draining{<nyxid_selector>} == 0)
```

These timestamps are gauges, so `increase()` (for counters) does not apply.
`changes()` misses a failure before a new Pod's first scrape and can false-fire
when an in-place restart resets a retained timestamp from T to 0.

Scrape failure has a present target reporting failure:

```promql
up{<nyxid_selector>} == 0
```

A vanished target has no `up` series. Join trusted running-Pod inventory, exclude
terminating Pods, and retain `up == 0` as a distinct scrape failure by matching
`up` presence without a value comparison:

```promql
(kube_pod_status_phase{namespace="<nyxid_namespace>",pod=~"nyxid-backend-.*",phase="Running"} == 1)
  unless on(cluster, namespace, pod)
    kube_pod_deletion_timestamp{namespace="<nyxid_namespace>",pod=~"nyxid-backend-.*"}
  unless on(cluster, namespace, pod) up{<nyxid_selector>}
```

Worker and capacity missing-series detection checks 58 fixed samples on each successful target.
They comprise the worker enabled, timestamp and state gauges, `nyxid_draining`
and the twelve assistant capacity counters. The query selects those families
explicitly so its count is independent of HTTP traffic and phase histograms.

```promql
(up{<nyxid_selector>} == 1)
  unless on(cluster, namespace, pod, instance)
    (count by (cluster, namespace, pod, instance) ({__name__=~"nyxid_job_.*|nyxid_draining|nyxid_assistant_capacity_.*", <nyxid_selector>}) == 58)
```

| Target | Missing-contract result |
| --- | --- |
| `up == 1`, 58 series | Healthy, dropped. |
| `up == 1`, 0, 1–57 or more than 58 series | Fires. |
| `up == 0` | Absent; classified as a scrape failure. |

`count` returns an empty vector when every series is absent, so testing
`count != 58` alone misses the zero-series case. For a per-worker diagnostic,
run this anchored query for each fixed worker (shown for `turn_sweep`):

```promql
(up{<nyxid_selector>} == 1)
  unless on(cluster, namespace, pod, instance)
    nyxid_job_enabled{<nyxid_selector>,worker="turn_sweep"}
```

Deployment coverage compares desired replicas with distinct non-draining,
non-terminating successful targets. The label-preserving zero fallback detects
loss of every target as well as a Pod that is never created:

```promql
kube_deployment_spec_replicas{namespace="<nyxid_namespace>",deployment="nyxid-backend"}
  > on(cluster, namespace)
    (
      count by (cluster, namespace) (
        max by (cluster, namespace, pod) (
          (up{<nyxid_selector>} == 1)
            and on(cluster, namespace, pod, instance)
              (nyxid_draining{<nyxid_selector>} == 0)
            unless on(cluster, namespace, pod)
              kube_pod_deletion_timestamp{namespace="<nyxid_namespace>",pod=~"nyxid-backend-.*"}
        )
      )
      or on(cluster, namespace)
        (0 * kube_deployment_spec_replicas{namespace="<nyxid_namespace>",deployment="nyxid-backend"})
    )
```

Run Deployment-level queries in vmalert or VictoriaMetrics directly. chrono-cd's
`/telemetry/metrics` pins queries to `pod=~"^(nyxid-backend)-…"`, which excludes
Deployment-level series. Cross-check desired and available replicas with
`kube_deployment_status_replicas_available` and the deployment status.

A draining or terminating Pod is suppressed only for itself through
`nyxid_draining == 1` or `kube_pod_deletion_timestamp`. Missing
`nyxid_draining` is not 0. Old-version 404s and missing series during rollout are
incomplete coverage. A disabled worker has a present `nyxid_job_enabled == 0`
series; absence means missing data. A healthy peer never replaces the missing
observations of another Pod.

### Rollout evidence

The deployment and monitoring owners retain the following per-Pod collection
evidence for the actual deployed revision:

1. Effective app spec, rendered Pod metadata/container ports, Deployment
   selector, public Service/route port lists, all matching NetworkPolicies,
   actual namespaces and effective collector configuration.
2. At least two staging replicas with distinct Pod/instance targets and 46
   samples each; one scrape per Pod and preserved identity labels.
3. Requests from the monitoring namespace succeed on 9091; an unrelated
   namespace is denied; public `/metrics` is 404 and no public route forwards
   9091. Network isolation is checked with an actual CNI-enforced test.
4. During onboarding and subsequent rollouts, new targets appear and removed or
   old-version targets are accounted for against Deployment/Pod inventory.
   Retain evaluated queries for failed/stale workers, recent recovered failure,
   disabled workers, drain, scrape failure, vanished targets, a missing critical
   series and Deployment coverage. Verify that a healthy peer does not mask a
   stopped worker and that absent coverage is not healthy.

The monitoring owner separately verifies Alertmanager routes and receivers and
records a timed failure-to-human notification drill.
