# Opus 5.5 review: Singapore payroll filings

Historical scope: this review concerns the initial payroll-workflow proposal.
The [current connector proposal](sg-payroll-filings.md) and
[architecture review](sg-payroll-ai-service-review.md) define the scope after
the user requested a simpler AI Services connection. The conclusions below
are not an approval of those later changes. The [implemented prototype guide](../APEX_CONNECTOR_PROTOTYPE.md)
supersedes this review's runtime status and records local acceptance evidence.

Date: 1 December 2026.
Issue: [NyxID #3169](https://github.com/ChronoAIProject/NyxID/issues/3169).
Companion: [proposed implementation plan](sg-payroll-filings.md).
The later OSP onboarding alignment is a source-based supplement, distinguished
from the original Opus-reviewed conclusions below.

## Review provenance

The user requested convergence between Codex and Opus 5.5 in this session.
Codex invoked the installed Claude CLI with the explicit model
`claude-opus-5-5`. Both review results reported that exact canonical model,
successful completion and no tool permission denials. The reviewer had only
Read, Glob and Grep tools, with external MCP tools excluded. It did not edit
code or configure credentials, providers, deployments or GitHub protections.

Round one independently inspected the existing OAuth, encrypted default headers,
organisation scopes, proxy, exact approval and managed-execution code. Round two
reviewed Codex's challenges and the newly retrieved official APEX OAuth guide.
The reviewer accepted the corrections below and reported no remaining design
disagreement. A third review inspected the written artifacts and returned
“Approved” with no material blocker. Its recommended clarifications are included
in the plan: initial NyxBot-only tool scope, live acting-person checks, guest
exclusion, a dedicated callback/PKCE boundary, durable encrypted authorisation
across replicas, and explicit reauthorisation by the same human confirmer.

## Agreed conclusions

1. The requested feature needs backend authentication and filing-workflow code.
   A simple managed OAuth provider row cannot implement it.
2. Use a module inside the existing NyxID backend. No separate deployable service,
   database or queue product is justified by the established requirements.
3. Keep government tokens in the filing domain. Do not expose them as ordinary
   `user_api_keys` or a raw government submission service. This is a conservative
   NyxID design choice, not a documented agency ban on token renewal/reuse.
4. Reusable NyxBot tools can prepare, report status, request review and execute an
   already confirmed immutable filing ID. The human creates authorisation; the
   server executes. Model text and arbitrary tool arguments cannot create or
   widen the permit. An execute retry returns the same attempt.
5. A catalog offering, if introduced, targets the bounded NyxID workflow and
   preserves the caller's employer authority. Publishing a raw government Submit
   overlay would create an alternative filing path around the intended review.
6. The final-request APEX API key plus bearer token can use existing secret/header
   primitives. Token acquisition is a different capability: the documented APEX
   flow requires signed client assertions not implemented by generic outbound
   OAuth. Existing ES256 cryptography can be reused after the contract is verified.
7. Generic approval machinery is a useful reference for binding and dispatch
   fences, but its policy bypasses and plain JSON argument storage do not provide
   the required encrypted payroll review workflow. `managed_execution_service`
   implements platform-billing admission, not payroll execution.
8. Keep package review, government authorisation, network attempts, official
   agency results and CPF payment independent. A validation response, HTTP 200
   or accepted CPF filing does not prove a completed payment.
9. A lost response after send can represent a successful filing. Preserve
   unknown outcomes and reconcile before retrying; never automatically resend
   accepted chunks or an uncertain attempt.

## Corrections resolved during convergence

- **Government requirement versus NyxID design:** the initial review described
  per-filing authorisation too categorically. Current evidence does not establish
  whether refresh, reuse or multi-employer authorisation is permitted. The plan
  explicitly treats confinement as our design and leaves protocol details open.
- **Catalog fit:** reuse across the NyxID network remains possible through bounded
  workflow operations. The objection concerns direct raw-government forwarding,
  not a blanket prohibition on a discoverable connector.
- **Agent execution:** an agent may request an already authorised exact execution;
  it must not authorise itself. A human need not personally send the HTTP request.
- **Approval bytes:** validation and submission have different payloads. Approval
  binds the final submission, warning choices and ordered chunk digests; an
  approval of the validate-only body is insufficient.
- **Authentication sequencing:** validate-only still requires government
  authorisation. Reauthentication may be necessary after validation. Payload
  confirmation and proof of current employer authority are separate bindings.
- **Additional controls:** step-up authentication and a default-off rollout are
  possible NyxID controls, not established agency mandates. The byte interpretation
  of the agency's size limit is an acceptance question, not an assumed binary unit.

## Implementation disposition

Both reviewers recommend documentation changes at this stage rather than
speculative runtime hooks, provider seeds, callable overlays or unused scaffolding.
The missing contracts are the current APEX auth/JWKS details, CPF API details,
reliable employee schema/validation annex and approved payroll input/versioning.
Application ownership and signing-key custody also need a concrete decision.

The older official APEX OAuth guide establishes the client-assertion gap, but its
staging hostnames and the current AIS resource hostnames differ. That difference
needs resolution; it is not evidence that either document is incorrect. Sandbox
credentials alone are not a reason to postpone offline implementation once the
protocol and input contracts are established.

The implementation plan records proposed file boundaries, external prerequisites
and offline/sandbox acceptance checks. No backend feature or working government
connection is claimed by these documentation changes.

## Official onboarding supplement

After the original review, the user supplied the OSP software-developer
onboarding page. Codex checked all six steps and the linked Resource Room, and
retrieved the public CPF API DOCX (v1.0, 16 January 2025) and file specification.
The prior statement that the CPF contract was unavailable is too broad: public
references are available, while the approved version and sandbox subscription
still need verification.

The revised plan maps the official stages, contact channel and connectivity
checks, separates customer-service and internal-pilot delivery, and treats the
annual AIS validation dates independently from OSP account/sandbox onboarding.
It also describes signed-client authentication as a reusable capability consumed
by the filing adapter rather than an entirely separate OAuth implementation.

The current OSP page identifies the sandbox OAuth base. Its linked consumer
authentication guide still returns 403 in this research environment. Successful
retrieval of an onboarding page or specification does not establish an account,
subscription or live filing result.

Opus 5.5 reviewed the supplement and approved it after the plan explicitly
confined the reusable signing component and managed OSP application credentials
to the filing adapter. This prevents generic setup from reusing those credentials
outside review, without imposing a blanket restriction on unrelated government
APIs or credentials acquired independently. The supplemental review also
confirmed that CPF payment mode and deduction date belong in the final approval.
