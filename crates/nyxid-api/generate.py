"""Generate the Rust management client from the server's OpenAPI document.

Usage: python3 generate.py [--check] < openapi.json
Use management operations and the account reads described in account_reads.
"""
import argparse
import difflib
import hashlib
import json
import re
import subprocess
import sys
from pathlib import Path

OUT = Path(__file__).with_name("src") / "wire.rs"
ROOT = "#/components/schemas/"
METHOD_NAMES = {
    "list_keys": "provision_and_list_keys",
    "get_archived": "get_archived_keys",
    "get_history": "get_key_history",
    "clear": "clear_key_monitoring",
    "monitoring_get": "get_key_monitoring",
    "save": "save_key_monitoring",
    "probe": "probe_key_monitoring",
    "validate": "validate_key_monitoring",
    "read": "read_consent_disclosure",
    "rotate_key": "rotate_api_key",
}


def has_default(ty):
    return ty in {"String", "u64", "i64", "bool", "f64", "Secret", "Value"} or ty.startswith(
        ("Option<", "Vec<", "BTreeMap<"))


def pascal(name):
    return "".join(s[:1].upper() + s[1:] for s in re.split(r"[^a-zA-Z0-9]", name))


def ident(name):
    if not re.fullmatch(r"[A-Za-z_][A-Za-z_0-9]*", name):
        raise ValueError(f"Unsupported field name {name}")
    if name in {"type", "match", "ref", "async", "loop", "move", "use", "in", "enum", "box", "gen"}:
        return "r#" + name
    return name


def ref(schema):
    path = schema["$ref"]
    if not path.startswith(ROOT):
        raise ValueError(path)
    return ident(path[len(ROOT):])


def nonnull(s):
    kind = s.get("type")
    if isinstance(kind, list) and "null" in kind:
        value, = [x for x in kind if x != "null"]
        return dict(s, type=value), True
    for op in ("oneOf", "anyOf"):
        if any(x.get("type") == "null" for x in s.get(op, [])):
            value, = [x for x in s[op] if x.get("type") != "null"]
            return value, True
    return s, False


def account_reads(document):
    """Supply missing management metadata until these GETs are in server OpenAPI."""
    paths = document["paths"]
    schemas = document["components"]["schemas"]
    account = ["user_session", "oauth_client"]
    org = account + ["api_key"]
    rollout = ["oauth_management_rollout"]
    delegated = ["delegated_account_read"]

    me = paths["/api/v1/users/me"]["get"]
    me.setdefault("x-nyxid-credentials", org)
    me.setdefault("x-nyxid-conditions", rollout + delegated + ["api_key_requires_identity_view"])
    me.setdefault("x-nyxid-open-response-values", True)

    # Mirror handlers/{users,orgs,admin_service_accounts}.rs. They serialize
    # nullable fields even when empty. In particular, a missing revoked_at
    # must never be decoded as evidence of an active membership.
    string = {"type": "string"}
    flag = {"type": "boolean"}
    number = {"type": "integer"}
    count = {"type": "integer", "minimum": 0}
    strings = {"type": "array", "items": string}

    def nullable(schema):
        return {"oneOf": [{"type": "null"}, schema]}

    def model(name, /, **fields):
        if name in schemas:
            raise ValueError(f"Use the server schema for {name} and remove its local definition")
        schemas[name] = {"type": "object", "required": list(fields), "properties": fields}
        return {"$ref": ROOT + name}

    def get(path, operation, body, credentials, conditions):
        item = paths.setdefault("/api/v1/" + path, {})
        if "get" in item:
            raise ValueError(f"Use the server operation for GET {path} and remove its local definition")
        item["get"] = {
            "operationId": operation,
            "x-nyxid-credentials": credentials,
            "x-nyxid-conditions": conditions,
            "x-nyxid-open-response-values": True,
            "parameters": [{"name": name, "in": "path", "required": True, "schema": string}
                           for name in re.findall(r"{(\w+)}", path)],
            "responses": {"200": {"content": {"application/json": {"schema": body}}}},
        }

    user = model("AccountAuthorizationEvidenceResponse", id=string, is_active=flag,
                 mfa_enabled=flag, display_name_length=nullable(count),
                 avatar_url_length=nullable(count), updated_at=string)
    get("users/me/authorization", "get_account_authorization", user, account, rollout + delegated)
    row = model("OrgListItem", id=string, slug=string, display_name=nullable(string),
                avatar_url=nullable(string), contact_email=nullable(string),
                your_role=string, created_at=string)
    listing = model("OrgListResponse", orgs={"type": "array", "items": row})
    get("orgs", "list_orgs", listing, org, delegated)
    detail = model("OrgAuthorizationEvidenceResponse", id=string, your_role=string,
                   member_count=count, is_primary=flag, active_invite_count=count,
                   remote_credential_integrity_verification_opt_out=flag,
                   created_at=string, updated_at=string)
    get("orgs/{org_id}/authorization", "get_org_authorization", detail, org, delegated)
    member = model("MemberAuthorizationEvidenceResponse", membership_id=string,
                   user_id=string, role=string, scope_source=string,
                   allowed_service_ids=nullable(strings), effective_allowed_service_ids=nullable(strings),
                   created_at=string, revoked_at=nullable(string))
    get("orgs/{org_id}/members/{member_id}/authorization", "get_member_authorization",
        member, org, delegated)
    grant = model("CurationGrantResponse", id=string, service_ids=strings,
                  ornn_proxy_service_id=nullable(string), issued_by=string, issued_at=string,
                  expires_at=nullable(string), max_writes=number, window_seconds=number,
                  window_started_at=string, writes_used=number)
    service = model("ServiceAccountItem", id=string, owner_id=string, purpose=string,
                    is_active=flag, catalog_scope_authorized=flag, platform_protected=flag,
                    credential_generation=number, curation_grant=nullable(grant),
                    name=string, description=nullable(string), client_id=string,
                    secret_prefix={"type": "string", "x-nyxid-secret": True},
                    allowed_scopes=string, role_ids=strings, rate_limit_override=nullable(count),
                    created_by=string, created_at=string, updated_at=string,
                    last_authenticated_at=nullable(string))
    get("admin/service-accounts/{sa_id}", "get_service_account", service, account,
        rollout + ["platform_or_owning_org_admin_read"])


class Generator:
    def __init__(self, document):
        account_reads(document)
        self.schemas = document["components"]["schemas"].copy()
        self.contract = {}
        self.pending = set()
        self.generated = {}
        self.methods = {}
        for path, item in sorted(document["paths"].items()):
            for verb, op in sorted(item.items()):
                if "x-nyxid-credentials" in op:
                    self.contract[path, verb] = op
                    self.operation(path, verb, op)
        while self.pending:
            name = min(self.pending)
            self.pending.remove(name)
            if name not in self.generated:
                self.generated[name] = self.model(name, self.schemas[name])

    def rust(self, schema, sensitive=False):
        sensitive |= schema.get("x-nyxid-secret", False)
        s, nullable = nonnull(schema)
        kind = s.get("type")
        if "$ref" in s:
            ty = ref(s)
            self.pending.add(ty)
        elif kind == "array":
            ty = f'Vec<{self.rust(s["items"], sensitive)}>'
        elif kind == "string":
            ty = "Secret" if sensitive else "String"
        elif kind == "integer":
            ty = "u64" if s.get("minimum") == 0 else "i64"
        elif kind == "boolean":
            ty = "bool"
        elif kind == "number":
            ty = "f64"
        elif kind == "object" and isinstance(s.get("additionalProperties"), dict):
            ty = f'BTreeMap<String, {self.rust(s["additionalProperties"], sensitive)}>'
        elif not (set(s) & {"type", "oneOf", "anyOf", "allOf", "properties"}) or kind == "object" and not s.get("properties"):
            ty = "SecretJson" if sensitive else "Value"
        else:
            raise ValueError(f"Unsupported type {s}")
        return f"Option<{ty}>" if nullable else ty

    def fields(self, name, s, query=False, tag=None, variant=False):
        required = set(s.get("required", []))
        lines = []
        for key, field in sorted(s.get("properties", {}).items()):
            if key == tag:
                continue
            ty = self.rust(field)
            if query and ty.startswith("Option<"):
                ty = ty[7:-1]
            if name == "OperationJsonShape" and key == "items":
                ty = f"Box<{ty}>"
            if key not in required:
                ty = f"Option<{ty}>"
                lines.append('#[serde(default, skip_serializing_if="absent", deserialize_with="present")]')
            elif ty.startswith("Option<") or ty in {"Value", "SecretJson"}:
                lines.append('#[serde(deserialize_with="required")]')
            visibility = "" if variant else "pub "
            lines.append(f'{visibility}{ident(key)}: {ty},')
        if not query and not variant and s.get("additionalProperties") is not False:
            # Response additions must survive round trips, including new capabilities.
            ty = "Secret" if s.get("x-nyxid-secret") else "Value"
            lines.append(f'#[serde(flatten)] pub extra: BTreeMap<String, {ty}>,')
        return "\n".join(lines)

    def model(self, name, s):
        options = s.get("oneOf", s.get("anyOf"))
        derive = "#[derive(Clone, Serialize, Deserialize)]"
        if options:
            if all("$ref" in opt for opt in options):
                tag = "#[serde(untagged)]"
                variants = [f"{ref(o)}(Box<{self.rust(o)}>)," for o in options]
            elif options[0].get("type") == "string":
                # Externally tagged variants (unit strings and single-key objects).
                tag = ""
                variants = []
                for opt in options:
                    if opt.get("type") == "string":
                        label, = opt["enum"]
                        fields = ""
                    else:
                        label, = opt["required"]
                        payload = opt["properties"][label]
                        fields = "{" + self.fields(name, payload, variant=True) + "}"
                    variants.append(f'#[serde(rename="{label}")] {pascal(label)} {fields},')
                variants.append("#[serde(untagged)] Unknown(Value),")
            else:
                # Keep an unrecognized tagged variant intact, including its tag.
                key = next(k for k in options[0]["required"] if all(
                    len(o["properties"].get(k, {}).get("enum", [])) == 1 for o in options))
                tag = f'#[serde(tag="{key}")]'
                variants = []
                for opt in options:
                    label, = opt["properties"][key]["enum"]
                    fields = self.fields(name, opt, tag=key, variant=True)
                    variants.append(f'#[serde(rename="{label}")] {pascal(label)} {{ {fields} }},')
                variants.append("#[serde(untagged)] Unknown(Value),")
            header = "\n".join(line for line in (derive, tag) if line)
            body = f'{header}\npub enum {name} {{\n' + "\n".join(variants) + "\n}"
        elif "allOf" in s:
            obj = {"properties": {}, "required": []}
            parts = []
            for part in s["allOf"]:
                item = self.schemas[ref(part)] if "$ref" in part else part
                if "properties" in item:
                    obj["properties"].update(item["properties"])
                    obj["required"].extend(item.get("required", []))
                else:
                    # The flattened enum already sees every unconsumed field.
                    # A second flattened map would serialize its fields twice.
                    field = {"DurableValueConstraint": "rule", "ScheduleTimingDto": "timing"}[ref(part)]
                    obj["additionalProperties"] = False
                    parts.append(f'#[serde(flatten)] pub {field}: {self.rust(part)},')
            body = f'{derive}\npub struct {name} {{' + "\n".join(parts) + self.fields(name, obj) + "}"
        elif "properties" in s or s.get("x-query"):
            if all(has_default(self.rust(s["properties"][k])) for k in s.get("required", [])):
                derive = "#[derive(Clone, Default, Serialize, Deserialize)]"
            body = f'{derive}\npub struct {name} {{\n' + self.fields(name, s, query=s.get("x-query", False)) + "\n}"
        else:
            return f"pub type {name} = {self.rust(s)};"
        return body + f"\nredact!({name});"

    def operation(self, path, verb, op):
        name = ident(METHOD_NAMES.get(op["operationId"], op["operationId"]))
        if not op.get("x-nyxid-open-response-values") or not path.startswith("/api/v1/"):
            raise ValueError(path)
        args = ["&self"]
        segments = []
        query = {"x-query": True, "properties": {}, "required": []}
        params = {p["name"]: p for p in op.get("parameters", [])}
        for segment in path[len("/api/v1/"):].split("/"):
            if segment.startswith("{"):
                field = ident(segment[1:-1])
                param = params.pop(field)
                assert param["in"] == "path" and param["required"]
                ty = self.rust(param["schema"])
                if ty == "String":
                    ty = "&str"
                    segments.append(field)
                else:
                    segments.append(f"&{field}.to_string()")
                args.append(f"{field}: {ty}")
            else:
                segments.append(json.dumps(segment))
        calls = [f'self.request(Method::{verb.upper()}, &[{", ".join(segments)}])?']
        for key, p in params.items():
            if p["in"] == "query":
                query["properties"][key] = p["schema"]
                if p.get("required"):
                    query["required"].append(key)
            elif p["in"] != "header" or key not in {"Idempotency-Key", "Accept"}:
                raise ValueError((name, key))
        if query["properties"]:
            model = pascal(name) + "Query"
            assert model not in self.schemas
            self.schemas[model] = query
            self.pending.add(model)
            args.append(f"query: &{model}")
            calls.append(".query(query)?")
        docs = [f"`{verb.upper()} {path}`.", "Allowed credentials include " + ", ".join(f"`{v}`" for v in op["x-nyxid-credentials"]) + "."]
        if op.get("x-nyxid-conditions"):
            docs.append("Conditions include " + ", ".join(f"`{v}`" for v in op["x-nyxid-conditions"]) + ".")
        if (verb, path) == ("get", "/api/v1/keys"):
            docs.append("An ordinary account read may provision services. Agent Key and federated reads skip provisioning.")
        if name == "channel_managed_complete":
            docs.append("Requests the JSON result. Progress streaming is opt-in on the server.")
        if name == "create_channel_bot":
            docs.append("A reused registration returns 200 and a new one returns 201. Inspect your bots after a lost answer.")
        if name == "channel_relay_send":
            docs.append("Keep the same `idempotency_key` in the request body for a retry.")
        codes = []
        types = set()
        for code, response in sorted(op["responses"].items()):
            if not code.startswith("2"):
                continue
            content = response.get("content", {})
            if "text/event-stream" in content:
                assert name == "channel_managed_complete"
                continue
            codes.append(int(code))
            if "application/json" in content:
                types.add(self.rust(content["application/json"]["schema"]))
            elif "*/*" in content and content["*/*"]["schema"]["format"] == "binary":
                types.add("Attachment")
                calls.append(".binary()")
            elif code != "204" or content:
                raise ValueError((path, code, content))
        assert codes and len(types) <= 1, (name, codes, types)
        ty = next(iter(types), "()")
        decoder = {"Attachment": "attachment", "()": "empty"}.get(ty, "json")
        if 204 in codes and types:
            decoder = "optional"
            ty = f"Option<{ty}>"
        body = op.get("requestBody")
        schema = body["content"]["application/json"]["schema"] if body else None
        key = "Idempotency-Key" in params
        if op.get("x-nyxid-idempotency"):
            assert key and op["x-nyxid-idempotency"]["windowSeconds"] == 86400
            docs.append("Keep the same key and inputs for up to 24 hours. A completed 409 identifies the resource without repeating secrets.")
        if schema and schema.get("$ref") == ROOT + "HostedLinkRequest":
            assert key
            variants = {ref(o) for o in self.schemas[ref(schema)]["oneOf"]}
            assert variants == {"CreateConnectLinkRequest", "CreateCustomLinkRequest"}
            self.pending.update(variants)
            self.method("create_custom_link", args + ["body: &CreateCustomLinkRequest", "key: &IdempotencyKey"],
                        calls + [".body(body)?.key(key)?"], docs + ["Reuse this key for a retry of the same custom connection."], ty, codes, decoder)
            name = "create_catalog_link"
            key = False
            args.append("body: &CreateConnectLinkRequest")
            docs.append("Catalog links have no replay protection. Check the original attempt before sending another.")
            calls.append(".body(body)?")
        elif body:
            args.append(f"body: &{self.rust(schema)}")
            calls.append(".body(body)?")
        if key:
            args.append("key: &IdempotencyKey")
            calls.append(".key(key)?")
        self.method(name, args, calls, docs, ty, codes, decoder)

    def method(self, name, args, calls, docs, ty, codes, decoder):
        assert name not in self.methods
        comments = "\n".join("/// " + text for text in docs)
        self.methods[name] = f"""{comments}
pub async fn {name}({', '.join(args)}) -> Result<Reply<{ty}>, Error> {{
    {''.join(calls)}.send(&{codes}).await?.{decoder}()
}}"""

    def digest(self):
        # Include constraints, error envelopes and extensions which may not
        # change the Rust spelling. Ignore deployment URLs and prose edits.
        todo = set()
        def visit(node):
            if isinstance(node, list):
                return [visit(x) for x in node]
            if not isinstance(node, dict):
                return node
            if "$ref" in node:
                todo.add(ref(node))
            return {k: visit(v) for k, v in node.items()
                    if k not in ("description", "summary", "example", "examples") or isinstance(v, dict)}
        projection = {f"{verb} {path}": visit(op) for (path, verb), op in self.contract.items()}
        while todo:
            name = todo.pop()
            if name not in projection:
                projection[name] = visit(self.schemas[name])
        canonical = json.dumps(projection, sort_keys=True, separators=(",", ":"))
        return hashlib.sha256(canonical.encode()).hexdigest()

    def render(self):
        models = "\n\n".join(self.generated.values())
        methods = "\n\n".join(self.methods.values())
        return f"""// Generated by generate.py from NyxID OpenAPI. See docs/RUST_API.md.
// Contract SHA-256 {self.digest()}
use super::{{Attachment, Client, Error, IdempotencyKey, Method, Reply, Secret, SecretJson, absent, present, required}};
use serde::{{Deserialize, Serialize}};
use serde_json::Value;
use std::collections::BTreeMap;

{models}

impl Client {{
{methods}
}}
"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    generator = Generator(json.load(sys.stdin))
    source = subprocess.run(["rustfmt", "--edition", "2024"], text=True, input=generator.render(),
                            stdout=subprocess.PIPE, check=True).stdout
    print(f"{len(generator.methods)} methods, {len(generator.generated)} types")
    if args.check:
        old = OUT.read_text()
        if old != source:
            diff = difflib.unified_diff(old.splitlines(), source.splitlines(), n=1)
            print("\n".join(list(diff)[:80]))
            sys.exit("Regenerate nyxid-api as described in docs/RUST_API.md")
    else:
        OUT.write_text(source)


if __name__ == "__main__":
    main()
