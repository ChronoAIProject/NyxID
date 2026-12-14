# Architecture review: CPF/IRAS as ordinary NYXID AI Services

Historical baseline design review. The [current plan](sg-payroll-filings.md) and
[implemented prototype guide](../APEX_CONNECTOR_PROTOTYPE.md) supersede its runtime
status and implementation gaps. The findings below describe the referenced base;
they are not an approval of the later implementation.

Date: 2 December 2026.
Issue: [NyxID #3169](https://github.com/ChronoAIProject/NyxID/issues/3169).
Governing proposal: [CPF and IRAS connections](sg-payroll-filings.md).
Reference: `origin/dev` at `f3195a0a290cf157bc90ed9d64ac869606069ca2`.

## Verdict

The architectural fit is an extension of the existing OAuth connection/proxy
system: APEX provider authentication, agency catalog services, standard
per-connection tokens and existing execution/ACL paths. The connector does not
require a parallel payroll platform. Real submission features retain the human
confirmation and receipt requirements from #3169 as a separate milestone.

This is a source/code design review, not proof of deployed correctness. No APEX
runtime change, application credential, subscription or successful government
call is introduced by these documentation changes.

## Evidence inspected

The review reads the AI Services, service configuration, hosted connection,
organisation, managed OAuth and NyxBot execution contracts, then traces provider
validation, app-source selection, modern token storage, OAuth request building,
proxy resolution/header injection and exact-service approval/dispatch.

| Evidence | Architectural consequence |
| --- | --- |
| [AI Services](../AI_SERVICES_ARCHITECTURE.md), [service configuration](../SERVICE_CONFIGURATION.md) | A catalog service linked to a provider is already the unit of connection discovery and execution. |
| [UserService](../../nyxid-core/src/models/user_service.rs), [UserApiKey](../../nyxid-core/src/models/user_api_key.rs) | Org/person ownership and modern encrypted OAuth tokens already have a canonical home, with per-connection IDs, app source and credential epochs. |
| [Credential resolver](../../backend/src/services/user_credentials_service.rs), [OAuth app source](../../backend/src/services/oauth_app_source.rs) | Managed versus BYO is existing app provenance. Provider readiness currently expects a client secret; signed apps need a real additional variant. |
| [Provider validation](../../backend/src/handlers/providers.rs), [OAuth flow](../../backend/src/services/oauth_flow.rs) | Only secret-post/basic are accepted; a new auth-method string alone cannot implement APEX assertions. |
| [Proxy](../../backend/src/services/proxy_service.rs), [default headers](../../nyxid-core/src/models/default_request_header.rs) | OAuth bearer injection and encrypted sensitive additional headers exist. Matching the application header to the selected OAuth app needs explicit handling. |
| [Token lifecycle](../../backend/src/services/user_token_service.rs) | Modern tokens refresh in place under per-key leases. Missing-refresh-token errors and fallback behaviour need an expiry/reauthorise path for APEX. |
| [Exact approvals](../../backend/src/services/exact_service_approval_service.rs), [approval model](../../nyxid-core/src/models/approval_request.rs) | Request binding, durable claims and uncertain-outcome handling exist; conditional approval policy and plain JSON arguments are not ready to handle required payroll approval privately. |
| [Dispatch registry](../../backend/src/services/service_dispatch_registry.rs), [NyxBot execution](../NYXBOT_SERVICE_EXECUTION.md) | Common dispatch and protected-org gates already exist. Extend them for every APEX agency resource request using managed credentials rather than inventing a second executor. |

Relevant code was compared with the fetched reference commit. The ordinary OAuth
flow, provider validation, app resolver, key models and architecture contracts
were unchanged from the inspected worktree; OAuth-state and proxy changes in
the reference branch were also checked for impact. Repository AGENTS.md directs
new provisioning through `unified_key_service` and treats legacy OAuth stores as
compatibility paths.

## Findings and anti-patterns to avoid

| Priority | Finding | Resolution in the proposal |
| --- | --- | --- |
| High | Earlier design made a custom payroll credential store, enrollment model, roles and dispatcher prerequisites for an API connection. | Reuse ordinary AI Services/provisioning/ACL/token/proxy paths. Keep richer payroll workflow optional and #3169 submission readiness separate. |
| High | Application identity can be confused with employer authority. | Managed OAuth app is shared software identity; each actual consent has its own connection/token. A platform OAuth app must not become one shared government bearer credential. |
| High | APEX's signed-client flow is unsupported by current OAuth readiness/request construction. | Add typed signed-client credentials and assertion generation using the existing encrypted application model and resolver. |
| High | Static app headers can be mixed with a token from another app, environment or owner. | Resolve the API key/client/signing identity as one selected bundle. Enforce final destination and prevent caller/header/app-source overrides. |
| High for submissions | Existing risk/approval modes do not by themselves guarantee Rona's mandatory exact human confirmation, and approval arguments can persist raw payroll. | Reuse and extend existing exact approval/dispatch with protected payloads and an operation-specific confirmation floor before enabling production Submit. |
| High for submissions | Blind retry, pool failover or a fresh logical attempt after a timeout can duplicate effects or change employers. | Pin exact connection and attempt; retain uncertain outcome and prohibit automatic resend. No invented agency idempotency guarantee. |
| Medium | Forcing authorisation per filing is a NYXID policy choice, not an established APEX requirement. | Use documented token scope/lifetime/refresh; keep per-request confirmation separate from OAuth consent. |
| Medium | API key only, client-credentials exchange, or a PEM stuffed in client_secret falsely appears compatible. | Use the actual authorisation-code + PKCE + signed assertion flow. User-facing connection remains simple. |
| Medium | New legacy token shadows create duplicate authority and lifecycle state. | Modern OAuth tokens remain in the existing per-connection UserApiKey record. |
| Medium | Login/OIDC signing keys reused for APEX couple unrelated trust domains. | Dedicated APEX keys/public JWKS, existing key-provider and encryption primitives. |
| Medium | Self-proxying into a new payroll endpoint with an admin key can lose actor/org authority or recurse. | Keep agency traffic on normal authenticated proxy resolution and admit every managed APEX agency resource request at the existing dispatch boundary. |
| Medium | New billing, payroll roles, machines, queues or databases are imposed before the connector works. | Reuse applicable infrastructure; separately specify any requested domain product. No new billing classification is needed merely for OAuth. |

Sensitive encrypted default headers are a supported NyxID mechanism, not an
intrinsic anti-pattern. A reviewed, pinned single-app service can use them safely
with the required authority/destination controls. The selected-app binding is
preferable where credentials rotate or multiple OAuth app sources could exist.
The private signing key is never a resource-request header.

The label AI Service does not require NYXID to own every customer's APEX app or
create an LLM model offering. Managed onboarding is the initial chosen credential
source because the Admin is registering our app. BYO is a separately supported
choice only after signing-key/API-key/registration inputs are implemented.

## Minimal implementation boundary

The existing user journey stays Add service, choose owner, authorise, connected,
then grant an agent access. The provider/app owner supplies callback/JWKS/signing
and egress configuration; customers using that app need not manage those values.
Expired authorisation uses the normal reconnect experience. A configured card
or NyxID service grant is not proof of a particular employer's government role.

Use separate CPF and IRAS catalog rows and separate government-environment
configuration. They may share the same auth implementation and a provider record
where the contract permits it. Do not assume CPF consent authorises IRAS or that
one provider-wide token can be substituted across owners/connections.

The incremental code work is:

1. Typed signed-client auth, method-aware readiness and contextually encrypted
   app credential fields with existing lifecycle/version fences.
2. Public APEX JWKS and registration-compatible callback routing through the
   existing OAuth completion implementation; preserve state/PKCE/owner fences.
3. Selected-app API-key header binding on the common proxy credential path,
   covering destination/override/source pairing and safe no-redirect behaviour.
4. Explicit token expiry/refresh/reconnect semantics, plus approved catalog
   scopes and operation policies. Managed server transport initially.
5. Before real submission: the narrow confirmation/privacy/attempt/receipt
   extensions needed for Rona's requirements on every execution ingress.

The fifth item is not a reason to invent a second OAuth/token system. It is
also not safe to advertise production filing as ready merely because OAuth
connects. Connection tests and real submission acceptance are distinct.

## Verified external facts and limits

[IRAS AIS v2.6](https://file.go.gov.sg/aisapi2-specs.pdf) requires an application
API key and Corppass bearer token. The [APEX OAuth guide](https://file.go.gov.sg/apex-oauth-guide.pdf)
documents PKCE, EC P-256/ES256 assertions, public JWKS and exact HTTPS redirect
matching. It contains older staging examples, so current Approved API contracts
must supply the operative endpoints/audiences. [OSP onboarding](https://www.onestoppayroll.gov.sg/partner-with-us/software-developer/onboarding-steps/)
requires agency access, testing and production authorisation separately.

Public sources do not establish our approval, the exact multi-employer app reuse,
the full current token refresh/revocation rules, sandbox network process or usable
account/CSN claims. Confirm these through the Admin. Record employer metadata
as verified only when the agency evidence supports it. Apply existing org ACLs
and agency permissions rather than claiming arbitrary UEN text proves identity.

## Required implementation evidence

Prove signature/claims/key rotation and ordinary OAuth regression tests; state/
PKCE/callback replay protection; correct expiry without refresh; coherent
app/API-key/token pairing; no caller-controlled destination/header leak; exact
connection isolation, org/agent ACL and revocation across UI/CLI/MCP/NyxBot.
For submission, prove mandatory exact confirmation, encrypted payroll handling,
concurrent/crash/timeout recovery and truthful business/payment outcomes.

Documentation checks verify references and consistency only. No zero-risk or
production-readiness claim follows from this review. Live sandbox tests with
fictitious data and agency production eligibility remain external gates.

## Review provenance

This review replaces the 1 December payroll-product scope after the user's
explicit request for a simpler connector and an architecture/anti-pattern check.
Earlier Opus findings are historical evidence for that earlier scope. Any
independent review of this revised connector design is recorded separately here.

Opus 5.5 (`claude-opus-5-5`, verified from CLI model metadata), session
`1533c3e7-ce1f-4607-ad4e-719522f14232`, reviewed the revised connector proposal
and targeted source files. Its verdict was cleared as a proposed architecture,
not implementation validation, with focused refinements: shared typed auth
across all lifecycle paths, explicit issuing-client provenance, credential-bound
submission admission, authoritative header precedence, one managed signing-key
storage approach, profile-specific expiry and protected approval readers. These
refinements are incorporated in the proposal. Codex checked the external primary
sources; Opus's additional evidence is its direct local code/contract review.

Its follow-up review again cleared the proposed architecture and found no
remaining anti-patterns, with wording refinements subsequently applied to
distinguish NyxID platform Admins from the company Corppass/APEX Admin, align
the single signing-key storage choice, specify resource-request admission,
and distinguish the connector-only policy from later sandbox/production sends.
Implementation tests and live sandbox/OSP evidence remain pending.
