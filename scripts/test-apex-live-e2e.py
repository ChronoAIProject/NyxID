#!/usr/bin/env python3
"""Isolated live NyxID APEX onboarding and fake-provider qualification.

Layer A uses the normal server executable. Layer B uses the existing cfg(test)
startup child, which calls production server_main, with local fake upstreams.
All configuration/identities are disposable; no live agency is contacted.
"""
import argparse
import base64
import datetime
import hashlib
import http.client
import http.cookies
import http.server
import json
import os
import pathlib
import re
import secrets
import signal
import socket
import subprocess
import tempfile
import threading
import time
import urllib.parse
import uuid


def b64(data):
    return base64.urlsafe_b64encode(data).decode().rstrip("=")


def unb64(value):
    return base64.urlsafe_b64decode(value + "=" * (-len(value) % 4))


def free_port():
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class Journey:
    def __init__(self, args):
        self.args = args
        self.root = pathlib.Path(args.root).resolve()
        self.root.mkdir(parents=True, exist_ok=True, mode=0o700)
        self.root.chmod(0o700)
        self.records = []
        self.canaries = []
        self.private_files = []
        self.server = None
        self.fake = None
        self.fake_thread = None
        self.clients = {}
        self.codes = {}
        self.jtis = set()
        self.counts = {"token": 0, "agency": 0, "refresh": {}}
        self.fake_errors = []
        self.api_port = args.api_port or free_port()
        self.internal_port = args.internal_port or free_port()
        self.fake_port = args.fake_port or free_port()
        self.base = f"http://127.0.0.1:{self.api_port}"
        self.origin = f"http://127.0.0.1:{self.fake_port}"
        self.cookies = {}
        self.checked_responses = 0
        self.checked_cli_outputs = 0
        self.storage_secrets = []
        self.token = None
        self.setup_secret = secrets.token_hex(32)
        self.password = secrets.token_urlsafe(24)
        self.storage_secrets.extend([self.setup_secret, self.password])
        self.db_url = args.database_url
        parsed = urllib.parse.urlsplit(self.db_url)
        assert parsed.hostname in ("127.0.0.1", "localhost"), "E2E requires isolated loopback MongoDB"
        assert parsed.path.strip("/").startswith(("nyxt", "nyxid_test_", "nyxid_apex3169_e2e")), "E2E needs its own database name"
        assert len({self.api_port, self.internal_port, self.fake_port}) == 3
        for port in (self.api_port, self.internal_port, self.fake_port):
            with socket.socket() as sock:
                sock.bind(("127.0.0.1", port))

    @staticmethod
    def file_hash(path):
        digest = hashlib.sha256()
        with open(path, "rb") as source:
            for block in iter(lambda: source.read(8 * 1024 * 1024), b""):
                digest.update(block)
        return digest.hexdigest()

    def run(self, cmd, **kwargs):
        result = subprocess.run(cmd, capture_output=True, timeout=kwargs.pop("timeout", 30), **kwargs)
        self.records.append({"tool": str(cmd[0]), "operation": str(cmd[1]), "exit": result.returncode})
        assert result.returncode == 0, f"command failed: {cmd[0]} (see restricted artifacts)"
        return result.stdout

    def key(self, label):
        path = self.root / f"{label}.private.pem"
        self.run(["openssl", "genpkey", "-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-out", str(path)])
        path.chmod(0o600)
        self.private_files.append(path)
        public = self.run(["openssl", "pkey", "-in", str(path), "-pubout", "-outform", "DER"])
        point = public[-65:]
        assert point[0] == 4
        jwk = {"crv": "P-256", "kty": "EC", "x": b64(point[1:33]), "y": b64(point[33:])}
        kid = b64(hashlib.sha256(json.dumps(jwk, sort_keys=True, separators=(",", ":")).encode()).digest())
        der = self.run(["openssl", "pkey", "-in", str(path), "-outform", "DER"])
        offset = der.find(b"\x04\x20")
        assert offset >= 0
        self.canaries.extend([path.read_text().splitlines()[1], b64(der[offset + 2:offset + 34])])
        return path, kid

    def check_private(self, raw, surface):
        for canary in self.canaries:
            assert canary.encode() not in raw, "Private-key canary appeared in " + surface

    def remember_secrets(self, value):
        if isinstance(value, dict):
            for name, item in value.items():
                if name in {"access_token", "refresh_token", "api_key", "client_secret", "password"} and isinstance(item, str) and item:
                    self.storage_secrets.append(item)
                self.remember_secrets(item)
        elif isinstance(value, list):
            for item in value:
                self.remember_secrets(item)

    def http(self, method, path, body=None, auth=True, expected=None):
        url = path if path.startswith("http") else self.base + path
        parsed = urllib.parse.urlsplit(url)
        assert parsed.scheme == "http" and parsed.hostname == "127.0.0.1", "Only local HTTP peers may be called"
        assert parsed.port in (self.api_port, self.fake_port) and not parsed.username and not parsed.fragment
        token = auth if isinstance(auth, str) else self.token if auth else None
        headers = {}
        if token:
            headers["Authorization"] = "Bearer " + token
        if parsed.netloc in self.cookies:
            headers["Cookie"] = self.cookies[parsed.netloc]
        payload = None
        if body is not None:
            payload = json.dumps(body).encode()
            headers["Content-Type"] = "application/json"
        connection = http.client.HTTPConnection("127.0.0.1", parsed.port, timeout=20)
        try:
            target = parsed.path or "/"
            if parsed.query:
                target += "?" + parsed.query
            connection.request(method, target, body=payload, headers=headers)
            response = connection.getresponse()
            status = response.status
            raw_headers = response.getheaders()
            pairs = {name.lower(): value for name, value in raw_headers}
            raw = response.read()
        finally:
            connection.close()
        self.check_private(raw, "an HTTP response")
        self.check_private(json.dumps(raw_headers).encode(), "HTTP response headers")
        self.checked_responses += 1
        if "set-cookie" in pairs:
            cookies = http.cookies.SimpleCookie()
            cookies.load(self.cookies.get(parsed.netloc, ""))
            for name, value in raw_headers:
                if name.lower() == "set-cookie":
                    cookies.load(value)
            self.cookies[parsed.netloc] = "; ".join(name + "=" + item.value for name, item in cookies.items())
        # Persist only route/status metadata: no queries, headers or raw bodies.
        route = re.sub(r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}", "{id}", parsed.path)
        self.records.append({"method": method, "path_template": route, "status": status})
        if expected is not None:
            assert status in expected, f"{method} {route} returned {status}; expected {expected}"
        try:
            value = json.loads(raw)
        except (json.JSONDecodeError, UnicodeDecodeError):
            value = raw.decode(errors="replace")
        self.remember_secrets(value)
        return status, value, pairs

    def api(self, method, path, body=None, **kwargs):
        return self.http(method, "/api/v1" + path, body, expected=[200, 201, 204], **kwargs)[1]

    def cli(self, words, ok=True):
        assert self.args.cli, "CLI executable is required for this invocation"
        env = os.environ.copy()
        env.update(NYXID_ACCESS_TOKEN=self.token, NYXID_URL=self.base, NYXID_PROFILE="apex3169-e2e", BROWSER="false")
        env.pop("NYXID_API_KEY", None)
        cmd = [self.args.cli, *words, "--base-url", self.base, "--output", "json"]
        result = subprocess.run(cmd, input=b"", capture_output=True, env=env, cwd=self.root, timeout=25)
        output = result.stdout + result.stderr
        for canary in self.canaries:
            assert canary.encode() not in output, "Private-key canary appeared in CLI output"
        self.checked_cli_outputs += 1
        self.records.append({"cli_operation": " ".join(words[:3]), "exit": result.returncode})
        assert (result.returncode == 0) == ok, f"CLI exit mismatch: {' '.join(words[:3])}"
        return result

    def start(self):
        private = self.root / "jwt.private.pem"
        public = self.root / "jwt.public.pem"
        self.run(["openssl", "genrsa", "-traditional", "-out", str(private), "4096"])
        self.run(["openssl", "rsa", "-in", str(private), "-RSAPublicKey_out", "-out", str(public)])
        self.private_files.extend([private, public])
        self.canaries.append(private.read_text().splitlines()[1])
        env = {"PATH": os.environ["PATH"], "RUST_MIN_STACK": "16777216", "DATABASE_URL": self.db_url,
               "ENCRYPTION_KEY": secrets.token_hex(32), "JWT_PRIVATE_KEY_PATH": str(private), "JWT_PUBLIC_KEY_PATH": str(public),
               "NYXID_ADMIN_SETUP_SECRET": self.setup_secret, "BASE_URL": self.base, "FRONTEND_URL": self.base,
               "PORT": str(self.api_port), "INTERNAL_BIND_ADDR": f"127.0.0.1:{self.internal_port}",
               "ENVIRONMENT": "development", "CONTEXTUAL_RECORD_WRITES": "true", "CONTEXTUAL_RECORD_WRITERS_DRAINED": "true",
               "SHARE_ANALYTICS": "false", "SHUTDOWN_DRAIN_TIMEOUT_SECS": "2", "CHAIN_VERIFY_INTERVAL_SECS": "0",
               "OAUTH_REFRESH_SWEEP_INTERVAL_SECS": "1", "OAUTH_REFRESH_SWEEP_WINDOW_SECS": "0",
               "SMTP_HOST": "127.0.0.1", "SMTP_PORT": "1", "RUST_LOG": "nyxid=info",
               "HTTP_PROXY": "http://127.0.0.1:1", "HTTPS_PROXY": "http://127.0.0.1:1", "ALL_PROXY": "http://127.0.0.1:1",
               "NO_PROXY": "127.0.0.1,localhost"}
        cmd = [self.args.server]
        if self.args.test_server:
            cmd += ["--exact", "startup_signal_tests::startup_signal_child", "--nocapture", "--test-threads=1"]
            env["NYXID_TEST_STARTUP_STEP"] = "apex3169-live-no-pause"
        log = open(self.root / "server.log", "wb")
        self.server = subprocess.Popen(cmd, cwd=self.root, env=env, stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
        log.close()
        self.records.append({"server_command": cmd, "pid": self.server.pid, "base": self.base,
                             "internal_port": self.internal_port, "fake_port": self.fake_port,
                             "environment_keys": sorted(env), "database": urllib.parse.urlsplit(self.db_url).path,
                             "server_sha256": self.file_hash(self.args.server),
                             "cli_sha256": self.file_hash(self.args.cli) if self.args.cli else None})
        deadline = time.monotonic() + 120
        while time.monotonic() < deadline:
            assert self.server.poll() is None, "E2E server exited during startup (see server.log)"
            try:
                status, health, _ = self.http("GET", "/health", auth=False)
            except OSError:
                time.sleep(0.2)
                continue
            if status == 200:
                if self.args.expected_commit:
                    assert health["commit"].startswith(self.args.expected_commit[:12]), "Serving commit mismatch"
                self.records.append({"health": {name: health[name] for name in ("status", "version", "commit")}})
                return
            time.sleep(0.2)
        raise AssertionError("E2E server readiness timed out")

    def bootstrap(self):
        self.http("POST", "/api/v1/auth/setup", {"email": "admin@apex-fixture.test", "password": self.password,
                  "display_name": "APEX local admin"}, auth=self.setup_secret, expected=[200])
        login = self.api("POST", "/auth/login", {"email": "admin@apex-fixture.test", "password": self.password, "client": "token"}, auth=False)
        self.token = login["access_token"]
        self.api("PUT", "/notifications/settings", {"global_approval_mode": "off"})

    def create_provider(self, name, method="client_secret_post", mode="user", client=None, secret=None):
        origin = self.origin if self.args.layer == "b" else "https://apex-fixture.example"
        body = {"name": "Local fixture " + name, "slug": "fixture-" + name, "provider_type": "oauth2", "credential_mode": mode,
                "authorization_url": origin + "/authorize/" + name, "token_url": origin + "/token/" + name,
                "supports_pkce": True, "default_scopes": ["cpf.read"], "token_endpoint_auth_method": method}
        if client:
            body["client_id"] = client
        if secret:
            body["client_secret"] = secret
        return self.api("POST", "/providers", body)

    def catalog(self, provider, name, upstream=None):
        return self.api("POST", "/services", {"name": "Local fixture " + name, "slug": "fixture-" + name,
                        "service_type": "http", "base_url": upstream or (self.origin if self.args.layer == "b" else "https://apex-fixture.example"),
                        "auth_method": "bearer", "auth_key_name": "Authorization", "service_category": "connection",
                        "provider_config_id": provider["id"], "proxy_operation_policy": {"rules": [{"method": "GET", "path_template": "/fixture/read"}]}})

    def import_key(self, provider, path, kid, ok=True):
        if self.args.cli:
            self.cli(["admin", "provider", "set-apex", provider["id"], "--signing-key-file", str(path), "--expected-kid", kid], ok=ok)
        else:
            self.http("PUT", "/api/v1/providers/" + provider["id"], {"client_signing_key_pem": path.read_text(), "expected_signing_kid": kid}, expected=[200] if ok else [400])

    def onboarding(self, name="signed", environment="sandbox"):
        provider = self.create_provider(name)
        path = "/providers/" + provider["id"]
        self.api("PUT", path, {"is_active": False})
        profile = {"environment": environment, "resources": []}
        profile_file = self.root / (name + ".profile.json")
        profile_file.write_text(json.dumps(profile))
        if self.args.cli:
            self.cli(["admin", "provider", "set-apex", provider["id"], "--profile-file", str(profile_file)])
        else:
            self.api("PUT", path, {"credential_mode": "admin", "token_endpoint_auth_method": "private_key_jwt", "apex_profile": profile})
        keyless = self.api("GET", path)
        assert not keyless["has_client_signing_key"] and keyless["client_assertion"]["public_jwks"] == []
        key, kid = self.key(name)
        self.import_key(provider, key, kid)
        jwks_path = "/.well-known/apex/" + provider["id"] + "/jwks.json"
        self.http("GET", jwks_path, auth=False, expected=[404])
        self.api("PUT", path, {"is_active": True})
        _, jwks, _ = self.http("GET", jwks_path, auth=False, expected=[200])
        assert len(jwks["keys"]) == 1 and jwks["keys"][0]["kid"] == kid and "d" not in jwks["keys"][0]
        setup = self.api("GET", path)
        assert not setup["apex_setup"]["oauth_ready"] and not setup["apex_setup"]["client_id_present"]
        assert not setup["apex_setup"]["app_api_key_present"] and setup["apex_setup"]["jwks_published"]
        if self.args.cli:
            shown = self.cli(["admin", "provider", "show", provider["id"]])
            assert json.loads(shown.stdout)["apex_setup"] == setup["apex_setup"]
            self.records.append({"checkpoint": "cli_setup_matches_admin", "matches": True})
        before = self.counts["token"]
        status, _, _ = self.http("GET", "/api/v1/providers/" + provider["id"] + "/connect/oauth")
        assert status in (400, 403, 409, 422, 503) and self.counts["token"] == before
        service = self.catalog(provider, name)
        if self.args.cli:
            self.cli(["service", "add", service["slug"], "--oauth", "--no-wait"], ok=False)
        self.import_key(provider, key, kid)
        repeated = self.api("GET", path)
        assert repeated["updated_at"] == setup["updated_at"] and repeated["client_assertion"] == setup["client_assertion"]
        other, other_kid = self.key(name + "-other")
        self.import_key(provider, other, other_kid, ok=False)
        unchanged = self.api("GET", path)
        assert unchanged["client_assertion"] == setup["client_assertion"]
        self.records.append({"checkpoint": "profile_first_import_enable", "provider_id": provider["id"], "environment": environment,
                             "kid": kid, "keyless_before_import": True, "published_key_count": len(jwks["keys"]),
                             "private_jwk_members_absent": True, "setup": setup["apex_setup"],
                             "same_key_import_noop": repeated["updated_at"] == setup["updated_at"],
                             "different_key_without_rotation_refused": True, "incomplete_launch_refused": True})
        return provider, service, key, kid

    def manager_boundary(self, provider, key, kid):
        user = self.api("POST", "/admin/users", {"email": "manager@apex-fixture.test", "password": self.password,
                        "display_name": "Local catalog manager", "role": "user"})
        roles = self.api("GET", "/admin/roles")["roles"]
        for slug in ("operator", "catalog_manager"):
            role = next(r for r in roles if r["slug"] == slug)
            self.api("POST", "/admin/users/" + user["id"] + "/roles/" + role["id"])
        login = self.api("POST", "/auth/login", {"email": "manager@apex-fixture.test", "password": self.password, "client": "token"}, auth=False)
        manager = login["access_token"]
        # Positive permission control through the same real Catalog Manager surface.
        self.api("POST", "/providers", {"name": "Manager ordinary fixture", "slug": "fixture-manager-ordinary", "provider_type": "oauth2",
                 "credential_mode": "user", "authorization_url": "https://fixture.example/authorize", "token_url": "https://fixture.example/token"}, auth=manager)
        for body in [{"client_signing_key_pem": key.read_text(), "expected_signing_kid": kid},
                     {"client_assertion": {"audience": "https://fixture.example/token"}},
                     {"apex_profile": {"environment": "sandbox", "resources": []}}]:
            self.http("PUT", "/api/v1/providers/" + provider["id"], body, auth=manager, expected=[403])

        self.records.append({"checkpoint": "catalog_manager_boundary", "ordinary_create_positive_control": True,
                             "signing_import_assertion_and_profile_edits_refused": 3})

    def connect(self, provider, service):
        key = self.api("POST", "/keys", {"service_slug": service["slug"], "label": "Local E2E consent"})
        launch = self.api("GET", "/providers/" + provider["id"] + "/connect/oauth?key_id=" + key["api_key_id"])
        query = urllib.parse.parse_qs(urllib.parse.urlsplit(launch["authorization_url"]).query)
        assert query["code_challenge_method"] == ["S256"] and len(query["code_challenge"][0]) == 43
        assert "client_secret" not in query
        if self.args.layer == "b":
            _, _, consent = self.http("GET", launch["authorization_url"], auth=False, expected=[302, 303, 307])
            self.http("GET", consent["location"], expected=[302, 303])
            current = self.api("GET", "/keys/" + key["id"])
            assert current["status"] == "active", "OAuth callback did not install an active credential"
        self.records.append({"checkpoint": "oauth_connect", "provider_id": provider["id"], "client_id": query["client_id"][0],
                             "pkce": query["code_challenge_method"][0], "scope": query.get("scope"),
                             "secret_absent_from_authorize": True, "callback_installed_active_token": self.args.layer == "b"})
        return key, launch

    def conventional(self):
        for method in ("client_secret_post", "client_secret_basic", "none"):
            name = method.replace("client_secret_", "")
            client = "fake-" + name
            provider = self.create_provider(name, method=method, mode="admin", client=client, secret=None if method == "none" else "fake-secret-" + name)
            self.clients[client] = {"method": method, "initial_ttl": 1 if self.args.layer == "b" else 300}
            service = self.catalog(provider, name)
            key, _ = self.connect(provider, service)
            if self.args.layer == "b":
                self.wait_for_refresh(client, key)

    def wait_for_refresh(self, client, key):
        deadline = time.monotonic() + 25
        while time.monotonic() < deadline:
            current = self.api("GET", "/keys/" + key["id"])
            expiry = current.get("expires_at")
            if self.counts["refresh"].get(client, 0) >= 1 and current["status"] == "active" and expiry:
                timestamp = datetime.datetime.fromisoformat(expiry.replace("Z", "+00:00")).timestamp()
                if timestamp > time.time() + 30:
                    self.records.append({"checkpoint": "refresh_persisted", "client_id": client,
                                         "status": current["status"], "expires_at": expiry})
                    return
            time.sleep(0.2)
        raise AssertionError("OAuth refresh was not observed and persisted")

    def verify_assertion(self, params, config):
        encoded = params["client_assertion"]
        header_part, body_part, signature = encoded.split(".")
        header, claims = json.loads(unb64(header_part)), json.loads(unb64(body_part))
        assert header["alg"] == "ES256" and header["kid"] == config["kid"]
        assert params["client_assertion_type"] == "urn:ietf:params:oauth:client-assertion-type:jwt-bearer"
        assert claims["iss"] == claims["sub"] == params["client_id"]
        assert claims["aud"] == "https://fake-apex.example/token"
        now = int(time.time())
        assert now - 10 <= claims["iat"] <= now + 5 and claims["exp"] > now and 1 <= claims["exp"] - claims["iat"] <= 300
        assert uuid.UUID(claims["jti"]).version == 4 and claims["jti"] not in self.jtis
        self.jtis.add(claims["jti"])
        _, jwks, _ = self.http("GET", config["jwks"], auth=False, expected=[200])
        jwk = next(j for j in jwks["keys"] if j["kid"] == header["kid"])
        assert "d" not in jwk
        canonical = {k: jwk[k] for k in ("crv", "kty", "x", "y")}
        assert b64(hashlib.sha256(json.dumps(canonical, sort_keys=True, separators=(",", ":")).encode()).digest()) == header["kid"]
        der = bytes.fromhex("3059301306072a8648ce3d020106082a8648ce3d030107034200") + b"\x04" + unb64(jwk["x"]) + unb64(jwk["y"])
        def integer(raw):
            raw = raw.lstrip(b"\0") or b"\0"
            if raw[0] & 128:
                raw = b"\0" + raw
            return b"\x02" + bytes([len(raw)]) + raw
        raw_signature = unb64(signature)
        assert len(raw_signature) == 64
        components = integer(raw_signature[:32]) + integer(raw_signature[32:])
        with tempfile.TemporaryDirectory(dir=self.root) as temp:
            temp = pathlib.Path(temp)
            (temp / "public.pem").write_text("-----BEGIN PUBLIC KEY-----\n" + base64.b64encode(der).decode() + "\n-----END PUBLIC KEY-----\n")
            (temp / "signature.der").write_bytes(b"\x30" + bytes([len(components)]) + components)
            self.run(["openssl", "dgst", "-sha256", "-verify", str(temp / "public.pem"), "-signature", str(temp / "signature.der")], input=(header_part + "." + body_part).encode())

    def start_fake(self):
        journey = self
        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass
            def answer(self, code, value):
                payload = json.dumps(value).encode()
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)
            def do_GET(self):
                try:
                    if self.path == "/fixture/read":
                        journey.counts["agency"] += 1
                        assert self.headers.get("x-apex-apikey") == "fake-sandbox-app-key"
                        assert self.headers.get("Authorization", "").startswith("Bearer fake-access-fake-signed-")
                        journey.records.append({"checkpoint": "agency_headers", "bearer_matched": True, "application_key_matched": True})
                        self.answer(200, {"fixture": "approved sandbox read", "ok": True})
                    else:
                        query = urllib.parse.parse_qs(urllib.parse.urlsplit(self.path).query)
                        expected_callback = journey.base + "/api/v1/providers/callback"
                        state = query.get("state", [])
                        if (query.get("redirect_uri") != [expected_callback]
                                or len(state) != 1 or not re.fullmatch(r"[A-Za-z0-9_-]{1,256}", state[0])
                                or "\r" in state[0] or "\n" in state[0]):
                            journey.fake_errors.append("invalid_callback_or_state")
                            self.answer(400, {"fixture_error": "invalid callback or state"})
                            return
                        assert query["code_challenge_method"] == ["S256"]
                        code = str(uuid.uuid4())
                        journey.codes[code] = query["code_challenge"][0]
                        location = expected_callback + "?" + urllib.parse.urlencode({"code": code, "state": state[0]})
                        self.send_response(302)
                        self.send_header("Location", location)
                        self.end_headers()
                except Exception as error:
                    journey.fake_errors.append(type(error).__name__)
                    self.answer(500, {"fixture_error": "fake validation failed"})
            def do_POST(self):
                try:
                    journey.counts["token"] += 1
                    params = dict(urllib.parse.parse_qsl(self.rfile.read(int(self.headers["Content-Length"])).decode()))
                    authorization = self.headers.get("Authorization")
                    client = params.get("client_id")
                    if authorization:
                        assert authorization.startswith("Basic ")
                        client, secret = base64.b64decode(authorization[6:]).decode().split(":", 1)
                        assert secret == "fake-secret-basic"
                    config = journey.clients[client]
                    if config["method"] == "private_key_jwt":
                        assert authorization is None and "client_secret" not in params
                        journey.verify_assertion(params, config)
                    elif config["method"] == "none":
                        assert authorization is None and "client_secret" not in params
                    elif config["method"] == "client_secret_post":
                        assert authorization is None and params["client_secret"] == "fake-secret-post"
                    else:
                        assert authorization is not None and "client_secret" not in params
                    refresh = params["grant_type"] == "refresh_token"
                    if refresh:
                        assert params["refresh_token"] == "fake-refresh-" + client
                        journey.counts["refresh"][client] = journey.counts["refresh"].get(client, 0) + 1
                    else:
                        assert params["grant_type"] == "authorization_code"
                        assert b64(hashlib.sha256(params["code_verifier"].encode()).digest()) == journey.codes.pop(params["code"])
                    journey.records.append({"checkpoint": "token_endpoint_verified", "client_id": client, "method": config["method"],
                                            "grant": params["grant_type"], "pkce_s256_verified": not refresh,
                                            "es256_claims_jwks_verified": config["method"] == "private_key_jwt",
                                            "public_secret_and_auth_header_absent": config["method"] == "none"})
                    self.answer(200, {"access_token": "fake-access-" + client + "-" + str(journey.counts["token"]),
                                     "refresh_token": "fake-refresh-" + client, "token_type": "Bearer", "scope": "cpf.read",
                                     "expires_in": 300 if refresh else config.get("initial_ttl", 300)})
                except Exception as error:
                    journey.fake_errors.append(type(error).__name__)
                    self.answer(400, {"fixture_error": "fake token validation failed"})
        self.fake = http.server.ThreadingHTTPServer(("127.0.0.1", self.fake_port), Handler)
        self.fake_thread = threading.Thread(target=self.fake.serve_forever, daemon=True)
        self.fake_thread.start()

    def configure_signed(self, provider, service, kid, environment="sandbox", ttl=1):
        client = "fake-" + ("signed" if environment == "sandbox" else "production")
        profile = {"environment": environment, "resource_origin": self.origin, "resources": [{"catalog_service_id": service["id"],
                   "sandbox_get_paths": ["/fixture/read"], "default_scopes": ["cpf.read"], "allowed_scopes": ["cpf.read"]}],
                   "token_lifetime_secs": 300, "refresh_supported": environment == "sandbox"}
        self.api("PUT", "/providers/" + provider["id"], {"apex_profile": profile, "client_assertion": {"audience": "https://fake-apex.example/token"},
                 "client_id": client, "apex_api_key": "fake-sandbox-app-key" if environment == "sandbox" else "fake-production-app-key"})
        self.clients[client] = {"method": "private_key_jwt", "kid": kid, "jwks": self.base + "/.well-known/apex/" + provider["id"] + "/jwks.json", "initial_ttl": ttl}
        return client

    def layer_b(self, provider, service, kid):
        client = self.configure_signed(provider, service, kid)
        key, _ = self.connect(provider, service)
        # This fixture deliberately expires its initial bearer in one second.
        # Observe the real sweeper's refresh before dispatch so slower HTTP/CLI
        # hosts do not race the initial expiry against the first request.
        self.wait_for_refresh(client, key)
        assert self.counts["refresh"].get(client, 0) >= 1, "Signed refresh was not observed"
        self.http("GET", "/api/v1/proxy/s/" + key["slug"] + "/fixture/read", expected=[200])
        if self.args.cli:
            self.cli(["proxy", "request", key["slug"], "/fixture/read", "--no-approval-wait"])
        self.http("GET", "/api/v1/proxy/s/" + key["slug"] + "/fixture/read", expected=[200])
        before = dict(token=self.counts["token"], agency=self.counts["agency"])
        self.http("PUT", "/api/v1/providers/" + provider["id"], {"token_url": "http://fixture.example/plaintext"}, expected=[400])
        _, refused_pool, _ = self.http("POST", "/api/v1/service-pools", {"name": "Refused APEX pool", "slug": "fixture-refused-pool", "strategy": "round_robin",
                  "members": [{"user_service_id": key["id"]}]}, expected=[403])
        assert "APEX" in refused_pool["message"]
        assert before == dict(token=self.counts["token"], agency=self.counts["agency"])
        production, prod_service, _, prod_kid = self.onboarding("production", "production")
        assert kid != prod_kid, "Environments require distinct signing identities"
        self.configure_signed(production, prod_service, prod_kid, environment="production", ttl=300)
        prod_key, _ = self.connect(production, prod_service)
        before = dict(token=self.counts["token"], agency=self.counts["agency"])
        status, _, _ = self.http("GET", "/api/v1/proxy/s/" + prod_key["slug"] + "/fixture/read")
        assert status in (400, 403, 409, 503) and before == dict(token=self.counts["token"], agency=self.counts["agency"])
        self.records.append({"zero_call_refusals": ["http_url", "APEX_pool", "production_dispatch", "incomplete_setup"]})

    def scan(self, include_api=True):
        if include_api:
            self.api("GET", "/admin/audit-log?per_page=200")
        server_log = self.root / "server.log"
        if server_log.exists():
            self.check_private(server_log.read_bytes(), "server logs")
        self.records.append({"private_canary_hits": 0, "in_memory_http_responses_scanned": self.checked_responses,
                             "in_memory_cli_outputs_scanned": self.checked_cli_outputs})
        if self.args.mongo_container:
            parsed = urllib.parse.urlsplit(self.db_url)
            url = urllib.parse.urlunsplit(("mongodb", "127.0.0.1:27017", parsed.path, parsed.query, ""))
            dump = subprocess.run(["docker", "exec", self.args.mongo_container, "mongosh", url, "--quiet", "--eval",
                                   "print(EJSON.stringify(db.audit_log.find({}).toArray()))"], capture_output=True, timeout=30)
            assert dump.returncode == 0
            assert not any(c.encode() in dump.stdout for c in self.canaries), "Private-key material appeared in raw audit rows"
            rows = json.loads(dump.stdout)
            assert rows, "Live app must produce raw audit rows"
            self.records.append({"checkpoint": "raw_audit_canaries", "rows": len(rows), "private_canary_hits": 0})
    def check_storage(self):
        forbidden = [*self.canaries, *self.storage_secrets]
        scanned = 0
        for path in self.root.rglob("*"):
            if path.is_file():
                data = path.read_bytes()
                assert not any(value.encode() in data for value in forbidden), "Secret material persisted in run artifacts"
                scanned += 1
        self.records.append({"checkpoint": "artifact_secret_scan", "files": scanned, "secret_hits": 0})

    def finish(self):
        if self.server and self.server.poll() is None:
            os.killpg(self.server.pid, signal.SIGTERM)
            try:
                self.server.wait(timeout=12)
            except subprocess.TimeoutExpired:
                os.killpg(self.server.pid, signal.SIGKILL)
                self.server.wait(timeout=5)
        if self.fake:
            self.fake.shutdown()
            self.fake.server_close()
            self.fake_thread.join(timeout=3)
        for path in self.private_files:
            path.unlink(missing_ok=True)
        ports = {}
        for port in (self.api_port, self.internal_port, self.fake_port):
            with socket.socket() as sock:
                ports[str(port)] = sock.connect_ex(("127.0.0.1", port)) != 0
        self.records.append({"teardown": {"server_pid": self.server.pid if self.server else None,
                             "server_exit": self.server.returncode if self.server else None,
                             "listeners_closed": ports, "generated_private_key_files_removed": True}})
        assert all(ports.values()), "An issue-owned E2E listener remains open"

    def execute(self):
        passed = False
        try:
            self.start()
            if self.args.layer == "b":
                self.start_fake()
            self.bootstrap()
            provider, service, key, kid = self.onboarding()
            self.manager_boundary(provider, key, kid)
            if self.args.layer == "b":
                self.layer_b(provider, service, kid)
            self.conventional()
            assert not self.fake_errors, "A local fake rejected protocol validation"
            self.scan()
            passed = True
        finally:
            self.finish()
            if passed:
                self.scan(include_api=False)
            if passed:
                self.check_storage()
            report = {"layer": self.args.layer, "kind": "test-build full production app listener" if self.args.test_server else "live production server binary",
                      "passed": passed, "counts": self.counts, "cli_exercised": bool(self.args.cli), "records": self.records}
            (self.root / "report.json").write_text(json.dumps(report, indent=2) + "\n")
            if passed:
                self.check_storage()
        # Existing Rust parent consumes this generated-key fixture, scans raw
        # Mongo rows in memory and removes it before its TempDir is dropped.
        # Standalone runs scan Mongo in-process and need no fixture handoff.
        if self.args.test_server and not self.args.mongo_container:
            canary_path = self.root / "private-canaries.json"
            canary_path.write_text(json.dumps(self.canaries))
            canary_path.chmod(0o600)
        print(json.dumps({"layer": self.args.layer, "passed": passed, "fake_counts": self.counts, "report": str(self.root / "report.json")}))


def main():
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--layer", choices=["a", "b"], required=True)
    parser.add_argument("--server", required=True)
    parser.add_argument("--test-server", action="store_true")
    parser.add_argument("--cli")
    parser.add_argument("--root", required=True)
    parser.add_argument("--database-url", required=True)
    parser.add_argument("--expected-commit")
    parser.add_argument("--mongo-container")
    parser.add_argument("--api-port", type=int)
    parser.add_argument("--internal-port", type=int)
    parser.add_argument("--fake-port", type=int)
    args = parser.parse_args()
    assert args.layer != "b" or args.test_server, "Local HTTP token fixtures require the cfg(test) app"
    def stop(_signal, _frame):
        raise TimeoutError("Bounded E2E process interrupted")
    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGALRM, stop)
    signal.alarm(240)
    Journey(args).execute()


if __name__ == "__main__":
    main()
