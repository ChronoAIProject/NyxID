#!/usr/bin/env python3
"""Exercise an already-running local NyxID server through its public HTTP API.

Requires a disposable database, NYXID_ADMIN_SETUP_SECRET matching the server,
and a generated NYXID_LIVE_PASSWORD for the local fixture's admin account.
Start the development server with NYXID_PROXY_ALLOW_DEV_LOOPBACK=true.
Requires python3-pymongo for the disposable global-mode fixture.
Run inside the server's container/network namespace so its custom connection can
reach the loopback HTTP fixture. No provider credentials or paid services are used.
"""

import concurrent.futures
import http.server
import json
import os
import secrets
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from datetime import datetime
from pymongo import MongoClient


BASE = os.environ.get("NYXID_LIVE_BASE_URL", "http://127.0.0.1:3001").rstrip("/")
if urllib.parse.urlsplit(BASE).hostname not in {"localhost", "127.0.0.1", "::1"}:
    raise SystemExit("This fixture accepts only a local server with disposable data")

observed = []


class Downstream(http.server.BaseHTTPRequestHandler):
    def handle_call(self):
        self.rfile.read(int(self.headers.get("Content-Length", "0")))
        observed.append((self.command, self.path))
        payload = json.dumps({"method": self.command, "path": self.path}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    do_GET = do_PUT = do_DELETE = handle_call

    def log_message(self, *_args):
        pass


def call(method, path, body=None, token=None, expected=(200,), headers=None):
    request_headers = {"Content-Type": "application/json", **(headers or {})}
    if token:
        request_headers["Authorization"] = "Bearer " + token
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(BASE + path, data, request_headers, method=method)
    try:
        with urllib.request.urlopen(request, timeout=20) as response:
            status, raw = response.status, response.read()
    except urllib.error.HTTPError as error:
        status, raw = error.code, error.read()
    result = json.loads(raw) if raw else None
    if status not in expected:
        # Do not print successful key/token response bodies on fixture failure.
        error = result.get("error") if isinstance(result, dict) else None
        raise AssertionError(f"{method} {path}: HTTP {status}, error={error}")
    return result


def run():
    fixture = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Downstream)
    threading.Thread(target=fixture.serve_forever, daemon=True).start()
    fixture_url = f"http://127.0.0.1:{fixture.server_port}"
    suffix = secrets.token_hex(4)
    email = os.environ.get("NYXID_LIVE_EMAIL", "org-key-live@example.test")
    password = os.environ["NYXID_LIVE_PASSWORD"]
    # The first run bootstraps an admin. Repeated runs authenticate that same
    # local account and create independent organizations and connections.
    call("POST", "/api/v1/auth/setup", {
        "email": email, "password": password, "display_name": "Local API fixture",
    }, os.environ["NYXID_ADMIN_SETUP_SECRET"], expected=(200, 403))
    login = call("POST", "/api/v1/auth/login", {
        "email": email, "password": password, "client": "cli",
    })
    human = login["access_token"]
    org = call("POST", "/api/v1/orgs", {"display_name": "API fixture " + suffix},
               human, expected=(200, 201))["id"]
    connection = call("POST", "/api/v1/keys", {
        "label": "Local downstream", "slug": "org-live-" + suffix,
        "endpoint_url": fixture_url, "auth_method": "none", "target_org_id": org,
    }, human, expected=(200, 201))
    service = connection["id"]
    key = call("POST", "/api/v1/api-keys", {
        "name": "Scoped deployment", "scopes": "proxy", "target_org_id": org,
        "allowed_service_ids": [service], "allow_all_services": False,
        "allow_all_nodes": False,
    }, human, expected=(200, 201))["full_key"]
    proxy = "/api/v1/proxy/s/" + connection["slug"]
    history = "/api/v1/approvals/requests?org_id=" + org
    policy = "/api/v1/approvals/service-configs/" + service + "?org_id=" + org
    checks = []

    for method in ("GET", "PUT", "DELETE"):
        before = len(observed)
        result = call(method, proxy + "/default", {} if method != "GET" else None, key)
        assert result["method"] == method and len(observed) == before + 1
        checks.append("default " + method + " reaches downstream")
    assert call("GET", history, token=human)["total"] == 0
    checks.append("default dispatch creates zero approvals")

    # The upstream Off default must not override the explicit Writes only marker.
    database = os.environ["NYXID_LIVE_DATABASE"]
    assert database.startswith("nyxid_issue")
    db = MongoClient(os.environ.get("NYXID_LIVE_MONGO_URL", "mongodb://mongo:27019/?replicaSet=rs0&directConnection=true"))[database]
    now = datetime.utcnow()
    db.notification_channels.update_one({"user_id": org}, {
        "$set": {"approval_writes_only": True, "updated_at": now},
        "$unset": {"approval_required": ""},
        "$setOnInsert": {"_id": str(uuid.uuid4()), "created_at": now},
    }, upsert=True)
    before = len(observed)
    assert call("GET", proxy + "/explicit-writes-only", token=key)["method"] == "GET"
    assert len(observed) == before + 1
    checks.append("explicit global Writes only allows reads")
    before = len(observed)
    call("PUT", proxy + "/explicit-writes-only", {}, key, expected=(403,),
         headers={"X-NyxID-Approval-Wait-Seconds": "1"})
    assert len(observed) == before
    checks.append("explicit global Writes only still holds organization writes")
    db.notification_channels.update_one({"user_id": org}, {
        "$unset": {"approval_required": "", "approval_writes_only": ""},
    })

    call("PUT", policy, {"approval_required": True, "approval_mode": "per_request"}, human)
    before = len(observed)
    with concurrent.futures.ThreadPoolExecutor(max_workers=1) as executor:
        waiting = executor.submit(call, "PUT", proxy + "/approved", {}, key,
                                  headers={"X-NyxID-Approval-Wait-Seconds": "10"})
        deadline = time.monotonic() + 8
        pending = None
        while time.monotonic() < deadline:
            rows = call("GET", history + "&status=pending", token=human)["requests"]
            pending = next((row for row in rows if row["service_slug"] == connection["slug"]), None)
            if pending:
                break
            time.sleep(0.1)
        assert pending is not None and pending["from_org_policy"]
        assert len(observed) == before and not waiting.done()
        call("POST", "/api/v1/approvals/requests/" + pending["id"] + "/decide",
             {"approved": True}, human)
        assert waiting.result()["method"] == "PUT"
    assert len(observed) == before + 1
    checks.append("explicit org approval holds request and dispatches once after approval")

    call("PUT", policy, {"approval_required": True, "default_effect": "deny"}, human)
    before = len(observed)
    call("PUT", proxy + "/denied", {}, key, expected=(403,))
    assert len(observed) == before
    checks.append("explicit Deny blocks downstream")

    other = call("POST", "/api/v1/keys", {
        "label": "Out of scope", "slug": "org-other-" + suffix,
        "endpoint_url": fixture_url, "auth_method": "none", "target_org_id": org,
    }, human, expected=(200, 201))
    call("PUT", "/api/v1/proxy/s/" + other["slug"] + "/out-of-scope", {}, key,
         expected=(403,))
    assert len(observed) == before
    checks.append("ungranted org service is rejected before dispatch")
    print(json.dumps({"checks": checks, "passed": len(checks), "downstream_calls": len(observed)}, indent=2))
    fixture.shutdown()


if __name__ == "__main__":
    run()
