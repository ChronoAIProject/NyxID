# Connected-service monitoring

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

The platform collector scrapes `GET /metrics` directly from each NyxID backend
pod and sends the samples to VictoriaMetrics. vmalert evaluates per-replica
signals and Alertmanager handles notification. chrono-probe continues its
public API, readiness and credential-broker checks. MongoDB primary, NyxAgent
and CMA checks remain independent. See [private worker metrics deployment](DEPLOYMENT.md#private-worker-metrics).

Each scrape returns Prometheus text format 0.0.4 with `Cache-Control: no-store`.
The process emits 46 gauge series from startup. The only application labels
are the worker name (`turn_sweep`, `schedules`, `channel_polls`,
`billing_reconcile`, `chain_verify`) and the five state values below.

| Gauge | Meaning |
| --- | --- |
| `nyxid_job_enabled{job}` | 1 for an enabled worker, 0 for a configured-off worker. Disabled workers still publish every series. |
| `nyxid_job_state{job,state}` | Exactly one of `starting`, `live`, `failed`, `stale`, `disabled` is 1. The other four are 0. |
| `nyxid_job_heartbeat_timestamp_seconds{job}` | Unix seconds of the most recent worker observation. |
| `nyxid_job_last_success_timestamp_seconds{job}` | Unix seconds of the latest successful pass, including a successful empty scan. A billing lease contender can report liveness while leaving this value untouched. |
| `nyxid_job_last_failure_timestamp_seconds{job}` | Unix seconds of the latest failed pass or substep, retained through recovery. |
| `nyxid_draining` | 1 while this process intentionally drains, otherwise 0. |

Timestamps include fractional seconds and start at 0 (never observed).
Enabled workers start in `starting`. A scheduled wait pulses every 15 seconds,
active work records progress checkpoints, and an intentional bounded provider
wait can pulse until its existing deadline. A fresh observation gives `live`
or `failed` according to the worker outcome. At 60 seconds without evidence,
including 60 seconds after initialization, the monotonic clock gives `stale`.
A zero interval keeps a disabled worker in `disabled` indefinitely. A process
restart resets its observation history. Scraping only reads memory. It cannot
start a job, refresh evidence, access MongoDB or call downstream services.

For manual diagnosis, `GET /internal/v1/health/jobs` on the private dispatch
listener returns HTTP 200, `Cache-Control: no-store`, the `draining` boolean and
a `jobs` object keyed by worker name. Each entry has the same `status` and
three RFC 3339 or null fields (`heartbeat_at`, `last_success_at`,
`last_failure_at`). Both endpoints read the same process snapshot.

### Per-replica alerts

These PromQL examples assume a discovery label `service="nyxid-backend"`.
With the default `honor_labels: false`, the collector keeps its target `job`
label and stores the application's `job` as `exported_job`. Check the stored
labels in each environment. Match drain suppression to the exact target.

```promql
# Current failure or stalled worker, per target and worker.
(nyxid_job_state{service="nyxid-backend",state=~"failed|stale"} == 1)
  unless on (cluster,namespace,pod,instance) (nyxid_draining{service="nyxid-backend"} == 1)

# A failure within the last two minutes, even if the worker has recovered.
(nyxid_job_last_failure_timestamp_seconds{service="nyxid-backend"} > time() - 120)
  and (nyxid_job_enabled{service="nyxid-backend"} == 1)
  unless on (cluster,namespace,pod,instance) (nyxid_draining{service="nyxid-backend"} == 1)

# Discovered target whose scrape failed.
up{service="nyxid-backend"} == 0

# Expected running pod missing from discovery altogether.
nyxid_expected_backend_pod unless on (cluster,namespace,pod) up{service="nyxid-backend"}

# Successful scrape missing the schedules worker. Evaluate for each fixed name.
(up{service="nyxid-backend"} == 1) unless on (cluster,namespace,pod,instance)
  nyxid_job_enabled{service="nyxid-backend",exported_job="schedules"}
```

`nyxid_expected_backend_pod` denotes a platform recording rule sourced from
Kubernetes inventory. Select the environment's backend Deployment, its owned
ReplicaSets and their running pods, excluding pods with a deletion timestamp.
Build this inventory independently of scrape annotations and application
metrics. Compare desired replicas with running pods separately to detect a
Deployment with no pods. Keep old-version pods visible as unsupported
coverage during rollout. A terminating pod's drain suppresses its own worker
alarm only. Disabled workers have explicit zero enabled samples, so a missing
series on an otherwise healthy target still signals incomplete coverage.
