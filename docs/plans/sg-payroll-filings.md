# CPF and IRAS connections in NYXID AI Services

Status: managed connector prototype with reusable ES256 client authentication,
write-only prepared-key import and bounded sandbox dispatch. Local acceptance
uses the real router against disposable fake APEX/agency servers; independent
exact-commit review is a separate gate. Government approval, deployment and live
sandbox access are not established. Integration base is `origin/dev`
`4bdf8483edc77a3f0a3b3f4f3db1c4d2f67ccc14`.
Tracks [NyxID #3169](https://github.com/ChronoAIProject/NyxID/issues/3169).
The [local prototype guide](../APEX_CONNECTOR_PROTOTYPE.md) records the implemented
boundary, passing local acceptance checks, reproducible commands and separate
sandbox/production Admin setup. The [earlier architecture review](sg-payroll-ai-service-review.md)
records the baseline design findings. Earlier reviews and workflow proposals are
historical and do not establish acceptance of this implementation.

## Product scope

Provide ordinary **CPF Contributions** and **IRAS AIS** connections under AI
Services. Users add a service, authorise through Corppass, and grant their agents
the resulting NyxID connection. The initial onboarding uses NYXID's managed
APEX application, subject to OSP accepting that application/customer model.
The actual applicant is the legal company/UEN operating the software.

AI Services is the existing connection product, not an inference-provider
classification. Do not add model-list or inference metadata. An organisation
can own a connection through the existing organisation model; personal versus
organisation ownership remains the normal product choice permitted by the
agency/account contract. Organisation membership is never proof of government
employer authority.

This is a connection/authentication extension. Payroll calculation, a payroll
review dashboard, a new billing system and an independent payroll credential
inventory are outside the connection milestone. Rona's preparation, human
confirmation and receipt requirements remain a separate delivery milestone;
production submission stays unavailable until its operation checks pass.

## Existing architecture to preserve

Use the governing [AI Services architecture](../AI_SERVICES_ARCHITECTURE.md),
[service configuration](../SERVICE_CONFIGURATION.md),
[organisation model](../ORG_MODEL.md) and
[NyxBot execution contract](../NYXBOT_SERVICE_EXECUTION.md).

| Layer | Existing NyxID responsibility | APEX integration |
| --- | --- | --- |
| Provider | `ProviderConfig` owns OAuth endpoints, app credentials and protocol options. | Add signed-client authentication and an APEX protocol profile. |
| Catalog service | `DownstreamService` describes API destination, provider link, scopes, operations and policy. | Distinct CPF and IRAS rows, separately configured for government sandbox/production. Keep `offering_kind=ai_service`, `service_category=connection`. |
| Connection | `unified_key_service` provisions `UserService`, `UserEndpoint` and `UserApiKey`. | Reuse provisioning, owner selection and per-add OAuth `connection_id`. |
| OAuth credential | Modern multi-connection OAuth tokens live encrypted on `UserApiKey`. | Persist APEX access tokens, granted scopes, expiry and source on that same path. Do not add a shadow token store. |
| Agent authority | Existing connection UUID, service/operation grants, org ACLs and protected org admission. | Preserve all checks before token exchange/decryption and before dispatch. |
| Execution | Shared HTTP proxy, destination validation, operation policy and credential injection. | Supply the matching application API key alongside the connection's bearer token. |
| Lifecycle | Existing reconnect, disable/enable, delete, credential revision, erasure and audit. | Extend the affected readers/writers for new secret fields and expiry rules. |

One OAuth provider can back multiple services. Share an APEX provider record
only where environment, registered client, authorisation contract and lifecycle
match; otherwise use separate provider records with the same implementation.
Do not automatically share consent/tokens across CPF and IRAS connections.
Separate catalog entries preserve independent subscriptions, scopes and health;
any grouped discovery card is optional presentation.

Configure and enforce reviewed agency scopes through the existing managed-app
scope policy (`scope_catalog` and OAuth initiation). Required/default scopes and
any user-selected increments must stay inside the subscribed application scope;
a new provider slug must not silently bypass that policy.

## Connection experience

1. Select CPF Contributions or IRAS AIS in AI Services and choose the existing
   owner scope. An org admin can establish an organisation connection.
2. Show the managed APEX application and the requested agency access. Do not ask
   customers to create callback/JWKS endpoints, key IDs or backend IP addresses.
3. Use the existing hosted connect-link and OAuth launch/state/PKCE completion
   flow. The user signs in and consents on the government-owned pages.
4. Complete the same pending connection and display granted/expired status.
   Agents receive access through normal NyxID connection/operation grants.
5. Reconnect when the contract requires new consent or tokens expire without a
   supported refresh flow. Do not impose login per filing or assume permanent
   refresh access without the agency contract.

The distinction between a managed **OAuth application** and a shared platform
**API credential** is essential. `credential_source=platform` selects NYXID's
OAuth client. It must not turn all employers into one `credential_binding=platform`
master-token connection. Each authorisation remains its own encrypted connection.
The NYXID API key used by an agent to call NyxID is a third, unrelated credential.
Validate CPF/IRAS connector catalog rows without `platform_key`; reject attempts
to create a shared master-token binding through `use_platform_key`. A connection
must complete the approved OAuth flow before agency access becomes available.

## Required authentication extension

The [APEX OAuth guide](https://file.go.gov.sg/apex-oauth-guide.pdf) documents
PKCE and signed `client_assertion` authentication with an EC P-256/ES256 key and
public JWKS. The [AIS specification](https://file.go.gov.sg/aisapi2-specs.pdf)
requires `x-apex-apikey` and a Corppass bearer token on agency requests. An APEX
application API key alone does not authorise employer submissions.

The existing OAuth resolver and shared closed client-auth enum support the signed
variant using provider-level `client_assertion` settings and one contextually
encrypted `client_signing_key_encrypted` field. The APEX profile is the validated
contract gate; other providers retain post/basic until a contract is implemented.
The signing primitive uses generic ES256 settings without APEX-specific claims or
key fields. [Service configuration](../SERVICE_CONFIGURATION.md#managed-apex-oauth-applications)
defines key import/generation, the single bundle revision, activation CAS,
HTTPS, publication and setup-summary semantics.

Client authentication is shared by code exchange, modern/legacy refresh and
inherited revocation, preserving ordinary provider wire behavior. APEX remote
revocation and unsupported grants remain closed. APEX scopes start from the
selected resource defaults before generic additive/override semantics and its
own ceiling. Without a refresh token, a valid bearer remains usable to expiry,
then enters expired/reconnect state. Disabled APEX providers refuse refresh
before decryption or request construction. Resource GETs use full-path APEX
allowlists and service-relative live catalog policy; all connection pools are
refused before credential effects, including pools predating activation.

The managed application and linked credential-bearing catalog configuration
remain owned by NyxID platform Admins. Classify new configuration/secret fields in the existing
catalog-authority checks; a catalog editor must not gain a new route to redirect
or replace shared signing/application credentials. Reuse existing audit/rotation
paths and keep write-only secrets out of metadata/export responses.

For the managed-app milestone, store the signing private key and application
API key in explicit contextually encrypted fields on the existing provider
application record. Reuse current encryption/key-provider primitives and version
fences, registering the new encrypted fields with lifecycle inventories. Defer
alternative signing-key backends and BYO key storage to an actual requirement.
Never place PEM data in `client_secret`, public metadata or the version-header map.
Use a separate APEX key from NyxID login/OIDC signing keys and Apple keys.
Register its public JWKS URL and publish public material only in a separate
APEX JWKS document. Do not add APEX keys to NyxID's login/OIDC JWKS key set.

Use the existing hosted callback wherever the registered URL permits it. Reuse
its state, one-time completion, owner and attempt fences. If a distinct sandbox
URL is required, route it to the same implementation with trusted environment
binding; do not create a separate payroll OAuth subsystem. Exact callback,
assertion audience, issuer/subject, expiry, PKCE and scope rules come from the
approved current contract.

The credential selection must resolve one coherent application bundle: OAuth
client ID, signing-key identity, application API key, environment and credential
revision. On agency traffic, combine that bundle only with a token issued through
that application. Recheck destination/application authority before decryption
and egress. Client-ID changes require renewed authorisation where appropriate;
key rotation for the same client is coordinated using the actual refresh/overlap
contract, not treated automatically as a different employer.

The same per-connection `OAuthAppObservation` records the issuing client-ID
fingerprint, provider identity, canonical catalog and government environment at
successful exchange/refresh, alongside app source, credential epoch and time. A changed
client/environment requires reconnect before that token can be used. Replacing
an API key or signing key for the same client follows the permitted rotation
contract without automatically forcing new consent. Capture the selected app
configuration before exchange and fence its completion against concurrent edits.

NyxID already has encrypted sensitive default headers. They can transport a fixed
application header for one reviewed, pinned app/service configuration; they are
not inherently an anti-pattern. For the managed connector, prefer a typed
application-header binding resolved from the selected OAuth bundle, so app
rotation and future BYO support cannot mix one client's API key with another
client's bearer token. Caller/per-connection headers must not override that
binding. Reuse shared secret-header preparation; do not bypass the proxy stack.
Apply the selected binding after ordinary header merges, removing duplicate
values with that header name. Reject conflicting catalog/connection default
headers for the APEX application-key name. Raw caller headers already exclude
`x-apex-apikey`, but per-connection defaults currently take precedence over
catalog defaults. The plaintext `oauth_request_headers` map is for public version
metadata and must never hold the application API key.

The initial connector supports only the managed app. Customer-owned APEX apps
are a follow-up requiring explicit signing credential, API-key and callback/JWKS
setup through the same resolver. Do not display ordinary client-ID/secret BYO
fields as if they supported this profile. Signing and approved egress run on
server transport; node routing is unavailable until equivalent key custody,
callback and network behaviour is implemented and tested.

## Expiry, employer identity and isolation

Reuse the modern per-connection `UserApiKey` lifecycle, rather than writing new
`UserProviderToken` legacy shadows or introducing payroll-token collections.
Add only the protocol metadata necessary for scope/environment/application and
validated account identity. A user-entered connection label/UEN is not verified
government identity. Establish the supported employer/CSN selection and returned
claims with OSP; reflect unknown identity honestly and preserve agency-side ACLs.
The service must not promise tenant isolation that token claims or the supported
account model cannot establish.

Identity facts used for enforcement must come from verified agency claims or a
supported agency-authorised lookup, not an unverified JWT decode, callback query
or user label. AIS own-business versus tax-agent authorisation is an explicit
agency flow choice; operating the software does not make NYXID a tax agent.
Corppass consent is an external service connection, not a new NyxID social-login
method or permission to impersonate a customer's Singpass identity.

Use known expiry and supported refresh behaviour. The existing refresh path
returns an internal error when no refresh token exists, and the proxy can fall
back to the current token on that error. APEX needs explicit expiry/reauthorise
handling so an expired token is not silently reused. The reconnect flow must
preserve the chosen connection and app source. Disabling, deleting or revoking
one connection must not affect sibling employer connections.

Scope the new reauthorisation-required outcome to this profile so unrelated
providers retain their existing compatibility behaviour. Obtain a usable lifetime
from the approved token contract when `expires_in` is absent; do not assume
unbounded lifetime. A verified invalid/expired-token response can trigger
reconnect, while application-key/subscription/network failures remain distinct.
Do not classify every 401/403 as token expiry or retry the agency request blindly.
Disable/delete has its existing local lifecycle meaning; remote revocation is
performed only if the agency documents and supports it. Do not claim local
deletion revoked a government-side grant.

Never switch an exact submission to another connection, employer, environment,
application or service-pool member. A NyxID org grant controls access to a
connection; the government's user/role/CSN controls employer authority. Reuse
those two boundaries before inventing new payroll roles or enrollment tables.

## Submission milestone and Rona's requirements

Connection establishment and production filing are separate acceptance steps.
The connection milestone can be completed with the production Submit operations
disabled. Implement only supported API operations and schemas, with exact
method/path allowlists; a host-wide wildcard is inappropriate for a managed app.
Do not forward the caller's NyxID token to government endpoints.

Today `service_dispatch_registry` protects only the registered CMA policy and
leaves other services unprotected. Add the required APEX guard to that existing
boundary using trusted credential/provider/issuing-app provenance and final
destination, not just a catalog slug. Any agency resource request using the
managed APEX application key or its connection token must carry that admission; a renamed,
duplicated or custom catalog route cannot opt out. During the connection
milestone the guard refuses real submissions independently of editable catalog
risk labels or operation policies. This is scoped to managed APEX credentials,
not a blanket restriction on unrelated services at `api.gov.sg`.

The connector-only release's deployed APEX policy allows approved authentication/
validation probes and refuses submission requests. Later code supporting sandbox
submission testing permits fictitious test data only with the same confirmation,
privacy and attempt/retry controls. Production writes remain refused until the
implementation supporting those controls is shipped and enabled by the deployed
policy. A catalog rename, risk edit or operation-policy change cannot enable an
unimplemented production submission path. OAuth token exchange/refresh uses its
own auth/owner fences and is not an agency resource dispatch.

For real submissions, reuse existing approval and exact-execution primitives
with the smallest operation-specific policy needed for #3169:

- Require human confirmation of the exact agency request and its selected
  connection, employer/CSN, period, totals and CPF payment consequence. Preserve
  that requirement across raw HTTP, MCP and NyxBot; generic permission modes
  must not bypass Rona's required confirmation.
- Existing approval code has request binding, claims, receipts and unknown-outcome
  handling, but its policy is conditional and its stored arguments are plain
  JSON. Reuse the mechanisms after adding encrypted payload/receipt storage or a
  protected payload reference and safe review projection. Do not store payroll
  bodies in ordinary approval arguments or notifications.
  Update policy revalidation, request reconstruction, redemption, receipt readers,
  notification and export paths together; encrypting one field alone is not enough.
- Extend the existing dispatch/approval boundary rather than add a parallel
  dispatcher. Verify canonical service identity and actual final destination,
  not a mutable slug alone. A custom route/alias must not bypass managed-app
  restrictions. Operations with these protections cannot use alternate proxy,
  streaming, node or fallback paths that omit them.
- Claim the exact attempt before network traffic and retain the acknowledgement.
  Do not blindly retry a timeout or uncertain outcome, or advertise downstream
  idempotency without a documented contract. A same-body digest alone is not
  proof of a duplicate business filing; retries bind the existing logical
  attempt/confirmation. A replacement filing needs explicit new intent.
- Distinguish API business rejection from HTTP success. CPF acceptance and payment
  completion are separate. PayNow QR generation is not payment; Direct Debit
  consequences appear before confirmation. Use supported agency evidence.

A payroll calculation engine, complete filing dashboard and retained employer
filing ledger can be added if the user requests that product. They are not
prerequisites for storing and using an authorised API connection. Any payload or
attempt records required for a submitted request have bounded, documented
retention, encryption, erasure and audit ownership.

## Infrastructure and Admin handover

NYXID engineering supplies deployed callback/JWKS URLs, public `kid` and verified
backend egress addresses to the applicant company's Corppass/APEX Admin.
Engineering generates the private key and stores it only in the contextually
encrypted provider fields described above; it is not given to the company's
Corppass/APEX Admin. That Admin configures the application,
requests subscriptions and hands engineering the API key/client ID, registered
configuration, approval/network evidence and current API/test contracts.

[IRAS callback requirements](https://www.iras.gov.sg/taxes/individual-income-tax/employers/auto-inclusion-scheme-(ais)-for-employment-income/technical-format-specifications)
include an HTTPS FQDN callback, response parameters, no IP address/explicit port/
fragment/wildcard, and distinct sandbox/production URLs. Verify HTTP/2, TLS and
applicable IP allowlisting from the actual execution network. No new service
process, queue product, database platform or VPN is established as necessary.

Follow [OSP onboarding](https://www.onestoppayroll.gov.sg/partner-with-us/software-developer/onboarding-steps/).
Confirm managed-app reuse across customers, current OAuth endpoints/claims,
token expiry/refresh/revocation, scopes, key rotation, callback edits, sandbox
entity and network setup from Approved APIs. Annual AIS production qualification
is separate from obtaining a sandbox connection. No portal steps, keys or
subscriptions are claimed completed by this proposal.

## Delivery and validation

1. Confirm the current APEX contract and complete managed application intake.
2. Add the typed signed-client capability, explicit encrypted app fields, public
   JWKS and companion application-header binding to the existing OAuth/proxy path.
3. Configure sandbox provider/catalog rows and run the standard AI Services
   add/consent/reconnect flow. Validate real sandbox auth with fictitious data.
4. Enable only operations whose schemas and permissions have been checked.
   Complete the approval, privacy, attempt/receipt and no-blind-retry checks
   before allowing production submissions for #3169.

Meaningful implementation checks cover assertion signatures/claims, key rotation,
callback replay/state/PKCE, managed/BYO source pinning, expiry without refresh,
wrong-app header/token pairing, destination/override attacks, owner/org grants,
exact connection isolation, and disabled/deleted callbacks. Submission checks
add confirmation bypass attempts on every ingress, changed payload/payment
fields, concurrent redemption/crash/timeout, safe receipts and payroll-data leaks.
Re-run existing generic OAuth/proxy tests to detect regressions. A documentation
review or local fixture pass does not establish live sandbox or production access.

## References

- [APEX OAuth guide](https://file.go.gov.sg/apex-oauth-guide.pdf)
- [AIS-API 2.0 specification](https://file.go.gov.sg/aisapi2-specs.pdf)
- [CPFB API specification](https://file.go.gov.sg/cpfb-apex-apispecs.docx)
- [OSP onboarding](https://www.onestoppayroll.gov.sg/partner-with-us/software-developer/onboarding-steps/)
- [IRAS vendor qualification](https://www.iras.gov.sg/digital-collaboration/for-software-developers/payroll-software/how-to-support-ais-submission-as-a-vendor)
