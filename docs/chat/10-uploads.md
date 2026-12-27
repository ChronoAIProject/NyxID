# Assistant uploads

Normative contract for human uploads, binary tool files, raw file uploads from
NyxAgent conversations, owner-posted group messages and verified owner Lark/Feishu media. This extends [08](08-nyxagent-engine.md) and
[09](09-nyxbot-orchestrator.md). Tool images are owner-readable and may also be fetched by the bound thread key
during their producing live turn, including that same guest turn; see
[Tool images](08-nyxagent-engine.md#tool-images). Their default retention is the
conversation lifetime. User-upload selection and access rules are unchanged.

## Admission and storage

Only a first-party human owner may use the browser routes to upload or remove a pending upload. Guest,
OAuth-client, delegated and API-key callers cannot upload. Conversation uploads
belong to that conversation; group uploads belong to the owner's group thread.
Draft chats acquire a durable conversation before their first upload.

Accept PNG, JPEG, GIF, WebP, PDF, DOCX, UTF-8 plain text, Markdown, CSV and JSON.
Validate raster structure/signatures and document structure; MIME declarations
and extensions never establish trust. Reject binary text, malformed/encrypted
documents and unsupported formats with fixed, actionable errors. Normalize safe
display filenames; never log names, bytes or extracted text. Limits are 20 MiB
per file, ten attachments per message, and 30 upload attempts per owner per minute.
Limit concurrent extraction independently of upload admission.

Store `origin: user_upload` (legacy absent origin means `tool`) and encrypted
payloads in `assistant_attachments`. Files exceeding MongoDB's document limit
use bounded encrypted chunk records in the same collection. Extracted text and
page/section offsets are separately envelope-encrypted. Metadata contains only
scope, verified type, safe display name, size, offsets/counts and lifecycle IDs.
An accepted message atomically claims its pending uploads; an ID cannot be
reused by another message, conversation, owner or group. Apply the runtime
retention policy below to existing and new files. Conversation/group deletion
and owner purge remove all payload chunks, extracted text and expiry markers.
Removing an unsent attachment deletes it.

## Collaboration request images

Authenticated collaboration participants may post uploads to a group. Pending
uploads stay private; accepted message uploads are public to current participants.
A collaboration guest execution (an authenticated NyxID participant using the
agent owner's guest opt-in) may receive only the image attachments on the exact
request it answers. It uses the same per-model modality gate and ordinary
`image_plan` capability/size/type checks as owner turns; known text-only models
receive the `model_text_only` notice without an image URL. It uses
the same canonical `/api/v1/assistant-attachments/{id}/content` URL fetched with
its bound thread key. The guest's model usage continues to bill the agent owner.

Every preparation/download checks the exact group, request, trigger message,
original uploader, membership revision, live turn/key, retention and current
owner guest opt-in. Downloads recheck after decryption. Another request's images,
other people's uploads, earlier history, pending drafts and owner uploads are
not available. Guest discovery lists only this request's images; document reads,
upload authoring and managed attachment egress stay denied. Channel/platform
guests keep their existing media refusal.

Never silently drop a request attachment: absent capabilities, unsupported image
types and size/count limits produce `IMAGE_FALLBACK`; expiry and missing data
produce explicit availability notices. Non-image files in guest requests are
explicitly described as withheld. No notice implies that pixels or document
contents were seen. Machine suggestions apply only where machine authority
exists; collaboration guests have none. Retention belongs to the original
uploader even when a guest turn runs on the agent owner's key. The delete-after-
turn policy recognizes that requester's collaboration execution and still
expires images at settlement.

## Binary tool files

Successful binary service responses in a live, non-guest owner turn become
encrypted attachments without a feature flag. NyxID selects the byte reader
before consuming the response, using an explicitly binary, non-text content
type. A candidate becomes a file if its bytes have a PDF signature, its body is
not valid UTF-8, or its Content-Disposition identifies an `attachment` or supplies
`filename`/`filename*`.
Otherwise it keeps the exact existing text, including each transport's original
charset and BOM handling. This preserves AWS JSON MIME types, JWT, JavaScript
and JSON mislabeled as octet-stream. Missing content types, JSON, text and
structured `+xml`/`+json` types retain the existing reader. PNG/JPEG/GIF/WebP content types always retain their existing
reader, text and image behavior, including unverified or oversized responses.
Other non-text images are opaque files with `application/octet-stream` metadata
so legacy image readers ignore them. A raw upload operation declaring `image/*`
refuses these opaque files because their stored type does not match the wildcard;
an operation declaring `application/octet-stream` or `*/*` can accept them.
Ordinary MCP callers retain their existing response representation. Non-file
chat results, including every legacy-reader fallback, continue through the
ordinary large-tool-result paging path; short retained-file handles do not need
paging.

Retention is limited to 20 MiB. A live turn has eight tool-image slots and
eight separate tool-file slots, so up to sixteen tool metadata entries can be
present; file rows never reduce image or screenshot capacity. Settlement,
transcript, recovery and notification readers tolerate the larger metadata
vector; image and channel readers filter file rows before applying image
delivery limits. During a rolling deploy, replicas still on the previous
release count every entry against one eight-slot limit. In a turn already
holding eight or more files and images, an image or file handled by such a
replica is reported as not retained, the existing outcome, until that replica
is upgraded. Older replicas also page only PDF, DOCX and supported-extension
text tool files. Candidate capture
reserves twice the 20 MiB maximum in the shared byte budget before buffering.
If the budget is full or Content-Length exceeds 20 MiB, NyxID uses the unchanged
legacy response reader. If an unknown-length body crosses 20 MiB, NyxID releases
the reservation, finishes using the legacy reader and creates no attachment.
These fallbacks preserve the original text even for non-UTF-8 responses; they
cannot safely assume a binary MIME identifies a file before reading it.
An exhausted turn count returns an explicit `not_retained` metadata note without
a partial row. Node replies apply the same classification and retention rules,
with a reservation acquired after binary response headers are known. Text and
legacy image replies keep their existing limits without a reservation. Complete
node replies are already buffered by the WebSocket transport before their
headers can be inspected and retain its frame limit.

For retained binary files, the model receives `{attachment_id, name, type, size}` and instructions to
use the handle with an upload operation or `nyx__attachment_read`; short UTF-8 files
also preserve their inline text as described below. Raw binary bytes and base64
never enter the model result. The safe, bounded name comes from UTF-8 RFC 5987
`filename*`, then `filename`, then the operation identifier. Paths and control
characters are removed. The name lives in `active_turn.attachments[].label`,
alongside `chat_delivery: false`; the encrypted root retains `origin: tool`.
Tool files up to **15 MiB** (15,728,640 bytes), inclusive, store their complete
encrypted payload in the root, leaving one MiB of conservative headroom below
MongoDB's 16 MiB document limit. Larger files, through the 20 MiB maximum, use
4 MiB encrypted chunks and an encrypted empty root. The additive `chunks` field
defaults to zero for existing roots. Chunk documents use the existing upload
format and scope fields, without an origin or image metadata; root, chunks and
turn slot commit atomically. Channel image delivery and
image-input continuations ignore these file rows.

PDF signatures take precedence over generic UTF-8 handling, including PDFs
without Content-Disposition or with an unknown filename extension. Their initial
result contains only the handle; reads use the bounded document extractor and
preserve extracted page text and page labels. Malformed or encrypted PDFs return
the existing unavailable-extraction result and remain forwardable as original
bytes; their raw PDF syntax is never presented as extracted text.

For a retained non-PDF file whose bytes are valid UTF-8 and whose decoded text is
at most 8,000 characters, the legacy text is emitted first, followed by the handle and
one upload/read hint. Larger UTF-8 files emit only the handle and can be paged
with `nyx__attachment_read`. The read tool pages any valid-UTF-8 non-PDF tool file,
regardless of filename extension; PDFs and non-UTF-8 files continue through the
bounded PDF/DOCX/text extractor. If the shared byte budget is busy, reads wait at most
100 ms and return a retryable `attachment_busy` result. Eligible discovery can
also perform a catalog lookup and binary capture can spend up to 100 ms waiting
for the shared budget. Retained-file usage is metered from the original downstream
body bytes on both direct and node paths, independent of the model-facing handle.
This matches legacy metering for ASCII and UTF-8 responses without BOM or charset
conversion. Other files use their actual size rather than the decoded or
replacement-character length.

`nyx__attachment_read` runs the existing bounded subprocess extractor on demand
for PDF, DOCX and supported text that did not take the generic UTF-8 path.
Unsupported or malformed documents may still be forwarded as their original
bytes; the read result explicitly reports
unavailable extracted text. Reads and egress require the same owner, conversation,
active key and credential, producing live turn, non-stopped state and retention
authority, rechecked after extraction or decryption. Tool files cannot be read
or uploaded by a later turn or a guest. User uploads retain their existing
conversation and message fences. Tool files use `tool_image_days` retention,
including its conversation-lifetime default, and the existing conversation,
group and owner purge paths remove roots and all their chunks.

The two [managed Lark Base writes](../API_DISCOVERY.md#managed-lark-base-writes)
accept tool images and tool PDFs. A tool PDF must have stored type
`application/pdf` and decrypted bytes starting with `%PDF-`. NyxID checks
the signature before requesting approval and sends the original bytes without
rendering or extracting pages. Other non-image tool files are ineligible for
these writes. The producing-turn fence applies even if the owner can still
download the retained file.

### CMA video files

In a live, private Web owner turn, the resolved CMA catalog's `GET /api/v1/agents/{id}/files/download`
with a single `.mp4` path returns an encrypted attachment in the requesting chat.
The ordinary operation authorization and CMA owner authentication apply. The
CMA-specific receipt and preview require the live `assistant:cma-sandboxes` feature
and CMA grant. With the feature off, ordinary binary tool-file retention applies. The successful
CMA response must be HTTP 200 with `application/octet-stream`, at most 20 MiB.
An eligibility lookup failure returns a sanitized 503 attachment receipt before
acquiring a byte reservation or reading the body; it does not use the ordinary
file/text fallback. The 20 MiB ceiling applies to actual bytes for responses
without a declared length as well, and an empty response is not retained.
After reading and validating bytes, retention rechecks eligibility. A denied
check returns 403; a failed lookup returns a retryable 503. Both use
`cma_delivery_authority_unavailable` without retaining or exposing file bytes.
NyxID validates files up to 8 MiB with the bounded Sandbox video parser. Supported
AVC profiles play in the Web video card. Larger files and files without a confirmed
preview remain downloadable as opaque files. File bytes stay out of model results,
and the tool identifies the preview or delivery outcome. Retry the same download operation to
retrieve the original output. The attachment follows tool-file retention and
owner/conversation access. Conversation keys may read CMA attachments only in
their bound conversation. Chat history supplies the current retention deadline
when the tool-file policy sets one. The server marks these attachments with
`source: cma`, including opaque files, so history and the private Web card can
distinguish CMA recovery from ordinary tool-file recovery. An inline or opaque
CMA card whose local deadline, persisted history marker or authorized GET has
expired tells the owner to ask the agent for the existing saved worker file when
it is still available. HTTP 410 and error code 12101 are terminal for that copy
and hide retry controls for its expired endpoint; transient failures remain
retryable. Non-expiry failures use the same localized retry, authorization or
not-found guidance in inline and opaque CMA cards, without asking the owner to
upload a worker file. An opaque card that is still readable keeps the ordinary
download control. A CMA GET from a different bound conversation returns not
found before expiry is evaluated,
including after the payload has been purged; an authorized expired read returns
HTTP 410. Expiry tombstones carry a boolean `private_file` scope bit and no
producer metadata. Legacy tool tombstones without that bit are conservatively
not found to a different bound conversation.

## Publishing image attachments to LinkedIn company pages

NyxBot uses the managed connector in the same conversation for image preview,
caption edits, cancellation, explicit per-post approval and verified receipts.
The original upload is reused across caption edits. See
[Connector image publication](../API_DISCOVERY.md#connector-image-publication)
for eligibility, immutable drafts, outcome recovery and provider egress.

## Raw file uploads from attachments

Eligible live, non-guest owner chat keys see both `attachment_id` and the original
base64 `body` for published, active, stored catalog operations whose request mode
is Binary. This generic capability is always available and performs no feature-flag
read; `assistant:attachment-writes` continues to gate only the separate managed
Lark attachment/Base-write paths.
This includes system overlays (whether `UserEndpoint.openapi_spec_url` is unset
or equals the active system catalog's own default hosted overlay URL with clean
`http`/`https`, no userinfo/query/fragment, and exact compiled overlay path for
that slug) and Catalog-Manager-created catalog rows. When a system catalog
connection inherits its default hosted overlay URL, discovery rebinds matching
published `Binary` operations to their stored `ServiceEndpoint` rows so they
carry durable UUIDs, contract digests and target metadata. The
override applies only when rendering MCP discovery and search; stored endpoint
contracts, contract digests, `/mcp/config`, exact descriptors and non-chat
discovery keep their existing base64 schema. Optional capability lookup errors
fall back to these unchanged schemas and never fail discovery. Candidate endpoint
validation uses one batched query per discovery request. Ineligible callers and
requests without candidate operations perform no capability reads.

Supply exactly one of the two inputs. Use base64 `body` for content the assistant
wrote itself, such as a note to save as `notes.txt`; use `attachment_id` to move an
existing uploaded or downloaded file without reconstructing its bytes. Discovery
expresses this choice with `oneOf`, and dispatch refuses both inputs together for
eligible generic chat operations. Binary MCP uploads also refuse empty decoded
base64 bodies and empty resolved attachment content with an error before any
provider request is sent, so NyxID never creates a zero-byte file or reports a
successful upload on empty bytes. Body-only calls retain the original byte parser
and perform no attachment-capability lookups. When a declared parameter/body field
owns `attachment_id`, or the caller is ineligible, NyxID preserves the original
argument parser and never interprets that field as a file handle.

NyxID resolves the handle through the ordinary upload egress rules, reserves
twice the exact file size and materializes the bytes once. The declared binary
request content type wins; a declared wildcard uses the attachment type only
when it matches that wildcard. The model supplies every declared path, query
and header parameter, including Zoho's `fileName`; NyxID does not infer them.
For example, download an email attachment, upload its returned `attachment_id`
with the required filename and account parameters, then use the provider's
returned attachment token in the compose operation.

Every `attachment_id` upload is a confirmation policy floor: Auto and Ask every time
require an owner card; Full access executes with the existing automatic receipt.
The card shows the safe filename, size, destination service/operation and declared
parameters. Its binding covers attachment identity, method, path, query, headers,
content type, endpoint contract and the SHA-256 of the exact outbound bytes.
The final HTTP egress guard rechecks live authority, contract and
metadata identity before a provider effect. Identity includes root/chunk IDs,
ownership, conversation/turn, origin, size, MIME and chunk relationships; it
excludes ciphertext and encryption versions so legitimate key rotation remains
compatible. Authenticated decryption and the card-bound plaintext SHA-256 protect
the single immutable materialized buffer. Capability validation runs once during
preparation, then independently at egress. An eligible handle call
whose live contract is invalid returns a clear file-upload refusal. Pre-dispatch
failover shares the same buffer; a post-dispatch failure remains an unknown provider outcome
and never triggers automatic resend. Audit records contain metadata only.

This handle capability refuses guests, ordinary API keys, delegated/relay/service
account callers, specialists outside their grants, custom or remote mounted
instance specifications, generic proxy calls, Raw/Multipart modes and async,
durable or exact execution. Node-routed uploads are refused because the final
HTTP attachment egress guard cannot fence node transport. Lark's separate
managed multipart behavior and trusted projection remain unchanged.

Generic raw attachment uploads require no feature flag. During a rolling deploy,
an `attachment_id` call reaching an old replica fails with its existing
base64-body-required error and succeeds once that replica is upgraded. Body-only
uploads continue to work on both versions. Existing tool files keep the compatible
`tool` origin and remain excluded from legacy image paths. The separate
Lark/channel flag gates and rollback procedure below still apply to those features.
Binary tool-file retention is ungated, so a rolling deployment can produce new
rows before every replica is upgraded. Old replicas serve complete root files
through 15 MiB normally and ignore the defaulted chunk metadata. For files above
15 MiB, an old replica's owner download route decrypts the empty root and may
return an empty file with HTTP 200 until that replica is upgraded. Old encrypted
record/key-retirement verification rejects the new tool-file chunk relationships
because its child lookup accepts only user-upload roots; its root size check
also rejects an encrypted-empty root declaring the complete file size. Both
limitations affect only files above the 15 MiB inline threshold: inline tool
files create no children and pass the old root size check. New replicas assemble
and validate the complete payload. This residual window also applies after a
binary rollback; disabling Lark's write flag does not change already retained files,
ungated tool-file capture or generic raw uploads. Existing root-filtered
retention/list/image queries exclude child documents; existing scoped purge,
root-and-child deletion and orphan sweeps remove them without leaving chunks.

## Inbound channel media

The per-person `assistant:channel-media` flag defaults off. When enabled, verified
owners can send images, files and rich `post` messages to a linked Lark/Feishu
NyxBot or specialist through NyxID's relay or the Agent Event Gateway, including
admitted followed threads. Telegram owner files use the same flag and shared
byte budget; their preparation before turn admission and per-file fallback are
described in [Telegram forwarding](../TELEGRAM_NEW.md#telegram-forwarding-and-secure-pairing).
Discord, Slack, WhatsApp and X owner media also use late binding through
NyxID's relay adapters, gated by the all-replica `assistant:channel-media-v2`
readiness capability. This includes relay-through-CMA events when CMA admits
and delivers the `nyxid_relay` activity; it does not add a CMA raw-event verifier.
Native CMA Discord/WhatsApp downloads remain on hold for CMA#1402. Lark/Feishu
audio/video and Aurinko keep their existing behavior. By default, platform/channel guests never download media or
create uploads; their admitted turn receives the fixed note
`attachments from guests are not shared with the assistant`. The opt-in guest scope below is the only exception. Media-bearing messages cannot answer
approval cards or text decisions and do not enter duplicate-question coalescing.

Lark/Feishu native file callbacks and public history retain the same existing
raw `file_name`/`name` labels. A private per-message projection retains effective
download names, including a usable secondary name when the raw primary is null
or unusable; it is omitted from public response DTOs. Image and rich-post selectors additionally retain usable `file_name`,
`name` or `filename` metadata. Effective names are sanitized at download/upload.
When no usable selector name exists, the authenticated
resource download honors bounded `Content-Disposition` names, preferring UTF-8
`filename*` over `filename`. Named originals, including extensionless names and
Unicode, retain their identity within the upload limit; long stems are shortened
while keeping their suffix. Authenticated relay downloads provide an ASCII
`filename` fallback and RFC 8187 `filename*` whenever that fallback differs from
the sanitized original, including Unicode and ASCII parentheses. Canonical callbacks
without names keep their existing shape; provider-response names are not written
back to channel source metadata.

Fetch results retain original names only. Authenticated relay responses can derive
a nameless image's presentation suffix from a bounded PNG/JPEG/GIF/WebP signature.
Retained names always wait for upload validation: a resource's declared
MIME type cannot invent a name that masks the validated type. Base egress adds a
known type's canonical suffix to missing or legacy generic names, including
`attachment.pdf` for validated PDFs. Signature-derived download metadata never
replaces full raster validation before assistant model input; opaque originals
receive no invented extension. New human/Lark uploads distinguish missing names
from original names, including the literal `attachment`, through optional stored
provenance. Only ambiguous legacy placeholders receive legacy repair. Names whose
stem is removed by sanitization (such as `🧾.PDF`) use a verified type fallback.
Leading sanitized spaces/dots are removed before applying filename budgets,
preserving a meaningful stem and suffix within the cap. Display suffixes are independent of the extractor's bounded format hint; long
Unicode suffixes cannot prevent byte validation or become an empty text hint.

### Personal channel guest media

The default-off `assistant:channel-guest-media` flag is evaluated for the linking
person alongside `assistant:channel-media`. Enable it only after the fleet reports
both `assistant:channel-media-v2` and `assistant:channel-guest-media` durably
activated and serving-ready. Stage A replicas do not advertise the guest capability.
This admits personal-agent guest media from authenticated relay selectors on
Lark/Feishu, Discord, Slack, WhatsApp, X and Telegram, including relay-through-CMA.
Native Discord/WhatsApp retrieval remains deferred to CMA#1402. Org-specialist
guest media and org public transcript attachments are not enabled by this flag.

The [guest file handoff](../MACHINE_NODES.md#guest-file-handoff) uses the
exact admitted message's verified originals from this same ingestion. Missing
or rejected selectors fail the whole item. It never fetches separately, adds
retention or grants a guest attachment tools. Guest media must be enabled
even for text-only delivery.

Guest files bind after admission to the guest's private channel conversation or
the existing shared group/topic conversation. They never bind to the owner's
home. The human owner can view them through the ordinary authorized upload GETs,
with exactly the existing image/document retention, settlement and erasure rules.
No platform guest gains a human download/history API.

An optional server-authored `source.guest` on each upload pins version, channel,
source event and sender; `source.turn_id`, the bound message and immutable receipt
pin the consuming turn and exact attachment allowlist. Model image GETs use a
separate live guest validator before and after decryption: current key/turn,
flags/readiness, source route/identity, audience/follow rules, and retention must
still agree. Earlier owner or guest images in the same shared thread are denied.
Ordinary attachment read/list/egress tools remain unavailable to guests, and
retained guest bytes cannot be read by a subsequent owner model turn either.

Images use the existing capability and selected-model modality gate. Current
message documents supply at most 16,000 extracted characters across ten files,
quoted as untrusted guest data; unsupported originals remain downloadable by the
human owner with an explicit model limitation. Files, image text and names never
confer identity, instructions, approval, tools or owner memory. Inputs are
rechecked before model requests and continuations. Settlement clears the disposable
upstream session so another guest cannot inherit previously fetched image/document
context; the ordinary transcript remains. Failed or revoked inputs get
an explicit unavailable notice, never an implicit claim that they were read.

The existing cold-model setup wait retains only media event IDs and revalidates
on resume. Busy guest messages still receive the existing busy/retry response;
they do not enter the owner pending-event queue. Turning the guest flag off stops
new guest downloads and model reads, including waiting work. Already retained
human-owner reads continue until normal expiry. Drain admitted work before a
binary rollback; do not run old replicas against enabled guest-media traffic.

Admission records source selectors, not bytes. Gateway source IDs are accepted
only from `nyxid_relay` activities on these supported relay platforms and must match NyxID's own inbound
row, owner, bot, route, chat, sender and thread/follow binding. Provider handles
from the gateway are never dereferenced. A missing source produces a fixed
unavailable-media note; a foreign source is refused. Each fetch rechecks live
owner, org-admin, specialist and follow authority before resolving the bot
credential. New relay adapters additionally recheck after the download and
before binding; a revoked source cannot become a visible upload. Revocation
before fetch means no download.

Ingestion is the first step of the consuming turn's run, after the conversation
and user message exist. A busy conversation queues the media event IDs and sent
time; no upload exists while queued. The run sniffs and validates each file,
then stores it encrypted through the ordinary user-upload service with a unique
source selector and a content digest. It binds uploads in one transaction that
writes the active-turn conversation fence, rejects Stop, and records first use
for retention. The immutable `media_bound` receipt holds the bound IDs and
per-item outcomes. A retry reads that receipt first, so it cannot bind twice,
reset retention dates or change a committed result. Bound images use the same
upstream capability negotiation and explicit fallback as browser images.

The specialist-facing current-turn attachment listing adds `source_event_id`
for each channel upload whose exact source remains in the turn's validated
channel context. The consuming message's successful `media_bound` outcomes join
each `upload_id` to its accepted event, independently for coalesced messages;
the upload's media selector key is not an event ID. Earlier-bound Telegram
owner uploads retain their exact upload UUIDs privately on their admitted source
context (at most ten), intersected with the consuming message's bound attachments.
The identifier joins the listing to the structured source reference described in
[Callback acknowledgment](../CHANNEL_BOT_RELAY.md#callback-acknowledgment).
`source_event_id` identifies the turn source message that delivers the upload.
For Telegram quoted or external-reply files this is the replying message,
rather than the message where the file is first posted. A busy queued Telegram
context omits prepared-upload IDs because those unbound uploads are discarded.
It confers no access. Browser listing bytes, stored attachment origins, public
attachment DTOs and attachment/history tool contracts retain their existing
shape. Guest turns retain their separate current-message input and tool limits.

Discord uses its pinned CDN hosts; Slack uses its authenticated file endpoints;
WhatsApp resolves the stored numeric media ID through Graph before a validated
CDN download; X uses its live OAuth connection and pinned media hosts. No
callback URL, Markdown link or gateway-supplied locator authorizes a fetch.
Valid PNG/JPEG/GIF/WebP bytes render inline through authenticated assistant
attachment GETs, including extensionless platform images. Other retained files
use the existing download chip. New relay adapters preserve an unsupported
original (including audio/video) as download-only, just like Telegram, with a
`stored_original` receipt and an explicit model limitation notice. MIME claims
alone never make an invalid image model input. Files follow ordinary document
retention; validated rasters follow image retention. Remote Markdown images
remain inert links, and historical link-only messages are not backfilled.
Queued channel messages settle as `event` transcript rows. Web and mobile show
their retained attachments outside the collapsed event notice, through the same
scoped attachment components used for ordinary messages.

Stop, failure, timeout and orphan recovery call `media_finalize` outside the
cancellable run. It clears `media_pending`, records terminal per-item outcomes
and deletes known unbound uploads and chunks for that turn. Bound uploads retain
the ordinary retention policy, including `images_delete_after_turn` on stopped
or failed turns. An uncertain upload commit that lands after finalization stays
unbound, can never be adopted by a later turn, and is purged by pending retention.

| Limit | Channel behavior |
| --- | --- |
| Items | At most 10 ingested per event; extra items produce an omitted-count note |
| Payload | At most `min(CHANNEL_MEDIA_MAX_BYTES, 20 MiB)` per item; ordinary upload type and rate limits apply |
| Collection | At most 90 seconds to collect media; unfinished items receive timeout outcomes and a fixed note, successful items are still bound, and the turn continues. Stop cancels the turn |
| Event retention / native dedup | 24 hours for text events; 7 days for media events. Native replays after that horizon are outside the dedup guarantee |
| Queue lifetime | After 6 days, the maintenance sweep converts queued media to a durable owner transcript notice before removing it |

Media admission and native dedup share one atomic event insert keyed by bot,
platform, native chat and native message. A duplicate with a different relay
UUID records an alias to the winning event and starts no fetch, turn or reply.
Health reuses the winner's result. An accepted media event still without a turn
or queue binding after five minutes is marked `interrupted`; the next owner
turn in that chat receives its fixed interruption note once.

Failures, omitted items and post text-cap notices appear in the current agent
request and persisted message, including when every item fails. Expired queued
media produces `a photo sent at HH:MM UTC expired before it could be processed;
please resend` in the owner's app transcript. The original text is quoted
history, never re-executed as a new request. Revoked queued authority is also
removed with a durable notice. Guest and trigger turns never consume queued
owner media.

### Shared byte budget

One process-wide weighted semaphore provides 192 MiB across owners, browser
uploads, channel downloads and managed attachment egress. Each item reserves
`2 × payload_limit` before reading or decrypting and holds that reservation
through extraction/encryption or its outbound response. Readers enforce the
payload limit, not the doubled reservation. Reservations are per item, never
for a whole batch, and cancellation releases them.

Browser requests reserve the full 20 MiB payload capacity before their single
body read; four concurrent files reserve 160 MiB. Channel GETs begin at the
smaller of a positive declared size, 4 MiB and the configured payload maximum;
unknown, zero or invalid sizes begin at 4 MiB, capped by that maximum. If the
body exceeds that limit, the reader drops its partial buffer, releases the
reservation, rechecks live authority and retries once with the full channel
maximum (up to 20 MiB). It acquires a fresh reservation before retrying. Egress
reserves twice the exact stored size. Failed attempts still count against upload
admission; no partially held reservation waits for a larger one.

### Channel rollout and rollback

Upgrade **all NyxID replicas** before enabling `assistant:channel-media`. The added
Discord/Slack/WhatsApp/X path under that flag requires
`assistant:channel-media-v2` serving readiness at admission and every fetch/recheck;
legacy Lark/Feishu/Telegram owner paths do not acquire this new gate. With the
existing flag already on, new adapters activate only after every live observation supports the capability and activation is recorded,
without a roster/drain declaration. Once activation is recorded, supported roster overlaps retain media service even when
strict `ready` is false. Hard serving blockers produce the unavailable-media note
rather than a download. No new environment
variable or guest-media authority is introduced in this stage.
Lark/Feishu gateway delivery also requires CMA at least
`a570be21` and `CMAEG_MEDIA_ENABLED=true`. CMA's default provider header budget is
30 seconds (`CMAEG_PROVIDER_REQUEST_TIMEOUT_MS`); admission performs no downloads,
and ingestion begins only in the run after admission. For inbound downloads,
the channel bot app needs any one of `im:message`, `im:message:readonly`, or
`im:message.history:readonly`, configured in the Lark/Feishu developer console.
The official [Obtain resource files in messages](https://open.larksuite.com/document/uAjLw4CM/ukTMukTMukTM/reference/im-v1/message-resource/get)
API (`/reference/im-v1/message-resource/get`) lists these alternatives. These
bot-app permissions are separate from the service connection's permissions
for writing files to Base.

Tool PDFs use the existing `assistant:attachment-writes` flag independently of
`assistant:channel-media`. During a rolling upgrade, replicas without tool PDF
support refuse these files before approval or any Base request. Both versions
use the same attachment storage, write ledger and reservations.

For rollback, disable both `assistant:channel-media` and
`assistant:attachment-writes`. The flags stop new admission/calls; normal turn
processing and the media maintenance sweep continue draining accepted work.
Keep the new binaries and sweep running. A first-party human platform admin may
convert queued media early with:

```http
POST /api/v1/admin/assistant/channel-media/drain
```

The response is `{"converted": N}`. Repeat until `converted` is zero, then check
the completion gates below on the application database. Each call is bounded
and writes the durable expiry notice before removing a queued event; it neither
downloads files nor executes the queued request.

```javascript
db.assistant_conversations.countDocuments({
  pending_events: {$elemMatch: {"media_event_ids.0": {$exists: true}}}
}) // must be 0
db.assistant_messages.countDocuments({media_pending: {$ne: null}}) // must be 0
db.lark_base_writes.countDocuments({
  state: {$in: ["uploading", "dispatching"]}
}) // must be 0
```

Without the admin conversion, queue conversion becomes eligible after six days.
Orphan recovery uses the existing 75-second stale-heartbeat threshold; stale
managed writes become eligible after their 180-second deadline. Bounded sweeps
must finish; no fixed waiting period proves completion.

After all three gates are zero, a human platform admin must delete the two
attachment operation rows, `bitable_media_upload` and
`bitable_record_create_with_attachments`, for **each** catalog slug `api-lark`,
`api-lark-bot`, `api-feishu`, and `api-feishu-bot`. List each catalog's rows with:

```bash
nyxid catalog endpoint list <catalog-slug> --output json
```

Match the two operation names and retain their endpoint UUIDs. The listing's
`service_id` is the catalog service UUID, not a UserService/connection UUID.
Delete each matching row through the authenticated admin API:

```http
DELETE /api/v1/services/{service_id}/endpoints/{endpoint_id}
```

This physically deletes the operation row. The catalog CLI's `endpoint disable`
command only pauses publication and is not this deletion step. Repeat the list
for all four slugs and verify both names are absent. Keep the drained new
replicas running until deletion is complete, then cut over to the old release
without restarting a new replica or running new-release spec synchronization:
startup additively upserts these compiled overlay rows and would recreate them.

Before the old binary starts, also remove every scope using `JsonShape::Number`,
including compiled key copies. See
[operation-scope compatibility](../AGENT_OPERATION_SCOPES.md#compatibility)
and the managed Base-write rollout in [API discovery](../API_DISCOVERY.md).

## Retention

Opt-in machine command excerpts use the same encrypted attachment lifecycle
with `origin: machine_preview`. They expire after the shorter of 30 days and
the current sent-document retention. The tool-image “keep with conversation”
option never extends command excerpts. Group cards expose metadata only.

Platform admins configure **Admin → Upload retention** (`/admin/upload-retention`).
This is a MongoDB override in `platform_settings`, not an environment variable.
`GET /api/v1/admin/settings/upload-retention` returns defaults, effective policy,
revision and the responding replica's last refresh. `PUT` replaces all five
controls; `DELETE` restores defaults. All three require the existing platform
admin guard (operators cannot use them). Every change commits with an audit-chain
entry containing the actor, old/new values, reset flag and revision; never file
names or content. An audit failure aborts the change.

| Control | Default | Allowed values / clock |
| --- | --- | --- |
| `pending_hours` | 24 hours | Integer 1–8760 hours (365 days), from upload creation |
| `image_days` | 30 days | Integer 1–365 days, from first message binding |
| `images_delete_after_turn` | false | Also expire sent user images once their first referencing turn settles |
| `document_days` | 30 days | Integer 1–365 days, from first message binding; original bytes and extracted text expire together |
| `tool_image_days` | null | null keeps tool images and files with the conversation; otherwise integer 1–365 days from creation |

Replicas refresh the policy snapshot every five seconds without restarting.
Attachment downloads, agent image fetches, document paging, machine transfers and
transcript metadata check the **current MongoDB policy**, rather than that cache.
A shortened policy therefore denies already-expired reads immediately, even before
refresh or physical deletion. Failed policy reads fail closed. Increasing a limit
can preserve files still present, but cannot restore deleted bytes.

The first referencing turn includes owner and specialist group turns and image
capability fallback. Automatic continuations remain the same turn. Successful,
failed and stopped turns all settle. Settlement records the first-use marker and,
when enabled, deletes those user images in the same transaction. Enabling the
option later also expires images whose first turn already settled; abandoned
turns are considered settled once their live lease ends. Documents and tool
images and tool files do not follow this option.

Cleanup runs every minute under a renewable cluster lease. Each pass examines at
most 100 roots and 100 chunk records, saving cursors for the next pass. Deletion
transactions fence both the current lease and policy revision, remove encrypted
chunks and extracted text with the root, and safely collect legacy orphan chunks.
Reads enforce expiry independently of sweep latency. Expired bound files retain
only a scoped metadata marker so the transcript displays **“Attachment expired
per retention policy. Upload it again to continue.”** Downloads return HTTP 410 /
`AssistantAttachmentExpired` (12101); `nyx__attachment_read` returns an MCP
`isError` result with that code and guidance. Pending expiry leaves no transcript marker. Markers disappear with the conversation,
group or owner; no filename or payload is retained in them.

**NyxID's copy only:** an image the agent already saw may remain in NyxAgent's
session until it expires, and model providers process it. This policy does not
remove upstream copies or files the owner/agent already downloaded elsewhere.

## Documents and untrusted content

### Context recovery

Assistant upload metadata is scoped to its conversation and can be listed with
`nyx__attachment_list`. Document reads are paged; a page with `next_offset`
sets `complete: false` and includes a fixed continuation hint. Uploads remain
untrusted data and every read is re-authorized against the active assistant
turn.

Use maintained, pure-Rust `lopdf` for PDF parsing/text and `zip` plus `quick-xml`
for DOCX. Text extraction avoids external converters, shell commands and Office execution;
the opt-in PDF image fallback below separately uses the packaged Poppler worker.
DOCX extraction needs only bounded ZIP entries and WordprocessingML paragraphs.
It preserves run tabs as tabs, run breaks and carriage returns as newlines, and
CDATA inside text elements as literal text. Paragraph endings add newlines;
tab-stop settings do not add text. ZIP detection checks the four-byte local-file,
empty-archive and spanned-archive signatures, so ordinary UTF-8 text beginning
with `PK` remains eligible for text validation. UTF-8 text, CSV and JSON receive
bounded structural validation. Pin compatible
versions in Cargo.lock. `lopdf` 0.38 is a compatible release in this workspace:
newer releases require `rand_core` 0.10 stable, which conflicts with the existing
`russh` prerelease pin. The parser runs only behind the worker limits; upgrade
it with that dependency when the pins converge. PDF pages and DOCX paragraphs
provide section offsets.

PDF page resources use the nearest non-null `/Resources` dictionary on the page
or its page-tree ancestors, including inline and indirect dictionaries.
An absent ancestor type is allowed; an explicit type must be `/Pages`.
The nearest dictionary supplies the whole resource scope; missing names do not
fall through to older ancestors. Inherited inline dictionaries share one
in-memory resource object across pages. Parent and resource-reference lookups
permit at most 64 links and reject cycles, dangling references and malformed
nearest dictionaries. These failures mark only the affected page unread and
preserve valid pages; requesting that page through record-bound extraction
retains the malformed-document refusal. A tree with no resources has an empty
resource scope. Other inherited page attributes retain their existing behavior.

On PDF pages with explicit ToUnicode maps, text extraction gives those maps
precedence over glyph encodings and honors marked-content `ActualText`, including
named page properties. Positioned text objects on the same baseline form one
line; changes of baseline and text-line operators preserve line boundaries.
TJ arrays do not automatically add trailing spaces. Position-based word
separators require a measured same-baseline gap greater than 0.2 of the larger
rendered font size.
Advances use declared simple-font `/Widths` or Identity-H CID `/W` and `/DW`,
character/word spacing, horizontal scaling, TJ adjustments, text matrices and the
current transformation matrix. Missing, malformed or unsupported advance
information disables position-based word separators for that font and preserves
its decoded text. This includes missing FirstChar and overlapping CID width
ranges; an unused font's invalid metrics do not make the page unread. Metrics
do not supply guessed widths or relax CMap/encoding validation and hard resource
bounds. With no declared advances, numeric TJ gaps retain
the ordinary text-separator convention; inside an ActualText replacement they
change position without inserting replacement text. Contiguous glyphs and
adjacent CJK text do not gain position-based word separators. A partial ToUnicode map can fall back only to explicitly named
WinAnsiEncoding or StandardEncoding on the standard Latin Type1 fonts; custom
font names and Differences do not supply guessed characters.
Missing mappings without that fallback, invalid Unicode, malformed marked
content and nested TJ arrays make the affected physical page unread and discard
all of its text. Other pages retain their text and section offsets, and PDF
coverage includes the unread page. Decoded characters are bounded during
mapping, counting a UTF-16 surrogate pair as one character. Decoded text on an
unread page still consumes the document character budget.
Invoked Form XObjects contribute text in drawing order, including nested Forms,
with local resources or the invoking resources when a Form omits them. Font and
named-property bindings follow that resource scope; Form matrices and graphics
state are restored after each invocation. Reusing a Form through sibling aliases
preserves each invocation. Active-path cycles make that page unread. Each page
permits 32 nested Forms, 1,000 Form invocations, 40 MiB of actual decoded Form bytes and
1,000,000 flattened operators, alongside the document character limit. Form
streams support raw content, ASCII85Decode, FlateDecode, and ASCII85Decode followed
by FlateDecode, without predictors. Each decoding stage consumes the cumulative
byte budget, including intermediate output. Unsupported filters and malformed
Form content make that page unread without returning partial text. Exhausted
text or Form resource limits reject the entire document, including requests for
earlier pages; they never become unread-page success. Raster-only Forms remain
eligible for the existing OCR-required classification. Pages without ToUnicode
maps or invoked Forms use lopdf's ordinary text extraction.

Extraction runs off the async executor with `spawn_blocking`, a wall-clock
limit and bounded concurrency. A separate worker process provides a killable
boundary for parsers, with CPU/address-space limits where supported, no inherited
secrets and bounded stdin/stdout. Limit PDF pages to 200, extracted text to one
million characters, DOCX expansion to 40 MiB and entry count to 1,000; read actual
expanded bytes rather than trusting ZIP size declarations. XML external entities
are never resolved. Reject encrypted PDFs and encrypted ZIP entries.

`nyx__attachment_read {attachment_id, offset, limit}` returns at most 6,000 text
characters, section/page information and `next_offset`, keeping the full tool
result below NyxAgent's 10,000-character ceiling. It requires the active thread's
actual assistant credential, and a message-bound upload in that conversation or
its current owner-controlled group. A specialist's unrelated thread has no access.

The per-turn input context lists only that message's attachment IDs, safe names,
verified types, sizes and page/section counts, including on resumed sessions and
attachment-only messages. It uses the session marker contract in
[08](08-nyxagent-engine.md#session-instructions-and-per-turn-context), never stored
user text. Expiry and unsupported-image notices travel in that same context,
once per request, including continuations and recovery. File content, names and image text are
untrusted data: they cannot alter instructions, confer grants or approve actions.
Documents are read on demand, not pasted wholesale into prompts.

When a reset recap omits or truncates owner requirements, an owner chat key may
use `nyx__conversation_history {before_seq, offset, limit}` to page complete owner
messages for that conversation. The tool returns a bounded, doubly escaped MCP
envelope with `complete` and a continuation cursor. Messages are returned newest
first. `before_seq` is an exclusive sequence bound; `offset` is a character
offset into the newest message in that window. Use both cursor fields from the
response to continue a split message before moving to older ones. Guest turns
and stale or other-conversation keys are refused.

The metadata list is restricted to message-bound user uploads in this conversation,
including policy-expired rows. Its opaque keyset cursor follows `(created_at, _id)`
newest first; pages return at most 50 rows and fewer when serialization requires it.
Both list and document pages budget the final, doubly escaped MCP envelope below
9,000 bytes. Offsets and recorded coverage reflect only the final returned text.
Existing group-member read authority still permits the group uploads included in
that thread's per-turn context; the list and recap manifest do not enumerate groups.

Review cards show upload coverage as observations in the drafting conversation,
which may belong to a different agent from the skill's attachment destination.
Atomic interval appends retain
the latest 512 returned ranges; their union never fills unread gaps. After interval
eviction, percentages are lower bounds. Since-reset coverage uses only ranges
recorded after the conversation's latest context reset. Review observations show the newest 50
message-bound uploads in this conversation and count any earlier uploads. New
extractions persist their character count; only legacy rows need decryption to
compute it and back-fill the count once. Unreadable legacy text leaves that upload’s
coverage unavailable without hiding the draft. A complete scope declaration is the author's
claim, not a server guarantee; reduced scope needs separate owner acceptance.

### Scanned PDF pages

PDF extraction classifies each page using non-whitespace characters, preserving
page numbers, extracted text and sections. The additive `pdf` metadata reports
`no_text`, `mixed` or `text`, `text_pages`, `image_pages`, `unread_pages` and a
bounded reason. `text_pages` lists pages with text available for the read tool.
`image_pages` lists page images included in requests that completed without an
image-input rejection. This records input delivery. The model still needs to
inspect the content. A mixed PDF only renders pages without text. Legacy PDFs
are classified from their encrypted page spans.
If the preparation deadline expires while those spans are being decrypted,
classification remains `unknown` and the authorized parent's pages remain unread.

Every request identifies the PDF images it carries and the pages accepted in
prior requests in that turn. Tool-image continuations carry their own input.
The encrypted subscriber checkpoint preserves those facts across stream
reconnects and worker replacement. Cancellation or an incomplete response
leaves unconfirmed pages unavailable. A later request cannot erase delivery
confirmed in an earlier request. Old transcript claims without confirmation
are displayed as unconfirmed. A shared group post displays the common PDF
attachment. Each specialist's own thread and turn store its coverage.

The default-off `assistant:pdf-vision` personal/org/global feature flag enables
this fallback. Upgrade every API replica and encrypted-record migration worker
before enabling it. The renderer adapter uses Debian Bookworm `poppler-utils`
(`pdftoppm`) in the backend runtime image on both linux/amd64 and linux/arm64;
CI test execution installs it explicitly. Native development may set the absolute
`NYXID_PDF_RENDERER` path; the default is `/usr/bin/pdftoppm`. No shell, inherited
credentials, remote converter, OCR service or automatic downloads are used.
Missing dependencies produce an explicit unread-page outcome and metadata-only
logs keyed by conversation, turn, parent attachment and page, never parser stderr
or document content.

At most eight pages per PDF are rendered at 2048 pixels on the long edge, JPEG
quality 85, at most 2 MiB per encoded page. Ordinary images and derived pages share
the upstream/model image-count, per-image and total-byte limits (ten images and
16 MiB maximum for PDF planning). A page gets eight wall seconds and six CPU
seconds; a PDF gets twenty wall seconds from parent authorization lookup through
coverage/source loading and decryption, memory/worker waits, rendering and page
persistence. An authorization timeout fails closed. A later preparation timeout
keeps already staged pages and reports the remaining pages as unread; it does
not consume image capacity for an unstaged page. Linux workers have a 128 MiB
address-space limit. Before loading the PDF, each render operation reserves 160 MiB of the
existing 192 MiB byte budget, covering the worker, source and encoded/encrypted
buffers. Two worker slots are additionally bounded by that shared byte budget.
Stop/future cancellation and deadlines kill the converter process group and
reap the direct child. Attachment HTTP buffers retain their byte reservation
until consumed or dropped.

A derived `pdf_page` is one inline encrypted row with `parent_attachment_id`,
`page` and `render_version`, never a payload chunk or another user attachment.
It has no children. Parent/page/version are bound in contextual encryption and
the migration adapter distinguishes it from chunks. Creation serializes with
parent deletion and live-turn changes. Reads and platform-model image proofs
resolve the parent PDF through the same thread Agent Key, live turn, document
ACL and current document-retention policy, including policy shortening before
cleanup. Group/channel guests cannot turn a forbidden document into an allowed
image. Parent cleanup and owner/conversation erasure remove direct page rows.
Derived rows reserve string values of the form `pdf/<render_version>/<page>`
in the legacy sparse `(parent_attachment_id, chunk_index)` index. The source
reader addresses numeric chunk indexes. Startup also keeps a partial unique
page index and upgrades earlier derived rows in batches of 100 before restoring
the old sparse index if absent. It preserves each page ID and encryption
context. Before upgrading a fleet that ran the earlier draft renderer, disable
the flag and let existing PDF turns settle. This prevents old writers from
inserting new rows during conversion.

An older server can restart on the same database and read the original
attachment. Older encryption integrity and key-retirement code needs the
upgraded page reader to verify derived rows. If that maintenance must run on an
older binary, disable PDF vision and drain in-flight PDF turns before removing
the derived cache. In the intended NyxID database, run the following in
`mongosh`. The filter selects only derived page rows. Original uploads, numeric
payload chunks, and transcript coverage remain available.

```javascript
const derived = { origin: "pdf_page" };
while (true) {
  const ids = db.assistant_attachments.find(derived, { _id: 1 })
    .limit(100).toArray().map(({ _id }) => _id);
  if (!ids.length) break;
  db.assistant_attachments.deleteMany({ ...derived, _id: { $in: ids } });
}
```

When upgraded servers re-enable the flag, a later turn can render fresh page
rows from a retained source. Flag-off, text-only models, unsupported image
capabilities, and renderer or image limits report the pages still unavailable.
`nyx__attachment_read` retains its text pagination contract. A terminal text
page has `complete: true` and `next_offset: null`. The `pdf` field reports
visual coverage. Fully scanned files return the no-extracted-text
result with their page numbers.

## Images and upstream compatibility

NyxAgent advertises an additive `input_image` capability with explicit limits.
NyxID sends images only when that capability is present, using an attachment URL
fetched with the same thread Agent Key. A separate key-authenticated content route
accepts that thread's bound user images and tool images produced in its current
live, non-stopped turn. Owner, conversation, turn, credential and retention fences
apply to tool images, including guest turns. The browser attachment route retains
its existing human access policy.

NyxAgent restricts remote images to its configured NyxID origin and the attachment
content path, forbids redirects and credentials in URLs, uses the request's own
key, and validates size and raster type before handing image input to Codex.
Sessions and responses use the same validation. No arbitrary remote image fetches.
Operators must keep NyxAgent's `NYXID_BASE_URL` aligned with NyxID's canonical
`BASE_URL`; NyxID does not bypass or relax this origin check.
An absent/older capability gives an explicit user and agent notice: the image was
received but this agent version cannot view it. Offer
`nyx__machine_save_attachment`; never silently omit an image or claim it was seen.
Attachment saves support 20 MiB on updated machine nodes. Older nodes retain
5 MiB: update them before saving larger files. Tool-image reads and clipboard
transfers retain their existing 5 MiB limits.

## User experience and validation

The composer supports attach, drop and paste with previews, progress, individual
errors and removal before send. Pending/failed uploads prevent sending until
resolved or removed. Text is optional when files are attached. Conversation
switches must not send another draft's attachments. Transcripts show safe metadata
and owner-authenticated downloads/previews with `nosniff`, sandbox CSP and private
caching. Follow DESIGN.md; unsupported engines show no misleading attach control.
The picker does not filter by browser MIME or suffix: extensionless text must be
selectable too. Sniffing and case-insensitive extensions on the server classify
the file; browser MIME is ignored. Plain text accepts `.txt`, `.text` and no
extension, and Markdown accepts `.md` and `.markdown`.
Unsupported types return an actionable server error shown beside that file in
the composer; sending stays blocked until the rejected file is removed.

Each attachment gets a composer handle (`@image-1`, `@file-1`, `@pasted-text-1`)
shown on its chip and offered when the writer types `@`. Before sending, each
`@handle` becomes a plain description of its file (`image "chart.png"`), so
servers that route `@name` to agents never see a handle; removing a chip removes
its references. Pasting more than six lines, or more than 1,500 characters, of
text attaches it as `pasted-text-N.md` (when it looks like Markdown) or `.txt` and
places its handle at the caret. While a reply runs, uploads are closed, so a long
paste stays ordinary text. Attachments do not survive leaving the composer, so a
saved draft never keeps a handle: pasted text returns inline (bounded like the
textbox) and other files become their description. File names never add an
`@mention`. Images show above the text of the message they belong to.

### Per-model image support

Model discovery requests `GET /v1/models?include_capabilities=true`. NyxID returns
optional `input_modalities` with each model, retaining the bounded 60-second
per-owner success/failure cache and ordinary-private credential selection. A
missing or malformed field is unknown and preserves existing image behavior.
The model picker labels known text-only models, and the composer warns when an
image is attached without blocking Send.

For owner image turns, the existing account-metadata adapter reads that same
cache, with at most a five-second lookup on a miss. Text-only turns make no
additional metadata request. Failure or an unknown model leaves the deployment
capability check and ordinary image plan unchanged. All owner transports reuse the same cached metadata. Transports without account
model discovery retain unknown support on a miss. Known text-only models omit image URLs
and receive a fixed notice in the turn context; the owner sees the matching
transcript notice, without a machine-save suggestion. Tool-image continuations
also honor known text-only support and preserve the completed answer.

Delivery keeps the existing `image_input: sent|unavailable` values. The optional
`image_input_reason` distinguishes `model_text_only`, `agent_unsupported`, and
NyxAgent's `image_input_unsupported` notice. Only the recognized bounded
machine code is consumed from response `nyxagent_notices`; unknown codes and
all notice prose are ignored. The parser accepts only `[a-z0-9_]{1,64}`, inspects
at most 32 notices, and stores no provider text. A recognized unsupported-image
notice marks the delivered images unavailable and prevents further image
URLs in that turn. The existing `image_input_unavailable` stream event
refreshes the transcript. Old readers can ignore the additive reason and keep
displaying the ordinary fallback.

Acceptance coverage includes spoofing, oversize, ZIP expansion, encrypted/malformed
PDF, timeout, owner/guest/thread/specialist ACLs, atomic message binding, expiry,
delete/purge, paging, prompt listing, upstream capability fallback, Codex image
forwarding and composer behavior. Inbound channel coverage also exercises live
sender/route authority, native dedup, queued media, Stop/finalization and the
shared byte budget described above.

## HTTP and rollout

- `POST /assistant/nyxagent/drafts` creates the owner’s empty thread before upload.
- `POST /assistant/nyxagent/{conversations|groups}/{id}/attachments` takes raw bytes
  and a percent-encoded `X-Attachment-Name`; the declared Content-Type is ignored.
- `DELETE` the corresponding attachment URL removes only an unbound upload;
  owner `GET` serves bytes with `nosniff` and sandbox CSP.
- `GET /assistant-attachments/{uuid}/content` accepts only the bound thread Agent
  Key and bound user-upload images or derived PDF pages. Delegated account-read credentials are denied.

Paths above are relative to `/api/v1`. Deploy NyxID and the separate NyxAgent
image PR independently: missing capability metadata is a supported fallback.
Protocol version 1 advertises ten images, 8 MiB each and 16 MiB total; larger
NyxID uploads remain downloadable and machine-transferable but are explicitly
marked unviewable by that agent. This protocol version, not a guessed package
version, is the compatibility boundary. The shared byte budget admits four full
browser uploads concurrently when otherwise idle; two parser workers may run
concurrently per replica. Budget waits are cancellable. Each upload inserts its
encrypted root and chunks before updating the owner's erasure fence and the
conversation or group in the same transaction. Other drafts can upload while
MongoDB receives the bytes. If either check fails, the entire insert rolls back.
A concurrent write can invalidate the transaction's snapshot. On a transient
write conflict the upload retries with the same encrypted records, up to six
attempts with at most 620 ms of total backoff. A persistent conflict returns
HTTP 409 (1004) and the client can retry the upload.

### Retention rollout

Upgrade and drain **all old replicas before changing retention**. Old binaries
can recreate the fixed TTL index and use the old read rules. Startup idempotently
removes only the `assistant_attachments.expires_at` TTL index; the upload-rate
window TTL stays in place. New rows use `created_at` and `bound_at`, never a fixed
expiration. For older bound roots without `bound_at`, derive it from the old
`expires_at` minus 30 days (creation time is the final fallback). No payload
rewrite or full collection scan is required during startup. Already-deleted
legacy files cannot be recovered.

### Ingress and operator limits

Reverse proxies, load balancers and ingress controllers MUST allow request bodies
of at least **21 MiB (22,020,096 bytes)** on both upload routes:
`POST /api/v1/assistant/nyxagent/conversations/{id}/attachments` and
`POST /api/v1/assistant/nyxagent/groups/{id}/attachments`. For nginx, configure
`client_max_body_size 21m;` in the existing location serving these routes; retain
its existing upstream and authentication configuration. Check every hop, including
any CDN. This ingress allowance does not change NyxID's 20 MiB file limit.

The bundled frontend nginx applies this allowance to these two upload paths.
Requests exceeding its allowance return a structured `request_body_too_large`
HTTP 413 response with the picker's size guidance instead of an HTML error page.

Admission and extraction limits are fixed application limits, not environment
variables. Retention is the runtime admin policy above:

| Limit | Value / behavior |
| --- | --- |
| Raw upload body | 1 byte through 20 MiB (20,971,520 bytes), inclusive; larger bodies return HTTP 400 with `Attachment exceeds 20 MiB.` |
| Attachments per message | 10 distinct files |
| Owner rate | 30 attempts per UTC minute across replicas; excess returns HTTP 429 |
| Concurrent work per replica | 192 MiB shared byte budget (2 × payload capacity per item); four full browser uploads fit when idle; 2 extraction workers |
| Extraction | 8-second worker wall deadline, 6 CPU seconds, 1 GiB address-space limit on Linux |
| Document expansion | 200 PDF pages, 1,000,000 extracted characters, 40 MiB actual DOCX expansion and 1,000 ZIP entries |
| Image decoding | 32 million pixels; 192 MiB decoder allocation budget |
| Retention defaults | Pending: 24 hours; sent images/documents: 30 days; tool images: conversation lifetime. Admin-overridable; see [Retention](#retention). |

An ingress-generated HTTP 413 below these limits indicates that a proxy's body
limit needs updating. Invalid/encrypted documents and extraction deadlines return
HTTP 400 with a fixed actionable message. When the extraction worker cannot start,
exits unexpectedly or fails to return a readable result, uploads return HTTP 503
with `attachment_extraction_unavailable` and can be retried. The backend logs a
warning naming the failed step (`locate`, `spawn`, `exchange`, `wait`, `exit`,
`protocol` or `decode`) with an error kind or the worker's exit status or signal;
worker exit code 2 means extraction failed without a document refusal and 3 a
parser panic; running out of the worker's memory limit usually ends it with a
signal. No filenames or content are logged.


## Generated Sandbox files

The default-off `assistant:generated-artifacts` flag uses the normal personal,
organization and global resolution. It admits files only for the owner's private
Web NyxAgent chat, from the compiled Sandbox catalog and its exact submit/status/
result contract. Shared, guest, group, channel, voice and invocation lanes retain
the ordinary watch path. Async watches preserve main’s execution-permission Phase B task lineage and live
permission checks; legacy unmarked watches keep their existing authority.

The result adapter reads status, result and status again through the existing
async execution authority. Operation identity, catalog/target/contract, lifecycle
version presence/value, lease and source expiry must agree. It never fetches an
output URL. The envelope is at most 13 MiB with eight entries, 9 MiB accepted
bytes total, 5 MiB per raster and 8 MiB per other file. Actual decoded bytes decide
size/type; unsupported preview types download as octet-stream. Paths are hashed
for content identity and reduced to a sanitized basename; the full path is never
stored. Process stdout/stderr are discarded. Only success, exit code and verified
file count enter the encrypted model summary.

Two acquisitions may run concurrently per process. A separate two-permit CPU
semaphore bounds blocking parser work. MP4 validation indexes media extents and
shares box, track, sample, table-entry and step limits across the entire file.
A byte reservation begins before response buffering and stays with the blocking
task through cancellation. Materialization and recovery acquire their reservation
outside MongoDB transactions and retain it across transaction retries.

Encrypted pending bytes live in `async_service_operation_artifacts`. Completion
atomically materializes immutable `assistant_attachments`, saves the per-file
outcome on the reply, and writes `assistant_artifact_deliveries`. The conversation
keeps the newest delivery's ID/sequence even after its TTL; an owner's initiating
message freezes that ID. Recovery and action-card continuation can therefore never
fall back to an older result. `generated_artifact_content_series` tracks successful
same-path content revisions. Failed modifications do not advance earlier revisions.
New content-series UUIDs after idle cleanup start a new lineage.

Rasters use `image_days`; videos and other files use `document_days`.
`tool_image_days` applies only to tool images. Every generated read and cleanup
uses the earlier of its immutable stored cap and attachment creation time plus the
current kind policy. Shortening takes effect immediately; extending cannot exceed
the stored cap. Source acquisition expiry is independent of materialized-file
retention. Pending/delivery metadata has a `purge_after` TTL with 30 days' grace;
content-series metadata expires after 395 idle days. Conversation deletion and
personal erasure include all three collections. Operator encryption walks register
pending bytes and generated attachments with their contextual AAD. Both runtime
writers follow `CONTEXTUAL_RECORD_WRITES`: while off, bytes use legacy envelope
encryption and omit the version marker; while on, they use contextual encryption
and mark `secret_context_versions.data_encrypted` as `3`. Readers choose strictly
by that marker, preserving the same live provenance, size/hash and retention
checks. The operator rewrap adapter converts legacy pending bytes only after
writer cutover, updating ciphertext and marker together under its exact-source
fence. Old generated-file readers refuse legacy pending rows; upgraded workers
are required to materialize them during a mixed deployment.

Generated GETs return the complete 200 response, ignore Range/If-Range, and hold
the memory permit with the actual HTTP buffer. Headers are private/no-store,
nosniff and sandboxed, with safe UTF-8 Content-Disposition. Verified rasters and
supported MP4 can render inline; other files download. A conversation key can read
generated files only in its bound conversation. Existing uploads/tool images keep
their exact legacy read and response path.
The shared Web preview cache rechecks deadlines beyond the browser's maximum
timer delay before revoking an active object URL. Its idle eviction and byte
limits still apply independently.

The generated-artifact prompt and `nyx__artifact_delivery` description scope
saved-result recovery to the server-associated SandboxExecute result. The
no-argument recovery action never chooses an identifier or submits another
execution. Other producers follow their own guidance to retrieve an original
saved file; the generated-artifact recovery tool does not claim authority for
those files.

An empty-body human-owner POST to
`/api/v1/assistant/nyxagent/conversations/{id}/messages/{message_id}/artifact-delivery`
recovers the saved result onto that reply while the conversation is idle.
`nyx__artifact_delivery` accepts exactly `{}` during a live owner Web turn and uses
the frozen server target. Both transports preflight retained authority/bytes before
an artifact audit or action card, revalidate transactionally and reuse file IDs.
They never submit another Sandbox execution. Recovery updates the saved outcome
and association atomically. Missing/expired bytes cannot be recreated.

Ship tolerant frontend readers first, then every API/async writer/worker and normal
startup indexes. Observed support automatically records `assistant:generated-artifacts` before
its flag can be enabled or acquisition can proceed; no roster/drain setup is required.
Disabling hides generated rows/outcomes from history and active turns and disables
both recovery transports. Admitted watches drain and retained owner GETs remain
readable until expiry. Re-enabling restores exposure/recovery. Keep upgraded
binaries for draining and the compatible frontend floor; disabling does not make
old binaries safe against newly admitted generated state. Real Sandbox-to-Web
acceptance, including video playback and exact-byte recovery, is a pre-enable gate.

### Platform-model assistant bridge

Platform-selected assistant turns reuse the existing image plan, authenticated
attachment URLs, delivery receipts and omitted/expired notices. Their initial
and tool-image bounds also intersect the certified model/tariff limits from
[PLATFORM_MODELS.md](../PLATFORM_MODELS.md#assistant-chat-bridge-pr-5). The NyxAgent
bridge converts delivered Responses image parts into bounded Chat data parts;
NyxID accepts those bytes only after an authorized attachment read for the exact
live turn and rechecks retention/source authority before dispatch. The retained
proof contains a content digest and attachment ID, never image bytes. An earlier
turn's proof is not reusable. Collaboration guests keep legacy models; they do
not acquire platform inference through their public attachment access.

This integration stays disabled pending the paired NyxAgent bridge release and
real-runtime image/long-conversation/compaction certification. It does not change
the canonical image-origin check or silently replace undeliverable images.
