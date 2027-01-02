# API key issuance and lifetime

New ordinary API keys use empty service/node lists with both allow-all flags false.
An empty restricted list grants no resources. Callers can explicitly select broad
grants, subject to the existing owner ACL. A nonempty resource list cannot be
combined with its allow-all flag. Existing persisted model defaults and authority
are unchanged; this policy applies at creation.

## Parent and child expiry

For ordinary creation, omitted, null or empty `expires_at` means creation time plus
90 days. A future RFC3339 value or date-only value selects an explicit expiry; a
date alone means 23:59:59 UTC. `never_expires: true` explicitly selects a
nonexpiring parent and conflicts with a nonempty date. All stored expiry values
and create/rotate responses use BSON millisecond precision; a value that rounds
to an already expired instant is rejected. Use the returned `expires_at`, rather
than a client clock calculation, as the authoritative result.

Agent Key login and the restricted auth-device flow issue separate child
credentials. An omitted child expiry means the earlier of creation time plus
90 days and the parent's expiry. An explicit child expiry must be future and
within the parent's lifetime. A nonexpiring parent still receives a finite new
child by default. Selecting an existing parent does not edit its lifetime.
New-parent and child intent is resolved before retryable approval transactions;
one-time login codes persist the resolved intent when minted. Existing stored
child null expiry remains null during delivery and authentication.

Rotation retains existing expiry, resource grants and authority; it does not
restart the 90-day window or reinterpret a legacy null. Assistant action creation
uses the finite ordinary default; rotation and metadata readback preserve policy.
Managed NyxBot, conversation and internal shared transport keys deliberately
retain their own nonexpiring constructors. Public platform keys retain their
explicit finite policy. Permission-bound and scheduled invocation keys retain
exact finite expiries and the existing scope-plan digest contract.

## NyxBot key requests

The [account tools](chat/08-nyxagent-engine.md#nyxid-account-tools) reserve
one key UUID in a secret-free assistant action receipt. A new key uses
`proxy`, a 90-day lifetime and one to eight distinct, executable personal
connections from the workspace grant catalog. Ask which services to include
when unclear. Each connection requires all operations, a
[read-only snapshot](AGENT_OPERATION_SCOPES.md#filter-or-save-read-only-operations)
or selected published operations. The [shared resolver](AGENT_OPERATION_SCOPES.md#compiled-contract)
accepts exact unique names, mounted inventory IDs and matching stored IDs.
Save the IDs shown by `list_my_services` for this key. A connection can carry its service's
specification. Its operations then use the stored endpoint of the same method
and path, and the connection's own marks can only narrow what counts as a read.
For a service without stored endpoints, the limits are explicit rules for the
operations in the connection's specification. A service with no known reads is
shown as excluded from a read-only request. Refuse a request with no
usable grant before asking for approval. There is no node, automatic
connection or allow-all-services grant.

The existing action card or automatic receipt and the private page show the
key name and access per connection. Both approval and issuance bind the
resolved connection identities and compiled operation contracts. A request
with an approval ID must consume that exact decision even after switching
to Full access. Recheck the contracts before issuance and insert the key with its operation scopes in the
same write. Rotation names one personal general key and its exact
state version. It preserves the old policy and expiry and retires the
predecessor when the owner issues its replacement. Managed chat keys and
special-purpose keys are ineligible. The separate browser action
`key.create` still requires its existing service selection.

The link contains a random request ID. It confers no authority. For ten
minutes the signed-in owner can inspect the immutable plan and explicitly
issue and view the key once. Neither chat, navigation nor a preview
generates key material. Recheck the owner, conversation credential, active
agent, approval or current Full access and resource scope at issue time.
The reserved UUID and transactional rotation guard prevent duplicate
effects. A replay never returns a secret. If delivery is lost, inspect the
key list and rotate the key to get a new value. No cleartext key is stored
in a request, URL, log, audit or chat. Pending request data expires and
completion discards the draft. Completed receipts retain safe identities.

Existing pending requests retain their original fingerprint and access,
including older requests without services. A replica that drops the new
selection cannot reproduce the request fingerprint and cannot issue it.
Deploy the review UI and server together before relying on scoped requests.

## Client behavior

The dashboard, Agent Key login form, CLI wizard and ordinary mobile creation form
start restricted and finite. Opening/resetting a form or changing owner restores
those defaults. Explicit broad grants and nonexpiry require a fresh choice for
that owner. CLI `--expires-in-days 0` means explicit nonexpiry; omission means
90 days. Clients omit `never_expires` when false. Creation success views show the
returned expiry; an absent field from an older server is shown as unavailable.
Rotation preserves the stored lifetime; the shared wizard and terminal rotation
summaries currently omit it. Read the rotated key's details to review its expiry.

For [keys created by an app](OIDC.md#client-keys), the Agent Keys list and
detail page show the app's name. After expiry they show a future renewal
deadline only while the app has renewal enabled. Rotate is unavailable
after expiry. Revoke remains available and ends renewal for that key.
The editor offers `proxy`, `read` or both and lets the person select
individual services and nodes.

Web device approval for a new Agent Key starts with requested scopes and
disclosed dependencies. With no scope or service requirements, the approver
explicitly chooses access, including the built-in read-only option. Resource
restrictions and finite expiry defaults apply. See the
[device-login consent contract](DEVICE_LOGIN_PROTOCOL.md#requester-hints-in-logindevice-and-loginagent-key)
for draft retention, reduction and grant review.

Device-code provisioning (`/devices/code/approve` and approved polling) and QR
onboard redemption create finite keys and expose their actual stored lifetime
as `api_key_expires_at`. Existing `expires_in` fields still describe the delivery
or bootstrap envelope timeout, never the API-key lifetime. Device approval shows
the default before approval and the stored value afterward.

## Deployment and compatibility

Upgrade all serving backend replicas and issuance clients, including embedded CLI
wizards, before enabling or promising this contract. During a rolling upgrade,
drain or pause the API-key creation, Agent Key/auth-device approval and one-time
login-code mint/redeem routes; resume them only after every serving replica runs
the new contract. Continue normal authentication of stored keys. Do not send
these issuance requests to mixed backend versions: old replicas retain broad
creation defaults and may interpret null expiry as nonexpiring. An action SHA or
client-side default does not make an old backend enforce the new policy.

Ordinary selections omit false `never_expires`, preserving the prior JSON shape;
old-shaped pending selections remain readable. Explicit true is a new intent in
persisted `LoginCode.selection`: old readers use `deny_unknown_fields` and reject
it. Do not mint that intent until all readers are upgraded, and do not restart
old replicas against pending selections containing it. This is an all-replica
cutover requirement, not a claim of mixed-version support or a runtime rollout
flag. Expire or redeem such pending codes under the new version before any
rollback. Existing key records require no lifetime rewrite.

## Durable owner audit evidence

Owner child revocation, parent rotation/deletion, operation-scope changes,
scheduled-key activation, individual durable-grant revocation and permission-key
creation/pause/revocation commit audit intents with their authority changes.
The existing relay chains each occurrence once. Ordinary audit facts, including
non-secret authorization-contract digests, are preserved; secrets and their
hashes/prefixes never enter an intent. Authentication cleanup and grant
reauthorization retain their previous audit paths for separate migrations.

Parent deletion commits deactivation with the existing child revocations and
one intent per changed child. An intent failure rolls back that unit. Existing
callers supplying a transaction keep their boundary; standalone assistant-key
and binding cleanup remains after commit, and a cleanup error can still be
returned after the key is inactive. Scheduled-key preparation remains separate
from its audited activation. No transaction spans provider or node I/O.

Login-credential issuance has no per-key count cap. Expiry limits authorization,
not the number of retained, unrevoked rows selected by parent deletion. The
measured operating range for standalone deletion is up to 10,000 unrevoked
children, one owner mutation at a time, production indexes, and no existing
Machine confirmations or concurrent parent/child document writes. The MongoDB 8.0
probe used a 1 GiB WiredTiger cache and completed in 29.25s with one
transaction attempt. Its 20,000-child run committed in 83.77s; do not rely on
that size under the default 60-second transaction lifetime. Expiry cleanup is
periodic, so one commit past that lifetime is not a safe operating guarantee.

Before exceeding the measured range, revoke obsolete children individually or
run the ignored probe on an isolated replica set with representative authority
and confirmation populations. Do the same under concurrent key/credential
writes, including authentication last-use updates. Deletion holds the parent
write until commit, so same-key authentication can wait on its last-use update.
The range is operational guidance, not a new validation limit. A failed
source transaction returns the existing database error with no partial parent,
child or intent changes. MongoDB 8's 16 MiB limit is per BSON document/oplog
entry, not the sum of all transaction writes.

Through the Cargo slot wrapper and normal test environment, run
`key_authority_large_parent_delete_probe -- --ignored --nocapture --test-threads=1`;
`NYXID_PARENT_DELETE_PROBE_CHILDREN=10000` selects the documented size (the probe
defaults to 20,000). Rotation keeps its existing child/binding transaction and
has a separate ignored `key_authority_thousand_children_probe` for 1,000 children.
Both probes print timings without speed assertions. Deterministic small-fixture
rollback tests remain in the default suite.

## Caller access

A personal key created at `POST /api/v1/api-keys` with a
[caller access token](OIDC.md#acting-for-a-caller) belongs to the issuing
app. It starts in its own slot at attempt 1. The usual one-time key
response, platform, callback URL, rate limits and scope plan precondition
apply. Supply the current plan digest when requesting nodes.

Both this route and `POST /oauth/client-keys` use the same client key
issuance policy. Request only individual services and nodes covered by
the token and live authority, and services covered by the app consent.
Empty lists give no access to those resources. Wildcard and automatic
service grants, wildcard nodes and scheduled invocation grants are
unavailable. Scopes are `proxy`, `read` or both. The lifetime is 30 days.
The personal key route also accepts an earlier explicit expiry. A longer
or unlimited lifetime or a broader grant fails the request. The person
can delete the key and the owning client can end it without a person's
session. Withdrawal applies to every key of this app for this person.

An explicit `target_org_id` still requires the organization's admin and
creates an ordinary organization key with no client ownership. Planning,
creating, reading and deleting organization keys follow the same app
management policy as other OAuth access tokens from that client.
