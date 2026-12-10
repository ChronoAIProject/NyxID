"""SM-01 smoke checks, deployment identity, supersession, summary and commit status."""

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from datetime import datetime, timezone
import hashlib
from html.parser import HTMLParser
import http.client
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import threading
import time
from urllib.parse import urlsplit
import uuid

from deploy_images import DIGEST, DeployError, TARGETS, https_url, load_target, resolve_commit


MANIFEST_PATH = Path(__file__).resolve().with_name("deploy_checks.json")
# Runners reach Tokyo over a high-latency path; the shared budget covers
# every SM-01 request, including retries, with room for slow handshakes.
SM01_SECONDS = 60
IDENTITY_SECONDS = 10
REQUEST_TIMEOUT = 5
MAX_JSON_BYTES = 256 * 1024
MAX_HTML_BYTES = 2 * 1024 * 1024
ASSET_PREFIX_BYTES = 1024
MAX_ASSETS = 64
ASSET_CONCURRENCY = 8
RETRYABLE_STATUSES = frozenset({502, 503, 504})
RETRY_DELAY_SECONDS = 1
CHECKS_REPORT_NAME = "post-deploy-checks.json"
ACCEPTANCE_ARCHIVE_NAME = "release-acceptance.json"
VALID_CHECK_STATUSES = frozenset({"PASS", "FAIL", "BLOCKED", "N/A"})
ASSET_PATTERN = re.compile(r"^assets/[a-zA-Z0-9_.-]+\.(js|css)$")
HEX12 = re.compile(r"^[0-9a-f]{12}$")
HEX40 = re.compile(r"^[0-9a-f]{40}$")
HEX64 = re.compile(r"^[0-9a-f]{64}$")
SAFE_VERSION = re.compile(r"^[A-Za-z0-9.+_-]{1,64}$")
SAFE_BUILD_ID = re.compile(r"^[A-Za-z0-9._-]{1,128}$")
SAFE_STATUS = re.compile(r"^[A-Za-z0-9_-]{1,32}$")

SM01_RUNNERS = frozenset({
    "sm01_backend_health",
    "sm01_backend_ready",
    "sm01_public_config",
    "sm01_oidc_discovery",
    "sm01_frontend_health",
    "sm01_frontend_ready",
    "sm01_frontend_build",
    "sm01_frontend_assets",
})
KNOWN_RUNNERS = SM01_RUNNERS | frozenset({"nyxbot_turn_and_channel"})


class DeadlineExpired(TimeoutError):
    """Outer SIGALRM deadline expired; never retried as a socket timeout."""


class Sm01TransportError(Exception):
    """Sanitized transport failure (class name only, never private host/body)."""

    def __init__(self, name, *, retried=False):
        super().__init__(name)
        self.retried = retried


@contextmanager
def time_limit(seconds):
    # Socket timeouts alone allow a slow trickle to hold the deploy slot indefinitely.
    def expired(*_):
        raise DeadlineExpired

    previous = signal.signal(signal.SIGALRM, expired)
    signal.alarm(seconds)
    try:
        yield
    finally:
        signal.alarm(0)
        signal.signal(signal.SIGALRM, previous)


def deployment_operation_id(env, run_id, sha, *, attempt=None):
    """Derive a canonical RFC 4122 UUID v4 stable across reruns of the same deployment."""
    if not isinstance(env, str) or not env or not isinstance(run_id, str) or not run_id:
        raise ValueError("Expected non-empty environment and run_id")
    if not isinstance(sha, str) or not HEX40.fullmatch(sha):
        raise ValueError("Expected full 40-hex deploy SHA")
    if attempt is not None and (type(attempt) is not int or attempt < 1):
        raise ValueError("Expected positive integer attempt")
    suffix = "" if attempt is None or attempt == 1 else f":attempt:{attempt}"
    material = f"nyxid:deploy-check:v1:{env}:{run_id}:{sha}{suffix}"
    digest = bytearray(hashlib.sha256(material.encode("utf-8")).digest()[:16])
    digest[6] = (digest[6] & 0x0F) | 0x40
    digest[8] = (digest[8] & 0x3F) | 0x80
    return str(uuid.UUID(bytes=bytes(digest)))


def receipt_fingerprint(platform_message_id):
    return hashlib.sha256(platform_message_id.encode("utf-8")).hexdigest()[:12]


def status_context(env):
    return f"Release acceptance ({env})"


def load_manifest(path=MANIFEST_PATH):
    data = json.loads(Path(path).read_text())
    if not isinstance(data, dict) or data.get("schema_version") != 1:
        raise ValueError("deploy_checks manifest must have schema_version 1")
    checks = data.get("checks")
    environments = data.get("environments")
    if not isinstance(checks, dict) or not checks:
        raise ValueError("deploy_checks manifest checks must be a non-empty object")
    if not isinstance(environments, dict):
        raise ValueError("deploy_checks manifest environments must be an object")
    for check_id, spec in checks.items():
        if not isinstance(check_id, str) or not check_id or not isinstance(spec, dict):
            raise ValueError("Invalid check definition in manifest")
        for field in ("scenario", "title", "runner"):
            if not isinstance(spec.get(field), str) or not spec[field].strip():
                raise ValueError(f"Check {check_id} missing {field}")
        if spec["runner"] not in KNOWN_RUNNERS:
            raise ValueError(f"Check {check_id} uses unknown runner {spec['runner']}")
        if type(spec.get("requires_account")) is not bool:
            raise ValueError(f"Check {check_id} requires boolean requires_account")
        if "rollback_on_fail" in spec and type(spec["rollback_on_fail"]) is not bool:
            raise ValueError(f"Check {check_id} requires boolean rollback_on_fail")
    for env in TARGETS:
        entries = environments.get(env)
        if not isinstance(entries, list) or not entries:
            raise ValueError(f"Manifest environment {env} must be a non-empty list")
        seen = set()
        for entry in entries:
            if not isinstance(entry, dict):
                raise ValueError(f"Invalid entry in manifest environment {env}")
            check_id = entry.get("id")
            if not isinstance(check_id, str) or check_id not in checks:
                raise ValueError(f"Unknown check {check_id!r} in manifest environment {env}")
            if check_id in seen:
                raise ValueError(f"Duplicate check {check_id} in manifest environment {env}")
            seen.add(check_id)
            enabled = entry.get("enabled")
            if type(enabled) is not bool:
                raise ValueError(f"Check {check_id} in {env} requires boolean enabled")
            na_reason = entry.get("na_reason")
            if not enabled:
                if not isinstance(na_reason, str) or not na_reason.strip():
                    raise ValueError(f"Disabled check {check_id} in {env} requires non-empty na_reason")
            elif na_reason is not None:
                raise ValueError(f"Enabled check {check_id} in {env} must not define na_reason")
    return data


def environment_checks(manifest, env):
    entries = []
    for entry in manifest["environments"][env]:
        spec = manifest["checks"][entry["id"]]
        entries.append({
            "id": entry["id"],
            "scenario": spec["scenario"],
            "title": spec["title"],
            "runner": spec["runner"],
            "requires_account": spec["requires_account"],
            "rollback_on_fail": bool(spec.get("rollback_on_fail", False)),
            "enabled": entry["enabled"],
            "na_reason": entry.get("na_reason"),
        })
    return entries


def raw_get(url, max_bytes=MAX_JSON_BYTES, partial=False):
    parsed = urlsplit(url)
    path = parsed.path or "/"
    if parsed.query:
        path += "?" + parsed.query
    connection = http.client.HTTPSConnection(parsed.netloc, timeout=REQUEST_TIMEOUT)
    try:
        # Send no User-Agent header (matching deploy_images.py) and disable redirects.
        connection.request("GET", path, headers={"Cache-Control": "no-store"})
        response = connection.getresponse()
        headers = {k.lower(): v for k, v in response.getheaders()}
        if partial:
            body = response.read(max_bytes)
            truncated = False
        else:
            raw = response.read(max_bytes + 1)
            truncated = len(raw) > max_bytes
            body = raw[:max_bytes]
        return response.status, headers, body, truncated
    finally:
        connection.close()


def sm01_get(url, *, max_bytes=MAX_JSON_BYTES, partial=False, send=raw_get, sleep=time.sleep):
    """Fetch once with at most one retry on transport error or HTTP 502/503/504."""
    for attempt in range(2):
        try:
            status, headers, body, truncated = send(url, max_bytes=max_bytes, partial=partial)
        except DeadlineExpired:
            raise
        except (OSError, http.client.HTTPException) as error:
            if attempt == 0:
                sleep(RETRY_DELAY_SECONDS)
                continue
            raise Sm01TransportError(type(error).__name__, retried=True) from None
        if status in RETRYABLE_STATUSES and attempt == 0:
            sleep(RETRY_DELAY_SECONDS)
            continue
        return status, headers, body, truncated, attempt > 0
    raise AssertionError("unreachable")


def _origin(url):
    return "https://" + urlsplit(url).netloc


def _header_contains(headers, name, needle):
    value = headers.get(name.lower(), "")
    return isinstance(value, str) and needle.lower() in value.lower()


def _parse_json_response(status, headers, body, truncated, *, require_no_store=False):
    if status != 200:
        return None, f"http_{status}"
    if truncated:
        return None, "response_too_large"
    if not _header_contains(headers, "content-type", "application/json"):
        return None, "invalid_content_type"
    if require_no_store and not _header_contains(headers, "cache-control", "no-store"):
        return None, "missing_no_store"
    try:
        value = json.loads(body)
    except (ValueError, UnicodeError):
        return None, "invalid_json"
    if not isinstance(value, dict):
        return None, "invalid_json_object"
    return value, None


def _is_https_origin_or_url(value):
    try:
        https_url(value, "url")
        return True
    except DeployError:
        return False


def _is_wss_url(value):
    if not isinstance(value, str) or not value.startswith("wss://"):
        return False
    return _is_https_origin_or_url("https://" + value.removeprefix("wss://"))


class _BuildIdMetaParser(HTMLParser):
    def __init__(self):
        super().__init__()
        self.build_id = None

    def handle_starttag(self, tag, attrs):
        if tag.lower() != "meta" or self.build_id is not None:
            return
        mapping = {k.lower(): v for k, v in attrs if isinstance(k, str)}
        if mapping.get("name") == "nyxid-build-id" and isinstance(mapping.get("content"), str):
            self.build_id = mapping["content"]


def _extract_html_build_id(html_bytes):
    parser = _BuildIdMetaParser()
    try:
        parser.feed(html_bytes.decode("utf-8", errors="replace"))
    except ValueError:
        return None
    return parser.build_id


def _validate_build_version_payload(data, sha):
    commit = data.get("commit")
    build_id = data.get("buildId")
    assets = data.get("assets")
    assistant = data.get("assistant")
    if not isinstance(commit, str) or not HEX12.fullmatch(commit):
        return None, "invalid_commit"
    if not isinstance(build_id, str) or not SAFE_BUILD_ID.fullmatch(build_id):
        return None, "invalid_build_id"
    if commit != sha[:12]:
        return None, "commit_mismatch"
    if build_id != sha[:12]:
        return None, "build_id_mismatch"
    if (not isinstance(assets, list) or not 1 <= len(assets) <= 256
            or not all(isinstance(a, str) and ASSET_PATTERN.fullmatch(a) for a in assets)):
        return None, "invalid_assets_manifest"
    if not any(a.endswith(".js") for a in assets) or not any(a.endswith(".css") for a in assets):
        return None, "missing_entry_js_or_css"
    if assistant is not None and (not isinstance(assistant, str) or not HEX64.fullmatch(assistant)):
        return None, "invalid_assistant_fingerprint"
    return {"commit": commit, "build_id": build_id, "assets": assets}, None


def _run_sm01_check(runner, target, sha, state, get):
    backend_origin = _origin(target.backend.version_url)
    frontend_origin = _origin(target.frontend.version_url)
    retries = 0
    # Asset fetches call `fetch` from worker threads.
    retries_lock = threading.Lock()

    def fetch(url, *, max_bytes=MAX_JSON_BYTES, partial=False):
        nonlocal retries
        status, headers, body, truncated, retried = get(url, max_bytes=max_bytes, partial=partial)
        if retried:
            with retries_lock:
                retries += 1
        return status, headers, body, truncated

    def finish(status_label, reason=None, evidence=None):
        ev = dict(evidence or {})
        if retries:
            ev["retried"] = True
            ev["retry_count"] = retries
        else:
            ev["retried"] = False
        return {"status": status_label, "reason": reason, "evidence": ev}

    try:
        if runner == "sm01_backend_health":
            status, headers, body, truncated = fetch(target.backend.version_url)
            data, err = _parse_json_response(status, headers, body, truncated, require_no_store=True)
            if err:
                return finish("FAIL", err, {"http_status": status})
            health_status = data.get("status")
            commit = data.get("commit")
            version = data.get("version")
            encryption = data.get("encryption")
            ev = {"http_status": status}
            if isinstance(health_status, str) and SAFE_STATUS.fullmatch(health_status):
                ev["status"] = health_status
            if isinstance(commit, str) and HEX12.fullmatch(commit):
                ev["commit"] = commit
                state["backend_commit"] = commit
            if isinstance(version, str) and SAFE_VERSION.fullmatch(version.strip()):
                ev["version"] = version.strip()
                state["backend_version"] = version.strip()
            if health_status != "ok":
                return finish("FAIL", "unhealthy_status", ev)
            if not isinstance(commit, str) or not HEX12.fullmatch(commit):
                return finish("FAIL", "invalid_commit", ev)
            if commit != sha[:12]:
                return finish("FAIL", "commit_mismatch", ev)
            if not isinstance(version, str) or not SAFE_VERSION.fullmatch(version.strip()):
                return finish("FAIL", "missing_version", ev)
            if not isinstance(encryption, dict):
                return finish("FAIL", "missing_encryption_health", ev)
            return finish("PASS", None, ev)

        if runner == "sm01_backend_ready":
            status, headers, body, truncated = fetch(backend_origin + "/ready")
            no_store = _header_contains(headers, "cache-control", "no-store")
            ev = {"http_status": status, "empty_body": len(body) == 0 and not truncated, "no_store": no_store}
            if status != 200:
                return finish("FAIL", f"http_{status}", ev)
            if "location" in headers:
                return finish("FAIL", "unexpected_redirect", ev)
            if body or truncated:
                return finish("FAIL", "non_empty_ready_body", ev)
            if not no_store:
                return finish("FAIL", "missing_no_store", ev)
            return finish("PASS", None, ev)

        if runner == "sm01_public_config":
            status, headers, body, truncated = fetch(backend_origin + "/api/v1/public/config")
            data, err = _parse_json_response(status, headers, body, truncated, require_no_store=False)
            if err:
                return finish("FAIL", err, {"http_status": status})
            version = data.get("version")
            ev = {"http_status": status}
            if isinstance(version, str) and SAFE_VERSION.fullmatch(version.strip()):
                ev["version"] = version.strip()
            if not isinstance(version, str) or not SAFE_VERSION.fullmatch(version.strip()):
                return finish("FAIL", "missing_version", ev)
            health_version = state.get("backend_version")
            if health_version is not None:
                matches = version.strip() == health_version
                ev["version_matches_health"] = matches
                if not matches:
                    return finish("FAIL", "version_mismatch", ev)
            else:
                ev["version_matches_health"] = None
            frontend_url = data.get("frontend_url")
            mcp_url = data.get("mcp_url")
            node_ws_url = data.get("node_ws_url")
            if not _is_https_origin_or_url(frontend_url):
                return finish("FAIL", "invalid_frontend_url", ev)
            if not (_is_https_origin_or_url(mcp_url) and urlsplit(mcp_url).path.endswith("/mcp")):
                return finish("FAIL", "invalid_mcp_url", ev)
            if not (_is_wss_url(node_ws_url) and urlsplit(node_ws_url).path.endswith("/api/v1/nodes/ws")):
                return finish("FAIL", "invalid_node_ws_url", ev)
            providers = data.get("social_providers")
            if not isinstance(providers, list) or not all(isinstance(p, str) and p for p in providers):
                return finish("FAIL", "invalid_social_providers", ev)
            for flag in ("invite_code_required", "email_auth_enabled", "mobile_new_domains"):
                if type(data.get(flag)) is not bool:
                    return finish("FAIL", f"invalid_{flag}", ev)
            return finish("PASS", None, ev)

        if runner == "sm01_oidc_discovery":
            status, headers, body, truncated = fetch(backend_origin + "/.well-known/openid-configuration")
            data, err = _parse_json_response(status, headers, body, truncated, require_no_store=False)
            if err:
                return finish("FAIL", err, {"http_status": status})
            ev = {"http_status": status}
            issuer = data.get("issuer")
            if not isinstance(issuer, str) or not issuer.strip():
                return finish("FAIL", "missing_issuer", ev)
            for field, suffix in (
                ("authorization_endpoint", "/oauth/authorize"),
                ("token_endpoint", "/oauth/token"),
                ("jwks_uri", "/.well-known/jwks.json"),
            ):
                val = data.get(field)
                if not (_is_https_origin_or_url(val) and urlsplit(val).path.endswith(suffix)):
                    return finish("FAIL", f"invalid_{field}", ev)
            if "nyxid_api_origins" in data:
                origins = data["nyxid_api_origins"]
                if not isinstance(origins, list) or not all(isinstance(o, str) for o in origins):
                    return finish("FAIL", "invalid_api_origins", ev)
                normalized = {o.rstrip("/") for o in origins}
                matched = backend_origin.rstrip("/") in normalized
                ev["api_origin_matched"] = matched
                if not matched:
                    return finish("FAIL", "api_origin_mismatch", ev)
            if not isinstance(data.get("response_types_supported"), list) or "code" not in data["response_types_supported"]:
                return finish("FAIL", "missing_response_type_code", ev)
            algs = data.get("id_token_signing_alg_values_supported")
            if not isinstance(algs, list) or "RS256" not in algs:
                return finish("FAIL", "missing_rs256", ev)
            pkce = data.get("code_challenge_methods_supported")
            if not isinstance(pkce, list) or "S256" not in pkce:
                return finish("FAIL", "missing_pkce_s256", ev)
            ev.update(rs256=True, pkce_s256=True)
            return finish("PASS", None, ev)

        if runner == "sm01_frontend_health":
            status, headers, body, truncated = fetch(frontend_origin + "/frontend/health")
            data, err = _parse_json_response(status, headers, body, truncated, require_no_store=True)
            if err:
                return finish("FAIL", err, {"http_status": status})
            if data != {"status": "ok", "component": "frontend"}:
                return finish("FAIL", "unexpected_probe_body", {"http_status": status})
            return finish("PASS", None, {"http_status": status, "status": "ok", "component": "frontend"})

        if runner == "sm01_frontend_ready":
            status, headers, body, truncated = fetch(frontend_origin + "/frontend/ready")
            data, err = _parse_json_response(status, headers, body, truncated, require_no_store=True)
            if err:
                return finish("FAIL", err, {"http_status": status})
            if data != {"status": "ok", "component": "frontend"}:
                return finish("FAIL", "unexpected_probe_body", {"http_status": status})
            return finish("PASS", None, {"http_status": status, "status": "ok", "component": "frontend"})

        if runner == "sm01_frontend_build":
            status, headers, body, truncated = fetch(target.frontend.version_url)
            data, err = _parse_json_response(status, headers, body, truncated, require_no_store=True)
            if err:
                return finish("FAIL", f"build_version_{err}", {"http_status": status})
            parsed_bv, bv_err = _validate_build_version_payload(data, sha)
            if bv_err:
                ev = {"http_status": status}
                if isinstance(data.get("commit"), str) and HEX12.fullmatch(data["commit"]):
                    ev["commit"] = data["commit"]
                if isinstance(data.get("buildId"), str) and SAFE_BUILD_ID.fullmatch(data["buildId"]):
                    ev["build_id"] = data["buildId"]
                return finish("FAIL", bv_err, ev)
            state["frontend_build_id"] = parsed_bv["build_id"]
            state["frontend_assets"] = parsed_bv["assets"]

            c_status, c_headers, c_body, c_truncated = fetch(frontend_origin + "/crash-build.json")
            crash, c_err = _parse_json_response(c_status, c_headers, c_body, c_truncated, require_no_store=False)
            if c_err:
                return finish("FAIL", f"crash_build_{c_err}", {"http_status": c_status, "build_id": parsed_bv["build_id"]})
            app_build = crash.get("app_build")
            app_version = crash.get("app_version")
            artifact_id = crash.get("artifact_id")
            ev = {
                "http_status": 200,
                "commit": parsed_bv["commit"],
                "build_id": parsed_bv["build_id"],
                "asset_count": len(parsed_bv["assets"]),
            }
            if isinstance(app_build, str) and SAFE_BUILD_ID.fullmatch(app_build):
                ev["app_build"] = app_build
            if isinstance(app_version, str) and SAFE_VERSION.fullmatch(app_version.strip()):
                ev["app_version"] = app_version.strip()
            if app_build != sha[:12]:
                return finish("FAIL", "app_build_mismatch", ev)
            if not isinstance(app_version, str) or not SAFE_VERSION.fullmatch(app_version.strip()):
                return finish("FAIL", "missing_app_version", ev)
            try:
                if not isinstance(artifact_id, str) or str(uuid.UUID(artifact_id)) != artifact_id.lower():
                    raise ValueError
            except ValueError:
                return finish("FAIL", "invalid_artifact_id", ev)
            return finish("PASS", None, ev)

        if runner == "sm01_frontend_assets":
            assets = state.get("frontend_assets")
            if not assets:
                b_status, b_headers, b_body, b_truncated = fetch(target.frontend.version_url)
                b_data, b_err = _parse_json_response(b_status, b_headers, b_body, b_truncated, require_no_store=True)
                if b_err:
                    return finish("FAIL", "build_manifest_unavailable", {"http_status": b_status})
                parsed_bv, bv_err = _validate_build_version_payload(b_data, sha)
                if bv_err:
                    return finish("FAIL", bv_err, {"http_status": b_status})
                assets = parsed_bv["assets"]
            for shell_path in ("/", "/assistant"):
                s_status, s_headers, s_body, s_truncated = fetch(
                    frontend_origin + shell_path, max_bytes=MAX_HTML_BYTES,
                )
                if s_status != 200:
                    return finish("FAIL", f"shell_http_{s_status}", {"shell": shell_path, "http_status": s_status})
                if s_truncated:
                    return finish("FAIL", "shell_too_large", {"shell": shell_path})
                if not _header_contains(s_headers, "content-type", "text/html"):
                    return finish("FAIL", "shell_invalid_content_type", {"shell": shell_path})
                observed_build = _extract_html_build_id(s_body)
                if observed_build != sha[:12]:
                    return finish("FAIL", "shell_build_id_mismatch", {"shell": shell_path})
            selected = _select_assets(assets, MAX_ASSETS)
            checked = 0
            for asset, (a_status, a_headers, a_body) in zip(
                selected, _fetch_assets(frontend_origin, selected, fetch),
            ):
                if a_status != 200:
                    return finish("FAIL", f"asset_http_{a_status}", {
                        "assets_checked": checked, "assets_total": len(selected), "http_status": a_status,
                    })
                if not a_body:
                    return finish("FAIL", "asset_empty", {"assets_checked": checked, "assets_total": len(selected)})
                ctype = a_headers.get("content-type", "")
                valid_type = ("text/css" in ctype.lower() if asset.endswith(".css")
                              else bool(re.search(r"(?:javascript|ecmascript)", ctype, re.IGNORECASE)))
                if not valid_type:
                    return finish("FAIL", "asset_invalid_content_type", {
                        "assets_checked": checked, "assets_total": len(selected),
                    })
                checked += 1
            return finish("PASS", None, {
                "shells_verified": ["/", "/assistant"],
                "build_id": sha[:12],
                "assets_checked": checked,
                "assets_total": len(selected),
            })

        raise ValueError(f"Unknown SM-01 runner: {runner}")
    except Sm01TransportError as error:
        if error.retried:
            retries += 1
        return finish("FAIL", f"transport_{error}", {})


def _fetch_assets(origin, assets, fetch):
    """Fetch asset prefixes concurrently and yield results in list order.

    Each request opens its own connection, so sequential fetches spend most of
    the shared deadline on handshakes. The first failure is still reported in
    list order. A transport error surfaces when its result is reached.
    """
    pool = ThreadPoolExecutor(max_workers=ASSET_CONCURRENCY)
    try:
        futures = [
            pool.submit(fetch, origin + "/" + asset, max_bytes=ASSET_PREFIX_BYTES, partial=True)
            for asset in assets
        ]
        for future in futures:
            status, headers, body, _ = future.result()
            yield status, headers, body
    finally:
        # Never wait past the SIGALRM deadline for requests still in flight;
        # each is bounded by REQUEST_TIMEOUT and the prefix size.
        pool.shutdown(wait=False, cancel_futures=True)


def _select_assets(assets, limit):
    if len(assets) <= limit:
        return list(assets)
    css = [a for a in assets if a.endswith(".css")]
    js = [a for a in assets if a.endswith(".js")]
    selected = css[:max(1, limit // 2)]
    selected += js[:limit - len(selected)]
    return selected


def run_sm01_checks(entries, target, sha, *, get=sm01_get):
    """Run all enabled SM-01 checks in manifest order inside SM01_SECONDS."""
    sm01_entries = [e for e in entries if e["runner"] in SM01_RUNNERS]
    results = {}
    state = {}
    timed_out = False
    try:
        with time_limit(SM01_SECONDS):
            for entry in sm01_entries:
                if not entry["enabled"]:
                    results[entry["id"]] = {
                        "id": entry["id"], "status": "N/A", "reason": entry["na_reason"], "evidence": {},
                    }
                    continue
                outcome = _run_sm01_check(entry["runner"], target, sha, state, get)
                results[entry["id"]] = {"id": entry["id"], **outcome}
    except DeadlineExpired:
        timed_out = True
    if timed_out:
        first_missing = True
        for entry in sm01_entries:
            if entry["id"] in results:
                continue
            if not entry["enabled"]:
                results[entry["id"]] = {
                    "id": entry["id"], "status": "N/A", "reason": entry["na_reason"], "evidence": {},
                }
            elif first_missing:
                first_missing = False
                results[entry["id"]] = {
                    "id": entry["id"], "status": "FAIL", "reason": "timeout", "evidence": {"retried": False},
                }
            else:
                results[entry["id"]] = {
                    "id": entry["id"], "status": "BLOCKED", "reason": "deadline_exceeded", "evidence": {},
                }
    return results


def read_live_identity(target, *, get=sm01_get):
    """Best-effort bounded read of live backend and frontend commits."""
    identity = {
        "backend_commit": None,
        "backend_version": None,
        "frontend_commit": None,
        "frontend_build_id": None,
    }
    try:
        with time_limit(IDENTITY_SECONDS):
            try:
                status, headers, body, truncated, _ = get(target.backend.version_url)
                data, err = _parse_json_response(status, headers, body, truncated)
                if not err and data:
                    if isinstance(data.get("commit"), str) and HEX12.fullmatch(data["commit"]):
                        identity["backend_commit"] = data["commit"]
                    if isinstance(data.get("version"), str) and SAFE_VERSION.fullmatch(data["version"].strip()):
                        identity["backend_version"] = data["version"].strip()
            except (Sm01TransportError, OSError, http.client.HTTPException, ValueError):
                pass
            try:
                status, headers, body, truncated, _ = get(target.frontend.version_url)
                data, err = _parse_json_response(status, headers, body, truncated)
                if not err and data:
                    if isinstance(data.get("commit"), str) and HEX12.fullmatch(data["commit"]):
                        identity["frontend_commit"] = data["commit"]
                    if isinstance(data.get("buildId"), str) and SAFE_BUILD_ID.fullmatch(data["buildId"]):
                        identity["frontend_build_id"] = data["buildId"]
            except (Sm01TransportError, OSError, http.client.HTTPException, ValueError):
                pass
    except DeadlineExpired:
        pass
    return identity


def git_is_ancestor(ancestor, descendant):
    result = subprocess.run(
        ["git", "merge-base", "--is-ancestor", ancestor, descendant],
        capture_output=True, timeout=10,
    )
    return result.returncode == 0


def detect_superseding_commit(identity, target, sha, *, resolve=resolve_commit, is_ancestor=git_is_ancestor):
    """Return a newer descendant full SHA if either component advanced past sha."""
    candidates = []
    for role, app in (("backend", target.backend), ("frontend", target.frontend)):
        observed = identity.get(f"{role}_commit") if isinstance(identity, dict) else None
        if not isinstance(observed, str) or not HEX12.fullmatch(observed) or observed == sha[:12]:
            continue
        try:
            full = resolve(app, observed)
        except (DeployError, OSError, subprocess.SubprocessError):
            continue
        if full != sha and is_ancestor(sha, full) and full not in candidates:
            candidates.append(full)
    if not candidates:
        return None
    if len(candidates) == 2 and is_ancestor(candidates[0], candidates[1]):
        return candidates[1]
    return candidates[0]


def github_api_read(endpoint):
    response = subprocess.run(
        ["gh", "api", "repos/{owner}/{repo}/" + endpoint],
        capture_output=True, timeout=10, check=True,
    )
    return json.loads(response.stdout)


def find_superseding_run(target_name, branch, superseding_sha, *, read=github_api_read):
    workflow = "publish-dev-images.yml" if target_name == "staging" else "publish-images.yml"
    try:
        runs = read(f"actions/workflows/{workflow}/runs?branch={branch}&head_sha={superseding_sha}&per_page=5")
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError):
        return {}
    for run in runs.get("workflow_runs", []):
        if (isinstance(run, dict) and run.get("head_sha") == superseding_sha
                and run.get("head_branch") == branch
                and run.get("event") in ("push", "workflow_dispatch")):
            run_id = run.get("id")
            html_url = run.get("html_url", "")
            if isinstance(run_id, int) and isinstance(html_url, str) and html_url.startswith("https://github.com/"):
                return {"run_id": str(run_id), "run_url": html_url}
    return {}


def publish_commit_status(sha, state, context, description, target_url):
    command = [
        "gh", "api", "--method", "POST", f"repos/{{owner}}/{{repo}}/statuses/{sha}",
        "-f", f"state={state}",
        "-f", f"context={context}",
        "-f", f"description={description[:140]}",
    ]
    if target_url:
        command += ["-f", f"target_url={target_url}"]
    subprocess.run(command, capture_output=True, timeout=10, check=True)


def decide_status_publication(verdict, checks, *, secrets_configured):
    """Return (state_or_None, reason) per PQ1 and commit-status contract."""
    if verdict == "PASS":
        return "success", None
    if verdict == "FAIL":
        return "failure", None
    if verdict == "SUPERSEDED":
        return None, "superseded"
    if verdict == "BLOCKED":
        blocked = [c for c in checks if c["status"] == "BLOCKED"]
        if not blocked:
            return ("failure", None) if secrets_configured else (None, "missing_config")
        only_incomplete_account = all(c.get("reason") == "incomplete_account" for c in blocked)
        only_unset_or_incomplete = all(
            c.get("reason") in ("missing_config", "incomplete_account") for c in blocked
        )
        if only_incomplete_account:
            return None, "incomplete_account"
        if not secrets_configured and only_unset_or_incomplete:
            return None, "missing_config"
        return "failure", None
    return None, "unknown"


def _status_description(verdict, counts):
    if verdict == "PASS":
        if counts["N/A"]:
            return f"PASS ({counts['PASS']} passed, {counts['N/A']} N/A)"
        return f"PASS ({counts['PASS']} passed)"
    if verdict == "FAIL":
        return f"FAIL ({counts['FAIL']} failed, {counts['BLOCKED']} blocked, {counts['PASS']} passed)"
    return f"BLOCKED ({counts['BLOCKED']} blocked, {counts['PASS']} passed)"


def _identity_matched(identity, sha):
    if not isinstance(identity, dict):
        return False
    return (identity.get("backend_commit") == sha[:12]
            and identity.get("frontend_commit") == sha[:12]
            and identity.get("frontend_build_id") == sha[:12])


def evaluate_acceptance(
    env,
    sha,
    run_id,
    run_attempt,
    *,
    manifest,
    report=None,
    rollout_deployed=True,
    rollout_superseded=False,
    rollout_superseded_commit="",
    live_identity=None,
    target=None,
    secrets_configured=False,
    run_url="",
    resolve=resolve_commit,
    is_ancestor=git_is_ancestor,
    find_run=find_superseding_run,
):
    entries = environment_checks(manifest, env)
    operation_id = deployment_operation_id(env, run_id, sha)
    report_valid = (
        isinstance(report, dict)
        and report.get("schema_version") == 1
        and report.get("environment") == env
        and report.get("commit") == sha
        and str(report.get("run_id", "")) == str(run_id)
        and isinstance(report.get("checks"), dict)
    )
    report_checks = report["checks"] if report_valid else {}
    missing_reason = "rollout_failed" if not rollout_deployed else "missing_report"

    identity_pre = report.get("identity_pre") if report_valid and isinstance(report.get("identity_pre"), dict) else None
    report_post = report.get("identity_post") if report_valid and isinstance(report.get("identity_post"), dict) else None
    rollback_info = report.get("rollback") if report_valid and isinstance(report.get("rollback"), dict) else {}
    # Preserve the candidate's pre-rollback post-check snapshot when rollback restored the previous release.
    identity_post = (
        report_post
        if rollback_info.get("disposition") == "restored" and report_post is not None
        else (live_identity if live_identity is not None else report_post)
    )
    supersession_probe = live_identity if live_identity is not None else identity_post

    superseded = {
        "is_superseded": False,
        "detected_at": None,
        "observed_backend_commit": None,
        "observed_frontend_commit": None,
        "superseding_commit": None,
        "superseding_run_id": None,
        "superseding_run_url": None,
    }
    if rollout_superseded and HEX40.fullmatch(rollout_superseded_commit or ""):
        superseded.update(
            is_superseded=True,
            detected_at="rollout",
            superseding_commit=rollout_superseded_commit,
        )
    elif report_valid and isinstance(report.get("superseded"), dict) and report["superseded"].get("is_superseded"):
        prior = report["superseded"]
        superseded.update(
            is_superseded=True,
            detected_at=prior.get("detected_at"),
            observed_backend_commit=prior.get("observed_backend_commit"),
            observed_frontend_commit=prior.get("observed_frontend_commit"),
            superseding_commit=prior.get("superseding_commit"),
        )
    elif target is not None and supersession_probe is not None:
        newer = detect_superseding_commit(supersession_probe, target, sha, resolve=resolve, is_ancestor=is_ancestor)
        if newer:
            superseded.update(
                is_superseded=True,
                detected_at="post_check",
                observed_backend_commit=supersession_probe.get("backend_commit"),
                observed_frontend_commit=supersession_probe.get("frontend_commit"),
                superseding_commit=newer,
            )

    if superseded["is_superseded"] and superseded["superseding_commit"]:
        branch = TARGETS[env][0]
        linked = find_run(env, branch, superseded["superseding_commit"])
        if linked:
            superseded["superseding_run_id"] = linked.get("run_id")
            superseded["superseding_run_url"] = linked.get("run_url")

    evaluated_checks = []
    for entry in entries:
        check_id = entry["id"]
        if not entry["enabled"]:
            evaluated_checks.append({
                "id": check_id,
                "scenario": entry["scenario"],
                "title": entry["title"],
                "status": "N/A",
                "reason": entry["na_reason"],
                "evidence": {},
            })
            continue
        item = report_checks.get(check_id)
        if (isinstance(item, dict) and item.get("status") in VALID_CHECK_STATUSES
                and item.get("status") != "N/A"):
            evaluated_checks.append({
                "id": check_id,
                "scenario": entry["scenario"],
                "title": entry["title"],
                "status": item["status"],
                "reason": item.get("reason"),
                "evidence": item.get("evidence") if isinstance(item.get("evidence"), dict) else {},
            })
        elif superseded["is_superseded"]:
            evaluated_checks.append({
                "id": check_id,
                "scenario": entry["scenario"],
                "title": entry["title"],
                "status": "BLOCKED",
                "reason": "superseded",
                "evidence": {},
            })
        else:
            reason = "missing_evidence" if report_valid else missing_reason
            evaluated_checks.append({
                "id": check_id,
                "scenario": entry["scenario"],
                "title": entry["title"],
                "status": "BLOCKED",
                "reason": reason,
                "evidence": {},
            })

    counts = {status: 0 for status in ("PASS", "FAIL", "BLOCKED", "N/A")}
    for check in evaluated_checks:
        counts[check["status"]] += 1

    enabled_count = sum(1 for entry in entries if entry["enabled"])
    if superseded["is_superseded"]:
        verdict = "SUPERSEDED"
    elif counts["FAIL"] > 0:
        verdict = "FAIL"
    elif counts["BLOCKED"] > 0 or enabled_count == 0:
        verdict = "BLOCKED"
    else:
        verdict = "PASS"

    desired_state, skip_reason = decide_status_publication(
        verdict, evaluated_checks, secrets_configured=secrets_configured,
    )
    images = report.get("images") if report_valid and isinstance(report.get("images"), dict) else {}
    baseline_eligible = (
        report_valid
        and report.get("nyxbot_outcome") == "passed"
        and not superseded["is_superseded"]
        and all(re.fullmatch(DIGEST, str(images.get(role, ""))) for role in ("backend", "frontend"))
    )

    return {
        "schema_version": 1,
        "timestamp": datetime.now(timezone.utc).isoformat(),
        "environment": env,
        "deployment": {
            "commit": sha,
            "short_commit": sha[:12],
            "run_id": str(run_id),
            "run_attempt": run_attempt,
            "run_url": run_url,
            "operation_id": operation_id,
            "images": images if baseline_eligible else {},
        },
        "identity": {
            "pre_check": ({**identity_pre, "matched": _identity_matched(identity_pre, sha)}
                          if identity_pre is not None else None),
            "post_check": ({**identity_post, "matched": _identity_matched(identity_post, sha)}
                           if identity_post is not None else None),
        },
        "superseded": superseded,
        "acceptance": {
            "verdict": verdict,
            "status_context": status_context(env),
            "status_state": desired_state,
            "status_published": False,
            "status_skipped_reason": skip_reason,
            "status_description": _status_description(verdict, counts) if desired_state else None,
            "counts": counts,
        },
        "rollback": {
            "disposition": rollback_info.get("disposition", "none"),
            "stage": rollback_info.get("stage"),
            "previous_commit": rollback_info.get("previous_commit"),
            "notification": rollback_info.get("notification"),
            "rollback_baseline_eligible": baseline_eligible,
        },
        "checks": evaluated_checks,
    }


def _format_evidence(check):
    status = check["status"]
    reason = check.get("reason")
    ev = check.get("evidence") or {}
    parts = []
    if status == "N/A":
        return reason or "not applicable"
    if status in ("FAIL", "BLOCKED") and reason:
        parts.append(f"`{reason}`")
    if "http_status" in ev and check["id"].startswith("sm01."):
        parts.append(f"HTTP {ev['http_status']}")
    if check["id"] == "sm01.backend_health":
        if ev.get("status"):
            parts.append(f"`status={ev['status']}`")
        if ev.get("commit"):
            parts.append(f"`commit={ev['commit']}`")
        if ev.get("version"):
            parts.append(f"`version={ev['version']}`")
    elif check["id"] == "sm01.backend_ready":
        if ev.get("empty_body"):
            parts.append("empty body")
        if ev.get("no_store"):
            parts.append("`no-store`")
    elif check["id"] == "sm01.public_config":
        if ev.get("version"):
            parts.append(f"`version={ev['version']}`")
        if ev.get("version_matches_health") is True:
            parts.append("matches `/health`")
        elif ev.get("version_matches_health") is False:
            parts.append("differs from `/health`")
    elif check["id"] == "sm01.oidc_discovery":
        if ev.get("rs256") and ev.get("pkce_s256"):
            parts.append("issuer/endpoints/RS256/S256 valid")
    elif check["id"] in ("sm01.frontend_health", "sm01.frontend_ready"):
        if ev.get("status") == "ok":
            parts.append("`status=ok`, `component=frontend`")
    elif check["id"] == "sm01.frontend_build":
        if ev.get("build_id"):
            parts.append(f"`buildId={ev['build_id']}`")
        if ev.get("app_version"):
            parts.append(f"`app_version={ev['app_version']}`")
    elif check["id"] == "sm01.frontend_assets":
        if ev.get("shells_verified"):
            parts.append("`/` & `/assistant` match build")
        if "assets_checked" in ev and "assets_total" in ev:
            parts.append(f"{ev['assets_checked']}/{ev['assets_total']} assets HTTP 200")
        elif ev.get("shell"):
            parts.append(f"shell `{ev['shell']}`")
    elif check["id"] == "nyxbot.turn_and_channel":
        if ev.get("stage"):
            parts.append(f"`stage={ev['stage']}`")
        if ev.get("receipt_sha256"):
            parts.append(f"receipt `sha256:{ev['receipt_sha256']}`")
        if "replayed" in ev:
            parts.append(f"`replayed={str(bool(ev['replayed'])).lower()}`")
    if ev.get("retried"):
        parts.append(f"`retried={ev.get('retry_count', 1)}`")
    return ", ".join(parts) if parts else "-"


def _format_identity_cell(identity_block, role):
    def fmt(snap):
        if not snap:
            return "unavailable"
        commit = snap.get(f"{role}_commit") or "unavailable"
        if role == "backend":
            ver = snap.get("backend_version")
            return f"`{commit}` (`v{ver}`)" if ver else f"`{commit}`"
        build = snap.get("frontend_build_id")
        return f"`{commit}` (build `{build}`)" if build else f"`{commit}`"

    return f"pre: {fmt(identity_block.get('pre_check'))} · post: {fmt(identity_block.get('post_check'))}"


def render_summary(record):
    env = record["environment"]
    dep = record["deployment"]
    acc = record["acceptance"]
    rb = record["rollback"]
    sup = record["superseded"]
    verdict = acc["verdict"]
    counts = acc["counts"]

    if acc["status_state"] is None:
        status_text = f"not published (`{acc['status_skipped_reason']}`)"
    elif acc["status_published"]:
        status_text = f"`{acc['status_state']}` (`{acc['status_context']}`)"
    else:
        status_text = f"`{acc['status_state']}` (publish failed)"

    run_label = (f"[Run #{dep['run_id']} (attempt {dep['run_attempt']})]({dep['run_url']})"
                 if dep.get("run_url") else f"Run #{dep['run_id']} (attempt {dep['run_attempt']})")
    baseline_text = "eligible" if rb["rollback_baseline_eligible"] else "not eligible"
    rb_line = f"`{rb['disposition']}`"
    if rb.get("stage"):
        rb_line += f" at `{rb['stage']}`"
    rb_line += f" (rollback baseline: {baseline_text})"

    lines = [
        f"## Release Acceptance — `{env}` (`{verdict}`)",
        "",
        "| Field | Value |",
        "| --- | --- |",
        f"| Release acceptance | **{verdict}** (commit status: {status_text}) |",
        f"| Rollback | {rb_line} |",
        f"| Deployment | commit `{dep['short_commit']}` · {run_label} |",
        f"| Backend identity | {_format_identity_cell(record['identity'], 'backend')} |",
        f"| Frontend identity | {_format_identity_cell(record['identity'], 'frontend')} |",
        f"| Operation ID | `{dep['operation_id']}` |",
    ]
    if sup["is_superseded"]:
        newer_short = (sup["superseding_commit"] or "unknown")[:12]
        if sup.get("superseding_run_url") and sup.get("superseding_run_id"):
            link = f"[Run #{sup['superseding_run_id']}]({sup['superseding_run_url']})"
        else:
            link = "manual/unlinked deploy"
        lines += ["", f"> Superseded at `{sup['detected_at']}` by commit `{newer_short}` — {link}."]
    elif verdict == "BLOCKED" and acc.get("status_skipped_reason") in ("missing_config", "incomplete_account"):
        lines += [
            "",
            f"> Missing configuration in `{env}`: check secrets are unset or incomplete. "
            "No commit status was published; SM-01 results remain recorded below.",
        ]

    lines += [
        "",
        f"### Required Checks (`{env}` — {counts['PASS']} PASS, {counts['FAIL']} FAIL, "
        f"{counts['BLOCKED']} BLOCKED, {counts['N/A']} N/A)",
        "",
        "| Scenario | Check | Status | Evidence / Reason |",
        "| --- | --- | --- | --- |",
    ]
    for check in record["checks"]:
        lines.append(
            f"| {check['scenario']} | {check['title']} (`{check['id']}`) | "
            f"`{check['status']}` | {_format_evidence(check)} |"
        )
    return "\n".join(lines) + "\n"


def _load_report(path):
    if not path.is_file():
        return None
    try:
        return json.loads(path.read_text())
    except (OSError, ValueError):
        return None


def summarize(
    env,
    *,
    manifest_path=MANIFEST_PATH,
    report_path=None,
    archive_path=None,
    publish_status=publish_commit_status,
    get=sm01_get,
    resolve=resolve_commit,
    is_ancestor=git_is_ancestor,
    find_run=find_superseding_run,
):
    sha = os.environ["GITHUB_SHA"]
    if not HEX40.fullmatch(sha):
        raise ValueError("Expected full deploy SHA")
    run_id = os.getenv("GITHUB_RUN_ID", "0")
    try:
        run_attempt = int(os.getenv("GITHUB_RUN_ATTEMPT", "1"))
        if run_attempt < 1:
            raise ValueError
    except ValueError:
        run_attempt = 1
    repo = os.getenv("GITHUB_REPOSITORY", "")
    run_url = f"https://github.com/{repo}/actions/runs/{run_id}" if repo and run_id else ""

    manifest = load_manifest(manifest_path)
    runner_temp = Path(os.environ["RUNNER_TEMP"])
    report_file = report_path or (runner_temp / CHECKS_REPORT_NAME)
    archive_file = archive_path or (runner_temp / ACCEPTANCE_ARCHIVE_NAME)
    report = _load_report(report_file)

    rollout_deployed = os.getenv("ROLLOUT_DEPLOYED", "true") == "true"
    rollout_superseded = os.getenv("ROLLOUT_SUPERSEDED", "") == "true"
    rollout_superseded_commit = os.getenv("ROLLOUT_SUPERSEDED_COMMIT", "")
    secrets_configured = os.getenv("NYXID_CHECK_SECRETS_CONFIGURED", "") == "true"

    target = None
    raw_target = os.getenv("NYXID_DEPLOY_TARGET")
    if raw_target:
        try:
            target = load_target(env, raw_target)
        except DeployError:
            target = None

    live_identity = None
    already_superseded = rollout_superseded or (
        isinstance(report, dict) and isinstance(report.get("superseded"), dict)
        and bool(report["superseded"].get("is_superseded"))
    )
    if target is not None and not already_superseded:
        live_identity = read_live_identity(target, get=get)

    record = evaluate_acceptance(
        env, sha, run_id, run_attempt,
        manifest=manifest,
        report=report,
        rollout_deployed=rollout_deployed,
        rollout_superseded=rollout_superseded,
        rollout_superseded_commit=rollout_superseded_commit,
        live_identity=live_identity,
        target=target,
        secrets_configured=secrets_configured,
        run_url=run_url,
        resolve=resolve,
        is_ancestor=is_ancestor,
        find_run=find_run,
    )

    desired_state = record["acceptance"]["status_state"]
    if desired_state is not None:
        try:
            publish_status(
                sha,
                desired_state,
                record["acceptance"]["status_context"],
                record["acceptance"]["status_description"],
                run_url,
            )
            record["acceptance"]["status_published"] = True
        except (OSError, subprocess.SubprocessError, ValueError):
            record["acceptance"]["status_published"] = False
            print("::warning::Release acceptance commit status publication failed.")

    serialized = json.dumps(record, sort_keys=True)
    archive_file.write_text(serialized + "\n")
    summary_md = render_summary(record)
    if os.getenv("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as handle:
            handle.write(summary_md)
    if os.getenv("GITHUB_OUTPUT"):
        with open(os.environ["GITHUB_OUTPUT"], "a") as handle:
            print(
                "archive_ready=true",
                f"verdict={record['acceptance']['verdict'].lower()}",
                sep="\n",
                file=handle,
            )
    return record


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="command", required=True)
    sum_parser = subparsers.add_parser("summarize")
    sum_parser.add_argument("target", choices=TARGETS)
    args = parser.parse_args()
    if args.command == "summarize":
        try:
            summarize(args.target)
        except Exception as error:  # noqa: BLE001
            # Acceptance reporting must never fail the deploy job: a failed job removes the
            # release from rollback evidence. Report only the error type; details can be private.
            print(f"::warning::Release acceptance summary failed ({type(error).__name__}).")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
