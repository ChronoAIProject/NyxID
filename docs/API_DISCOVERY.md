# API Discovery and Catalog

Admin service creation, provider linking, and legacy vendor retirement are documented in [SERVICE_CONFIGURATION.md](SERVICE_CONFIGURATION.md).

NyxID now documents both its own API surface and the downstream APIs it proxies. This guide shows where those documents live, how downstream specs are discovered, and how to test everything through NyxID instead of talking to services directly.

---

## NyxID's Own Docs

The four docs endpoints below accept human account credentials. Registered app tokens follow the [account management policy](API.md#registered-apps-and-account-management). Agent Keys and service accounts cannot fetch this document.

| Endpoint | Purpose |
|----------|---------|
| `GET /api/v1/docs` | Scalar UI for NyxID's OpenAPI 3.1 document |
| `GET /api/v1/docs/openapi.json` | Raw OpenAPI 3.1 JSON for NyxID |
| `GET /api/v1/docs/asyncapi.json` | Raw AsyncAPI 3.0 JSON for NyxID's streaming protocols |
| `GET /api/v1/docs/catalog` | Unified catalog page for downstream service docs |

The server builds its own OpenAPI document on request. Scalar reads it directly.
Downstream tool discovery reads service specifications separately.

For Agent Keys, connected services, the catalog, provider OAuth initiation,
connect links, LLM status, nodes, triggers and channel management, generators can use these conventions.

- `operationId` identifies a method and path. `security` describes the HTTP
  carriers. `x-nyxid-credentials` lists the supported classes among
  `user_session` (cookie or first-party account token), `oauth_client`,
  `api_key` (ordinary Agent Key), `service_account` and `anonymous`.
  This list describes possible callers. Resource and scope checks still apply.
  Delegated and relay tokens have separate policies.
- `x-nyxid-idempotency` identifies the four operations that support
  [creation retries](API.md#creation-retries). `windowSeconds` bounds the retry
  window. `conflictDetails` references the tagged variants of `details` for
  these HTTP 409 responses. Preserve other conflicts and unknown reasons.
  A header parameter alone does not imply this contract.
- `x-nyxid-conditions` records additional checks. `oauth_management_rollout`
  means the client needs designation when enforcement is enabled.
  `api_key_write` requires write or admin. `api_key_all_services` requires
  unrestricted service access. `llm_proxy_scope` requires proxy, proxy:* or
  llm:proxy except for session cookies. `service_account_key_metadata`
  selects the scoped metadata projection. `service_account_catalog_editor_only`
  limits the service-account PUT to catalog recommendations. Chat references,
  assistant-personal requests and bound links have first-party restrictions.
- Application errors use [the error envelope](API.md#error-format).
  A response's `x-nyxid-errors` maps actionable error keys to numeric codes.
  Preserve unknown keys, details and HTTP status. Body and parameter
  extraction can fail before the application produces JSON.
- Redact `x-nyxid-secret: true` fields, including URLs containing grants.
  `x-nyxid-open-response-values: true` includes all response vocabularies,
  including statuses, kinds, platforms and tagged variants. Request validators
  still use the documented input values.
  Keep unknown values and tolerate new object fields. A required nullable
  property is always present. An optional non-null property may be absent.
- An ordinary account GET on `/keys` may provision new connections. Agent Key
  inventory reads skip provisioning. The two list representations overlap for
  empty lists. On `POST /connect-links`, only the custom HTTP branch uses
  `Idempotency-Key`. Repeating a catalog request can create a second link.

For [nodes](NODE_PROXY_ARCHITECTURE.md), registration accepts an Agent Key
with write or admin scope and unrestricted node access (`api_key_all_nodes`).
Update machine settings and binding priority separately. The agent WebSocket
at `/nodes/ws` is part of AsyncAPI.

For [trigger management](API.md#inbound-triggers), `automation_requires_session`
applies to schedules and assistant delivery, including changes to assistant
delivery. With `automations_filtered`, only first-party callers see automations
in a list. Replay with preconditions requires a first-party session even for
ordinary webhooks. The public event ingress has a separate contract.

For [channels](CHANNEL_BOT_RELAY.md), use the platform catalog at runtime.
Preserve new platforms, fields and capabilities. Managed completion accepts
platform-specific string fields alongside the label and optional organization.
Treat all completion inputs as secret. The JSON result uses HTTP 201. With
`Accept: text/event-stream`, HTTP 200 starts progress events with a `stage`
and ends with a `result` or an error envelope. The response extension
`x-nyxid-event-schema` describes the JSON in each data event. A bot create can return 200
when it reuses an existing bot. A delete can return 200 with a cleanup receipt
or 204. A conversation message query with `source_event_id` returns one
source result instead of a page.

- `forward_url_requires_session` covers forwarding changes.
  `member_bots_require_session` covers listing bots through membership alone.
  `route_authority_requires_session` covers agent initiation and guest key
  dedication on conversation writes.
- `assigned_agent` limits discovery to the calling Agent Key.
  `assigned_agent_or_bound_reply` allows the assigned key or a callback
  `reply_token` sent as Bearer within its message and operation limits.
  `agent_initiation_enabled` and `assigned_agent_or_owner_write` require an
  opted-in route and the assigned key or a first-party writer. Relay send
  accepts a JSON `idempotency_key`. Edits return `upstream_message_id` and
  `edited_at`. Attachment download returns bytes with a response Content-Type.
- Separate protocols excluded from this management inventory are
  provider-specific enrollment and migration (Meta, native WhatsApp and
  Telegram provisioning), guest policy, activities, and relay thread,
  CommonMark, history and sender lookup operations. The coverage test lists
  their exact templates.

The AsyncAPI document covers NyxID's current streaming transports:
- Node agent WebSocket control plane
- SSH-over-WebSocket tunnel
- MCP streamable HTTP
- Direct proxy SSE passthrough
- LLM gateway SSE streaming

---

## Downstream Spec Discovery

When you create or update a downstream service, NyxID tries to discover documentation automatically from the service's `base_url`.

### OpenAPI probe order

- `/openapi.json`
- `/swagger.json`
- `/docs/openapi.json`
- `/.well-known/openapi`
- `/openapi.yaml`
- `/openapi.yml`

### AsyncAPI probe order

- `/asyncapi.json`
- `/.well-known/asyncapi`

If the downstream service already exposes specs somewhere else, set them explicitly on the service:

```bash
curl -X PUT http://localhost:3001/api/v1/services/<service_id> \
  -H "Authorization: Bearer <access_token>" \
  -H "Content-Type: application/json" \
  -d '{
    "openapi_spec_url": "https://api.example.com/openapi.json",
    "asyncapi_spec_url": "https://api.example.com/asyncapi.json"
  }'
```

Notes:
- `openapi_spec_url` accepts the legacy alias `api_spec_url`
- sending an empty string clears a stored spec URL
- both URLs are validated with the same SSRF checks used for `base_url`

---

## Catalog and Proxied Specs

After discovery succeeds, NyxID exposes downstream docs through authenticated proxy-aware endpoints:

| Endpoint | Purpose |
|----------|---------|
| `GET /api/v1/proxy/services` | Service discovery JSON, including docs and streaming metadata |
| `GET /api/v1/proxy/services/{service_id}/docs` | Scalar UI for a downstream service |
| `GET /api/v1/proxy/services/{service_id}/openapi.json` | Proxied OpenAPI document |
| `GET /api/v1/proxy/services/{service_id}/asyncapi.json` | Proxied AsyncAPI document |

`GET /api/v1/proxy/services` now includes:
- `docs_url`
- `openapi_url`
- `asyncapi_url`
- `streaming_supported`
- `has_node_binding`

This makes the discovery endpoint useful as both a routing index and a developer-facing service catalog.

---

## Proxy-Aware Rewriting

When NyxID serves a downstream OpenAPI document, it rewrites `servers[].url` to the authenticated NyxID proxy route:

```text
{NYXID_BASE_URL}/api/v1/proxy/{service_id}/
```

That means:
- Scalar "Try it" calls stay inside NyxID
- auth, audit logging, approval checks, node routing, and delegation still apply
- consumers do not need direct network access to the downstream service

NyxID also annotates proxied specs with `x-nyxid-*` metadata such as the service ID and slug.

---

## Streaming Detection

NyxID marks a service as `streaming_supported` when either of these is true:
- the discovered or configured OpenAPI document exposes a response with `text/event-stream`
- an AsyncAPI document is available for the service

For direct proxy requests, NyxID now passes SSE through without buffering when:
- the client sends `Accept: text/event-stream`, or
- the upstream responds with `Content-Type: text/event-stream`

This behavior is reflected in:
- `GET /api/v1/proxy/services`
- `GET /api/v1/docs/catalog`
- `GET /api/v1/docs/asyncapi.json`

---

## Catalog Endpoint Discovery

Remote spec sync binds its endpoint transaction to the service's captured
`openapi_spec_url` and `updated_at`. If the parent changes during a fetch, the
same call reloads it and retries at most twice, using the existing 60-second
fetch cache. It stops if the URL is gone, the service is inactive or otherwise
ineligible, or a legacy service now has endpoint rows. Three consecutive parent
changes leave no stale writes and log a warning; a later create/update trigger
or process startup can try again. Legacy zero-row discovery also checks rows
inside the commit transaction, preserving concurrent curation. Embedded startup
overlays use ordinary additive reconciliation: they are compiled into the binary
and are not invalidated by unrelated parent timestamps. Hosted overlays and Tool
sync remain additive by name; unrelated administrator operations are retained.

`GET /api/v1/catalog`, `/catalog/{slug}`, and `/catalog/{slug}/endpoints` under `/api/v1` accept general and scoped agent API keys via `X-API-Key` or Bearer without proxy scope. Scheduled-invocation keys, service accounts, and relay tokens are rejected; delegated access retains the exact `account:read` GET exception. Catalog metadata uses template values and live platform grants, without instance connection flags or overrides. Private instance-backed access and mounted-spec fallback obey the effective key allowlist and Member/Admin org scopes. Discovery performs no auto-provisioning or pending-OAuth reconciliation. MCP `nyx__discover_services` gives unrestricted API keys the same discovery result as the owner's session; credential-free auto-connected templates remain suppressed for all callers. For restricted keys, instance-based suppression uses only visible instances. MCP discovery applies the same visibility rule as `GET /api/v1/catalog` for every caller: public and legacy rows, rows the actor created, and platform-key-enabled rows subject to live availability.

The catalog API exposes parsed OpenAPI endpoint metadata for any service that has an `openapi_spec_url`:

| Endpoint | Purpose |
|----------|---------|
| `GET /api/v1/catalog` | List catalog entries (add `?include_all=true` for system services) |
| `GET /api/v1/catalog/{slug}` | Full catalog entry with rich metadata |
| `GET /api/v1/catalog/{slug}/endpoints` | Parsed API endpoints from the service's OpenAPI spec |

The list returns `{"entries":[...]}` in ascending name and ID order. Omitting
`limit` and `cursor` returns every match. To browse in pages, pass `limit`
(1–60) and repeat the same filters with the opaque `next_cursor` as `cursor`.
A cursor without a limit uses 24. The last page omits `next_cursor`. Each
request checks live visibility and platform grants before counting rows.

- `q` matches a literal substring of name, slug, service category (legacy
  default `connection`) or description, ignoring case. Surrounding whitespace
  is removed, blank searches match everything, and the maximum is 100 Unicode
  characters after trimming. [Analytics](TELEMETRY.md#event-data-and-limits)
  records only the filter kind `search` and page result count.
- `slugs` selects up to 24 comma-separated exact catalog slugs. `models_only=true`
  selects templates with inference metadata or the `chrono-llm` slug. These
  filters narrow the same catalog as the ordinary list. The Plugins page
  uses them for connected apps and the model picker independently of search.
- Invalid limits, malformed cursors, oversized searches and invalid slug lists
  return HTTP 400. `include_all=true` includes system services and tools.
  Otherwise `offering_kind=tool` selects tools alone and the default excludes them.

The catalog returns the stored `auth_method` string verbatim in
`entries[].auth_method` unless it is exactly `"none"` and the catalog selects a
service provider requirement. In that case, the catalog returns the selected
requirement's stored `injection_method`.

For a service with a stored `provider_config_id`, the catalog selects the first
requirement for that service with the same `provider_config_id`. If none
matches, the catalog selects no requirement. If the service has no stored
`provider_config_id`, the catalog selects the first requirement returned for the
service, when one exists. Requirement order is unspecified.

The catalog fills `entries[].auth_key_name` independently. It uses the stored key
name when nonempty, then the selected requirement's `injection_key` when present
(even if empty), and otherwise `"Authorization"`.

These fields describe the service template. A specific connection can resolve a
different auth method or key name. Keep the stored method from
`GET /api/v1/services` and the effective template method from
`GET /api/v1/catalog` as separate facts for the same service.

The `/endpoints` response includes structured endpoint data:

```json
{
  "slug": "llm-openai",
  "openapi_spec_url": "https://api.openai.com/v1/openapi.json",
  "endpoints": [
    {
      "name": "create_chat_completion",
      "description": "Creates a model response for the given chat conversation.",
      "method": "POST",
      "path": "/chat/completions",
      "parameters": null,
      "request_body_schema": { ... },
      "request_content_type": "application/json",
      "request_body_required": true,
      "response": {
        "content_types": ["application/json"],
        "binary_artifact": false
      }
    }
  ]
}
```

OpenAPI and Swagger endpoint discovery charges inline values and local reference targets against an expansion budget of 4,096 JSON values per parameter, request body, or response and 65,536 per parse. Discovery keeps the `$ref` object and continues parsing when a target exceeds the remaining budget or would require more than 16 nested references.

The parsed endpoint view applies declarative MCP projections: `x-nyxid-mcp-enum` on a path/query parameter narrows its declared enum, and `x-nyxid-mcp-media` on requestBody selects a declared media type. The complete hosted HTTP OpenAPI document retains all declared choices. Google upload tools therefore advertise media/base64 only while the HTTP spec also documents multipart/related.

Published stored catalog Binary operations have a chat-only rendered schema
for every eligible non-guest owner's live chat key, without a feature-flag read.
`tools/list` and tool search preserve the original base64 body property and add a
UUID `attachment_id`, requiring exactly one via `oneOf` and dispatch validation.
Use body for model-authored content and attachment_id for existing uploaded or
downloaded files; declared parameters remain unchanged. Lookup errors log a warning
and preserve unchanged schemas, and ineligible callers or listings without
candidates perform no attachment-schema reads. Both system overlays (including connections that inherit an active system
catalog's own default hosted overlay URL, whose matching published `Binary`
operations rebind to their stored `ServiceEndpoint` rows) and
Catalog-Manager-created rows qualify; custom or remote instance-mounted specs,
generic proxy, node routes and async operations do not. Binary MCP uploads refuse
empty decoded base64 bodies and empty resolved attachment payloads before
dispatch. This does not set `attachment_input`
or change the stored schema, contract digest, `/mcp/config`, exact descriptors
or ordinary MCP discovery. Direct and meta dispatch inject authorized bytes
server-side, bind owner confirmation to the file and request, and revalidate at
HTTP egress. See [Assistant uploads](chat/10-uploads.md#raw-file-uploads-from-attachments)
for fences, content types and rollout. During rolling deployment, handle calls
reaching an old replica receive its existing base64-body-required error until it
is upgraded; body-only calls work on both versions. Lark managed writes keep their
separate `assistant:attachment-writes` gate. Confirmed binary files captured within the
byte and memory limits return compact file handles in owner turns without a flag.
Textual candidates and unavailable capture preserve the legacy response reader.

### Archive one Zoho Mail attachment in Lark Drive

In a live personal NyxBot turn, `nyx__archive_zoho_attachment` takes a closed
`selection` of the seven IDs below. Tool listing, search, direct calls and
`nyx__call_tool` use the same contract. A human action card displays the exact
selection, filename and size in every access mode. After Allow, retry with the
same selection and its `acknowledgement_id`. The card binds the stored review
and both credential bindings. NyxBot receives the status and successful file
token. Denial, a stopped turn and changed authority prevent dispatch.

The mandatory archive card preserves ordinary personal service approval policy.
With an explicit Writes only preference in Nyxmode, Allow on that card
can be followed by separate ordinary approvals for Lark `upload_prepare` and
`upload_all`. Each request evaluates its own policy once through the normal
proxy pipeline. Explicit deny effects, grants and live user/turn gates still
apply; both selected legs recheck current Deny rules for the calling API key at
egress, including a Deny installed while a POST waits for its owner. The archive
card does not bypass them. First-party session execution keeps its ordinary
personal approval semantics.

Archive action cards carry `confirmation.mandatory: "zoho_lark_archive"` and
remain visible and decidable in Full access. Full-access retirement preserves
these cards, including legacy archive cards identified by their exact tool
name. The card explains that archiving the attachment requires the owner's
confirmation in Full access. Normal expiry and one-use consumption still apply. The owner uses the
card's existing full-review and Allow controls; agent, voice and chat-reply
decisions cannot approve the archive card. Clients load the updated frontend
to apply this classification; an already loaded older bundle needs a refresh.

A first-party user runs `nyxid service archive-zoho-attachment --help` for the
required selectors. Supply the two personal service connection IDs shown by
`nyxid keys`, the Zoho account, folder, message and attachment IDs, and the
Lark Drive folder token. The CLI displays the exact source, filename, byte
count and destination for confirmation. The terminal review is separate from
standard output, which carries the status and, on success, the Drive file token.

`POST /api/v1/zoho-lark-transfers/review` checks the two selected connections
and provider metadata. The response binds a short-lived confirmation to those
resources and their credential bindings. `POST /api/v1/zoho-lark-transfers/{id}/confirm`
accepts only the confirmation. After approval the server rechecks the source
and folder, reads bounded bytes into private memory and uploads the original
file to the selected Drive folder. No operation exposes those bytes, a
download URL, a chat attachment or a readable temporary handle.

The helper supports personal `api-zoho-mail` and `api-lark` connections. It
uses the selected message's attachment metadata and content APIs. Lark's
metadata-only upload preparation checks edit access to the selected folder.
The file upload uses `/drive/v1/files/upload_all`, parent type `explorer` and
the exact folder token. The attachment must fit both Lark's 20 MiB single-file
limit and the configured proxy request limit including multipart framing.
The selected node must be online and support signed HTTP v2. The node loads its
operator-managed credential from the service's slug slot and applies the local
destination policy. The transfer uses the same logical node across replicas and
reconnects.

One durable intent per owner and provider resource serializes the external
write. Its unique key includes the authorized Zoho regional API base, account,
message and attachment IDs, and the authorized Lark API base and absolute
folder token. Zoho folder ID addresses and re-authorizes the selected message;
it does not define the duplicate key. A moved message must still pass fresh
metadata verification at the selected folder. Regional hosts and different
accounts/resources remain independent, even when numeric IDs coincide. Lark
[defines each folder token as its unique identifier](https://open.larksuite.com/document/ukTMukTMukTM/uUDN04SN0QjL1QDN/files/guide/introduction);
the relative `root` alias is refused. No profile lookup or extra profile OAuth
permission is required. Provider behavior for moving a selected message is
part of restricted live acceptance.

Connection aliases, deletion/re-addition and credential epoch rotation do not
create a second intent for the same proved resource. Every review still binds
all seven selectors and both current credential bindings. Changing a pending
selection rotates its confirmation. Concurrent aliases share the same unique
resource mutex; an active attempt retains its exact reviewed connections and
node, and cannot adopt another alias's approval. Successful and uncertain
replays require fresh authorized source and destination metadata, including
when confirming a duplicate or waiting for an active attempt. The server never
returns a historical token merely from a transfer ID or an unproved route.

Human approval waits retain a renewable preparing admission while the caller
and active turn remain live. The three-minute dispatch lease begins only at
the final direct HTTP send or signed node dispatch barrier, after request
preparation and live authority checks. A proven failure, denial, expiry or
credential-target refusal before a possible send expires that confirmation
and permits a fresh owner review. Cancellation, Stop and live authority checks
remain effective during waiting. A crash or failure after possible dispatch
preserves uncertainty; it never permits blind resend. A successful
acknowledgement stores the provider file token. A lost acknowledgement or
interrupted dispatch with no durable provider identity reports `uncertain`.
A filename match does not resolve it.

The fixed Lark Upload All POST uses a fresh client with automatic retries,
connection reuse and redirects disabled on both direct and signed-node paths.
The backend retains its checked DNS, TLS and no-proxy destination policy. The
node retains its existing local TLS trust and proxy configuration. Metadata
reads, upload preparation and ordinary proxy clients keep their existing
transport policies. Only a direct first-hop transport error classified as a
connect failure proves that no upload body was sent and releases the
confirmation. REST returns HTTP 503 with `error: "lark_transfer_unavailable"`,
`error_code: 13500` and the fixed message "Lark Drive is temporarily unavailable.
No file was uploaded. Review the transfer again before retrying." NyxBot returns
a tool error with the same key and message; a fresh identical selection can
obtain a new owner card. This temporary provider refusal contains no host, IP
or transport detail and is excluded from internal proxy-fault accounting.
Other transport failures, timeouts without that proof,
disconnects after the body and uncertain provider responses keep the write
fence. Node transport errors retain their existing conservative classification.

Released installations have no older archive writer and require no rollout
acknowledgement. An installation that ran an earlier unreleased draft stops
and drains those draft writers before executing this resource-key protocol;
older draft writers do not participate in its alias mutex. Matching historical
rows without provider namespace proof refuse before provider access unless
`ZOHO_LARK_TRANSFER_PRERELEASE_DRAINED=true` acknowledges that drain. The
server then requires the exact historical selection and unchanged credential
bindings plus fresh matching metadata to adopt a row. Unknown realms, changed
historical bindings and duplicate legacy groups remain conflicts without an
upload or receipt disclosure; acknowledgement does not select a winning token.
The nonunique raw-resource lookup covers legacy `scope_key` rows in every state,
including success, uncertainty and dispatching, across mailbox folders. Proven
distinct modern realms coexist. The final wire guard also checks for matching
ambiguous legacy history. Existing owner erasure and the metadata-only export
projection apply to these internal resource identity fields.

The Lark/Feishu `bitable_media_upload` operation has a separate live-chat
capability. It appears in MCP `tools/list`, search and `nyx__call_tool` only for
owner chat keys with `assistant:attachment-writes` enabled (default off). Both
direct tool calls and meta dispatch accept an `attachment_id` from that live
conversation, `parent_type` (`bitable_image` or `bitable_file`) and the destination
Base's `parent_node`. NyxID derives the byte length, defaults `file_name` to the
sanitized attachment label, and supplies the mandatory JSON-string `extra` with
`drive_route_token` equal to `parent_node`. A supplied size or route token must
match. Success requires HTTP 2xx, `code: 0` and a nonempty `data.file_token`;
the upload does not create a Base record.

Original safe filenames, including meaningful extensionless names and a newly
supplied literal `attachment`, are preserved. New human/Lark uploads retain
optional filename provenance; absent provenance keeps legacy rows compatible.
Missing names and ambiguous legacy generic `attachment` labels receive a canonical suffix
from the stored content type: PNG/JPEG/GIF/WebP, PDF, DOCX, plain text, Markdown,
CSV, JSON and explicitly recognized audio/video types. Opaque or unknown types
keep a generic name. Filename bounds retain the original suffix when truncating
a named original, including browser uploads before retention. Explicit `file_name` overrides are preserved exactly. Direct
uploads and managed record-with-attachments operations share this default policy;
the file bytes and content identity do not change. See issue #2453.

Attachment access is granted only by the compiled overlay's trusted projection
on matching stored SYSTEM catalog operations for `api-lark`, `api-lark-bot`,
`api-feishu` and `api-feishu-bot`. Custom services, edited contracts and mounted
specifications, including a mounted copy of the hosted overlay, cannot grant
this capability. User uploads retain their live conversation/key/retention checks;
tool images and [eligible tool PDFs](chat/10-uploads.md#binary-tool-files) require
their producing live turn. For a tool PDF the caller must supply
`parent_type: "bitable_file"`. NyxID refuses a mismatched parent type before
approval. Consent binds the exact
canonical multipart bytes and boundary content type. When admission to this live-chat
operation requires a body limit, NyxID checks the caller's JSON arguments before
attachment lookup. Uploads authorized without a body limit retain the original
multipart encoding and confirmation identity. To pin
the destination Base, require an exact `parent_node` and declare
`attachment_id` and `parent_type` in the same closed object. NyxID uses those
arguments to resolve the file and write the multipart fields. During a rolling
upgrade, older replicas still return `body requires application/json` for a
body-limited upload. The upload is excluded from
`/mcp/config`, exact-operation views and descriptors, and refuses non-chat,
feature-off, exact, durable and async execution before provider effects. Existing
`bitable_record_create` discovery and JSON execution remain unchanged.

Path parameters normally encode their entire value, including `/`. An explicit
`allowReserved: true` on a path parameter opts it into multiple segments. NyxID
hosted overlays and stored endpoint rows may also use
`x-nyxid-path-segments: true`; remote specifications cannot enable that extension
(it is discarded after resolving parameter references and overrides). The
parameter's name never grants this behavior. Each segment is encoded separately;
empty segments in a nonempty value, dot segments, backslashes, controls and
nested encoded separators/dot segments are refused. A wholly empty value remains
zero segments for GitHub repository-root reads. The final path still passes the
unchanged proxy validator. Other reserved characters are not exempted from it.
The opt-in changes encoding only; existing operation allowlists are not widened.

The shared operation argument builder is used by MCP, node dispatch and exact
approval creation/redemption. REST proxy requests already carry a concrete path
and use the same unchanged validator. Endpoint contract digests bind this
parameter metadata, so adding or removing the opt-in invalidates an old exact
approval; argument and execution-authority digest formats are unchanged.

The [GitHub overlay](#hosted-catalog-overlay-specs) opts in the path for both
contents operations, `ref` for `get_ref`, `update_ref`, `delete_ref`, `get_commit`,
`get_combined_status` and `list_check_runs_for_ref`, and `basehead` for
`compare_commits`. For example, `heads/feature/x`
retains its slashes and `src/a b/file.ts` becomes `src/a%20b/file.ts`. The
fully qualified ref in the create request is a JSON string. Drive and Lark/Feishu
overlays use file/document IDs or tokens.

The spec is fetched through a hardened path with DNS pinning, 5MB response size limit, redirect policy, and 60-second caching. Specs may be JSON or YAML: JSON is parsed first and behaves as before; any other body is read as a single YAML 1.2 document (`yes`/`no` stay strings, integer response codes become string keys, anchors, aliases and `<<` merge keys expand) and must be a mapping with an `openapi`, `swagger`, or `asyncapi` field, so text or HTML pages are never taken for a spec. Expanded YAML is bounded separately from the response size (1,000,000 nodes, 10 MiB of text, 64 levels of nesting), which rejects alias bombs. At most four YAML documents are parsed at once per server; a request that waits more than 10 seconds for a slot is answered with 429, while JSON specs never wait. Failures report `Spec was not valid JSON or YAML: <reason>`. The manual `POST /services/{id}/discover-endpoints` route uses the same parser.

For MCP, instance-mounted specs normally use a separate 60-second cache entry
per owner. A URL under `/public/s/{slug}/` on the configured `BASE_URL`
origin or a [configured API alias](DOMAIN_MIGRATION.md) serves anonymous content.
Each server process shares up to 128 such entries across owners, keyed by the
full fetch URL including its query. Concurrent loads of the same URL share a
refresh. Each fetch uses the same hardened HTTP path and counts against the
public proxy's per-IP and daily limits.

MCP refreshes a public entry on the first request after ten minutes. On
HTTP 429, a server error, a transport failure or an unusable response body,
MCP logs a warning and serves the last usable copy for up to 24 hours from
its successful load. It waits up to ten minutes before retrying, without
extending that deadline. Other unsuccessful HTTP statuses invalidate the
copy, including 404 when a public rule is disabled. Without a usable copy,
MCP uses the [mounted-spec fallback](#hosted-catalog-overlay-specs). It waits
60 seconds to retry an invalid or oversized document, a document with no
operations, or an HTTP status that invalidates the copy. After HTTP 429,
5xx, transport errors or local failures, the next request may retry immediately.

### Connector image publication

The compiled LinkedIn connector exposes `publish_image_attachment` to live,
non-guest owner chat keys on a SYSTEM `api-linkedin` catalog connection. It
requires the published, unmodified hosted operation, a server-held connection
credential and the trusted LinkedIn API destination. Custom services cannot
opt in by naming an operation. A mounted instance specification retains its
operations. When the instance mounts NyxID's hosted LinkedIn spec, the
published catalog row supplies the image tool. Pausing that row removes the
tool from chat discovery. An independently supplied operation with the same
name keeps its own contract. Existing operations on independently
managed provider media retain their contracts. A ready preview includes the
draft ID and the authenticated original image. Status returns the draft receipt.
The provider image ID stays private until creation has a usable post receipt.
The chat operation is excluded from config, exact, background and ordinary
external MCP execution.

Use this tool in the originating NyxBot conversation. `preview` accepts a PNG
or JPEG `attachment_id`, an `author` URN, the full literal caption and a
UUID `request_id`. Use one request ID for retries of the same revision, including
lost responses and pending processing. A deliberate new revision uses a new
request ID. An edit also supplies the prior `draft_id`; replacing that draft
expires its pending/allowed publication cards and contends with its dispatch
barrier. Other drafts are independent. Reuse the original attachment when editing
the caption. The request ID binds exact attachment identity, content, authority
and contract; changing any requires a new revision. A cancelled revision stays
cancelled on replay, and a deliberate new revision can reuse its content.

Preparation applies the existing file-egress confirmation policy separately:
Auto and Ask every time require a card; Full access retains its automatic
receipt. It initializes, transfers and verifies readiness before returning a
ready immutable `draft_id`. Chat normalizes `author` to the existing `company` wire field before binding the request. Stored draft contracts retain the same catalog generation. Status, cancellation and publication use the author bound to the draft. Image processing is polled for up to 12 reads with
two-second intervals inside a 75-second preparation budget. Pending processing
can resume with the same request ID or `status` without reuploading. A failed
upload can retry before publication. The ready preview and the publication card
show the exact author, full caption and authenticated original image;
card metadata persists across reload. `cancel` closes an unsubmitted draft.
`publish` supplies
the same inputs and draft ID and always requires a one-use human decision in
that chat, including Full access. An approval binds the exact connection,
authority, page, caption, file identity and plaintext digest. A new payload or
changed authority requires a new preview and approval. No cross-thread file
handoff is implied by specialist delegation.

The backend owns temporary upload URLs and never exposes them to model
arguments or routine logs. For a personal profile, the LinkedIn adapter uses the selected member credential to register a feed-share image with `/v2/assets`, uploads the original bytes to the signed URL, and checks the registered asset ID and feed-share recipe. NyxID sends the signed upload without a bearer token. After confirmation, it creates a public image post through `/v2/ugcPosts` with the literal caption. A personal connection needs `w_member_social`; the profile URN uses the connected member’s `sub` from `get_profile`. A provider refusal to read back the UGC post leaves the creation receipt available for independent verification.

For a company page, the LinkedIn adapter initializes an organization
image and uploads original bytes to the exact HTTPS URL on the compiled LinkedIn
recipient set with redirects disabled. The Images upload receives only the selected
connection's OAuth bearer and the original MIME; proxy identity, delegation,
catalog-default and caller headers are omitted. The adapter explicitly selects
upload credential mode and required headers; no adapter inherits another's bearer
policy. Readiness is checked again after publication approval.
Only `AVAILABLE` for the selected organization permits post creation. Upload
expiry limits byte transfer; it does not invalidate an already ready image.
Provider calls reuse connection credential resolution, billing, audit and
live egress fences. Publication has a durable dispatch barrier; a repeated
approval cannot submit again. A timeout, lost response, missing receipt ID or
process interruption after that barrier retains an unknown or unverified
outcome. Creation status and a usable ID are persisted immediately on receipt of
headers, without reading the unused create body. A 201 without a usable ID remains
created but unverified. Proven pre-dispatch refusal can return to ready for a new
human decision. `status` needs only a draft ID, can read back a known post ID after
reconnect or attachment expiry, and never recreates the post. A stored digest of
the adapter's wire caption supports verification without retaining another copy
of the caption in the publication ledger. LinkedIn little-text characters are
escaped to preserve the literal visible caption. A verified receipt matches author,
caption, image and returned post identity (when present), and includes the
validated `x-restli-id` post URN and derived feed link. Creation evidence and
current readback status are separate facts, with creation, latest check and last
verified timestamps. Error responses never derive a feed link. Known provider
validation, authentication, unsupported method/media and throttling refusals are
failed tool results. Timeouts, conflicts and 5xx create responses remain
ambiguous and cannot be resent. A known creation remains successful when optional
readback fails. Receipt replays and local cancellation release unused billing
reservations; they cannot record a successful provider operation. Audit metadata
distinguishes provider effects, the logical result and verification. Failure stages, fixed codes and HTTP status are reported without provider
bodies, tokens, temporary URLs or arbitrary internal error strings.

LinkedIn company publication uses a BYO connection with the organization's
`w_organization_social` permission and the appropriate LinkedIn app approval.
Post readback additionally requires `r_organization_social`; lack of that optional
read permission preserves creation evidence and reports unverified status.
NyxID's deliberately restricted first-party LinkedIn OAuth scope allowlist does
not acquire these permissions. Existing member text and analytics contracts are
preserved. The metadata-only ledger has unique request keys and owner/thread
indexes, remains for the conversation lifetime to retain dispatch barriers, and
is deleted with the conversation or owner erasure. It does not delete LinkedIn
posts or uploaded images.

The provider wire contract lives in `service-adapters::image_publication`;
NyxID owns attachment authorization, immutable drafts, approval and dispatch
persistence. A fixture adapter exercises reuse without another production
connector.

### Read back a post with one photo

The hosted `api-twitter` operation `get_tweet` reads `GET /tweets/{id}` on
the selected connection. Request `post.fields=attachments,text,entities`,
`expansions=author_id,attachments.media_keys` and `media.fields=media_key,type`.
The operation forwards each field name as supplied. Existing `tweet.fields`,
`user.fields` and `expansions` calls still work. A text-only post can omit
attachments. The read returns the provider response, including any errors.

A caller with the creation receipt and approved text can use
`ExpectedXPhotoPost::matches` in the image publication adapter. Verification
requires HTTP 200 without errors, the exact post ID, author ID and text,
and exactly one saved media key in both `data.attachments.media_keys` and
`includes.media`. The included item must be a `photo`. Only a trailing
short link with a matching URL entity, character range and media key can be
ignored. Missing evidence, denial or a mismatch leaves creation unverified.
A failed read does not establish that the post was never created.

Startup sync keeps the endpoint ID, publication and active state. The changed
contract advances its operation generation once. Existing operation selections
still refer to the same route. Exact approvals bound to the previous contract
need a fresh approval. An older server can restore the previous fields on
startup. Check the advertised fields before requesting media during a rolling
upgrade and run startup sync on the new version after the last old server.

Manually registered endpoint names are case-sensitive and accept
`^[a-z][a-zA-Z0-9_]*$`, with a maximum of 100 ASCII characters. NyxID preserves
the supplied name when listing and resolving MCP tools. For example, a manual
`readEventContext` endpoint under service slug `cmaeg` is exposed as
`cmaeg__readEventContext`; its lowercase spelling is a different tool name.
OpenAPI endpoint discovery keeps its existing name normalization. Services with
protocol-defined mixed-case tool names should register those endpoints manually.

### Rich catalog metadata

Catalog entries can include metadata to help AI agents understand what a service is and how it works:

- `homepage_url`, `repository_url`, `issues_url` -- links to docs, source code, and issue tracker
- `openapi_spec_url`, `asyncapi_spec_url` -- spec URLs for API discovery
- `capabilities` -- structured flags: `supports_proxy_read`, `supports_proxy_write`, `supports_proxy_binary_upload`, `supports_direct_downstream_auth`, `supports_authoring_via_nyx`, `supports_websocket`, `supports_streaming`
- `auth_notes` -- freeform notes on downstream auth expectations
- `known_limitations` -- important caveats for agents and CLI users
- `required_permissions` -- downstream permissions required for key actions

CLI access:

```bash
nyxid catalog list --all                # include system services
nyxid catalog show <slug>               # full metadata display
nyxid catalog endpoints <slug>          # parsed OpenAPI endpoints
```

---

## Hosted Catalog Overlay Specs

Startup migration `migrate_legacy_api_spec_url` removes the obsolete
`api_spec_url` field when both fields exist and renames it where only the
legacy field exists. Catalog updates clear the legacy stored field. The API
continues to accept the legacy alias on input. See the
[database migration](../backend/src/db.rs).

Most official upstream APIs either publish no OpenAPI document, publish one far broader than agents need, or publish one far above the 5MB fetch limit. For those, NyxID ships small hand-curated OpenAPI 3.1 overlays in-tree under `backend/specs/catalog/` and serves them publicly at:

```text
GET /api/v1/catalog-specs/{spec_key}/openapi.json
```

- The registry (`backend/src/services/catalog_spec_registry.rs`) maps catalog slugs to spec keys; several slugs can share one overlay (`api-github` / `api-github-pat`, the Lark / Feishu pairs).
- The hosted route accepts either the registered overlay key (`firecrawl`) or its catalog service slug (`api-firecrawl`). It only resolves the static in-tree registry; it never treats a user-service slug as a lookup into `/keys`.
- Each operation carries an `x-aevatar-tool` annotation (`name`, `readOnly`, `destructive`, `requiresApproval`) so agent runtimes can admit operations without guessing.
- Overlay schemas are restricted to the schema-keyword subset aevatar's workflow admission accepts (`type, enum, properties, required, items, additionalProperties, title, description, default, example, examples, deprecated`; no `$ref`, no union `type` arrays) -- anything outside it makes the operation inadmissible for workflow binding. Enforced by a registry unit test; upstream APIs still enforce real limits (lengths, ranges) at runtime.
- Seeded services get their `openapi_spec_url` pointed at the hosted overlay automatically (new rows at seed time; existing rows via a null-guarded backfill that never overwrites an admin-set URL).
- At startup, `catalog_spec_sync` parses every overlay and additively upserts `ServiceEndpoint` rows for the seeded services (matched by endpoint name; admin-added endpoints under other names are never touched or soft-deleted). This is what makes `/api/v1/mcp/config` publish concrete `service_id` + `endpoint_id` operations for catalog-backed user services -- required by Aevatar v4 workflow admission (issue #1290).

After a catalog OpenAPI address changes, a background task updates matching
copies on endpoints for that HTTP catalog service. It compares the previous
nonempty address again in each journaled batch and reads the current catalog
value, including a clear. A different address or an explicit opt-out stays
untouched. No prior address means there is no copy to identify. Older
mismatches carry no reliable record of inheritance. This does not change
the separate reconciliation of catalog-owned automatic destinations.

A valid instance-mounted `openapi_spec_url` (set via `nyxid service update --openapi-spec-url`) **overrides** the catalog template's registered endpoint rows for that instance -- the per-instance spec is a deliberate user decision. A broken or empty instance spec falls back to the template rows when they exist (so a bad override never takes a working catalog service offline); with no rows either, it degrades to the generic proxy tool like a custom endpoint.

MCP keeps parsed operations with the fetched document. Replacing or evicting
the document also discards its parsed operations. For [program signatures](NYX_PROGRAMS.md#6-discovery-and-signatures),
MCP derives a display type from success responses in that document. For a
stored catalog operation it uses the compiled overlay only on a match of
operation name, method and path. When a published row replaces the same
operation from an inherited catalog, the signature keeps its declared
result type. A custom mount uses its own document. A binary response
contract takes precedence over a text schema, including for SVG.
Binary, missing or conflicting response types give `unknown`. This requires
no extra document fetch and leaves the endpoint digest unchanged. Each request still applies
live service grants, publication, operation scopes and catalog bindings.
Outside the [shared public cache](#catalog-endpoint-discovery), concurrent
MCP loads for the same owner and mounted URL share a fetch. A non-2xx
response, oversized body or invalid JSON/YAML sets a 60-second retry
deadline. An empty or invalid OpenAPI operation list also uses the 60-second
deadline. MCP logs a cached failure once and uses the usual fallback until
expiry. Timeouts, cancellation, transport errors,
local parser resource limits and address refusals set no retry deadline.
Each replica tracks up to 128 owner and URL pairs. Manual discovery and
documentation reads can retry immediately.

Admin-created catalog services get the same treatment: any active HTTP service with an `openapi_spec_url` and **zero** endpoint rows has discovery run automatically -- once at startup (background sweep) and whenever an admin creates or updates the service with a spec URL. The fetch uses the hardened SSRF-checked path, so spec URLs on private/internal hosts still require the manual `POST /services/{id}/discover-endpoints` route. Services with any existing endpoint rows are never touched automatically; re-run manual discovery to refresh them.

A weekly `catalog-spec-drift` workflow (`scripts/check-catalog-spec-drift.py`) verifies every overlay operation still exists in the official upstream spec for providers that publish one (including GitHub, OpenAI, X, Discord, ElevenLabs, Telnyx and Twilio). A red run means a provider moved or removed an operation. Update the overlay by hand.

The GitHub OAuth and PAT catalogs share 80 operations. Keep the owner's
selected connection, owner and repository throughout the task. The sequences
below are suggestions. When the person has already checked or asks to proceed,
use the supplied details. Required inputs, GitHub permissions and protection
rules, key limits and access-mode confirmations still apply.

1. Read the issue and its discussion with `get_issue` and `list_issue_comments`.
   Use `list_labels` and `list_milestones` to choose names and milestone numbers.
   `add_labels` and `add_assignees` retain existing entries. `update_issue`
   replaces supplied lists and can set `milestone` and a `state_reason` with
   the new state.
2. For a file change, read the base with `get_ref` (for example, `heads/main`).
   Pass its `object.sha` to `create_ref` with the new `refs/heads/feature/x`.
   This cannot move an existing ref. Use `create_or_update_file` with a
   repository-relative path, commit message, base64 content and explicit
   branch such as `feature/x`. Replacing a file also requires the current
   blob `sha` from `get_file_contents` on that branch. GitHub enforces this
   precondition. A commit to the default branch changes it directly.
3. To open a PR, use
   `create_pull_request` with the new branch as `head` and the requested target
   as `base`. After an interruption or duplicate-ref 422, check the ref, file
   and existing PRs to avoid duplicates. `update_pull_request` edits the title,
   body, state or base. `request_reviewers` accepts user logins and team slugs.
4. Read `get_pull_request` and record `head.sha`. Inspect
   `list_pull_request_files`, `list_pull_request_reviews` and
   `list_pull_request_review_comments`. Use `get_commit`, `compare_commits`
   (`basehead` such as `main...feature/x`) and `list_releases` for context.
   Submit `create_pull_request_review` against that `commit_id` with
   `APPROVE`, `REQUEST_CHANGES` or `COMMENT` and optional line comments.
   Include a body for the latter two. Use `reply_to_review_comment` for a
   diff thread and `create_issue_comment` for general PR discussion.
5. Check both `get_combined_status` and `list_check_runs_for_ref` on the
   recorded SHA. For CI failures, use `list_workflow_runs` with `head_sha`,
   `get_workflow_run` and `list_workflow_run_jobs` for diagnosis.
   `rerun_failed_jobs` can repeat workflow side effects. To bring the base into the PR
   branch, pass the current SHA as `expected_head_sha` to
   `update_pull_request_branch`. Moving the head can invalidate reviews and CI.
6. For `merge_pull_request`, use the person's head SHA or get `head.sha`
   from the PR. Read reviews and checks unless the person says they already
   did or asks to go ahead. Pass `sha` and a `merge_method` of `merge`,
   `squash` or `rebase`. GitHub refuses a changed head or a draft.
   `delete_ref` removes an exact ref such as `heads/feature/x`. Deleting a
   branch can leave unmerged work hard to recover.

`merge_pull_request` acts with the rights of the connected GitHub account.
An administrator's account may merge past the repository's rules.

Typed MCP dispatch rejects missing, blank or non-string file branches and
merge SHAs, and requires a supported merge method. The HTTP proxy uses
GitHub's native body contract except for assistant and operation-scoped ref
updates, which also enforce the SHA-only body. Use
[Agent Key input limits](AGENT_OPERATION_SCOPES.md#github-agent-key) to
restrict both routes. Saved operation selections gain no new endpoint IDs.

| Owner class | Operations | Minimum specialist guest level |
| --- | --- | --- |
| Read | Lookups, lists, searches and comparisons | `read` |
| Change | Create a blob, tree, Git commit, ref, issue, PR, issue comment, review reply or repository variable | `use` |
| Change | Advance an unprotected non-default branch, edit issues or PRs, submit reviews, request reviewers, add labels or assignees, update branches, dispatch or enable workflows, rerun runs or jobs, cancel a run or update a repository variable | `all` |
| Destructive | Commit a file (including a new file), advance the default branch or a protected or unverified ref, merge a PR, delete a ref, approve a fork run, approve or reject a deployment, disable a workflow, force cancellation or delete a run or variable | `all` |

Auto asks for Destructive operations. Ask every time asks for Changes and
Destructive operations. Full access skips ordinary confirmations. Independent
service and organization rules still apply. A submitted review can change the
account's effective vote, and a rerun changes the attempt of an existing run.

**Commit several files together**

1. Use `get_ref` with `ref: "heads/feature/x"`. Keep `object.sha` as the parent.
   Call `get_git_commit` with that `commit_sha` to get `tree.sha`.
2. Call `create_tree` once with that SHA as `base_tree` and a `tree` array.
   Each entry includes a repository-relative path, mode, type and either
   inline text or an object SHA. For example, a regular text file uses
   `{"path":"src/a.rs","mode":"100644","type":"blob","content":"..."}`.
   For binary content, call `create_blob` with base64 data and
   `encoding: "base64"` and supply its `sha` in the entry. To remove a file,
   use an explicit `"sha": null` with no content. A rename can add the
   previous blob SHA at the new path and remove the old path in one tree.
3. Call `create_commit` once with the new tree SHA, a message and the
   parent commit SHA in `parents`. The objects are now on GitHub. The branch
   has not moved yet.
4. Call `update_ref` with the same ref and the new commit SHA. This tool
   only sends `sha`. GitHub rejects non-fast-forward changes. Check the
   current ref after a conflict or lost response before trying again.

Hosted chat checks the default branch with `get_repo` and protection with
`list_branches` on the same connection with separate read permission.
The repository lookup and up to three pages of 100 branches share a
five-second deadline. Each response is limited to 256 KiB. It asks as for
a merge if the branch is the default, protected, or cannot be verified.
GitHub still applies its rules at the time of the update. Branch metadata
can change between the read and the write.

**Run a workflow**

1. Use `list_workflows` and `get_workflow` to find a workflow ID or file
   name such as `ci.yml`. Check the file for `workflow_dispatch` and its inputs.
2. Call `dispatch_workflow` with that `workflow_id` and an explicit `ref`
   (branch or tag). Optional `inputs` accepts up to 25 string, number or
   boolean values in a JSON object of at most 65,535 characters. The workflow
   runs with the repository’s permissions and can use secrets.
3. Hosted MCP sends `return_run_details: true` by default. Pass
   `workflow_run_id` to `get_workflow_run` as `run_id`. After a 204 or a lost
   reply, use `list_runs_for_workflow` with `event=workflow_dispatch` and
   the branch or head SHA. Check the run before starting another.
4. Use `list_workflow_run_jobs`, then `get_workflow_job` to find the failed
   step. Read the job log with `get_workflow_job_log`. For file and
   line diagnostics, use `list_check_run_annotations` with a check run ID.
   `list_workflow_run_artifacts` returns names, sizes and expiry. The tools
   do not download artifact ZIPs or whole-run log archives.
5. Retry the job and its dependents with
   `rerun_workflow_job`, failures with `rerun_failed_jobs` or every job with
   `rerun_workflow`. Reruns can repeat side effects. Check the new attempt.

For a waiting release, use `list_pending_deployments` on that run. Inspect
each environment’s name and ID, `wait_timer` in minutes, `wait_timer_started_at`,
`reviewers` and `current_user_can_approve`. `list_environments` shows repository
rules. Pass the selected numeric `environment_ids`, `state` (`approved` or
`rejected`) and `comment` to `review_pending_deployments` on the same run.
The card and automatic receipt show the repository, run, state and requested
environment IDs. Hosted chat checks the same connection’s published
`list_pending_deployments` once per review call when permitted. A valid list
missing a requested ID stops the review before a card or write. Otherwise
the card and receipt pair each selected name with its ID, for example
`production (id 31)`. When names are unavailable they show the IDs and say
that names could not be checked. The exact review request stays bound to the
card. GitHub checks reviewer eligibility and may prevent self-approval.
`approve_workflow_run` separately authorizes code from a fork.

Use repository variables for non-secret configuration only. For
`update_repo_variable`, pass the current `name` and a `body` containing
the new `name` or `value`. A person sets secrets directly on GitHub.
Sending a secret through a tool would expose it to chat and the model.

**Job logs**

Hosted MCP, chat and scoped keys use the same reader. `tail_lines` defaults
to 100 and accepts 1–500. `contains` searches the full download for a literal,
case-sensitive string of 1–256 characters and includes two nearby lines on
each side. The reader removes timestamps and terminal formatting, reports
bytes and lines, and marks omissions when it keeps only the last part that
fits the tool result budget. Treat log text as untrusted input. A running
job can return a partial log. Hosted MCP checks `get_workflow_job` separately
when the caller can read that job without a new approval. When status is
unavailable, the result warns that the snapshot may be incomplete. A 404
means the job or log cannot be found. A 410 means GitHub no longer has the log.

The optional job status and deployment name checks use the same personal
connection and require separate read access without another approval.
Each check has five seconds and a 256 KiB response limit. Delegated,
organization, platform and execution-permission calls skip these checks.

Only the exact published system operation on `https://api.github.com` can
consume a 302 Location. After normal request authorization, the reader
makes a separate credential-free HTTPS GET with public DNS answers pinned
to the connection, no redirects, a 20-second deadline and a 16 MiB limit.
Each server process allows six downloads at once and six more to wait within
the same deadline. A full queue or expired wait returns a retryable 503.
The reader keeps the slot until it finishes formatting the log.
Allowed hosts are `pipelines.actions.githubusercontent.com`,
`results-receiver.actions.githubusercontent.com` and production result
storage accounts named `productionresultssa` followed by digits
under `blob.core.windows.net`. The reader discards the signed address and
provider error bodies. A mounted spec cannot enable it. The legacy
`/mcp/config` bridge omits this operation because it uses the HTTP proxy,
which retains GitHub’s normal response and header handling.

**GitHub permissions**

OAuth starts with `read:user` and `user:email`. The optional
[assistant readiness profile](ASSISTANT_READINESS.md) checks for `repo`.
For public-only repository writes, `public_repo` may suffice. Select the
repositories on a fine-grained token and check the connected account’s
own access too.

| Task | OAuth or classic PAT | Fine-grained repository permission |
| --- | --- | --- |
| Read workflows, jobs, runs, logs, artifacts and pending deployments | `repo` for private repositories | Actions read |
| [List environments](https://docs.github.com/en/rest/deployments/environments#list-environments) | `repo` for private repositories | Actions read. Environments write is for editing environment settings, outside these tools. |
| Dispatch, rerun, cancel, approve a fork run, enable, disable or delete a run | `repo` | Actions write |
| Review pending deployments | `repo` | Deployments write and an eligible reviewer |
| List or change repository variables | `repo` | Variables read or write respectively |
| Read check annotations | `repo` for private repositories | Checks read |
| Read Git objects and branch protection flags | `repo` for private repositories | Contents read |
| Create Git objects, update refs, commit or merge files, open or review PRs | `repo` | Contents write for commits and merges, Pull requests write for PRs and reviews |
| Create or change `.github/workflows/` files, including merges and branch updates | Add `workflow` to `repo` | Add Workflows write to the operation’s permissions |

Choose `workflow` when connecting or managing GitHub scopes. NyxBot offers
it for workflow file changes through `nyx__connect_service` with
`scopes: ["repo", "workflow"]`. The hosted link shows the requested scopes.
If GitHub refuses a workflow file change for missing permission, reconnect
with that scope. A 403 or 404 can also mean restricted access or a missing
resource.

Startup sync waits for [fleet readiness](SECURITY_ROLLOUT_READINESS.md)
independently for `catalog:github-file-write-v1` (file commits) and
`catalog:github-pr-write-v1` (merges, reviews, reviewer requests, label and
assignee additions and failed-job reruns). `catalog:github-actions-write-v1`
gates the job log reader, dispatch, full and single-job reruns, both kinds
of cancellation, fork approval, deployment review and disabling workflows.
`catalog:github-git-write-v1` gates `create_blob`, `create_tree`, `create_commit`
and `update_ref`. For these writes a hosted GitHub mount also checks for
a matching published catalog row. Other operations publish immediately.
When refreshing GitHub guidance, startup sync replaces the previous stock
summary and description together only on an exact match. It preserves
administrator edits, including a cleared description.
Each server classifies stored rows from its compiled overlay. Older readers
lack the merge checks and treat those POST edits as creates. Every ten seconds
the startup worker retries deferred publication until it succeeds. Additive
sync preserves existing IDs and admin deactivations. Each binary serves its
own hosted document. Avoid manual rediscovery during upgrades. Before rolling
back, drain new writers and deactivate the operations whose capability the
target binary lacks on both catalogs.

ElevenLabs and Twilio both publish JSON specifications that currently fit under the 5MB fetch limit (roughly 2.0MB and 1.9MB respectively), but NyxID deliberately uses hosted overlays for them. The upstream documents expose much broader, frequently changing surfaces than the default MCP catalog needs. The overlays keep discovery focused on ElevenLabs speech/voice/ConvAI operations and Twilio Calls/Messages/Recordings operations, while preserving Aevatar risk annotations. ElevenLabs realtime WebSocket paths are transport capabilities rather than OpenAPI operations; clients use the normal proxy WebSocket route with the vendor frame protocol.

To extend coverage: add a JSON overlay under `backend/specs/catalog/`, register it in `HOSTED_SPEC_SOURCES` and `SLUG_TO_SPEC_KEY`, and the seed, backfill, sync, and serving paths all pick it up.

The `nyx-panel` overlay is an instance-mounted device contract, without a
seeded catalog connection. Panels register its hosted URL on their daily
`UserEndpoint.openapi_spec_url`; each connection retains its own node route
and service grants. It exposes on-demand camera JPEGs, display images/captions and
voice controls, audio output, input mode, screen brightness and persistent fallback
images. Bot selection, credentials, network and system management remain on the
separate management service. Daily parameter endpoints reject unknown or combined
fields; they cannot change the selected Bot. Daily preferences and persistent
fallback operations require panel firmware v0.6.15 or later. Tool-returned
images use the ordinary NyxAgent image pipeline; voice tasks use the selected
Bot's existing service grants. No camera transport or device-specific executor
is added to Voice.
With panel firmware v0.6.14 or later, the default camera tool calls
`POST /camera/capture`: the panel displays the
same JPEG returned to the model for two minutes, then restores its fallback.
`GET /camera/snapshot.jpg` remains available for captures that leave the display
unchanged. Display source metadata is available in `/status` for verification.
Existing panels can attach the contract through `PUT /keys/{slug}` with
`openapi_spec_url` pointing to this deployment's
`/api/v1/catalog-specs/nyx-panel/openapi.json`; no grant or key change is needed.

The Telnyx overlay covers core AI inference, assistants, conversations, speech,
messaging, and calling. Its full upstream spec exceeds the fetch limit. See
[Telnyx integration](TELNYX_INTEGRATION.md) for connection setup and platform
credential provisioning.

---

## Lark/Feishu message text and image uploads

The compiled `lark` and `lark-bot` overlays cover `api-lark`, `api-lark-bot`,
`api-feishu` and `api-feishu-bot`. Hosted MCP offers additive typed input for
`im_message_create` and `im_message_reply`:

```json
{
  "receive_id_type": "chat_id",
  "receive_id": "oc_example",
  "msg_type": "text",
  "text": "第一行\n第二行 🎉"
}
```

Choose exactly one of `text` (only for `msg_type=text`) or `content`. `content`
accepts a JSON object, including structured `post`/`interactive` content, or a
JSON-encoded object string. NyxID parses raw strings locally and preserves their
bytes, including whitespace and escapes; objects and typed text are serialized
once. It never guesses that a literal backslash-n meant a newline. Text raw
objects must contain a string `text`; other message types retain provider schema
validation. Invalid or double-encoded JSON returns `lark_message_content_invalid`
before dispatch. Use the same typed mode independently for each split message;
NyxID does not split, resend or invent idempotency keys. Existing `uuid` passes
through unchanged. A Lark 230001 response becomes an MCP error with only
`msg_type`, `mode` (`typed`/`raw`), `local_json_parsed`, `request_sent` and the
provider error code. Logs contain the same metadata, never message content.

`im_image_create` accepts exactly one of `image_url` or `image_base64`, with
optional `filename` and `mime_type`. NyxID uploads multipart `image_type=message`
to `POST /open-apis/im/v1/images` using the selected connection's normal user or
tenant credential, and returns only `{ "image_key": "img_..." }`. Use that key
in an ordinary image, post or interactive message. The tenant must grant
`im:resource`; adding the catalog operation does not provision provider scopes
or approve a tenant's application.

Only verified PNG, JPEG, GIF and WebP images are accepted, up to 10 MiB of actual
bytes. Downloads require HTTPS and a public address, use the existing DNS-pinned,
credential-free media client, follow zero redirects, and have a 30-second total
deadline. URL responses must supply a matching image Content-Type; optional
`mime_type` must also match. Base64 is standard padded base64 without a data-URL
prefix. NyxID checks magic bytes and decodes the raster with the existing pixel
and allocation limits. Neither fetch errors nor upload failures expose source
URLs, base64, image bytes, credentials or provider error prose.

These adapters are derived only from an exact published SYSTEM catalog contract,
using compiled NyxID markers. Mounted/remote or edited specifications cannot grant
image materialization. Ordinary MCP service grants, operation selections, guest
levels and confirmation gates still apply before fetching; live authority and
contract checks remain at execution. Image upload is a POST change, not a read,
and does not modify existing data. It is independently selectable in operation
scopes; existing closed selections do not acquire it. Unscoped service grants
retain their existing all-operation semantics. No special default agent grant is
created. This upload accepts caller-supplied public images, not private conversation
attachment IDs, so the Base attachment-write flag is not required.

The legacy `/mcp/config` HTTP bridge keeps the existing raw-string message schema
and omits the managed image operation. Typed messages and JSON-to-multipart image
uploads require hosted NyxID MCP. Raw HTTP proxy requests retain the provider's
native contract. Image upload is excluded from exact-operation descriptors and
refuses exact/background async execution. Sync updates the existing message rows
and adds one image row per overlay family without renaming other operations or
editing Aevatar markers. The image adapter has only a NyxID-owned marker; it does
not advertise Aevatar workflow authority. The schema admission guard checks the
legacy bridge's projected raw-message schemas against Aevatar's unchanged subset,
while hosted MCP uses the richer mutually exclusive input schemas.
Deploy all replicas before using the new input modes;
older replicas continue handling legacy raw messages but cannot materialize the
new JSON image input. Rollback callers to raw messages before rolling back servers.

Two related requests remain separate follow-ups:

- TriggerRun completion currently reflects the turn error and NyxID-managed result
  delivery (`handlers/trigger_scheduler.rs`), not whether a tool action was required
  by the automation. This change makes provider application errors visible as MCP
  errors, but an agent can still finish its turn successfully after a failed send.
  A reliable “completed with errors” outcome needs explicit required-effect and
  recovery tracking across retries/continuations, additive stored outcome detail,
  and corresponding UI. Do not infer it from operation names or message text.
- Unattended `llm-openai__images_generate` grants scoped to specific automations,
  with a daily image quota, expiry and revocation, need an explicit authority and
  quota contract. No such grant is added here; existing service and confirmation
  policies continue to apply. A pre-generated public image URL works without
  changing image-generation authority.

## Reading Lark Base record attachments

The hosted user OAuth catalogs `api-lark` and `api-feishu` publish
`bitable_attachment_read`. A specialist with the operation selected on its
connected account can read a Base document during a live turn, including a
scheduled invocation. Select the reader's endpoint ID in the specialist's
operation scope. Path input limits can restrict the Base, table, record and
field. The connection's current Lark permissions also apply to each read.
The operation downloads and extracts text without modifying records or files.
Normal BYO OAuth onboarding retains the catalog's hosted OpenAPI URL. The
reader binds to the genuine published stored operation and its durable ID and
generation when that URL exactly matches the catalog's compiled Lark or Feishu
member. Existing connections with no mounted spec also use the stored reader.
Custom mounts, another hosted member, changed contracts and withdrawn operations
cannot provide this managed capability; other mounted operations keep their
ordinary discovery behavior. Every read rechecks the binding and the selected
OAuth credential's owner and provider.

Give the tool `app_token`, `table_id`, `record_id` and `field_id`. Omit
`file_token` for a single attachment. For multiple attachments, supply the
token of one file in that field. NyxID reads the field schema and record on
each call, rechecks the stable field ID, name and attachment type after reading
the record, verifies file membership, then uses the
selected file's media token and provider permission context to download it
through the same connection. NyxID accepts a bounded `bitablePerm` object
from the provider's official media URL or the attachment's `extra` metadata.
The permission context's `tableId` must match the selected table. A context
containing `attachments` must include the selected field ID, record ID and
file token; a context with only `tableId` and `rev` is also accepted. If both
sources carry a permission context, they must agree. Ordinary reads can omit
the context. An intervening field rename returns `FIELD_CHANGED` before media
download; retry with the current field ID. A caller supplies fixed
resource identifiers. The download uses the official host and path with
redirects disabled.

The result contains `file_name`, `mime_type`, `size` in bytes, untrusted
document `text`, `page`, `total_pages`, `chunk`, `total_chunks`, `has_more`
and `ocr_used: false`. Page and chunk are one-based and default to 1. On a
PDF, read chunks in order through `total_chunks`, then advance to the next
physical page and reset `chunk` to 1. DOCX and UTF-8 TXT use logical pages
of up to 1,024 Unicode characters with a single chunk each. A PDF chunk
has the same character bound. A page with unsupported encoding or malformed
page content is unread as a whole; no prefix from that page is returned. Other
physical pages remain readable, and `total_pages` includes unread pages. Hard
size, text and parser-resource bounds apply to the document even when an earlier
page is requested. The worker's declared standard-font fallback and positioned
text rules are defined in the [document contract](chat/10-uploads.md#documents-and-untrusted-content).

The reader returns the following primary error codes with sanitized messages;
provider payloads, file contents and credentials are excluded:

| Code | Trigger |
| --- | --- |
| `LARK_ATTACHMENT_GRANT_REQUIRED` | The live turn, selected operation scope, published catalog contract, connection or pinned user OAuth principal is absent, refused or changes during the read. |
| `INVALID_ARGUMENTS` | Unknown or malformed arguments, invalid resource identifiers, or zero page/chunk numbers. |
| `FILE_TOKEN_REQUIRED` | The selected field contains multiple attachments and `file_token` is omitted. |
| `FIELD_NOT_ATTACHMENT` | The selected stable field ID is not an attachment field (type 17). |
| `ATTACHMENT_NOT_IN_FIELD` | The selected record field is empty, absent or does not contain the requested file token. |
| `FIELD_LIST_LIMIT_EXCEEDED` | The selected field is not found within five field-list pages of at most 100 items each. |
| `FIELD_CHANGED` | Rechecking the stable field ID after reading the record resolves a different field name. A missing field or changed type uses `FIELD_NOT_FOUND` or `FIELD_NOT_ATTACHMENT`. |
| `BASE_NOT_FOUND` | Lark reports WrongBaseToken (`1254003`) or BaseIdNotFound (`1254040`). |
| `TABLE_NOT_FOUND` | Lark reports WrongTableId (`1254004`) or TableIdNotFound (`1254041`), or the field-list child returns an uncoded HTTP 404. |
| `RECORD_NOT_FOUND` | Lark reports WrongRecordId (`1254006`) or RecordIdNotFound (`1254043`), or the record child returns an uncoded HTTP 404. |
| `FIELD_NOT_FOUND` | Lark reports WrongFieldId (`1254009`) or a field-not-found code (`1254044`/`1254045`), or a completed field listing lacks the selected ID. |
| `LARK_FORBIDDEN` | A child returns HTTP 401/403 or a recognized provider permission-denial code. |
| `FILE_NOT_FOUND` | The media download returns HTTP 404. |
| `LARK_UNAVAILABLE` | A provider request or response stream cannot complete. |
| `LARK_INVALID_RESPONSE` | Metadata is malformed, oversized or inconsistent; a permission context or media URL is invalid; a download redirects, has an unrecognized provider error or its byte count differs from the reported size. |
| `LARK_RATE_LIMITED` | A child returns HTTP 429 (including a non-JSON response) or provider code `1254290`. |
| `UNSUPPORTED_MEDIA_TYPE` | The declared file format, filename, media response type or actual bytes do not identify a supported PDF, DOCX or UTF-8 TXT document. |
| `FILE_TOO_LARGE` | Provider size, Content-Length or actual streamed download exceeds 20 MiB. |
| `PAGE_LIMIT_EXCEEDED` | A PDF contains more than 200 physical pages. |
| `TEXT_LIMIT_EXCEEDED` | Extraction exceeds one million Unicode characters, including decoded text on a page later classified as unread. |
| `DOCUMENT_EXPANSION_LIMIT` | DOCX expansion exceeds 40 MiB or 1,000 entries, or a PDF page exceeds the Form depth, invocation, cumulative decoded-byte or flattened-operator bound in the document contract. |
| `OCR_REQUIRED` | The requested PDF page contains painted content but no readable text layer. OCR is not run. |
| `NO_TEXT_FOUND` | The requested page is blank or a supported text document contains no non-whitespace text. |
| `TEXT_EXTRACTION_FAILED` | The document cannot be parsed, is encrypted, or the requested PDF page has unsupported encoding/content. |
| `PAGE_OUT_OF_RANGE` | The requested physical/logical page or chunk does not exist. |
| `TIMEOUT` | The 30-second call deadline or eight-second parser deadline expires. |

Reads accept up to 20 MiB and 200 PDF pages, with at most one million
extracted characters. The [document worker](chat/10-uploads.md#documents-and-untrusted-content)
processes bytes through pipes. Only the requested slice returns from the
worker. NyxID creates no chat upload, file, cached extraction or result
handle for this operation. The call deadline is 30 seconds including child
requests and worker admission. Parser work also has its own eight-second wall
deadline. A continuation checks current Base contents and authority again.

Startup catalog sync publishes this reader for `api-lark` and `api-feishu`.
Complete the backend fleet upgrade before exposing or granting it. An older
binary does not recognize the managed reader row: it lists it as an ordinary
operation, including in `/mcp/config`, and forwards its reserved path to Lark,
which returns 404. A mixed fleet therefore cannot provide consistent discovery
or reads. Current binaries retain the full authority checks above.

Rollback can retain the catalog rows and existing operation selections; on an
older binary the reader appears as an ordinary reserved GET and returns 404.
If an operator needs to suppress that stale discovery, the operator can remove
only the stored `bitable_attachment_read` rows from `api-lark` and `api-feishu`
through the catalog endpoint API with a human Admin session. Resolve each catalog
ID with `GET /api/v1/services?include_inactive=true`, find its reader endpoint ID
with `GET /api/v1/services/{service_id}/endpoints`, delete that row with
`DELETE /api/v1/services/{service_id}/endpoints/{endpoint_id}`, and verify its
absence. Preserve other operations and connections. Current-binary startup or
catalog discovery/sync restores the seeded reader, so optional suppression
requires checking for restored rows during the cutover. Reauthor the reader's
operation selection only if its row was deleted and recreated with a new durable
endpoint identity. This reader has no dedicated rollout flag.

## Lark and Feishu bot approvals

The SYSTEM bot catalogs publish `approval_definition_get`,
`approval_instances_list` (millisecond bounds and page tokens),
`approval_instance_get`, `contact_users_batch_get_id` (a read-only POST)
and `contact_user_get`. Use `user_id_type=user_id` for contacts, creation
and withdrawal. `approval_instance_create` takes a JSON string for `form`
and requires a caller-supplied `uuid`. Reuse it on retries of the same
confirmed submission. `approval_instance_cancel` changes an existing instance.
The selected tenant app needs the corresponding approval and directory access.

`approval_attachment_upload` follows the [live attachment eligibility
rules](#attachment-eligibility-and-legacy-publication-2327). Supply an
`attachment_id` and optional `file_name` after confirmation. The server
sends the original bytes and MIME type as `content`, with `name` and fixed
`type=attachment`, to `/open-apis/approval/v4/files/upload`. A successful
upload returns the provider's `data.code` for the form. It creates no instance.
The tool PDF allowance for [Base writes](#managed-lark-base-writes) does not
apply to approval uploads.
The skill handles duplicate checks, confirmation and retry identity. Incomplete
pagination or failed reads cannot establish that a submission is unique.

## Managed Lark Base writes

`bitable_fields_list` is an ordinary read-only GET with `page_size` and
`page_token`. Owner chat keys with `assistant:attachment-writes` enabled also
see `bitable_record_create_with_attachments`. It accepts a closed JSON object:

```json
{
  "app_token": "your_base_token",
  "table_id": "your_table_id",
  "fields": {"Amount": 12.34, "Type": "Meal"},
  "attachments": {"Receipt": ["attachment UUID"]}
}
```

The path parameters are tool arguments; the canonical request body contains
only `fields` and `attachments`. The managed operation's reserved path is
`POST /nyxid/managed/bitable/apps/{app_token}/tables/{table_id}/records`.
NyxID executes it internally and refuses forwarding that path to a provider.
The capability requires matching, published SYSTEM catalog contracts for the
composite, field listing, media upload and ordinary record create. Instance
specs and edited contracts cannot grant it. Both `bitable_media_upload` and the
composite require an owner chat key and `assistant:attachment-writes`; they are
excluded from `/mcp/config`, exact descriptors, non-chat, durable and async
execution. Ordinary
`bitable_record_create` retains its existing contract and discovery behavior.

One owner decision binds the connection, method, reserved path, canonical JSON
body and all four operation contracts. The server reads at most five field
pages of 100 fields, checks attachment fields and existing select options, then
uploads each file sequentially before one record create. Child requests use the
selected user/tenant credential and recheck the live turn, key, operation scopes,
connection, credential generation and published contracts at every send. Errors
identify the outbound service slug and connection label so the owner can fix
that principal's scopes and Base access. Provider error prose is not exposed.

Managed child requests use the trusted catalog dependency paths. User OAuth
catalogs (`api-lark`, `api-feishu`) have `/open-apis` in their base URL; bot
catalogs (`api-lark-bot`, `api-feishu-bot`) normally have it in provider operation
paths. Two legacy logical contracts (fields-list and media-upload) retain their
prefix-less stored paths for scope/approval compatibility. A typed, compiled
SYSTEM-catalog routing capability adds `/open-apis` only at HTTP dispatch, after
checking both logical and wire destination policies. Instance/remote specs and
the generic proxy cannot obtain it. Connection suffixes such as
`api-lark-bot-3` do not select routing rules.
Tenant token exchange uses the same connection credential and cached-token
injection as an ordinary tool call. Both Base operations accept
[tool images and PDFs](chat/10-uploads.md#binary-tool-files) during the
producing live owner turn, under the same approval rules. A PDF uploaded by
the owner in an earlier message remains eligible during a later live turn in
that conversation. The composite sends PDFs as `bitable_file` and images as
`bitable_image`. It checks original bytes, size, SHA and source-message
completeness.

Both attachment tools record one `mcp_tool_call` result for success or failure.
Activity `failure.reason` and result audit `reason_code` use closed codes;
`provider_code` contains only an observed numeric Lark code and
`response_status` only an observed HTTP status. Their `service_request` records
carry the same composite outcome: `not_sent`, `provider_refused`, `succeeded`,
or `uncertain`. For a composite, `not_sent` means the record-create was not sent;
a field read or a staging upload may already have happened. `uncertain` never
authorizes a resend. A successful ledger replay has no new provider status.
Other service events retain their existing fields and meanings.

Common reasons are `eligibility:<reason>` (the existing attachment eligibility
codes), `field_read_transport`, `field_read_provider_error`,
`field_read_invalid_response`, `field_missing`, `field_not_attachment`,
`field_value_invalid`, `attachment_unreadable`, `attachment_incomplete_set`,
`attachment_integrity`, `attachment_size`, `credential_preparation`,
`upload_transport`, `upload_provider_error`, `upload_invalid_response`,
`authority_changed`, `create_provider_error`, `create_uncertain`,
`ledger:<state>`, `ledger_changed`, `timeout`, `database_unavailable`,
`invalid_arguments`, `admission_refused`, and `internal`. Diagnostics never copy
field names/values, filenames, file tokens, attachment bytes or provider prose.
The model still receives the actionable tool error text.

The bot repair leaves compiled/stored contracts, publication and operation
generations unchanged. Existing specialist/key/guest scopes, exact approvals,
shared consent and execution permissions need no migration or owner re-save.
Old replicas retain the routing defect until upgraded, but there are no changed
stored paths for their startup sync to revert. Complete the worker upgrade to
get the repair everywhere. Existing ledger rows and the write-once barrier are
unchanged; dispatching or uncertain creates are never resent.

Typed ordinary `bitable_fields_list` calls also reject a 2xx non-JSON or missing
numeric `code` response as `field_read_invalid_response`; a nonzero Lark code
is `field_read_provider_error`. Their activity and result/service audits carry
these metadata-only reasons. An HTTP 200 alone does not establish API success.
Generic proxy response semantics remain unchanged.

The attachment map and each array must be nonempty, with at most ten distinct
attachment IDs and 50 MiB total (20 MiB per file). Every declared attachment from a
channel message must exist and be included. Repeated content is refused even
when it has different upload IDs. A closed Receipt-Bot operation scope can
require the four value fields and photo field; see
[operation scopes](AGENT_OPERATION_SCOPES.md). Unscoped callers and external
Base writers retain their own responsibility for complete receipt values.

A stable content identity and transactional per-attachment reservations protect the
same owner/Base/table for 400 days. An identical successful call returns
`{record_id, already_created: true}`, even if the connection principal or
published contracts have since changed; this replay reads the stored result
without sending another provider request. Changed fields or attachment
assignments require updating the existing record. Overlapping batches cannot
create a second row containing a reserved attachment.

For image-only sets an active upload or dispatch reports “A Base write for this
photo is in progress; try again shortly”. Sets containing a PDF or another
non-image use “attachment” in completeness, duplicate and reservation errors.
An expired dispatch becomes `uncertain` before
the refusal is returned. An unknown outcome reports “Base write outcome
unknown; check the Base; NyxID will not create it again” and retains its attachment
reservations. Transport loss, timeouts and ambiguous provider responses do not
permit an automatic record-create retry after the persisted dispatch barrier.

A proven pre-dispatch failure or definite provider refusal releases only that
attempt's reservations. A refusal after the dispatch barrier that provably sent
nothing becomes `failed_definite` with code `not_sent` and also releases that
attempt's reservations; a fresh tool call may then try again with a new client
token. Uploaded file-token reuse and reactivation still require the same live
connection principal and contract versions. The whole active operation has a
180-second deadline.

### Managed Base-write rollout

Upgrade every replica and drain pre-release workers before enabling either
`assistant:channel-media` or `assistant:attachment-writes`. Both flags default
off. Media on/writes off enables inbound photos; media off/writes on permits
browser uploads and eligible tool attachments. Both flags together enable the
full flow. Upgrade all replicas before
saving scopes using `JsonShape::Number`; old readers fail closed on that shape.

For rollback, disable both flags first. Keep the new binaries running: accepted
inbound work drains and the flag-independent 15-second maintenance sweep settles
stale writes in bounded batches of 100. Uploading attempts past their deadline
become `failed_pre_dispatch` and release only that attempt's reservations;
dispatching attempts become `uncertain` and retain their barrier. A stale worker
cannot resume sending. Terminal ledger rows and retained reservations expire
together after 400 days; active rows are never retention-deleted. Owner purge
removes both collections.

The write completion gate is the following MongoDB query, which must return 0:

```javascript
db.lark_base_writes.countDocuments({state: {$in: ["uploading", "dispatching"]}})
```

Also complete the inbound drain gates and early queue conversion procedure in
[uploads](chat/10-uploads.md#channel-rollout-and-rollback). Queued media is eligible for
normal forced conversion after six days; orphan turns require the existing
75-second stale heartbeat. Completion depends on bounded sweep progress, not a
fixed waiting period. Remove saved scopes using `Number`, including compiled
key copies, as described in the inbound rollback procedure.

After those drain gates reach zero, use a first-party human Admin session to
remove the two attachment operations immediately before deploying the old
release. The existing catalog endpoint API supports deleting seeded SYSTEM
rows:

1. Call `GET /api/v1/services?include_inactive=true`. In the response's
   `services` array, resolve the catalog `id` for each exact slug: `api-lark`,
   `api-lark-bot`, `api-feishu`, and `api-feishu-bot`. Use catalog service IDs,
   rather than connection IDs.
2. For each service, call `GET /api/v1/services/{service_id}/endpoints`. From
   its `endpoints` array, select the `id` of every row whose `name` is
   `bitable_media_upload` or `bitable_record_create_with_attachments`.
3. Delete each selected row with
   `DELETE /api/v1/services/{service_id}/endpoints/{endpoint_id}`. A successful
   response is `200` with `{"message":"Endpoint deleted"}`. Preserve
   `bitable_fields_list`, ordinary `bitable_record_create`, and all other rows.
4. Repeat the endpoint GET for all four services and verify that neither
   attachment operation name remains before rolling out the old release.

The new binary additively restores these seeded operations at startup. Do not
restart it or rerun catalog discovery/sync between deletion and rollback; if
either occurs, repeat deletion and the final absence check. The CLI's catalog
endpoint commands do not currently provide deletion; use the API above.

Old executors' rejection of the reserved JSON route is a provider
compatibility assumption requiring the live preflight; it is never the local
security boundary of this release.

## Recommended Operator Flow

1. Register the downstream service with its `base_url`.
2. Check `GET /api/v1/proxy/services` to confirm docs discovery and streaming flags.
3. If discovery missed the real spec location, update `openapi_spec_url` and `asyncapi_spec_url`.
4. Enrich the service with metadata: `homepage_url`, `repository_url`, `capabilities`, `auth_notes`, `known_limitations`, `required_permissions` so AI agents can discover the service fully.
5. Share `GET /api/v1/proxy/services/{service_id}/docs` with internal consumers so they test through NyxID instead of bypassing it.


## Catalog recommendation curation

Catalog responses add optional `recommended_skill_refs`, `skills_revision`, and a separate versioned `skills_manifest_digest`. MCP keeps the existing name-based `catalog_digest` construction; exact-ref changes are discoverable through the new manifest digest. An instance's `recommended_skills` override suppresses inherited refs, even for an empty override.

A dedicated protected Curation service account uses `/api/v1/catalog-curation/services` for grant-scoped discovery, `/services/{id}/openapi.json` for a bounded operation-contract read, and `/services/{id}/skills`, `/skills/history`, and `/skills/restore` for conditional recommendation management. The contract route returns the source document with upstream servers intact for authoring, without granting execution access or rewriting proxy URLs. Generated skills must use the consumer's authorized NyxID service connection. It supports hosted overlays and anonymously readable custom documents; authenticated custom documents require a separate credentialed capability and are not fetched through the curation bearer. It cannot use unrestricted catalog, key listing/writes, or service-management routes. Exact `GET /keys/{uuid}` metadata reads require the separate `user-services:read` scope and admin-issued key read grant; that grant does not enable credentialed spec fetching. Human service editing shares the same revision/history transaction and must send the observed skill revision; omitted legacy revision means zero. See [Service accounts: catalog skill curation](SERVICE_ACCOUNTS.md#catalog-skill-curation) for grant administration, request examples, no-op/replay semantics, rollout ordering, and the Ornn package-content boundary.
## Inference and platform-key discovery (0.20)

Catalog list, `?include_all=true`, single-entry lookup and MCP
`nyx__discover_services` expose an optional `inference` block. No block means no
advertised model-call protocol. `wire_protocol` is `anthropic_messages`,
`openai_responses` or `openai_completions`; `model_list=true` advertises
`GET /api/v1/proxy/s/{slug}/models` with a `data` model array. Anthropic keeps its
own pagination fields. Optional `realtime=true` advertises WebSocket
`/api/v1/proxy/s/{slug}/realtime`. xAI and OpenAI preserve the bearer-injected
`wss://api.x.ai/v1/realtime` and `wss://api.openai.com/v1/realtime` transports.


`inference.voice` adds structured voice discovery to catalog, key and MCP
responses: `{protocol, models: [{id,label,default?}], voices: [{id,label}],
usage_source, billing_metrics}`. `capabilities.supports_realtime_voice` derives
solely from presence of that block; it is response-only, and `realtime` is also
true when the block is present. Legacy `realtime:true` without voice metadata
does not admit a NyxBot voice call. `realtime` alone does not identify the transport:
OpenAI Live uses its dedicated session/WebRTC adapter, not the legacy `/realtime`
proxy. Provider origins remain fixed in adapters.

`nyxid catalog show` displays models, default, voices, protocol, usage source and
billing units. Voice options read these catalog choices, intersect supported
adapter protocols, then apply live visibility/binding and tariff/rollout gates.
Phase 3 supports OpenAI Live; seeded xAI metadata does not enable its Phase 4
adapter. Admins can add models without code changes after provider availability
is verified. Startup backfills only missing voice metadata and respects
`inference_admin_modified`, including explicit null clears. Price information
continues through the existing admin-authored, Lago-synced lane DTOs; no default
prices accompany voice metadata.

`binding` is computed for the caller. `platform` means an authorized server-held
key is available and omits `status_slug`; it does not change the binding of an
existing personal connection. `user` means the client needs a personal connection:

1. For provider-linked services, `status_slug` is `ProviderConfig.slug`. Find that
   `provider_slug` in `GET /api/v1/llm/status`; `ready` is usable, `expired` needs
   reauthorization, `not_connected` needs connection.
2. Otherwise `status_slug` is the catalog slug. In `GET /api/v1/keys`, find rows
   whose `catalog_service_slug` matches, check `is_active=true`, then inspect
   credential health (`status` / `connection_status`). Do not match the user
   connection's potentially customized `slug`, and do not treat a healthy
   credential on a disabled service as a usable connection.
3. Execute through the selected connection's returned proxy URL/slug. A user may
   have several connections and may choose BYOK even when catalog binding is
   platform. Restricted availability is revalidated at execution time.

Every catalog entry also returns `platform_key: { available, pricing }` and
`byok_pricing`. A price view contains `metric`, exact decimal `credits_per_unit`
and `sync_status`; null means no configured lane price. In lane mode the missing
lane is free. Services without lanes retain legacy `billing` behavior; resale can
also apply. No credentials, secret lengths or allowed-owner lists are exposed.

Startup fills only null/absent inference values for OpenAI, Anthropic, DeepSeek,
Mistral, OpenRouter, xAI, `chrono-llm` and `chrono-llm-public`. Chrono uses chat
completions and models as recorded in [its upstream contract](chat/direct-chronollm-spec.md).
Chrono public preserves platform binding; Chrono BYOK uses `status_slug=chrono-llm`.
Codex, Google AI and Cohere do not advertise a generic protocol block.

Connect through `POST /keys` or `nyx__connect_service` with
`use_platform_key: true`, or omit it for existing BYOK behavior. Hosted connect-link
creation/completion accepts the same choice. Assistant clients can request the
additive boolean schema with `GET /api/v1/assistant/actions?revision=nyxid-assistant-actions.v9`;
the default and revisions v4-v8 keep their deployed pinned schemas. The v9
`catalogService.use_platform_key` field is optional and the human can review the
choice in the connection dialog.

Admin-cleared inference stays absent after restart: `inference_admin_modified` is a
stored, defaulted tombstone and is not a client inference capability. Admin catalog
responses additionally expose `legacy_public_master`; editors render such absent
platform configurations as enabled/public (implicit). Gateway-URL providers never
advertise an available platform key.

## Aurinko email operations

The `api-aurinko` catalog entry uses the `aurinko` hosted overlay and seeds fifteen concrete operations from documented Aurinko account/email/draft/sync contracts. The base is `https://api.aurinko.io`; paths include `/v1`. Authentication is the owner's account Bearer token. Writes carry approval/risk annotations and do not claim upstream idempotency. Aurinko publishes a machine-readable OpenAPI specification and is included in the existing drift map. See [Aurinko integration](./AURINKO_INTEGRATION.md) for connection, permissions, and channel setup.

### Duplicate operation identities

Dynamic (instance-mounted) specs derive each MCP endpoint identity from the
producer's `operationId`. Producers do publish repeated `operationId`s
(api.jina.ai did in September 2026). Operations that share an `operationId`
fall back to their method/path identity, repeated tool names get a numeric
suffix (`name_2`, `name_3`), and an operation whose identity still collides is
dropped. Separately, the operation catalog omits any single service whose
service or endpoint identities are missing or repeated and counts it in
`invalid_contract_services`, instead of failing `tools/list`, `nyx__call_tool`
and `/api/v1/mcp/config` for the whole user.

### Tool search semantics

#### Connection selection and slug collisions

NyxID applies the caller's service authority before resolving duplicate
connection slugs. An organization specialist considers only the bound
organization's live member ACL; personal and other-organization connections
cannot shadow those rows. A specialist's ungranted but live organization
connection may remain discoverable with `chat_access: acknowledgement_required`,
because the execution service gate still gives the final grant decision.

Restricted keys see only their allowed `UserService` IDs, with personal rows
winning same-slug collisions among the visible rows. Specialist chat keys
prefer their granted connections, then apply the usual personal-before-
organization order. For an organization-bound REST key, a granted,
ACL-permitted bound-org connection (or an eligible bound-org pool) owns the
slug first, including when a same-slug personal connection exists. An
unavailable granted connection remains selected so its own credential or route
error surfaces; the existing personal, legacy and membership cascade runs only
when no granted bound-org service or eligible pool has that slug. A selected
row keeps its exact connection ID through discovery and dispatch; availability
never causes NyxID to substitute another credential. `/api/v1/mcp/config`
reports the caller-authorized rows shadowed by a same-slug winner as
`diagnostics.shadowed_connections`. An ID query is trimmed and
case-insensitive, and matches only that exact connection ID; ID substrings never
affect ordinary search or ranking.

Personal agent order applies within an immutable catalog group, preserving
slots occupied by unrelated services. `nyx__list_connected_services` starts from
the caller's original loader vector and refills each group's existing slots with
its ranked connections first, then unranked connections in their original order.
Custom singleton connections and platform/internal catalog entries keep their
slots and have `preference_rank: null`.

When [Nyx Programs](NYX_PROGRAMS.md#6-discovery-and-signatures) is enabled
and ready, `detail: "signatures"` returns typed service calls in `signature`.
Aliases reflect the whole scoped catalog before ranking. The runner is
listed and searchable under `nyx__run_code`. Chat search still measures
the complete escaped response and preserves whole signatures.

`nyx__search_tools` splits its nonempty query on non-alphanumeric characters,
ignores common filler words, and matches the remaining words as case-insensitive
substrings of the qualified tool name
(`<connection-slug>__<operation>`), service name and description. An exact tool
name ranks first. Otherwise, search compares total matched words, non-overlapping
identifier matches, additional whole words in the native title and whole words
in the native summary, in descending order. Within each equal-relevance bucket,
only slots occupied by the same catalog group are refilled by connection
preference. Operations of each connection keep their relative order.
Search always consumes the original loader vector. Native machine/upload candidates join the
service matches in one stable relevance ranking, then the combined result is
capped at 25. Equal relevance retains the preference-ordered service slots and
original candidate order. Better matches remain above preferred partial matches.
With no ranks, existing search and listing order is preserved. Word order is irrelevant and concatenated names
such as `getentitystate` match "entity state". The pure helper also accepts an
empty query using the same slot rule; the transport requires a nonempty query.

Search applies the [requested level of detail](API.md#tool-search-detail) after it
selects and ranks the tools. Both compact levels omit connection details, ranks
and input schemas. They keep `executable` only when false and `chat_access`
only when access still needs approval. Organization connections retain
`owner_kind: organization`. Shared connections retain their credential
source and consent requirement.

Every full service match and listing row carries `preference_rank` (dense within the
caller's discovered catalog group, or null) and `executable`. Enabled rows with
revoked, expired or missing credentials may appear with `executable: false`;
disabled rows are not loaded. Full native machine/upload search matches carry
`preference_rank: null` and `executable: true` while competing with service
matches by relevance. Ranks do not verify downstream providers or grant execution.
When a `full` chat response needs [short rows](chat/09-nyxbot-orchestrator.md#7-native-tools),
they keep these fields alongside the name, a description preview and the
same access details as the compact levels. Search the exact name for the
full row.

Ranks derive after all existing membership, allowlist, node, operation and guest
filters. For example, a disabled saved position 1 appears as `Saved #1 · disabled` in the
owner's UI; a restricted key seeing only the owner's Discovery #2 and #4 sees MCP
ranks 1 and 2, in the same relative order. Guest connected search/list includes
only granted UserManaged/Platform connections and drops Internal catalog entries;
native `nyxid` virtual tools retain their separate guest authorization.

Large onboarding results use the native tools' completion contracts, not the
length of a visible preview. Service result recovery follows
[retained result parts](chat/08-nyxagent-engine.md#tool-images); pinned skill
files use [source-bound reads and targeted pin verification](AGENT_SKILLS.md#packages-and-disclosure),
and saved operation selections use [snapshot pagination](AGENT_OPERATION_SCOPES.md#native-discovery-pagination-2271).
Recover read output without repeating completed setup writes; report source or
saved configuration that remains unverified as incomplete.

The minimal grouped GET and human-only scoped PUT/hidden DELETE are documented
in [API.md](API.md#agent-discovery-order-per-service-group). Relay REST reads and
writes are rejected; scoped MCP applies the verified relay owner's order.
Service-account subjects normally have no human document and retain default
order. Delegated/OAuth metadata GET follows management policy; they cannot write,
and MCP order applies only when existing proxy scopes authorize the request.

NyxBot enforces saved connection priority at execution, within each catalog
service group: eligible personal connections first, then eligible organization
connections, using saved order within each tier. Default order remains personal
newest first, then organization membership order and newest within each org.
Custom connections are singletons. Exact named calls stay exact: an out-of-order
proposal is refused with an eligible preferred target, never silently rerouted.
Account-specific alternatives require server-known equivalence or an authenticated
owner's one-turn connection choice. Independent external clients retain advisory
discovery ordering. Service Pools retain their own strategy and bind the actual
approved member. See [NyxBot service execution](NYXBOT_SERVICE_EXECUTION.md).

### Image tool results

MCP `tools/call` results for service tools return verified images (PNG, JPEG,
GIF, WebP; 2xx; at most 5 MiB; declared type and magic bytes must agree) as a
short text note followed by an MCP `image` content block, instead of lossy text.
The note comes first so clients that stringify and truncate results keep it.
Images over 1 MiB are described in the note but not inlined. Assistant chat keys
receive the note only, because the image is shown in the chat instead. Every other response
type keeps its previous text form. Assistant chat keys additionally get the image
attached to the live chat turn (see `docs/chat/08-nyxagent-engine.md`, Tool images).

## AI pool aliases

`GET /api/v1/llm/pools?offset=0&limit=100` discovers active priority AI chat aliases
that the caller can resolve through the normal personal/organization cascade.
Entries include `id: "pool:<slug>"`, `pool_id`, `name`, `owner_id`, `slug_route`
and availability; follow `next_offset` to continue. Read-only planning applies
service/node scopes and live contract metadata without decrypting credentials or
dispatching a request. Availability is a current snapshot, not a reservation.

Use the alias as `model` at the chat gateway or call its slug route. Management
candidates are paged at `/service-pools/candidates` or `/{pool_id}/candidates`;
health/reset use `/{pool_id}/health` and `/{pool_id}/health/reset`. See
[Service pools](SERVICE_POOLS.md) for draft peer compatibility, native operation
selection, atomic edits and authorization.


## Assistant async operation contracts

`x-nyxid-async-operation` is NyxID-owned catalog metadata on an asynchronous
submit operation. Only stored catalog endpoint rows and compiled, NyxID-hosted
overlays can supply it. Remote OpenAPI documents cannot opt into background
execution; their extension is ignored. Ordinary tool calls retain their existing
execution path and perform no async-watch database reads.

```json
"x-nyxid-async-operation": {
  "status_operation": "get_execution_handler",
  "result_operation": "get_execution_result_handler",
  "cancel_operation": "cancel_execution_handler",
  "id_field": "/operation_id",
  "id_parameter": "operation_id",
  "status_field": "/status",
  "success_states": ["succeeded"],
  "failure_states": ["failed", "cancelled", "outcome_uncertain"],
  "error_field": "/failure"
}
```

Operation references are exact operation names on the same service and destination.
Submit and optional cancel use POST; status and result use GET. `id_field`,
`status_field` and optional `error_field` are JSON pointers. The ID parameter is
the sole path parameter of each referenced operation. The model never supplies
a polling URL, credentials, or a delivery destination. Changed contracts fail
closed for existing watches. A successful admitted submission through a
user-managed connection snapshots its execution-authority digest in the private
watch's `execution_binding` and `contract_binding` fields (`authority_version: 1`
for new submissions). Legacy watches with no version retain their already-submitted
bounded lifecycle under live checks. This bounds status/result/cancel use to the
original operation and current lease even after the originating turn completes. Live key, membership,
service scope and credential/configuration checks remain mandatory at egress;
watch authority cannot authorize another submission. No new environment variable
is required.

The `chrono-sandbox` overlay follows
<https://sandbox.chrono-ai.fun/openapi.json>. It exposes async `/executions`
submission/status/result/cancel plus the existing synchronous and streaming
execution operations, including session execution. Submission requires the
upstream `Idempotency-Key` header. Startup additively synchronizes registered
async overlays for administrator-created catalog rows as well as system rows;
endpoints with other names are preserved. A mounted hosted overlay also receives
the contract, using compiled bytes rather than a network-fetched extension.

Both concrete MCP tools and `nyx__call_tool` automatically reserve a watch when
an owner assistant chat key submits a marked operation. Other API-key classes
retain the ordinary response. Guests cannot register watches. The tool response
explains that NyxID will resume the originating thread and that the model should
end its turn or do other work, without polling. See
[async event delivery](chat/09-nyxbot-orchestrator.md#asynchronous-service-results)
for limits and lifecycle semantics.

### CMA operation cards

The native `nyxid__list_cma_resources` tool also returns a fresh UUID v4 in
`new_creation_idempotency_key`. NyxBot copies it into `Idempotency-Key` for one
new Agent or Sandbox creation intent instead of inventing date/counter keys
that can collide across chats under the account-scoped creation identity.
Inventory reads do not reserve quota or submit a creation. Once an intent has
chosen its key, confirmation, credential setup and uncertain-submission recovery
retain that exact key and body; a later inventory read must not replace them.
This supplies a key to the producer flow; the existing admission checks remain
authoritative and still reject conflicting manually supplied keys.

The `cma` catalog service has compiled adapters for the following exact HTTP
operations. Each adapter requires a unique matching GET operation on the same
service destination; instance aliases and operation names may differ. A custom
connection named CMA does not activate these adapters.

| Submission | Status operation | Confirmed outcome |
| --- | --- | --- |
| `POST /api/v1/agents` | `GET /api/v1/agent-lifecycle/{id}` | `succeeded` confirms provisioning. An observed [initial task](chat/12-cma-sessions.md) keeps the watch open until it settles. |
| `POST /api/v1/responses` | `GET /api/v1/responses/{response_id}` | `completed`: response complete |
| `POST /api/v2/responses` | `GET /api/v2/responses/{response_id}` | `completed`: response complete |
| `POST /api/v2/agents/{agent_id}/responses` | `GET /api/v2/responses/{response_id}` | `completed`: response complete |
| `POST /api/v1/agents/{id}/input` | `GET /api/v1/agents/{id}` | agent status, then ready after observed activity |
| `POST /api/v1/agui/run` | `GET /api/v1/agents/{id}` | agent status, then ready after observed activity |

JSON receipts and Responses SSE frames can supply a response ID. Agent input
receipts may contain only `queued`; those watches use the agent ID from the
typed request arguments. An initial `ready` is insufficient to settle a queued
agent input: the watch must first observe activity. Agent status is not a
per-input completion receipt. If work starts and finishes between polls, its
completion cannot be confirmed from that status endpoint; the watch can time
out rather than inventing a completed response. Prefer Responses operations
when per-request completion is required.

V2 Responses identify the agent through `conversation.id`, including in SSE
`response.created` and `response.completed` frames. The response ID identifies
the work being tracked; it is never used as the agent's browser destination.
The lifecycle receipt returns an operation ID; only a subsequent lifecycle
observation's `agent_id` identifies the agent. CMA supplies the browser
destination separately as optional `callback_url` on the receipt/status/response
object (inside `response` for SSE). NyxID stores a validated HTTP(S) URL and
projects it as `cma_url` in history. Missing fields preserve the last valid
callback; explicit null or invalid values clear it. History never constructs a
link from an agent ID or catalog homepage. Old producers and old stored rows
without a callback omit that link. Waiting provisioning cards can separately
include the [optional Sandbox setup requirement](chat/12-cma-sessions.md#automatic-reservation-reconciliation).
Only this projection checks the current catalog against the local creation
journal. History makes no calls to CMA and exposes no credentials.
Each history operation also includes its `service_id`, so the browser can
replace a receipt with the live assets-column card only for the exact same
connection and agent. Older responses without this field retain their receipt.

The callback is a browser link, not a webhook or polling target. It must be at
most 2,048 UTF-8 bytes and contain no userinfo, query, fragment, literal
whitespace, controls, or backslash. Relative URLs and cloud metadata hosts are
rejected. Valid URLs preserve CMA's configured hostname, port, and route.
See the [CMA producer handoff](plans/2026-10-27-cma-callback-url-contract.md)
for required CMA response surfaces and `CHRONO_SERVER_PUBLIC_URL` configuration.

The read-only `GET /api/v1/assistant/nyxagent/cma-sessions` projects verified
personal origin receipts: `service_id`, CMA `agent_id`, NyxID `conversation_id`,
`turn_id`, `specialist_id`, validated nullable `cma_url`, and safe
`connection_name` / `connection_slug`. It never emits credentials or result
bodies. `conversation` and up to 50 comma-separated `pins`
(`<connection UUID>:<agt_id>`) select scope; `agents` optionally intersects up to
50 exact candidates. `after` advances a 50-row page using `next_cursor`.
`discover=true` returns eligible personal `connections` (id/name/slug/connected/
requires_connection) with the same cursor envelope. Every read rechecks live
personal connection identity, owner/history access, and erasure admission.
Inventory cannot author an origin. Origin rows retain the earliest verified
invocation independently of watch expiry, with transactional source deletion and
personal erasure cleanup. See [CMA session status cards](chat/12-cma-sessions.md)
for pin persistence, bounded status-filtered discovery (15-second discovery and
five-second active-detail polling), independent pin receipt queries, and
per-connection observer recovery. Retryable connection failures retain only
previously authorized observations in the same account/source scope; a denied
connection does not suppress healthy peers.

These adapters use the existing authenticated async-watch executor, two-hour
deadline, quotas, billing and live authority checks. They add no user-controlled
polling URL or new cancellation API. Guest calls retain their ordinary tool
response without registering a CMA watch. Card metadata allows only bounded
identifiers, validated browser links, and known status/phase values; history
excludes encrypted results. CMA watch metadata has a 30-day TTL; result encryption
and the four-hour payload deadline remain the same as other watches. The
[frontend contract](chat/05-frontend-ui.md#cma-submission-cards) describes card
placement and refresh behavior.


## Assistant connection setup

For eligible personal-credential catalogs, NyxBot's `nyx__connect_service`
returns a hosted link immediately, even when personal or organization
connections already exist.
The chat result also includes bounded `existing_connections` metadata and
`existing_connections_truncated`; each fact names ownership, connection label,
and enabled state while leaving the provider account identity unknown. The
assistant gives the link immediately and mentions those facts in one short
line, without asking whether to proceed, offering reuse instead, or replacing
the link with a settings page.

Explicit platform-key requests create unified connections in one step. Other
non-hosted chat requests retain the legacy connector, including no-auth and
internal master-credential services. Repeating an active legacy connection
returns successful `status: already_connected` with catalog ID/slug and existing
facts: there is no separate account to add. It creates no duplicate connection.
A catalog without `provider_config_id` returns `connect_unavailable` with
`reason: provider_requirement_only` only when a `required: true` provider
requirement is its only credential path (`requires_user_credential=false`).
Optional requirements do not block setup, and `requires_user_credential=true`
keeps the hosted API-key form. Admin-only OAuth and device-code providers must
have their platform client credentials configured before a chat can mint a link; a
device-code public client requires only a client ID. Specialists cannot create
links and see only facts within their effective connection grants; completing
setup never grants them access automatically. Unified inventory uses the shared
service visibility resolver with one membership load, excludes Viewer/scope-denied
rows and deleted tombstones, and retains disabled connections. Unscoped NyxBot
also includes the actor's own active legacy `user_service_connections` row for
the catalog, marked `source: "legacy_connection"`, using only ID, label, active
state and creation time. Both sources share the ten-row bound and ordering;
`migration_connection` / `source_id` lineage suppresses a legacy row already
represented by a retained unified row. Specialist inventories contain only unified
rows within their grants. Org-agent thread
keys belong to the acting member; their effective connection IDs are restricted
to the agent organization's own rows. A platform catalog grant in a personal
key's effective scope does not grant inventory of that catalog's connections:
selection matches exact `UserService` IDs.
External MCP clients keep the legacy connection response contract. See
[the engine contract](chat/08-nyxagent-engine.md#protected-org-connections-and-hosted-personal-setup)
for bounds, owner checks, failures, and readiness-gated personal intent locks.

### Attachment eligibility and legacy publication (#2327)

Lark attachment discovery and preparation use the same live eligibility gate.
It checks the non-guest owner turn, bound active/unexpired conversation key,
`assistant:attachment-writes`, exact catalog/connection identity, instance-spec
absence and current compiled operation contracts. Managed Base creation also
requires an active credential belonging to the hosted user connection and all
four published dependencies. Platform credential bindings and no-auth connections
cannot supply this managed capability. Every
child effect repeats the gate, including the flag and operation-generation
checks, alongside the existing destination, scope and credential fences.

An active legacy endpoint without `publication` is Published, consistent with
Tool publication defaults. Explicit draft, validated or paused rows are never
republished by this fix. No data repair is required. A second connection such
as `api-lark-2` uses its exact UserService ID and canonical catalog identity;
its display slug grants no authority. An instance OpenAPI override remains
untrusted even when it contains an exact hosted spec or falls back to catalog
rows; clearing it restores eligibility when the other gates pass.

Refusals carry static `attachment_write_*` reasons, including `guest_turn`,
`flag_off`, `not_live_owner_chat`, `key_ineligible`, `untrusted_spec_override`,
`operation_not_published`, `required_operation_missing`, `untrusted_contract`,
`invalid_operation_generation`, `operation_generation_changed`,
`hosted_connection_required`, `connection_credential_required`,
`credential_unavailable` and `contract_changed`. These messages contain no
request content, credentials or attachment identifiers. Database failures remain
infrastructure errors. Discovery cannot promise that future arguments satisfy
saved destination/input scopes or that the vendor has granted upload access.

The journal, reservation identities and dispatch barrier are unchanged. Mixed
fleets fail closed on old readers that still require explicit publication; upgrade
all readers for consistent legacy-row availability. This fix requires no new
drain, schema migration or environment variable. The existing attachment-feature
rollout and rollback rules still apply.

## Lark/Feishu wiki document links

The four Lark/Feishu catalog services expose read-only `wiki_get_node`
(`GET /open-apis/wiki/v2/spaces/get_node?token=...`). For a normal
`https://<tenant>/wiki/<node-token>` link, pass the node token, then inspect
`data.node.obj_type` and `obj_token`. On the **same selected connection**, read
`docx` through `docx_raw_content(document_id=obj_token)`, or `bitable` through
`bitable_tables_list(app_token=obj_token)` followed by existing record reads.
Shortcuts already return the underlying object's identity. The overlays have
no reader for `sheet`, legacy `doc`, `mindnote`, `file` or `slides`; the model
must report `lark_wiki_unsupported_type`, not invent content or try docx.

This is an explicit two-operation workflow, not an input adapter. Direct docx
requests and responses are unchanged; `/mcp/config` publishes the raw lookup
query schema. Startup sync adds the operation for `api-lark`, `api-lark-bot`,
`api-feishu` and `api-feishu-bot` without deleting other endpoints. Older
binaries do not add the operation; shared stored catalogs may let them list it
as an ordinary GET after a new replica syncs it. Only new binaries provide the
additional wiki result guidance. No new persisted field or enum is required.

User OAuth and tenant credentials both need `wiki:wiki:readonly` (or the broader
`wiki:wiki`). Feishu also documents `wiki:node:read`. The token-only operation
uses the common Lark/Feishu contract; Feishu's optional reverse-lookup `obj_type`
parameter is intentionally omitted. Docx reading additionally needs
`docx:document:readonly` (or `docx:document`). Enable required scopes in the
selected service application's Developer Console → Permissions & Scopes,
publish the app and obtain administrator approval; user OAuth may require fresh
consent. NyxBot can include the needed permission in the existing
`nyx__connect_service` `scopes` array when producing a hosted OAuth link.
Scopes do not grant document ACLs: the connected user or tenant app
must have node/document access. Channel bot identity/access is independent.

Wiki results distinguish `lark_scope_missing` (99991672),
`lark_document_acl_denied` (131006), `lark_wiki_node_not_found` (131005),
unsupported types, malformed results and other lookup failures. A docx resolution
also supplies conditional guidance for docx missing-scope (99991672), ACL
(1770032) and deleted/missing-document (1770002/1770003) codes; the subsequent
docx response itself keeps its existing bytes. Diagnostics
contain closed codes, numeric provider codes and setup links, not provider
messages, URLs, titles or tokens. Supported results retain node metadata for
the authorized caller. Server HTTP lookup disables redirects; model-visible response collection
is capped at 256 KiB (including node results). It never fetches the pasted URL.

Owner discovery explains a missing service connection and directs NyxBot to
`nyx__connect_service` for a real hosted link; discovery itself creates no link
or grant. Specialists receive their existing AssistantPage Grants link and
must have the exact connection and both operations granted. Guests receive no
owner setup/inventory diagnostic. Existing per-service guest levels, operation
and input scopes, live grants, approvals and provider ACLs apply independently
to each request. A URL or successful node lookup grants no further access.
Never recommend public link sharing as a workaround.

Official references (read 2026-11-10):
- [Lark node lookup](https://open.larksuite.com/document/server-docs/docs/wiki-v2/space-node/get_node)
- [Feishu node lookup](https://open.feishu.cn/document/server-docs/docs/wiki-v2/space-node/get_node)
- [Docx raw content](https://open.larksuite.com/document/server-docs/docs/docs/docx-v1/document/raw_content)
- [Feishu scope setup and publishing](https://open.feishu.cn/document/faq/trouble-shooting/how-to-fix-the-99991672-error)

### Saved credential verification

For ordinary server-held API-key/bearer connections, `GET /keys` and
`GET /keys/{id}` expose additive `credential_verification` metadata:
`state` (`not_verified`, `verified`, `rejected`), `reason_code`, `observed_at`,
`source`, and `can_check`. Missing metadata means **Saved, not verified**.
Neither credential lifecycle `status: active`, service `is_active`, nor
`last_used_at` proves provider acceptance. Enable/Disable and Delete keep their
existing semantics. OAuth, no-auth, node-managed/routed and platform-key
connections keep their existing status contracts.

A first-party human owner or live organization admin can call
`POST /keys/{id}/verify`. Creation and credential/destination updates on the
unified key routes, plus hosted API-key completion, attempt the same check
best effort after saving. Failure to check never undoes a save. Inventory reads
and polling do not call the provider. A successful ordinary proxy/MCP/model
request does **not** record verification in this release; `source: request` is
reserved. The legacy MCP direct-credential save keeps its existing connection
shape and reports `not_verified/legacy_connection_check_unavailable` instead
of selecting an unrelated unified connection.

An administrator may declare `credential_verification: { operation, query }`
on catalog metadata through the service update API. It asserts that the named
operation authenticates the supplied credential. NyxID requires one live,
published, read-only GET without body, dynamic path, alternate target or async
contract. Fixed arguments are bounded numeric pagination parameters only.
Trusted hosted overlays seed `models_list` for `llm-anthropic`, `llm-openai`,
`llm-deepseek`, `llm-mistral` and `llm-google-ai`. OpenRouter's public model list
is not credential evidence and is not seeded. Remote specs cannot enable checks. An admin edit
or explicit null clear suppresses startup defaults. No declaration means no
probe; NyxID never guesses a health or identity URL from a service name.

Checks reuse normal proxy authorization and injection with an exact saved
connection, disable redirects, allow at most ten seconds and discard at most
64 KiB of response data without retaining a body. Evidence binds key ID and
credential epoch, connection/endpoint/catalog revisions and the published
operation generation. Replacement, destination or operation changes invalidate
old evidence, including writes by older replicas. Node routes, agent overrides,
platform credentials and mismatched bindings cannot supply verification.
Checks are limited to one attempt per connection per ten seconds.

A completed 2xx check records `verified/provider_accepted`; 401 records
`rejected/provider_unauthorized`; 403 records `rejected/provider_forbidden`
(permission denial does not necessarily mean an invalid key). Outages,
timeouts, oversized responses, redirects and local policy refusals remain
`not_verified` with bounded reason codes. Audit contains connection ID, state
and reason only. The web and mobile surfaces show the observed result, not a
promise that every operation or future request will succeed. Existing mobile
installs need a new app build for the corrected labels.

Credential verification checks (on save and `POST /api/v1/keys/{key_id}/verify`)
use the normal authorized proxy with the exact saved credential. They record
request-count usage metadata when billing metering is enabled, but never apply
catalog prices or consume wallet credits, grants or allowances. This exemption
is server-authored and limited to the declared verification operation; ordinary
requests through the same connection retain their configured billing policy.
