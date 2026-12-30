# NyxBot turn traces (NyxID #2280)

Use the existing admitted turn UUID as the support ID. `X-NyxID-Trace-Id`
returns that UUID when admission finishes before HTTP headers. `X-Request-Id`
remains a separate, server-issued per-request ID. Before admission, the trace
header retains its request-ID fallback. A response that has already started
cannot acquire a new header: queued receipts link the original request to their
winning turn after the binding transaction commits.

This release instruments NyxID. NyxAgent and CMA continue working without
changes, but their internal spans and CMA's queued response adoption require
counterpart releases. Missing records are diagnostic gaps, never success.

## Identity and trust

`backend/src/turn_trace.rs` owns a non-authorizing typed context. A turn's W3C
trace ID is its UUID without hyphens. The logical root span is the first eight
bytes (big endian, zero replaced by one) of SHA-256 over
`nyxid-turn-root-v1:` followed by the 16 UUID bytes. Child spans and request IDs
are fresh. Recovery can reconstruct the root from existing persisted turn IDs.
Admission records use committed admission time; settlement is a separate root
milestone. Attempt spans are independent; engine idempotency keys, including
continuation/image suffixes, remain unchanged. Retry/causal admission links use
`related_turn_id` when the caller already knows the source turn.

Ingress IDs are server-generated. A browser, webhook or arbitrary trace header
cannot select a turn. MCP/proxy callbacks attach only after authentication has
loaded an exact live turn and one valid `traceparent` (at most 256 bytes) matches it. Missing,
malformed or stale propagation emits an uncorrelated metadata record with a
closed `gap_reason`; it never attributes an old callback to a successor turn.
Internal work uses explicit captured context or reconstructs it from its exact
persisted source. Nothing in this module authorizes execution or changes fences.

Turn egress replaces `traceparent`, `x-request-id`, `tracestate` and `baggage`
after execution identity/approval validation. Only the generated W3C parent and
request UUID are sent. Authenticated callbacks with missing or mismatched context
strip caller correlation at egress and use a fresh request UUID, without adopting
the current live turn. This distinction survives detached work and body polling.
Unrelated proxy traffic keeps its existing forwarding behavior. Node metadata is injected before normal signing; signed
bytes and node request IDs are not edited afterward.

`NyxbotEvent.trace_request_id` is optional, server-authored metadata on the
existing receipt insert. Binding reads it from the already-required
`findOneAndUpdate` result, and emits its link only after commit. A source joining
an already-active turn returns the association through the same transaction;
it does not emit a new admission. Legacy receipts have no source-request link. No trace-only recovery lookup or repair worker is added. Delayed
sends use the original event/reply turn, even when the conversation has moved on.

## Output and privacy

The `nyxid::turn_trace` target emits one JSON object per line to stdout through a
dedicated, bounded writer. Other log targets keep their existing format.
Collectors should select JSON objects with `target == "nyxid::turn_trace"` and
`schema_version == 1`; human-readable stdout lines are not trace records.

The closed schema contains:

| Field | Contract |
| --- | --- |
| `schema_version`, `target`, `service` | `1`, `nyxid::turn_trace`, `nyxid` (counterparts use `nyxagent`/`cma`). |
| `instance_id`, `timestamp` | Random process UUID v4 and RFC3339 UTC timestamp; no hostname/config values. |
| `turn_id`, `trace_id` | Canonical turn UUID v4 and its lowercase 32hex form; absent on pre-admission/uncorrelated ingress. |
| `span_id`, `parent_span_id` | Nonzero lowercase 16hex ID; parent is optional. |
| `request_id` | Server-issued UUID v4 for this operation; arbitrary upstream request IDs are excluded. |
| `phase` | `start`, `end`, `link`, `milestone`. |
| `stage` | `ingress`, `admission`, `execution`, `capacity_wait`, `skill_preload`, `engine`, `runtime_prepare`, `runtime_start`, `model`, `first_output`, `first_text`, `acknowledgement_created`, `acknowledgement_reused`, `tool`, `mcp`, `proxy`, `proxy_headers`, `proxy_body`, `node_headers`, `channel`, `channel_part`, `replay`, `gateway`, `platform`. The reader also accepts counterpart service stages: NyxAgent runtime preparation/start, model and tool operations, and CMA platform delivery. |
| `outcome` | `completed`, `failed`, `cancelled`, `unknown`, `streamed`, `silent`, `confirmed`, `rejected`. Optional on nonterminal records. |
| `duration_ms`, `http_status`, `error_code`, `part_index` | Optional bounded unsigned numbers. Duration is omitted when unmeasured. |
| `ingress_request_id`, `related_turn_id` | Optional server-issued UUID links; no source capability/platform ID. |
| `gap_reason` | Optional `missing_parent`, `invalid_parent`, `mismatched_turn`. No claimed victim trace ID is emitted. |
| `guest_service_failure` | Optional closed reason on an organization channel guest service failure. Correlated records use `mcp` or `proxy`. An uncorrelated record uses `ingress`, shares the gap's server request ID, and carries `gap_reason`. |

No prompt, answer, reasoning, tool argument/result/name, content hash, media,
raw error, header map, URL/path/query, credential/ciphertext, platform sender,
chat/thread ID, gateway capability, IP or user agent enters this envelope.
Serialization never inherits surrounding tracing fields. Existing consent/DNT
product telemetry is unchanged; raw turn IDs are not added to analytics.
Existing audit calls gain `event_data.turn_id`, `trace_id`, `trace_span_id`,
`trace_request_id` before hashing/spawning. An explicitly different persisted
source turn retains precedence. No new audit is emitted just for a span, and
existing chained audit rows are never rewritten.

Every assistant HTTP response writes one line to the server log with the
request ID, the route template and `duration_ms`, the time until the response
headers. A streamed reply can continue after that time.

## Timing and coverage

Ingress ends at response headers; it does not drain SSE. Engine/proxy response
spans end at body completion, stream error, or drop. MCP outcomes use the actual
JSON-RPC/tool result, not just HTTP 200. `proxy_headers` measures outbound
admission/send through headers. Existing relay diagnostics supply `proxy_body`
terminal milestones even across detached streaming tasks. `node_headers` ends
at node response headers (or the buffered response), not at a streaming body's
EOF; the enclosing proxy/engine span and relay diagnostic measure consumption.
Node internals are not claimed as instrumented.

`skill_preload` emits metadata-only start/end spans around live Ornn skill
preloading before engine dispatch, for owner turns and enrolled channel guest
skill turns. A successful outer preload result (`Ok(Ok(_))`) finishes as
`completed`; an outer error or the 30-second timeout finishes as `failed`.
Completed preparation can contain the existing unavailable notice for an
individual skill; it does not certify that every source loaded. Child `proxy`
operations inherit the preload context. Their durations overlap the enclosing preload and must not be
summed. No skill bodies, paths or source content enter these records. Counterpart
NyxAgent `runtime_prepare` and `runtime_start` spans describe runtime setup
separately from model inference (`model`); their availability depends on the
counterpart release.

Capacity-wait and first-output timings reuse existing turn observations.
`gateway` ends after its bounded response body. A successful gateway HTTP
exchange is transport completion only. `channel` records distinguish confirmed,
rejected, unknown, streamed (platform delivery unconfirmed), and intentional
silence. A crash/drop never triggers an observational retry or fabricated
confirmation. `replay` spans measure snapshot/SSE consumption and end as `streamed`, never
platform confirmation. Native replay/snapshot handling retains its current ownership
barriers and legacy wire shapes; its future negotiated correlation contract is
a counterpart rollout dependency. Execution and delivery outcomes stay separate.

### Model and tool calls before first text

The original POST subscription emits one `first_text` milestone immediately
before yielding its first nonblank `block.delta`. Its `duration_ms` uses the
[same handler clock as the phase histogram](SERVICE_MONITORING.md#listener-and-metric-contract).
Reasoning, tool events, whitespace, resumed SSE and engine `first_output` do
not qualify. Disconnects and turns without text can lack this milestone.
The root `execution` settlement remains independent of client delivery.

A NyxID `model` milestone marks the current `proxy` span after the live
assistant model observer identifies a request on the service proxy or LLM
gateway. For a `pool:` alias, only the outer gateway span carries the marker,
including when the proxy tries another member. Use the marked span for start
and end. The count includes callbacks that fail after identification.
It cannot establish
provider inference, see calls bypassing NyxID, or recover unmarked callbacks.
NyxAgent `model` and `tool` spans describe engine-side operations separately.
Do not sum across producers or add nested/overlapping durations. A later call
after a failure is a follow-up of unknown purpose unless the engine provides
explicit retry evidence. No argument comparison or model strategy is inferred.

NyxID `mcp` end records carry fixed classifications from dispatch, trusted
decision metadata and [service outcomes](chat/08-nyxagent-engine.md#service-tool-outcomes).

| Field | Values |
| --- | --- |
| `tool_family` | `tool_search`, `service_discovery`, `service_execution`, `workspace`, `other`. Direct and wrapped Workspace tools use the same native registries. |
| `tool_outcome` | `success`, `waiting`, `rejected`, `failed`, `unknown`. Waiting and rejected decisions use the existing top-level `rejected` outcome. HTTP 200 alone establishes neither success nor consent. |
| `failure_kind` | Optional `denied`, `invalid_acknowledgement`, `permission_mode`, `connection_unavailable`, `provider_resolution`, `invalid_arguments`, `downstream`, `transport`, `policy`, `stopped` or `unknown`. Success and waiting omit it. |

An allowlisted native refusal without a more specific classification, such as
`orchestrator_only`, records `rejected` with failure kind `policy`. Provider
response text cannot supply a native policy decision.

A committed pending request emits `acknowledgement_created` or
`acknowledgement_reused` on the current span. Reuse preserves the original
card creation time. Neither milestone proves display, user action or execution.
Aborted transaction attempts emit neither. Admission, card and first-text
records include `process_ms`, a monotonic millisecond sample relative to a
process-local origin. Compare it only within one `instance_id`. The reader
reports admission observation to first new card and first new card to first
text. Missing samples, reversed intervals and cross-process intervals are
`null`. Correlation still uses exact turn and span identities across replicas.

## Admin reader

Export the selected NDJSON records from service stdout, retaining their original
JSON fields. No network/database/credentials are needed by the reader:

```sh
python3 scripts/turn-trace.py --trace-id 11111111-1111-4111-8111-111111111111 --input nyxid.ndjson nyxagent.ndjson cma.ndjson
python3 scripts/turn-trace.py --trace-id 11111111111141118111111111111111 --input nyxid.ndjson --json
```

To compare ordinary questions, confirmation flows, failed tools and Workspace
assignments, retain the deployment version and task category alongside the
export. Select the same task and version cohort before comparing counts.

```sh
python3 scripts/turn-trace.py --trace-id "$TURN" --input nyxid*.ndjson nyxagent*.ndjson --json |
  jq '{coverage, iterations, calls: [.steps[] | select(.model_call_index or .tool_call_index) |
      {service, span_id, parent_span_id, start, end, model_call_index, tool_call_index,
       tool_family, tool_outcome, failure_kind}], milestones, execution}'
```

`iterations.calls` separates NyxID and NyxAgent. For each producer, the reader
numbers distinct spans in observed start order from one. An end-only span sorts
by its end and stays incomplete. Counts distinguish observed spans from starts
and ends strictly before first text. Missing text or a missing producer leaves
the corresponding counts unknown. Timestamps give observed order only. Check
clock skew before interpreting close cross-replica events. Neither sequence
numbers nor any correlation IDs are Prometheus labels. Older exports may lack
model markers, tool classifications and milestones. Zero observed calls cannot
prove that no calls occurred.

The reader accepts out-of-order records, deduplicates exports, pairs spans,
links bounded ingress records, and lists the longest observed operations. It
never computes latency from clock differences between hosts or sums overlapping
spans. Missing counterparts, root/terminal records, ingress links and malformed
or truncated input are shown as partial coverage. Channel milestones are kept
separate from HTTP transport outcomes. No records means unavailable coverage.
The reader discards unrecognized fields and never echoes invalid input.
RFC3339 timestamps accept one through nine fractional digits with `Z` or a
numeric timezone offset on Python 3.9 and newer. The reader normalizes them to
UTC at microsecond precision, truncating sub-microsecond digits. Non-string,
malformed or more-than-nine-digit timestamps are rejected consistently across
Python versions. Elapsed time continues to use recorded monotonic `duration_ms`;
rendered wall-clock timestamps do not determine durations.

Bounds: 2 KiB per line, 20,000 selected records, a 20,000-record ingress cache,
1,000,000 lines and 128 MiB scanned per invocation. Export a narrower window if
these limits are reached. A missing cached ingress is reported explicitly.

Admins/operators can also use **Admin → Audit log → Search field → Turn ID
(exact)**, or `GET /api/v1/admin/audit-log?turn_id=<UUID>` and the matching
`/count` route. Both use the same UUID validation and exact equality, reject
invalid/empty values, and retain current RBAC. Both queries explicitly match
the string type and UUID on `event_data.turn_id` to bound the scan to one
turn. Counts and all page sorts use the single partial index
`audit_log_turn_trace` on `(event_data.turn_id, created_at, _id)`.
Chronological pages read in index order. MongoDB sorts other columns in
memory over the matching rows and can spill to disk if needed. The page
window is 10,000 rows and each query has a three-second limit. See the
[audit API](API.md#get-apiv1adminaudit-log) for retry behavior.
Audit history is supplementary: it is not a complete timing trace. Old audits
without turn metadata remain unchanged and are not retroactively correlated.

### Organization guest Sheets append (#2704)

Use the admitted turn UUID to read the protected NyxID trace. Look for a
`mcp` or `proxy` milestone with `guest_service_failure`.

- `approval_required` means the effective policy required an approval. Check
  the connection owner's organization preference and the resolved catalog
  service's override. Guests cannot request or reuse owner approvals.
- `approval_denied` means policy blocked the operation outright.
- `guest_operation_denied` means a guest access or operation check blocked
  execution. For a Sheets append, check the effective operation access and
  whether the submitted query had exactly one `insertDataOption=INSERT_ROWS`.
  This option satisfies a guest operation restriction. Approval is a separate
  check.
- `invalid_tool_arguments` means MCP could not prepare the supplied inputs.
- `downstream_http_error` records a downstream HTTP 4xx or 5xx as `failed`
  with its status. A 5xx after dispatch leaves the write's effect unknown.
  Confirm the provider's specific cause and any write using authorized evidence,
  including the credential's file access and row readback when relevant.

MCP also records the code in the existing tool activity's failure reason.
Audit records can corroborate execution when present. If an authenticated
callback has a propagation gap, search for its exact server request ID in the
protected NDJSON when that ID is available. The gap and any observed failure
share that ID. Keep those records unlinked from the turn report. Missing
NyxID records leave tool execution unknown. This reason field covers observed
decisions and HTTP responses. A timeout or internal error can leave only a
generic failure record. Use the authorized NyxAgent or gateway trace to determine
whether a tool attempt was made.

The reported 07:37:25 and 07:39:36 UTC turns on 23 November 2026 lack authorized
per-turn evidence for the tool attempt, final query, dispatch policy, and
admission or downstream outcome. These diagnostics are prospective. Live
acceptance also needs an authorized guest append with row readback and a
denial on an unrelated workbook through the same connection.

## Resource budget and rollout

There are zero trace-only MongoDB reads/writes/transactions and no synchronous
collector calls. Trace metadata piggybacks existing writes; the audit index adds
ordinary index-maintenance cost. No per-token, per-chunk, heartbeat or typing
records are emitted. Each measured operation has at most a start and terminal
record plus bounded lifecycle milestones. Stream wrappers observe terminal
poll/drop without buffering or parsing content.

The process-wide queue holds at most 4,096 closed records, comfortably below
16 MiB. Records contain only fixed-size primitives and static metadata; recording
does not allocate owned strings. The writer formats IDs and serializes records
to less than 2 KiB, reusing one output buffer. Execution uses `try_send`; a full/disconnected writer increments
a fixed counter and never blocks, spills to MongoDB, retries a send, or changes
execution results. The writer reports cumulative drops at most once per minute
when it can make output progress. A process killed while output is blocked can
lose queued records and its last loss count; reports must remain best-effort.
The performance targets are <100 microseconds p99 per boundary, <1 ms p95
pre-dispatch overhead, and <1% mocked-upstream throughput regression. See the
validation report for measurements and shared-host limitations. The manual
throughput check sustains 32 concurrent HTTP calls over 1,024 requests per sample
against a 20 ms mock upstream, with request recording disabled. Two warmups and
twelve measured samples rotate baseline, healthy-writer and full-queue ordering.
The healthy writer uses the production encoder; the benchmark excludes stdout
I/O and measures median elapsed-time regression with the unchanged 1% limit.

The turn filter requires the existing audit index. The UI offers the field
only when the backend advertises it. List/count responses acknowledge the canonical `applied_turn_id`. The UI
refuses rows/counts from an old replica that silently ignores the filter; retry
after the rollout or pin admin requests to the upgraded pool. Roll out counterparts separately. No historical backfill, feature
activation, external collector, or service deployment is performed by this PR.

## Collection runbook placeholder (owner/infra)

**Expected input:** NDJSON stdout from NyxID, NyxAgent and CMA with the versioned
envelope above. Preserve timestamps, process IDs and trace/span IDs verbatim;
collect all replicas, including asynchronous workers. Index exact trace/request
IDs without turning them into metric labels. Apply administrator-only access
and an explicit operational retention policy.

**Deployment-owned decisions:** collector/product, transport, routing and JSON
selection, retention, access control, loss alerts, cross-service export/query
commands and an end-to-end staging exercise. Fill this section in the infra
work. No collector installation or collector-specific command is included here.
