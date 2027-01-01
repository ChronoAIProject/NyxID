# Server-encrypted field inventory and migration contract

This inventory mirrors the collection, field and adapter entries in the
[encrypted-record migration registry](../../backend/src/services/encrypted_record_migration.rs).
**Implemented** means the registry dispatches to a service-owned verifier and
migration adapter. It describes the source implementation; it does not establish
that a deployment has completed migration or is ready to retire a key.

A canonical context binds the collection, record ID, canonical owner and exact
field identity without ambiguous concatenation.
New envelope metadata and context are authenticated. Authentication failure in a
selected contextual format is terminal and never retries an unbound decoder.
Supported older formats use their explicit storage contract and obey the
legacy-reader policy. Existing additional authenticated data (AAD) contracts
must retain their established dimensions during rewrap.

## Registered fields

The registry has 60 entries for 58 collections, with 60 implemented adapters
and 0 Pending entries. Each row lists the exact BSON paths for one adapter.
A collection may use separate adapters for different fields.

| Collection | Exact encrypted field paths | Service-owned adapter | Status |
|---|---|---|---|
| `user_provider_tokens` | `access_token_encrypted`, `refresh_token_encrypted`, `api_key_encrypted` | [credential_record_service.rs](../../backend/src/services/credential_record_service.rs) | Implemented |
| `user_api_keys` | `credential_encrypted`, `access_token_encrypted`, `refresh_token_encrypted`, `user_oauth_client_id_encrypted`, `user_oauth_client_secret_encrypted` | [credential_record_service.rs](../../backend/src/services/credential_record_service.rs) | Implemented |
| `user_provider_credentials` | `client_id_encrypted`, `client_secret_encrypted` | [credential_record_service.rs](../../backend/src/services/credential_record_service.rs) | Implemented |
| `provider_configs` | `client_id_encrypted`, `client_secret_encrypted`, `client_signing_key_encrypted`, `apex_api_key_encrypted` | [credential_record_service.rs](../../backend/src/services/credential_record_service.rs) | Implemented |
| `platform_credentials` | `secrets` | [platform_credential_service.rs](../../backend/src/services/platform_credential_service.rs) | Implemented |
| `nodes` | `signing_secret_encrypted` | [node_service.rs](../../backend/src/services/node_service.rs) | Implemented |
| `mfa_factors` | `secret_encrypted` | [mfa_service.rs](../../backend/src/services/mfa_service.rs) | Implemented |
| `saved_logins` | `username_encrypted`, `password_encrypted`, `totp_secret_encrypted` | [saved_login_service.rs](../../backend/src/services/saved_login_service.rs) | Implemented |
| `oauth_states` | `code_verifier`, `device_code_encrypted`, `user_code_encrypted` | [oauth_state_record_service.rs](../../backend/src/services/oauth_state_record_service.rs) | Implemented |
| `assistant_agent_credentials` | `key_ciphertext` | [assistant_record_service.rs](../../backend/src/services/assistant_record_service.rs) | Implemented |
| `assistant_attachments` | `text_encrypted`, `data_encrypted` | [assistant_record_service.rs](../../backend/src/services/assistant_record_service.rs) | Implemented |
| `assistant_tool_results` | `data_encrypted` | [assistant_tool_result_service/storage.rs](../../backend/src/services/assistant_tool_result_service/storage.rs) | Implemented |
| `platform_public_sessions` | `credential_ciphertext`, `upstream_binding_ciphertext` | [platform_public_record_service.rs](../../backend/src/services/platform_public_record_service.rs) | Implemented |
| `platform_public_turns` | `input_ciphertext`, `reply_ciphertext` | [platform_public_record_service.rs](../../backend/src/services/platform_public_record_service.rs) | Implemented |
| `downstream_services` | `default_request_headers` | [default_header_service.rs](../../backend/src/services/default_header_service.rs) | Implemented |
| `user_services` | `default_request_headers` | [default_header_service.rs](../../backend/src/services/default_header_service.rs) | Implemented |
| `personal_erasure_effects` | `capability_encrypted` | [personal_erasure_service/provider.rs](../../backend/src/services/personal_erasure_service/provider.rs) | Implemented |
| `agent_key_login_requests` | `delivery_credential_encrypted` | [agent_login_record_service.rs](../../backend/src/services/agent_login_record_service.rs) | Implemented |
| `assistant_agent_learning_proposals` | `scope_encrypted`, `body_encrypted`, `publication.interface_encrypted` | [assistant_learning_record_storage.rs](../../backend/src/services/assistant_learning_record_storage.rs) | Implemented |
| `assistant_async_operations` | `result_encrypted` | [async_service_operation.rs](../../backend/src/services/async_service_operation.rs) | Implemented |
| `auth_device_codes` | `delivery_access_token_encrypted`, `delivery_refresh_token_encrypted` | [Device delivery](../../backend/src/services/auth_device_service/record.rs) | Implemented |
| `auth_device_codes_v2` | `agent_key_grant.delivery_credential_encrypted`, `delivery_access_token_encrypted`, `delivery_refresh_token_encrypted` | [Device delivery](../../backend/src/services/auth_device_service/record.rs) | Implemented |
| `device_codes` | `delivery_api_key_encrypted`, `delivery_refresh_token_encrypted` | [Node device delivery](../../backend/src/services/device_code_service/record.rs) | Implemented |
| `channel_bots` | `registration_pin_encrypted`, `webhook_secret_encrypted`, `bot_token_encrypted`, `app_secret_encrypted`, `lark_verification_token_encrypted`, `lark_encrypt_key_encrypted`, `forward_url_encrypted` | [channel_bot_record.rs](../../backend/src/services/channel_bot_record.rs) | Implemented |
| `channel_connect_links` | `receiver.secret_encrypted` | [channel_connect_link_service.rs](../../backend/src/services/channel_connect_link_service.rs) | Implemented |
| `downstream_services` | `credential_encrypted` | [catalog_credential_record_service.rs](../../backend/src/services/catalog_credential_record_service.rs) | Implemented |
| `downstream_services` | `ssh_config.ca_private_key_encrypted` | [ssh_ca_record_service.rs](../../backend/src/services/ssh_ca_record_service.rs) | Implemented |
| `nyxbot_channels` | `agent_key_ciphertext` | [nyxbot_channel_key.rs](../../backend/src/services/nyxbot_channel_key.rs) | Implemented |
| `nyxbot_threads` | `event_ref_ciphertext` | [Thread reference storage](../../backend/src/services/nyxbot_thread_reference.rs) | Implemented |
| `nyxbot_events` | `delivery.target_ciphertext`, `event_context_ciphertext`, `guest_setup_payload`, `response_reply.ciphertext`, `channel_guest_setup_payload` | [Event storage](../../backend/src/services/nyxbot_event_record.rs) | Implemented |
| `mobile_social_deliveries` | `ciphertext` | [Mobile sign-in delivery](../../backend/src/services/mobile_social_service/record.rs) | Implemented |
| `oauth_broker_bindings` | `refresh_token_encrypted` | [oauth_broker_record_service.rs](../../backend/src/services/oauth_broker_record_service.rs) | Implemented |
| `oauth_clients` | `revocation_webhook_secret_encrypted`, `connection_webhook_secret_encrypted`, `identity_event_secret_encrypted` | [OAuth client webhooks](../../backend/src/services/oauth_client_webhook_record.rs) | Implemented |
| `oracle_login_profiles` | `encrypted_envelope` | [oracle_login_record_service.rs](../../backend/src/services/oracle_login_record_service.rs) | Implemented |
| `oracle_login_snapshots` | `encrypted_envelope` | [oracle_login_record_service.rs](../../backend/src/services/oracle_login_record_service.rs) | Implemented |
| `platform_entry_gateway_transports` | `request_ciphertext` | [platform_entry_gateway_service.rs](../../backend/src/services/platform_entry_gateway_service.rs) | Implemented |
| `platform_native_reply_handles` | `ciphertext` | [Native reply handle](../../backend/src/services/platform_native_reply_record.rs) | Implemented |
| `platform_setups` | `facts_ciphertext` | [platform_setup_record_service.rs](../../backend/src/services/platform_setup_record_service.rs) | Implemented |
| `triggers` | `verification_secret_encrypted`, `delivery_secret_encrypted` | [trigger_record_service.rs](../../backend/src/services/trigger_record_service.rs) | Implemented |
| `trigger_deliveries` | `envelope_encrypted` | [trigger_record_service.rs](../../backend/src/services/trigger_record_service.rs) | Implemented |
| `user_service_connections` | `credential_encrypted` | [connection_record_service.rs](../../backend/src/services/connection_record_service.rs) | Implemented |
| `async_service_operation_artifacts` | `data_encrypted` | [generated_artifacts/storage.rs](../../backend/src/services/generated_artifacts/storage.rs) | Implemented |
| `assistant_cma_sandboxes` | `request_ciphertext` | [assistant_cma_request_record.rs](../../backend/src/services/assistant_cma_request_record.rs) | Implemented |
| `assistant_cma_creations` | `request_ciphertext` | [assistant_cma_request_record.rs](../../backend/src/services/assistant_cma_request_record.rs) | Implemented |
| `nyxbot_event_bindings` | `provider_key_ciphertext`, `producer_secret_ciphertext` | [storage.rs](../../backend/src/services/nyxbot_event_binding_service/storage.rs) | Implemented |
| `nyxbot_gateway_responses` | `payload_ciphertext` | [Gateway replay storage](../../backend/src/services/nyxbot_response_recovery/storage.rs) | Implemented |
| `channel_whatsapp_native` | `native_verify_token_encrypted` | [token_record.rs](../../backend/src/services/whatsapp_native/token_record.rs) | Implemented |
| `assistant_conversations` | `active_turn.restart_admission.window.input` | [Reattach window storage](../../backend/src/services/assistant_reattach_window_record.rs) | Implemented |
| `approval_requests` | `execution_proposal.v1.payload`, `execution_proposal.v1.result`, `execution_proposal.v2.payload`, `execution_proposal.v2.result`, `execution_proposal.v3.payload`, `execution_proposal.v3.result`, `execution_proposal.v4.payload`, `execution_proposal.v4.result`, `execution_proposal.program_result` | [Approval proposal storage](../../backend/src/services/execution_permission_dispatch/proposals/record.rs) | Implemented |
| `channel_meta_oauth_sessions` | `assets_encrypted` | [Meta OAuth consent assets](../../backend/src/services/channel_meta_service/asset_record.rs) | Implemented |
| `channel_messages` | `thread_id` | [Discord guest reply handle](../../backend/src/services/channel_guest_access/relay.rs) | Implemented |
| `gemini_call_signatures` | `signature_encrypted` | [Gemini and Claude function-call storage](../../backend/src/services/platform_model_execution/signatures.rs) | Implemented |
| `guild_runs` | `sealed`, `pending_arguments` | [Workspace assignments](../chat/14-guild.md#worker-leases-and-input) | Implemented |
| `guild_links` | `sealed` | [Workspace requests](../chat/14-guild.md#work-and-return-routing) | Implemented |
| `workspace_proposals` | `sealed` | [Workspace proposals](../chat/14-guild.md#workspace-setup-in-chat) | Implemented |
| `guild_answers` | `sealed` | [Workspace answers](../chat/14-guild.md#answering-workspace-asks) | Implemented |
| `guild_reviews` | `sealed` | [Organization workspace actions](../chat/14-guild.md#organization-ownership) | Implemented |
| `workspace_templates` | `sealed` | [Workspace templates](../chat/14-guild.md#workspace-templates) | Implemented |
| `workspace_requests` | `sealed` | [Workspace setup requests](../chat/14-guild.md#workspace-setup-requests) | Implemented |
| `mcp_program_runs` | `program.ciphertext`, `input.ciphertext`, `checkpoint.ciphertext`, `replays[].ciphertext`, `journal[].payload.ciphertext`, `final_answer.ciphertext` | [Program journal](../NYX_PROGRAMS.md#10-storage-activity-and-audit) | Implemented |

The workspace worker binds each envelope to the row, owner (the organization ID for an organization agent), share generation and purpose. On a running or settled run, `question_pending` identifies a sealed question to the person who gave the goal. Once the ask is confirmed the sealed pause replaces the question. The worker clears the envelope on consumption or termination.

The shared `guild_events` [receipts](../chat/14-guild.md#signed-event-receipts)
have no encrypted fields. They retain no webhook bodies, signatures, signing
keys, actor IDs, raw creator references or message content. Routing may
include a bounded pass reason and digests of the opaque creator reference and recipient. Personal
`guild_shares` stores identifiers, consent (including the public workspace description), sync state (including a disclosure
digest) and timestamps only.
It contains no encrypted fields or service account credentials.

[Combined handovers](../ADMIN_OWNERSHIP_TRANSFERS.md#handovers) stage
the same credential, channel, specialist and automation writes within one
transaction. Drafts, offers, slot maps and checklists contain no encrypted
fields or credential copies.
Reconnect snapshots hold policy metadata. The link binding contains only
IDs including the reserved service, slot, consent digest and epoch. The local
return invitation is an ID. The hosted token uses the existing
hash field. Neither the receipt nor trigger setup stores credential material.
An installed grant references the destination credential in its existing context.
The [administrative handover](../ADMIN_OWNERSHIP_TRANSFERS.md#administrative-takeover)
departure record and delivery queue contain no encrypted fields. Eligible
app and bot moves reuse the same owner-bound credential writes as ordinary
transfers. Personal OAuth user tokens stay in their original context,
including X connection keys and embedded Instagram account grants.

[Automation transfer](../ADMIN_OWNERSHIP_TRANSFERS.md#automations) creates
fresh verification material under the destination trigger context and
copies no delivery secret.

For `channel_messages.thread_id`, the walk selects sealed Discord guest reply
handles with the `guest-interaction.v3:` prefix. The relay adapter authenticates
the record binding and rewraps eligible handles under the current key.

OAuth client webhook signing keys use the registration ID, the persisted creator
and a separate field path for each webhook. System, dynamic and ownerless
registrations have distinct scopes. Compatible writers preserve legacy binary
storage. Contextual writers set the replaced field’s version atomically, and
disabling a connection or identity webhook clears its material and marker. The migration
compares the exact observed client document before replacing stored material.

Channel bot writers bind each local credential to its bot ID, owner and field when
contextual writes are enabled. The adapter verifies the six fields and preserves
verification, native-entry, Discord resume and Aurinko pins across storage rewrites.
Telegram manager, connection-backed and exactly revoked/removed Meta bots can
retain an unmarked empty local token. The adapter preserves that retired sentinel;
strict readers never interpret it as a contextual envelope. Shared signing
producers prepare their dependent bots before rewrap. A real replacement starts a
new field generation. Owner transfer rebinds local credentials and retires the old
generations in the transaction that moves the bot and its routes.
Meta manual credential PATCH, OAuth installation/reconnect and confirmed
Instagram refresh use this same record writer. Disconnect and signed
deauthorization retire only the captured current grant's token, clear its
decoder marker and advance its credential generation. Meta's grant/owner
transaction also owns the raw BSON credential write and any newly captured
shared signer fence. Storage rewrap preserves the retained logical pins;
transfer authenticates and rebinds the current transaction's source row.
[Bot record adapter](../../backend/src/services/channel_bot_record.rs) · [Fingerprint selection](../../backend/src/services/channel_credential_continuity.rs)

Each CMA request copy uses its own stored collection, row ID, user ID and field.
The adapter checks the hash of the exact HTTP body and compares the full source
document before updating the envelope and its marker. An uncertain creation
retains its request and idempotency key through rewrap and recovery.
[CMA request storage](../../backend/src/services/assistant_cma_request_record.rs)

Learning proposal writers use the record-write switch for the body, scope and
publication interface. Each field binds the proposal, owner and agent. The
interface also binds its publication operation. Migration compares the exact
source document and preserves terminal body sentinels and publication leases.
[Proposal storage](../../backend/src/services/assistant_learning_record_storage.rs)

Approval payloads and results bind the approval ID, user and selected versioned
field path. Migration compares the complete source approval before replacing
retained fields. Dispatch claims and per-effect send receipts keep their own fences.

Reattach input binds the conversation, user, admitted credential and window key.
Recovery and continuation writers store the marker with the input. Rewrap
compares the full source conversation so worker takeover, window replacement,
credential rotation, stop and settlement retain their own fences.
[Window storage](../../backend/src/services/assistant_reattach_window_record.rs)

Gateway thread references bind the thread ID, user and channel. Rewrap preserves
the reference deadline and relay message. A matching relay binding is recomputed
with the new ciphertext in the same exact-source update.
[Thread reference storage](../../backend/src/services/nyxbot_thread_reference.rs)

NyxBot event writers bind the event ID, owner, channel and field purpose. The
stored no-turn reply also binds its response ID. The adapter compares the exact
event before updating ciphertext and version pairs. Delivery claims, guest
leases, media retention and replay mappings keep their original values.
[Event storage](../../backend/src/services/nyxbot_event_record.rs)

Gateway response payloads bind the response row, owner, channel, binding and response ID.
Migration checks the stored snapshot and frame order, fences the complete source, and
rewraps the original bytes while preserving replay revision and expiry.
[Gateway replay storage](../../backend/src/services/nyxbot_response_recovery/storage.rs)

Device-code delivery binds the request in its actual collection to the approving person
and session. The v2 Agent Key grant binds its parent and issued child. Migration matches
the complete stored request before replacing the pair or the nested credential.
[Device storage](../../backend/src/services/auth_device_service/record.rs)

Node device-code approval binds each delivery field to the request, signer, approving
person, personal or organization owner, issued key and node. A signed poll clears the
pair and its marker in one claim. Retained expired pairs use the same migration.
[Node device delivery](../../backend/src/services/device_code_service/record.rs)

Mobile social sign-in binds its encrypted BSON response and prepared session rows to the
delivery ID, user, code hash, PKCE challenge and field. Rewrap matches the exact
stored row, including expiry. Redemption checks the database clock and installs the
session in the transaction that consumes the code.
[Mobile delivery](../../backend/src/services/mobile_social_service.rs)

NyxBot custom-event bindings retain a provider API key and a producer HMAC
secret. Each field binds to the binding ID, linking person, target agent and
its recorded owner, field name and corresponding key ID. Storage verification
checks the provider key against its independent API-key digest. For a legacy
producer secret, NyxID can check the original 32-byte base64 encoding. The
gateway receives the credentials during setup, and the owner receives the
producer secret once. Subsequent serving paths use binding metadata and live
authority. [Binding setup and cleanup](../../backend/src/services/nyxbot_event_binding_service.rs)

The NyxBot gateway agent key binds to the channel ID, linking person and
installed agent key ID. On an org route, the org owns the separate route key.
Direct-to-gateway preparation stores pending IDs. Adoption publishes the
ciphertext with its installed ID. Storage verification checks the matching
API key’s retained owner and SHA-256 digest, including for revoked keys.
[Channel key storage](../../backend/src/services/nyxbot_channel_key.rs)

The native WhatsApp Verify Token binds to the settings row’s bot ID, owner and
ownership generation. Callback transitions preserve it. Relay-phase settings
replacement clears it. Enrollment requires a matching live bot. Migration can
authenticate retained settings under the original owner after a transfer.
[WhatsApp enrollment and storage](../../backend/src/services/whatsapp_native/token_record.rs)

Meta consent assets bind the session, owner, actor, platform, app, grant subject
and attempt to the encrypted field. The adapter checks the selected Page or inbox
against the retained list, preserves its exact JSON and compares the full source
row before rewrap. Legacy validation checks the common subject and eligible
asset shape. Their envelope cannot distinguish two otherwise identical grants
from the same subject. A conflicting list produces a metadata-only finding.

## Source and storage boundaries

Services resolve the trusted collection, row, owner and field components before
calling `crypto::record_field`. For binary fields with historically unbound
encryption, the writer uses the rollout setting and the reader dispatches on
the stored marker. Marker 3 requires authenticated v3. An absent marker permits
the historical decoder only while legacy reads are enabled. BSON decoding,
version-map validation and exact-source migration stay in services.
[Crypto API](../../backend/src/crypto/record_field.rs) · [Storage orchestration](../../backend/src/services/record_field_service.rs)

[Nyx Programs](../NYX_PROGRAMS.md#10-storage-activity-and-audit) requires
contextual writes. Both `mcp_program_runs` and `mcp_program_callers` have an
`owner_id` index. The caller row holds quota metadata and keyed digests.
Run fields `program`, `input`, `checkpoint`, `replays[]`, `journal[].payload`
and `final_answer`
each store a revision and binary ciphertext bound to the run, owner, field,
position and revision. They cover source, input, name mappings, arguments,
decisions, answers, logs and results. These transient fields have no legacy
format. Migration verifies and rewraps each envelope against the exact source
snapshot. The retirement census observes every retained envelope, including
expired rows awaiting cleanup. A non-surviving key blocks retirement.
Top-level fields use position zero. Replay and journal positions start at one.

A private answer retained alongside a permission receipt uses
`approval_requests.execution_proposal.program_result`. This optional
contextual envelope binds the approval ID, owner and field path. It has
no legacy format. Migration, the retirement census and the one-day
result cleanup include it independently of the human receipt.

The dedicated connector store owns `oauth_states.pending_callback.encrypted_code` and its `context_version` marker under the [browser callback storage contract](../BROWSER_SSO_OPERATIONS.md#prepare-the-browser-origins). This transient field is outside the generic OAuth-state migration adapter’s registered paths. Retirement evidence includes retained callback payloads, including expired rows awaiting purge.

- The migration generation’s `provider_proof` authenticates its selected primary
  provider. The runner verifies it separately from the application field registry.
- For `node_pending_credentials`, the server queues and forwards a
  sender-encrypted delivery; recipient key lifecycle and expiry govern it
  independently of server KEK rewrap. Retained recipient-sealed rows in
  `managed_machine_bootstrap_deliveries` stay untouched with no active reader or
  writer and remain outside the server KEK rewrap registry.
- `assistant_upload.rs` re-exports the `assistant_attachments` collection name;
  there is no separate `assistant_uploads` collection. Text and binary attachment
  fields have separate contexts.
- Shared provider and platform credentials belong to their explicit credential
  owner or the platform. Actor metadata such as `created_by` or `updated_by`
  must not substitute for a separately recorded owner.
- Catalog master credentials bind `owner_user_id`, falling back to `created_by`
  only for missing or null legacy ownership. Service transfer authenticates and
  rebinds the master credential and headers in the same exact-source owner
  mutation. SSH CA context remains platform/service/public-key bound across
  owner transfer.
- Fields bound to an owner must authenticate and re-encrypt for the new owner
  in the same fenced transfer transaction. Oracle pool transfer must preserve the
  established pool-bound outer envelope contract.
- [Connection transfer](../ADMIN_OWNERSHIP_TRANSFERS.md#connections) authenticates
  the source `user_api_keys.credential_encrypted` and writes v3 under the fresh
  key UUID, destination owner and same field. Other secret fields and custom
  headers block transfer. No ciphertext enters a proposal, receipt or audit.
- Oracle profile and snapshot adapters authenticate and rewrap only the outer
  server envelope, preserving their established pool/profile/generation/revision
  or pool/snapshot/version AAD. Inner browser payloads remain recipient-sealed.
- OAuth broker bindings preserve the established binding-hash AAD for supported
  older storage and bind the owner, client and exact field in contextual
  storage. A broker binding is a NyxID protocol credential, distinct from an
  external provider token.
- Agent Key login delivery binds the request, approving person, selected parent
  and issued child. Platform setup facts bind their row and owner; anonymous
  native setup also binds its server-keyed sender scope, and adoption must
  re-encrypt for the new owner in the same fenced transaction.
- Platform gateway setup binds the serialized request to the transport ID,
  credential owner and field. Replay and migration check the exact bytes
  against the retained SHA-256, including for historical unbound envelopes.
  Retirement retains the request and its hash.
  [Gateway transport](../../backend/src/services/platform_entry_gateway_service.rs)
- Discord native reply handles use the recomputed receipt binding digest as historical
  AAD. Contextual storage also binds the handle ID, platform scope, field, profile,
  receipt ID and the handle's own creation and expiry times. Storage checks require
  the companion receipt even after expiry. Missing parents leave a blocked finding
  while the handle survives.
  [Native reply reader](../../backend/src/services/platform_native_reply_service.rs)
- Historical mobile sign-in delivery AAD authenticates the code hash, PKCE challenge and user.
  Execution proposals v1, v3 and v4 use `execution-proposal:v1:{id}`. V2 uses
  `execution-proposal:v2:{id}`. Each result appends `:result`.
  The assistant reattach window authenticates the serialized tuple of domain,
  user, conversation, credential ID and window key. These services own the
  encoding of their historical AAD.

## Header authority compatibility boundary

The header adapter uses storage metadata version **4** with the contextual v3
crypto envelope and encrypts every configured value. Its AAD binds collection,
record, effective owner, canonical case-insensitive header name and management
visibility. `sensitive` controls management masking, rather than whether a value
is encrypted. Explicit version 3 sensitive-only records retain their earlier
AAD. Unmarked plaintext is readable only under the legacy-reader policy.
Authentication failure in a selected encrypted format never retries another
format. Writing configured header values requires contextual writer activation;
there is no new plaintext-storage fallback.

The existing execution-authority v1/v2 `HeaderProjection` includes exact
plaintext header values. Storage encryption must preserve those serialized
values and digests; randomized ciphertext or replacement hashes cannot stand in
for the values.

Policy and ownership/ACL admission precede header authority decoding. The
bounded local decoder authenticates values using the trusted containing record
and canonical header identity solely to compute the existing read-only
authority projection. Owned plaintext buffers zeroize on drop. This path does
not issue upstream requests, refresh OAuth, exchange tokens or invoke generic
credential materialization. Normal credential materialization follows the
policy and approval gates, and the resolved execution authority is compared
again after materialization and before any provider effect.

Masked management edits preserve the live value under an exact-array or
raw-document compare-and-swap guard. A masked value cannot be renamed or made
public; those edits require an explicit replacement. Management input/output
types remain separate from server-owned encrypted storage metadata. Direct
HTTP, direct WebSocket, node HTTP and node WebSocket use the same authenticated
resolved header semantics. Header decoding or credential lookup failure stops
execution. Storage changes must retain both existing authority digests, and
policy-denial tests must prove that neither header decoding nor provider
materialization ran.

## Migration status and retirement contract

The explicit [migration API](../SECURITY.md#encrypted-record-migration) uses a
durable generation, lease and cursor, processes bounded batches, and records
per-field outcomes and durable findings. Rewrites compare the exact observed
source and the adapter's ownership/version fences, so a concurrent refresh,
replacement or transfer wins rather than being overwritten. Current-format
markers alone do not establish readiness: the winning material must
authenticate under the expected binding and selected primary provider.
Malformed, missing-key, binding and lifecycle failures remain unresolved until
repaired and rechecked. Removed-source and no-material observations are
reported separately from authenticated ciphertext.

After all serving replicas upgrade, start a fresh verification generation.
Status uses the stored registry digest to select field and collection labels.
For recognized historical registries it reports their original spellings and positions.
Digests with identical field names and positions share the same label mapping.
An unknown or missing digest returns aggregate totals, the mismatch blocker,
a null current collection and an empty field list. Resume, rewrap and finding
resolution require the live registry contract.

The current status response exposes phase, current collection, scanned rows,
`rewrite_operations_observed`, unresolved findings, per-field outcomes and
blockers. Rewrite observations are not an exact total: a crash between a
successful source update and its progress record can omit that rewrite on replay.
Backup/rollback-reader evidence, enabled legacy readers,
provider/registry changes, unfinished walks and unresolved findings also block
readiness. Completing a walk does not authorize key retirement. The complete
per-family format/key inventory and retirement report remain follow-up work.

Retirement readiness must account for every retained row, supported old
provider/key ID and legacy format, enabled legacy reader, backup dependency and
rollback binary. Short-lived families may use drain reporting only after all
writers/readers are converted, every writer's maximum lifetime is proved, and
contextual writes have been enabled for at least that lifetime. Drain checks
must include expired rows and rows awaiting purge; an expiry timestamp does not
remove a retained old-key dependency.

AWS and GCP KMS may decrypt several internal key versions behind one configured
logical key ID. Successful authentication with the current logical ID does not
prove old internal versions have been retired. Operators need provider-specific
key-version and backup evidence; the runner cannot infer it from a successful
decrypt. Rewrap also cannot erase an attacker's earlier database copy. Audit and
billing history must not be mutated or re-signed as part of ciphertext migration.

Follow the [reader-first cutover procedure](../ENV.md#contextual-encryption-writer-cutover):
deploy compatible readers with contextual writes off, drain old writers, and
activate writes only with the explicit drained-writer acknowledgement. The
legacy-reader switch applies to converted adapters and does not retire
unconverted raw crypto call sites or backups. Turning it off requires a
completed authenticated inventory and the separate readiness evidence. This
inventory does not certify a production cutover or retirement.

## Erasure retry capabilities

`personal_erasure_effects.capability_encrypted` is a server-encrypted migration
target, including retained capabilities for pending or operator-action effects.
Its trusted context is the collection, exact effect/attempt `_id`, canonical
personal `user_id`, and `capability_encrypted` field. `target_owner_id` identifies
a destination, which may be a service account; it does not replace the personal
owner in the context.

The supported pre-cutover contract uses encrypted v2 storage with
length-delimited `nyxid:erasure-capability:v1` AAD. Activated writers use
contextual v3. Neither writes plaintext. Old deletion and credential writers
must be drained before activating the new erasure contract.

The adapter authenticates and validates retained material, re-encrypts under the
selected current primary provider and compares the exact source
ciphertext/version/owner and effect lease. It preserves effect identity, app
lineage, status, retry/reconciliation state and timestamps. An active lease or
concurrent source change causes a retry instead of an overwrite. Resolving an
effect removes its retained capability in the same terminal update. The
migration registry includes this adapter; its presence does not establish that
migration or retirement has completed.

## Remaining work

[Encryption migration and retirement work (#1934)](https://github.com/ChronoAIProject/NyxID/issues/1934)
covers per-family readiness and
key-retirement reporting, including drain status and retained old-key, legacy
reader, rollback and backup dependencies.

Closing the unbound encryption API remains follow-up work for
[secret handling (#1933)](https://github.com/ChronoAIProject/NyxID/issues/1933) and
[encryption lifecycle (#1934)](https://github.com/ChronoAIProject/NyxID/issues/1934):
make raw unbound
`EncryptionKeys` methods private to that module, and convert remaining callers
to the record-field or dedicated recipient-sealed API. Enforce the boundary with
compilation and a source scan. The existing rollout switches alone do not close
this API or prove every encrypted field is context-bound.


### Generated Sandbox files (#2037)

Write mode and stored format are separate. New writes of both generated-file
fields below use legacy envelope encryption without a version marker unless
`CONTEXTUAL_RECORD_WRITES=true` (enabling it requires
`CONTEXTUAL_RECORD_WRITERS_DRAINED=true`); contextual writes store the formats
below and set `secret_context_versions.data_encrypted` to `3`. Reads follow each
row's version marker. See
[Generated Sandbox files](../chat/10-uploads.md#generated-sandbox-files).

In contextual format, `async_service_operation_artifacts.data_encrypted` uses
contextual v3 envelope AAD:
collection, pending record ID and owner, then `data_encrypted`, conversation,
originating turn, watch, operation and source-result identity. Only pending rows
retain ciphertext; materialized/expired/discarded/missing rows clear it and their
context-version map. In contextual format, `assistant_attachments.data_encrypted`
with generated origin uses the existing attachment/owner/conversation/completion-turn AAD plus originating
turn, watch, operation and source-result identity. Legacy attachment AAD is unchanged.
The selected metadata summary reuses `assistant_async_operations.result_encrypted`
and its existing adapter. Delivery/content-series metadata contains no ciphertext;
full source paths are never persisted.

The generated-artifact adapter handles pending files. Walks and privileged
lookups for these files and mixed attachments reserve bytes before fetching BSON and
process one large record per batch, retaining the budget through decrypt/rewrap/CAS.

### Census control records

An administrator starts a dated observational generation at
`/api/v1/admin/encrypted-records/censuses` and advances it to publication.
`encrypted_record_census_log` holds the protected journal. The
`encrypted_record_census_reports` collection holds encrypted checkpoints,
row contributions, prior dependency edges, findings and family summaries.
Each child partition is addressed by its ciphertext digest. Both collections
use the generation's seven-day deadline. Their purpose-bound sealing works
during the compatible-writer rollout. Application-key retirement requires
separate lifecycle authorization. The isolated-rig load gate remains open.
