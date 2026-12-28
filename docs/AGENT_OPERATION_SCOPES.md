# Operation scopes

Status: implementation contract. Introduced for specialist agents in 0.42.0 (B1);
extended to ordinary Agent Keys and converged with the permission engine
(`permissions/`, see [Google API permission keys](GOOGLE_API_PERMISSIONS.md)).

An operation scope limits a holder to selected operations within a service it
can already use. Scopes never confer service access; they only narrow it.

## Holders

- **Specialist agents.** `AssistantAgent.operation_scopes` lives beside `grants`,
  keyed by the granted UserService or platform DownstreamService ID. The compiled
  map is mirrored onto every thread ApiKey in the same MongoDB transaction as the
  agent change; creation, turn start, replacement and rotation converge through
  the fenced authority path. NyxBot and other non-specialist keys keep their
  existing behaviour.
- **Ordinary Agent Keys.** General-purpose keys store scopes directly in
  `ApiKey.assistant_operation_scopes`, keyed by UserService ID from the key's
  effective allowlist (or any of the owner's live services for allow-all keys).
  Conversation keys (managed through their agent), scheduled-invocation keys and
  permission-bound keys cannot be scoped this way. Agent Key login children and
  relay tokens inherit the parent's live map; rotation copies it.
  [NyxBot key requests](API_KEY_ISSUANCE.md#nyxbot-key-requests) use the same
  compiler and read classification for initial scopes. The key's first write
  includes the reviewed map at revision one for each restricted connection.

Absence means the whole service; a present empty selection denies every
operation. Removing and re-adding a grant must not silently discard a saved
restriction.

## Compiled contract

A scope holds a monotonically increasing revision, stable ServiceEndpoint IDs
and server-compiled operation rules. Endpoint selections bind the stored
endpoint ID and its method/path contract at selection time; changing an endpoint
cannot silently widen a saved selection. Where no endpoint rows exist, explicit
`ProxyOperationPolicy` rules are permitted: exact method, root-anchored
template, one segment per variable, no globs, no targets, no credential
injection, and no rule-level `inputs` or unknown fields. An explicit rule may
replace one or more single-use `{variable}` segments of a templated spec path
with literals accepted by the default single-segment grammar (same method and
segment count; repeated variables, parameter grammars and targets never match
this way).

Each selected endpoint may also carry **input limits** (`ScopedOperation.inputs`,
type `nyxid_permissions::values::InputRules`), keyed by selected `endpoint_id`
on `OperationSelection.inputs` and evaluated by the same closed rules the Google
permission engine uses:

- `path`: template variables pinned to literal `exact` / `one_of` strings;
- `query`: when present, a closed map: undeclared parameters are refused,
  `required` stops a filter from being dropped, and authentication, method
  override and NyxID routing parameters cannot be declared;
- `body`: when present, a closed JSON schema (`object`, `array`, `string`,
  `integer`, `number`, `boolean`, `exact`, `one_of`; every object closed, bounded depth).

Absent parts stay unconstrained. Limits are validated at save time against the
operation's method and template, and checked by `check_inputs` against the final
request on every transport after `authorize`. For a trusted, live-chat Lark/Feishu
`bitable_media_upload` that requires a body limit, the evaluator uses the supplied
JSON tool arguments. NyxID
checks them before reading the attachment and builds the multipart request from
them. An omitted argument stays absent for the closed schema, including
`file_name`, `size` and `extra` when NyxID supplies their wire values.
Uploads authorized without a body limit keep their existing multipart encoding
and consent inputs. Ordinary multipart requests still fail a JSON body limit.
A request satisfies a scope when
any operation it matches accepts its inputs. Streamed uploads have no buffered
body, so a body limit refuses them. Authoring is through the API or CLI
(`--inputs`); the UI shows a "Value limits" mark and preserves saved limits for
operations that stay selected.

HTTP operation-scope saves (`PUT /api/v1/assistant/nyxagent/agents/{id}/operations/{service_id}`,
`PUT /api/v1/assistant/nyxagent/agents/{id}/guest-operations/{service_id}`, and
`PUT /api/v1/api-keys/{key_id}/operations/{service_id}`) and native
`nyxid__set_agent_operations` / `nyxid__request_agent_operations` /
`nyxid__set_guest_access` reject any unenforced input limit or unsupported field
with HTTP 400 (`validation_error`) before mutating state or advancing the
revision: `inputs` or unknown fields inside `selection.rules[]`, `inputs` paired
with `all_operations: true` or guest level `none`, and `inputs` keys that do not
name a selected `endpoint_id`. Native `nyxid__set_agent_operations` and
`nyxid__request_agent_operations` also
validate the `selection.inputs` dictionary before reading or changing scope
state. Malformed entries return a bounded field path such as
`selection.inputs[0].body: expected path/query/body rules`. The zero-based
index identifies the entry in the decoded input map. Field paths omit
caller-supplied keys and rule values. A failed validation leaves the existing
permission unchanged. The body vocabulary above
is NyxID's tagged `JsonShape` form, rather than standard JSON Schema.

The **contract digest** (`contract_digest`) is a SHA-256 over the compiled
catalog identity and operations, excluding the revision. A selection that
carries `contract_digest` fails with a conflict if it now compiles differently.

[Workspace plans](chat/14-guild.md#workspace-setup-in-chat) and prepared
Agent Keys resolve operations from a connection's mounted specification
the same way. A published stored row with the same method and path supplies
the stable ID. A matching name may break a tie between rows for that route.
If either the instance or its catalog has rows, even inactive ones, a missing
or ambiguous match cannot become an explicit rule. Only a service with no
rows can use the mounted method and path as an explicit rule. A selection
of specific operations must resolve in full.

For workspace setup, specialist grants and prepared keys, each entry in
`endpoint_ids` accepts the operation ID in that inventory, the stable row ID
for the same published method and path, or the exact, case-sensitive operation
name unique within that connection. IDs take precedence. A name never selects
the first of several matches. An ambiguity lists IDs and paths. Spelling
suggestions are for correction only. Resolve a selection to inventory IDs
before review and persistence. Recheck saved IDs and contracts without
interpreting them as new names. Never drop a failed selection or convert it
to whole-service access.

### Decimal number limits

`number` accepts finite JSON numbers, including integers, within inclusive
`minimum` and `maximum` bounds (both signed 64-bit integers). Its
`max_fraction_digits` must be between 0 and 12; the minimum cannot exceed the
maximum. Strings such as `"12.34"` are refused. Use `integer` for dates expressed
as milliseconds.

For example, an Amount property in a closed receipt `fields` object can use:

```json
{"type":"number","minimum":0,"maximum":1000000,"max_fraction_digits":2}
```

Fraction precision is checked on serde_json's canonical decimal representation
of the parsed value, with exponents expanded and insignificant trailing decimal
zeros removed. `12.34` and `12.340` have two fractional digits; `12.345` has three
and is refused by this example. `12.0` and `1e2` have none. `1.5e-3` expands to
`0.0015` and has four. The original byte spelling does not preserve extra
precision after JSON parsing. Bounds are compared as scaled integers so the
inclusive i64 edges do not widen through floating-point conversion.

## Execution and discovery

Every scoped execution must pass the operation scope AND service grants, live
ownership/access, guest access, owner approval, destructive confirmation and
webhook automation policy.

- Raw UUID/slug proxy, LLM provider and gateway, pools (each actual member,
  including fallbacks; pool admission never substitutes for member
  authorization), node-routed proxy, exact-approval redemption, the machine
  gateway, MCP endpoint tools, `nyx__call_tool`, generic proxy calls, Ornn skill
  reads and voice enforce the same rules before service dispatch and billing.
- The pre-resolution preflight checks scopes only when the instance is
  explicitly selected (`_nyxid_via` or a pool member); otherwise the full check
  after resolution applies, so sibling connections to one catalog never
  intersect.
- Voice resolves the selected BYOK connection's identity first, like proxy/LLM.
- MCP endpoint tools enforce stored endpoint identity and the final method/path;
  dynamic instance-spec and generic calls enforce the selected method/path
  contract. Search, list and discovery omit out-of-scope operations. A
  literal-narrowed explicit rule (for example `GET /api/front_door/latest.jpg`)
  reveals the matching templated spec operation (`GET /api/{camera}/latest.jpg`)
  in discovery when every applicable scope allows it, while execution stays
  limited to the saved literal path and refuses any other value before
  downstream dispatch. Refusals name at most 20 allowed operations within 2 KiB
  and never echo arguments.
- Canonicalization reuses `proxy_authorization::CanonicalPath` and the raw URI
  guard on REST routes; LLM routes canonicalize the Axum-decoded path (decoded
  separators, percent signs and controls are rejected). Path case is
  significant, HEAD requires HEAD, method overrides are refused, and forwarding
  uses the matched canonical path.
- For a typed MCP operation, a colon supplied in a path parameter is data.
  Scope and input checks see the decoded value (for example, `event:42`).
  The outgoing segment retains `%3A`. A declared custom-method suffix such
  as `:append` stays literal and must match the selected operation.
  A service with an explicit operation allowlist also applies its own path
  constraints. Raw REST and generic MCP paths follow their existing custom-method grammar.
  Encoded separators, traversal, empty ordinary parameters and a second layer
  of percent encoding are refused.
- Scoped requests and permission-bound requests never follow upstream
  redirects. The HTTP proxy returns the 3xx. The compiled [GitHub job log
  reader](API_DISCOVERY.md#hosted-catalog-overlay-specs) consumes a 302
  privately and makes a separate, bounded download without credentials.
- WebSocket upgrades are denied for any scoped service.
- Services that inject a delegation token are refused for any key holding
  operation scopes: a delegated token carries service/node allowlists but no
  operation limits.
- Oracle tools and Oracle REST submission/attach/extract are refused for keys
  holding operation scopes, because pools have no operation identity.
- SSH has no HTTP operations: SSH services are excluded from key scoping, SSH
  REST routes are human-only, and MCP SSH meta-tools are hidden from scoped keys.

**Granularity.** Scopes and input limits constrain method, path, declared query
parameters and JSON bodies. Operations a service selects through an undeclared
query or body field (RPC-style `?action=…`, GraphQL operation names) are only
limited when the operation declares closed query/body rules.

**Guests and webhooks are turn authority, not scope authority.** Conversation
keys run the guest, guest-approval and webhook checks on raw proxy, LLM and
exact-approval routes whether or not the service is scoped. Without a matching
scoped operation, effects come from the stored endpoint contract, else from the
method (a POST is never a read). Guests may not send method overrides. Guests
never request owner approvals or spend the owner's approval grants. Webhook
calls needing an owner action card must use MCP. Ordinary keys acquire no
database reads for these checks.

Relay tokens intersect their claimed service/node allowlists with the parent
key's live allowlists, so a grant removed from the key stops working
immediately; they also inherit the parent's live operation map.

An already admitted request retains its auth snapshot; subsequent requests see
committed changes. No global scope cache is authoritative.

## Management

Configuration is gated by the default-off, admin-managed runtime feature flag
`assistant:operation-scopes`, resolved for the acting person. While disabled,
writes explain that the feature is not enabled yet and the UI hides the
selector. Enforcement of saved scopes never reads this flag.

Specialists:

- `GET /api/v1/assistant/nyxagent/agents/{id}/operations`,
  `PUT .../operations/{service_id}` (human owner, expected revision).
- NyxBot's `nyxid__set_agent_operations` may narrow immediately. Full access
  can approve widening with an automatic receipt. Auto, Ask every time and
  webhook policies that require confirmation use a one-use owner action card. The card binds the selection's compiled contract digest;
  the model must retry with the refusal's `retry_arguments` plus
  `acknowledgement_id`, and an endpoint change after the card was shown makes
  the retry conflict. The global skip-destructive setting cannot bypass it.
- Specialists cannot change their own scopes; their requests use the
  permission flow with NyxBot as decider and are bound to the contract digest
  computed when the request is raised.

On native `set_agent_operations` and `request_agent_operations`, new explicit
selections also accept unique names and mounted IDs. Resolve them to durable
IDs or explicit rules before the usual revision and widening checks. Remap
input keys with their selections. The guest-only editor continues to require
stored IDs. A confirmed retry uses the canonical selection on the card.
New cards bind the specialist ID. The request and the owner's decision show
the routes from the same compilation that supplies the contract digest.
The write checks that digest even for automatic approval in Full access.

After granting a service, read it with unfiltered `get_agent_operations` to
completion. Copy the service's `expected_revision` (or `revision` on older
replicas) to `selection.expected_revision`. Choose `operations[].endpoint_id`
or the exact unique name. When narrowing, omit `all_operations` and send
the saved `inputs` for each retained endpoint. Query rules accept `exact`,
`one_of`, `max_integer` and `max_length`. Path rules accept literal strings
through `exact` and `one_of`. A first unrestricted grant starts at revision
zero. Installing a selection with a first grant sets revision one.
Regranting can retain an earlier revision and limits.

Native set and request errors retain the public `error` class. Validation
and conflict responses carry a safe `message` and a stable `details.reason`.
For a stale scope revision or changed reviewed contract, `details` includes
`expected_revision` and `current_revision` from validation. Use
`retry_tool` and `retry_arguments` for a fresh unfiltered read, then review
the selection before resubmitting. The returned
revision alone cannot establish the owner's intent. A pending widening card
carries its own `retry_arguments` for the approved selection. Actions records
the closed failure reason and shows each later save as a separate attempt.

Agent Keys:

- `GET /api/v1/api-keys/{key_id}/operations`,
  `PUT /api-keys/{key_id}/operations/{service_id}` on the human-only key router.
  Personal keys require their owner; org keys require org write access, with
  member resource ACLs applied to listed services. The stored scope revision
  fences concurrent writers. A human owner may widen directly.
- UI: the key detail page's **Service operations** card.
- CLI: `nyxid api-key operations <key>` lists; add `--service <slug|id>` with
  `--allow-endpoint <id>…`, `--allow METHOD:/path…`, `--deny-all` or `--all`,
  and optionally `--inputs <file.json>` keyed by operation ID.

Widening detection compares the whole compiled operation: an identical entry
covers; otherwise only replacing a single-use, unconstrained variable with a
literal it matches, or adding input limits, narrows. Renaming variables,
changing parameter grammars, narrowing a repeated variable, or changing or
removing input limits widens.

Audits contain holder/service/endpoint IDs, revisions and counts only
(`assistant_agent_operations_changed`, `api_key_operations_changed`). No request
bodies, tool arguments, input-limit values, secrets or credential material.

## GitHub Agent Key

Give an ordinary Agent Key the `proxy` scope and allow only the selected
GitHub OAuth or PAT connection. As the owner, read
`GET /api/v1/api-keys/{key_id}/operations`. Find that connection's
`service_id` and `revision`. Match the [GitHub operations](API_DISCOVERY.md#hosted-catalog-overlay-specs)
to the connection's `operations[]` by method and path.

| Placeholder for the returned endpoint ID | Operation | Method and path under `/repos/{owner}/{repo}` |
| --- | --- | --- |
| `<pr>` | `get_pull_request` | `GET /pulls/{pull_number}` |
| `<checks>` | `list_check_runs_for_ref` | `GET /commits/{ref}/check-runs` |
| `<merge>` | `merge_pull_request` | `PUT /pulls/{pull_number}/merge` |

**Without merging**, save this selection with
`PUT /api/v1/api-keys/{key_id}/operations/{service_id}`. Replace the ID
placeholders in both places and use the current revision. The key can read
PRs and check runs only in `octo/example` and `octo/site`. Repeat both path
limits on every selected ID. Independent owner and repo lists allow every
combination of those values.

```json
{
  "expected_revision": 0,
  "all_operations": false,
  "endpoint_ids": ["<pr>", "<checks>"],
  "inputs": {
    "<pr>": {
      "path": {
        "owner": {"type": "exact", "value": "octo"},
        "repo": {"type": "one_of", "values": ["example", "site"]}
      }
    },
    "<checks>": {
      "path": {
        "owner": {"type": "exact", "value": "octo"},
        "repo": {"type": "one_of", "values": ["example", "site"]}
      }
    }
  }
}
```

**With merging**, read the revision again, retain both read IDs and their
limits, add `<merge>` to `endpoint_ids` and add this entry to `inputs`.
Replace `<checked-head-sha>` with the exact reviewed `head.sha`. This grant
allows only a squash merge of PR 7 in `octo/example` at that head. Path
limits use strings even for a numeric PR number.

```json
{
  "<merge>": {
    "path": {
      "owner": {"type": "exact", "value": "octo"},
      "repo": {"type": "exact", "value": "example"},
      "pull_number": {"type": "exact", "value": "7"}
    },
    "body": {
      "type": "object",
      "required": ["sha", "merge_method"],
      "properties": {
        "sha": {"type": "exact", "value": "<checked-head-sha>"},
        "merge_method": {"type": "exact", "value": "squash"}
      }
    }
  }
}
```

The same key works at `POST /mcp` and `/api/v1/proxy/s/{slug}/…`. Use the
connected instance's slug on the proxy. For example, a connection named
`personal` exposes `personal__list_check_runs_for_ref` on MCP and
`GET /api/v1/proxy/s/personal/repos/octo/site/commits/heads/feature/x/check-runs`
on the proxy. The UUID proxy route takes the catalog ID. To select the
connection explicitly there, pass `?_nyxid_via={service_id}`.
The proxy checks the concrete method, path and saved inputs. It does not
apply MCP's required merge fields by itself. The closed body above enforces
both fields on both routes and rejects a different head. GitHub still checks
the current head and the connected account's rights. An administrator's
account may merge past the repository's rules.

When choosing other read operations, check their path templates. For
example, the multi-segment `ref` on `get_commit` also matches a concrete
`/commits/{sha}/status` or `/commits/{sha}/check-runs` path on the proxy.
For access to a single commit, add an exact `ref` limit for that SHA.

**Publish one commit for multiple files.** Select `get_ref`, `get_git_commit`,
`create_tree`, `create_commit` and `update_ref`. Include `create_blob` for
binary data. Apply the same owner and repository limits to every selection.
The typed ref update and the scoped HTTP route accept only a JSON object
containing `sha` and no query parameters. The shared path limit evaluator
does not accept a slash in an exact value, so it cannot pin
`ref` to `heads/feature/x`. An exact SHA body limit can pin the target commit.
Chat can check branch protection only with permission for `get_repo` and
`list_branches`. Without those reads the update asks like a merge.

**Start only one workflow.** For a separate key select only the endpoint ID
for `POST /repos/{owner}/{repo}/actions/workflows/{workflow_id}/dispatches`.
This example permits only `ci.yml` in `octo/example` with `ref` equal to
`dev`. It allows the `return_run_details` boolean that MCP adds by default.
The closed body excludes workflow inputs. GitHub resolves the ref, which
can name a branch or tag. The key pins its spelling, not a commit.

```json
{
  "expected_revision": 0,
  "endpoint_ids": ["<dispatch>"],
  "inputs": {
    "<dispatch>": {
      "path": {
        "owner": {"type": "exact", "value": "octo"},
        "repo": {"type": "exact", "value": "example"},
        "workflow_id": {"type": "exact", "value": "ci.yml"}
      },
      "query": {},
      "body": {
        "type": "object",
        "required": ["ref"],
        "properties": {
          "ref": {"type": "exact", "value": "dev"},
          "return_run_details": {"type": "boolean"}
        }
      }
    }
  }
}
```

**Reject only selected deployments.** For a different key use just the ID for
`POST /repos/{owner}/{repo}/actions/runs/{run_id}/pending_deployments`.
The example permits rejection for environment IDs 31 and 33 in one
repository. Each array entry must match. An approval or even one other
ID fails before dispatch. To allow either decision, use
`{"type":"one_of","values":["approved","rejected"]}` for `state`.
Reading pending deployments requires its own GET selection.

```json
{
  "expected_revision": 0,
  "endpoint_ids": ["<review>"],
  "inputs": {
    "<review>": {
      "path": {
        "owner": {"type": "exact", "value": "octo"},
        "repo": {"type": "exact", "value": "example"}
      },
      "query": {},
      "body": {
        "type": "object",
        "required": ["environment_ids", "state", "comment"],
        "properties": {
          "environment_ids": {
            "type": "array",
            "max_items": 2,
            "items": {"type": "one_of", "values": [31, 33]}
          },
          "state": {"type": "exact", "value": "rejected"},
          "comment": {"type": "string", "max_length": 200}
        }
      }
    }
  }
}
```

## Receipt-Bot recipe

This example restricts the managed Lark Base receipt-write workflow using the
published field-list and managed-create operations. The connection and rollout
guide is [Lark Base](site/cli/guides/connect-a-service.md#lark-base).

Grant one Lark/Feishu UserService to a specialist, then select only
`bitable_fields_list` and `bitable_record_create_with_attachments`. A grant
still supplies service access; this scope only narrows it. Do not grant plain
`bitable_record_create` or standalone `bitable_media_upload` to this specialist.
The composite's internal field reads/uploads/create run under its managed
guard, so it does not need those child operations as separate grants.

First read the table's field definitions and current options with
`bitable_fields_list`. The example uses Base `bascnReceiptApp`, table
`tblReceipts`, select options `Expense`/`Refund` for `Type` and `1234`/`5678`
for `Card Number`, a UTC date in 2026 as integer milliseconds, Amount between
0 and 1,000,000 with at most two decimal places, and the attachment field
`Receipt Photos`. Replace these values with the owner's exact schema and
policy. A newly added dropdown option requires an explicit scope change; the
agent cannot invent options.

Identify the two operations through catalog/MCP discovery, then read
`GET /api/v1/assistant/nyxagent/agents/{agent_id}/operations` as the human
owner. Find the granted UserService and match each operation's method/path
to the returned scope options to obtain its endpoint ID. The options include
method, path, and summary; they do not expose operation names. Endpoint IDs
are the returned server IDs, not operation-name strings. In the following
selection, replace
`<fields-endpoint-id>` and `<composite-endpoint-id>` everywhere, including the
`inputs` object keys. Replace `expected_revision: 0` with that service's current
revision. Save the resulting JSON with:

```http
PUT /api/v1/assistant/nyxagent/agents/{agent_id}/operations/{service_id}
Content-Type: application/json
```

```json
{
  "expected_revision": 0,
  "all_operations": false,
  "endpoint_ids": ["<fields-endpoint-id>", "<composite-endpoint-id>"],
  "inputs": {
    "<fields-endpoint-id>": {
      "path": {
        "app_token": {"type": "exact", "value": "bascnReceiptApp"},
        "table_id": {"type": "exact", "value": "tblReceipts"}
      }
    },
    "<composite-endpoint-id>": {
      "path": {
        "app_token": {"type": "exact", "value": "bascnReceiptApp"},
        "table_id": {"type": "exact", "value": "tblReceipts"}
      },
      "body": {
        "type": "object",
        "required": ["fields", "attachments"],
        "properties": {
          "fields": {
            "type": "object",
            "required": ["Type", "Card Number", "Date", "Amount"],
            "properties": {
              "Type": {"type": "one_of", "values": ["Expense", "Refund"]},
              "Card Number": {"type": "one_of", "values": ["1234", "5678"]},
              "Date": {"type": "integer", "minimum": 1767225600000, "maximum": 1798761599999},
              "Amount": {"type": "number", "minimum": 0, "maximum": 1000000, "max_fraction_digits": 2}
            }
          },
          "attachments": {
            "type": "object",
            "required": ["Receipt Photos"],
            "properties": {
              "Receipt Photos": {
                "type": "array",
                "max_items": 10,
                "items": {"type": "string", "max_length": 128}
              }
            }
          }
        }
      }
    }
  }
}
```

Every `object` in this vocabulary is closed without an
`additionalProperties` keyword. This selection refuses missing fields,
unknown fields or top-level properties, unknown dropdown options, a different
Base/table, Amount `12.345`, and more than ten photo IDs. Amount `12.34` is a
number, not a quoted string. The scope vocabulary's `array` has a maximum but
no minimum length; the managed composite separately refuses empty photo
arrays, repeated IDs/content, incomplete inbound photo sets, and inaccessible uploads
before any provider call. The required `Receipt Photos` property makes an
empty `attachments` object fail the scope itself.

An ordinary Agent Key's equivalent management routes are
`GET /api/v1/api-keys/{key_id}/operations` and
`PUT /api/v1/api-keys/{key_id}/operations/{service_id}`, using that key's own
endpoint IDs and revision. The CLI can apply the same input map to an ordinary
key after saving the JSON object's `inputs` value as `receipt-inputs.json`:

```bash
nyxid api-key operations <key-id> --service <user-service-id> \
  --allow-endpoint <fields-endpoint-id> \
  --allow-endpoint <composite-endpoint-id> \
  --inputs receipt-inputs.json
```

This demonstrates scope management only: an ordinary Agent Key cannot execute
chat attachment writes. For the working Receipt-Bot, use the specialist's
scope endpoint above; its live owner conversation key inherits the saved
scope. The specialist's grants UI and the Agent Key **Service operations**
card can select operations and retain existing input limits, but cannot author
this nested JSON. Configuration requires `assistant:operation-scopes` for the
acting person; execution also needs `assistant:attachment-writes` and a live,
non-guest owner turn. Upgrade all replicas before saving the Number rule.

Success returns `{record_id, already_created:false}`; an authorized identical
replay returns `{record_id, already_created:true}`, even after credential
rotation. Active writes report `in progress; try again shortly`. For
`uncertain`, follow `outcome unknown; check the Base; NyxID will not create it
again`. Never call plain create or standalone upload to evade that decision.
A succeeded-photo conflict names the existing record and directs field changes
to `bitable_record_update`. An incomplete source set reports `N of M photos
from that message could not be read; ask the owner to resend`. Definite
non-application releases reservations; `failed_definite` / `not_sent` proves
the create request did not leave NyxID, permitting one create on a corrected
new call. See the guide for all outcomes, the 400-day protection horizon, and
[compatibility](#compatibility) for scope removal before rollback.

## Relationship to permission-bound keys

Permission-bound keys (`purpose: permission_bound`) remain an immutable,
single-connection pilot with their own ingress and existing personal Google/Drive
adapters. Both systems share the input-rule evaluator
(`permissions/src/values.rs`). Operation scopes and input limits are access
ceilings; they do not themselves supply affirmative execution consent.

The [execution permission contract](EXECUTION_PERMISSIONS.md) (#2193) adds an
optional versioned `ApprovalGrant.execution`, server-only task references, a
pure coverage/validity/binding evaluator, and reader fields for native policy
indirection and separately authored mandatory org review. The default-off
`permissions:execution-v1` flag is readiness-gated. This step enables no new
writer or dispatch behavior, does not fold `/permission-execution` into `/proxy`,
and does not extend resource adapters. Existing keys, scopes, service approvals,
Full/Auto/Ask behavior and exact/durable claims retain their contracts. The
contract names exactly three prompt floors that future integration may satisfy;
webhook, Machine, sign-in, delegation, org-instruction/mandatory and guest gates
remain separate.

## Compatibility

Legacy missing fields deserialize to empty maps or `None`, preserving
whole-service grants. **Upgrade every auth/proxy/MCP replica before enabling the
flag or saving Agent Key scopes or input limits**: older binaries ignore
`inputs` (under-enforcing), and refuse scoped Agent Keys on raw proxy and LLM
routes because they require a live conversation. Rollback starts by disabling the flag; existing scopes remain enforced by
current binaries, so remove scopes (or the keys/specialists holding them) before
returning traffic to old binaries. Older writers of `grants` cannot erase
sibling scopes.

**Upgrade all replicas before saving a scope that uses `number`**
(`JsonShape::Number`). A previous enum reader cannot deserialize this variant;
the typed API-key load fails closed instead of discarding the input limits or
falling back to unrestricted access. This may surface as an authentication or
database error on an old replica. Remove every Number scope, including its
compiled copies on keys, before rolling back to a binary without this variant.

Scopes contain no person-specific ownership assumptions; execution and billing
remain the acting person's.

Execution-permission dispatch (default-off #2194 Phase A) can satisfy only the
three eligible discretionary floors for a fully covered, exact actor/account
operation. Operation and input scopes remain ceilings and always run first.
Eligible assistant MCP/proxy gaps use one requester-private permission card
and exact retained-effect resume (#2195 Part A); other gaps keep existing cards.
Activation is per-person only and requires reader, dispatch and authoring readiness; see
[the execution contract](EXECUTION_PERMISSIONS.md#dispatch-integration-2194-phase-a).

## Native discovery pagination (#2271)

`nyxid__get_agent_operations` keeps `subagent` required and `guests` optional,
and adds optional `service_id`, `limit` (1–50, default 20), and `cursor`.
`service_id` is the exact granted connection or platform-service ID, not a
catalog alias or a slug. An unavailable or ungranted filter returns an empty
complete view; it never resolves arbitrary service IDs. The existing live
owner/organization maintenance checks, specialist self-only rule and shared/
guest exclusions apply on every page. This is management discovery within the
agent's grants, not permission to execute every listed operation.

The response retains `services` and its fields and adds `snapshot`, `offset`,
`count`, `total`, `complete`, `truncated`, `next_cursor`, and `continuation_hint`.
Each service carries `page: {offset, count, total, complete}`. Page units are
parallel slices of `operations`, selected `endpoint_ids`, explicit `rules`,
and the ordered `inputs` map. A service with no entries occupies one unit.
The service's `page.complete` means this page contains that entire service;
top-level `complete` means there are no further pages in the discovery view.
`total` counts these units, not only operations. Services sort by ID and
operations by endpoint ID; selected IDs, rules and input keys have stable order.
Append the three arrays and merge input keys for each service across pages.
Do not interpret an empty partial array as an empty selection, or call
`set_agent_operations` until all pages of the same snapshot are collected.

Continue with `cursor=next_cursor`, retaining the same `subagent`, `service_id`
and `guests`; `limit` may change. A page automatically shrinks to fit 9,200
UTF-8 bytes including the second JSON escaping layer in MCP text content,
below NyxAgent's 10,000-character projection and byte-oriented context budget.
Nothing is clipped. A single operation, summary, path or saved rule that
cannot fit yields a bounded error directing the user to Operations settings;
no complete selection is claimed. REST keeps its full authorized response.

The v1 cursor is a versioned view locator, not a bearer capability: it binds
actor, conversation key, conversation, calling agent, target agent, guest mode,
filter and the complete sorted view. No result cache or new collection is
introduced. Every read rebuilds the live authorized view. Changes between
pages return `discovery_snapshot_changed` with instructions to discard earlier
pages and restart without `cursor`; no acknowledgement is required. Concurrent
changes during a read may make the next page conflict; clients never silently
combine versions. Cursor offsets are untrusted and bounded, and cannot bypass
live authorization. Metadata diagnostics contain row counts and byte lengths
only, never descriptions, paths, input values or cursors.

The additional parameters and response fields are additive. Old replicas
reject the new parameters under their existing closed schema and retain the
old unpaged result; upgrade all serving replicas before relying on pagination.
No stored model, execution policy or permission is changed by discovery.

### Filter or save read-only operations

To narrow a newly granted specialist connection in one MCP call, pass the
exact granted service ID to `nyxid__set_agent_operations`.

```json
{
  "subagent": "merchant",
  "service_id": "<granted connection ID>",
  "selection": {"expected_revision": 0, "read_only": true}
}
```

Use the current revision for a previously edited service. The save transaction
selects active, published endpoint IDs with the same HTTP/catalog effect class
as a read action card. A GET can be marked as changing. A POST needs a trusted
read contract to qualify. Method, catalog marks and the request's default
effects determine the class. The operation's name and summary have no effect.
An operation whose path no rule can express, such as `/{Sid}.json`, is left out.

A restricted specialist keeps only its previously selected read IDs and their
saved input limits. A changed contract that would widen access causes a conflict.
The shorthand excludes explicit path rules and services without matching stable
endpoints receive an empty selection. More than 256 matching IDs fails the save.
Later publications require an explicit scope edit to join a saved selection.
Existing configuration, guest, sharing, webhook approval and Number rollout
requirements apply. A webhook card binds the compiled contract digest.

After saving, independently read back the same service with unfiltered
`get_agent_operations`, following its snapshot to completion. Check the saved
revision, selected IDs and input limits. Verify a known private skill pin with
the [targeted live pin reader](AGENT_SKILLS.md#packages-and-disclosure). Recover
missing read output without issuing setup writes again; incomplete source or
unverified saved state leaves onboarding explicitly incomplete. A large input
skill does not expand the authored-draft size or format limits.

For an inventory, pass `effect_class` to `nyxid__get_agent_operations` with
`read`, `change`, `sensitive` or `destructive`. For service endpoints the
current classifier emits read, change and destructive. Sensitive can return
an empty inventory. Keep the filter on every cursor call. Each service shows
only matching published endpoints and their selected IDs and inputs. For a
complete editable selection including explicit rules, omit `effect_class`.
Replicas with the older MCP schema reject the new arguments. The saved snapshot
uses the existing explicit scope format on every replica.
