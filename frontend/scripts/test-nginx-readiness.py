#!/usr/bin/env python3
"""HTTP fault/recovery tests using the production Dockerfile's exact runtime stage.

Build inputs are a tiny static fixture; no npm install, user credentials or
external service connections are required. Docker is required (including in CI).
"""
import json
from http.client import HTTPConnection
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import threading
import unittest
from urllib.error import HTTPError, URLError
from urllib.request import HTTPRedirectHandler, Request, build_opener
import uuid

FRONTEND = Path(__file__).resolve().parents[1]


class RejectRedirects(HTTPRedirectHandler):
    def redirect_request(self, *_):
        return None


def docker(*args, **kwargs):
    return subprocess.run(["docker", *args], check=True, capture_output=True, text=True, **kwargs).stdout.strip()


class NginxReadiness(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.name = "nyxid-readiness-" + uuid.uuid4().hex[:12]
        cls.image = cls.name + ":test"
        with tempfile.TemporaryDirectory() as directory:
            context = Path(directory)
            dist = context / "dist"
            (dist / "assets").mkdir(parents=True)
            (dist / "index.html").write_text('<html><script type="module" src="/assets/app.js"></script><link rel="stylesheet" href="/assets/app.css"></html>')
            (dist / "app.html").write_text((dist / "index.html").read_text())
            (dist / "__public").mkdir()
            (dist / "__public/home.html").write_text("<html><h1>Public home</h1></html>")
            (dist / "public-routing-maps.conf").write_text("# Public routing fixture\n")
            (dist / "public-routing.conf").write_text("""
location = /index.html { return 404; }
location = /app.html { internal; }
location ^~ /__public/ { internal; }
location = / { try_files /__public/home.html =404; }
location = /assistant { try_files /app.html =404; }
""")
            for filename in ["app.js", "lazy.js", "app.css"]:
                (dist / "assets" / filename).write_text("/* static fixture */")
            (dist / "legal-cache.conf").write_text('map $uri $nyxid_legal_etag { default ""; }\n')
            for filename in ["nginx.conf.template", "nginx-default.conf", "scripts/render-nginx.py",
                             "scripts/frontend-readiness.py", "scripts/nginx-policy-entrypoint.sh"]:
                target = context / "frontend" / filename
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(FRONTEND / filename, target)
            runtime = (FRONTEND / "Dockerfile").read_text().split("# ── Stage 2: Runtime", 1)[1]
            runtime = runtime[runtime.index("FROM "):]
            (context / "Dockerfile").write_text("FROM scratch AS builder\nCOPY dist /build/frontend/dist\n" + runtime)
            build = subprocess.run(["docker", "build", "-t", cls.image, str(context)], text=True,
                                   stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            if build.returncode:
                raise RuntimeError(build.stdout)
        cls.addClassCleanup(lambda: docker("image", "rm", cls.image))

    def setUp(self):
        self.name = "nyxid-readiness-" + uuid.uuid4().hex[:12]
        docker("run", "-d", "--name", self.name, "-p", "127.0.0.1::8080",
               "-e", "BACKEND_URL=http://127.0.0.1:18081", self.image)
        self.addCleanup(lambda: docker("rm", "-f", self.name))
        info = json.loads(docker("inspect", self.name))[0]
        if "8080/tcp" not in info["NetworkSettings"]["Ports"]:
            raise RuntimeError("frontend exited: " + docker("logs", self.name))
        binding = info["NetworkSettings"]["Ports"]["8080/tcp"][0]
        self.base = "http://127.0.0.1:" + binding["HostPort"]
        for _ in range(100):
            try:
                if self.request("/frontend/ready")[0] == 200:
                    break
            except (URLError, ConnectionError):
                pass
            time.sleep(0.1)
        else:
            raise RuntimeError("frontend failed to start: " + docker("logs", self.name))

    def request(self, path, headers=None):
        try:
            response = build_opener(RejectRedirects).open(
                Request(self.base + path, headers=headers or {}), timeout=4)
        except HTTPError as error:
            response = error
        with response:
            return response.status, response.headers, response.read()

    def probe(self, path, status, body, request_headers=None):
        actual_status, headers, data = self.request(path, request_headers)
        self.assertEqual(actual_status, status, data)
        self.assertEqual(headers["Content-Type"], "application/json")
        self.assertEqual(headers.get_all("Cache-Control"), ["no-store"])
        self.assertNotIn("Location", headers)
        self.assertEqual(json.loads(data), body)

    def loopback_probe(self, status, body):
        response = json.loads(docker("exec", self.name, "python3", "-c", """from http.client import HTTPConnection
import json
connection = HTTPConnection('127.0.0.1', 8080, timeout=4)
connection.request('GET', '/frontend/ready')
response = connection.getresponse()
print(json.dumps([response.status, response.getheader('Content-Type'),
                  response.getheader('Cache-Control'), json.loads(response.read())]))
connection.close()
"""))
        self.assertEqual(response, [status, "application/json", "no-store", body])

    def healthy(self):
        self.probe("/frontend/health", 200, {"status": "ok", "component": "frontend"})
        self.probe("/frontend/ready", 200, {"status": "ok", "component": "frontend"})

    def checker_pid(self):
        result = docker("exec", self.name, "python3", "-c", '''import pathlib
for p in pathlib.Path("/proc").glob("[0-9]*/cmdline"):
 try:
  if p.read_bytes().split(b"\\0")[:2] == [b"python3", b"/etc/nginx/nyxid/frontend-readiness.py"]:
   print(p.parent.name)
 except OSError:
  pass
''')
        self.assertTrue(result)
        return result

    def wait_for_ready(self):
        for _ in range(50):
            response = self.request("/frontend/ready")
            if response[0] == 200:
                return response
            time.sleep(0.1)
        self.fail("frontend readiness did not recover: " + repr(response))

    def test_01_backend_down_cannot_mask_frontend_health_or_readiness(self):
        self.healthy()
        self.assertEqual(self.request("/health")[0], 502)
        self.assertEqual(self.request("/ready")[0], 502)

    def test_02_missing_or_unreadable_artifacts_fail_then_recover(self):
        for path, reason in [("index.html", "entry_html"), ("app.html", "entry_html"),
                             ("__public/home.html", "entry_html"), ("assets/app.js", "static_assets"),
                             ("assets/app.css", "static_assets"), ("assets/lazy.js", "static_assets")]:
            target = "/usr/share/nginx/html/" + path
            for operation in ["missing", "unreadable"]:
                with self.subTest(path=path, operation=operation):
                    if operation == "missing":
                        docker("exec", "--user", "0", self.name, "mv", target, target + ".saved")
                    else:
                        docker("exec", "--user", "0", self.name, "chmod", "000", target)
                    try:
                        self.probe("/frontend/health", 200, {"status": "ok", "component": "frontend"})
                        self.probe("/frontend/ready", 503, {"status": "unavailable", "component": "frontend", "failing": [reason]})
                        self.assertIn(self.request("/" + path)[0], [403, 404, 500])
                    finally:
                        if operation == "missing":
                            docker("exec", "--user", "0", self.name, "mv", target + ".saved", target)
                        else:
                            docker("exec", "--user", "0", self.name, "chmod", "644", target)
                    self.healthy()

    def test_03_explicit_routes_do_not_use_spa_fallback(self):
        for path in ["/frontend/ready/", "/frontend/ready.js", "/frontend/health/", "/frontend/health.css", "/ready/", "/ready.js", "/ready/dependencies", "/ready/dependencies/", "/ready/dependencies.js"]:
            with self.subTest(path=path):
                status, _, body = self.request(path)
                self.assertEqual(status, 404)
                self.assertNotIn(b"static fixture", body)
        self.healthy()

    def test_04_legacy_health_and_backend_ready_are_forwarded(self):
        source = '''from http.server import BaseHTTPRequestHandler, HTTPServer
class Handler(BaseHTTPRequestHandler):
 def do_GET(self):
  self.send_response(200)
  if self.path == "/health": self.send_header("Content-Type", "application/json")
  self.send_header("Cache-Control", "max-age=86400")
  self.end_headers()
  bodies = {"/health": b'{"status":"ok","version":"legacy"}', "/ready": b''}
  self.wfile.write(bodies[self.path])
HTTPServer(("127.0.0.1", 18081), Handler).serve_forever()
'''
        docker("exec", "-d", self.name, "python3", "-c", source)
        for _ in range(50):
            if self.request("/health")[0] == 200:
                break
            time.sleep(0.1)
        self.probe("/health", 200, {"status": "ok", "version": "legacy"})
        status, headers, body = self.request("/ready")
        self.assertEqual(status, 200)
        self.assertEqual(body, b"")
        self.assertEqual(headers.get_all("Cache-Control"), ["no-store"])
        self.assertEqual(self.request("/ready/dependencies")[0], 404)
        self.healthy()
        target = "/usr/share/nginx/html/index.html"
        docker("exec", "--user", "0", self.name, "mv", target, target + ".saved")
        try:
            self.probe("/health", 200, {"status": "ok", "version": "legacy"})
            self.probe("/frontend/ready", 503, {"status": "unavailable", "component": "frontend", "failing": ["entry_html"]})
        finally:
            docker("exec", "--user", "0", self.name, "mv", target + ".saved", target)
        self.healthy()

    def test_05_checker_unavailable_is_bounded_and_never_cached(self):
        process = self.checker_pid()
        docker("exec", self.name, "kill", "-STOP", process)
        try:
            start = time.monotonic()
            self.probe("/frontend/ready", 503, {"status": "unavailable", "component": "frontend", "failing": ["checker"]})
            self.assertLess(time.monotonic() - start, 3.5)
        finally:
            docker("exec", self.name, "kill", "-CONT", process)
        self.healthy()
        docker("exec", self.name, "rm", "/tmp/nyxid-frontend-readiness.sock")
        self.probe("/frontend/ready", 503, {"status": "unavailable", "component": "frontend", "failing": ["checker"]})
        self.probe("/frontend/health", 200, {"status": "ok", "component": "frontend"})
        docker("stop", "--time", "2", self.name)
        with self.assertRaises((URLError, ConnectionError)):
            self.request("/frontend/health")

    def test_06_crashed_checker_is_reaped_and_restarted(self):
        process = self.checker_pid()
        docker("exec", self.name, "kill", "-KILL", process)
        self.probe("/frontend/health", 200, {"status": "ok", "component": "frontend"})
        self.probe("/frontend/ready", 503, {"status": "unavailable", "component": "frontend", "failing": ["checker"]})
        self.wait_for_ready()
        self.assertNotEqual(self.checker_pid(), process)
        docker("exec", self.name, "test", "!", "-e", "/proc/" + process)
        self.healthy()

    def test_07_concurrent_anonymous_probes_have_bounded_work(self):
        process = self.checker_pid()
        docker("exec", self.name, "kill", "-STOP", process)
        barrier = threading.Barrier(12)
        overloaded = threading.Event()

        def request_ready(_):
            barrier.wait(timeout=5)
            response = self.request("/frontend/ready")
            if json.loads(response[2]).get("failing") == ["overloaded"]:
                overloaded.set()
            return response

        try:
            with ThreadPoolExecutor(max_workers=12) as executor:
                pending = [executor.submit(request_ready, index) for index in range(12)]
                self.probe("/frontend/health", 200, {"status": "ok", "component": "frontend"})
                self.assertTrue(overloaded.wait(timeout=1.5), "external concurrency must be saturated")
                # Local healthchecks still reach the stalled checker while the
                # external connection budget is full, instead of reporting overload.
                self.loopback_probe(503, {"status": "unavailable", "component": "frontend", "failing": ["checker"]})
                responses = [future.result(timeout=5) for future in pending]
            reasons = []
            for status, headers, body in responses:
                self.assertEqual(status, 503, body)
                self.assertEqual(headers["Cache-Control"], "no-store")
                value = json.loads(body)
                self.assertEqual(value["status"], "unavailable")
                self.assertEqual(value["component"], "frontend")
                reasons.append(value["failing"])
            self.assertIn(["overloaded"], reasons)
            self.assertLessEqual(reasons.count(["checker"]), 2)
            self.assertTrue(all(reason in (["checker"], ["overloaded"]) for reason in reasons))
        finally:
            docker("exec", self.name, "kill", "-CONT", process)
        self.wait_for_ready()
        self.healthy()

    def test_08_credentials_never_change_public_frontend_probes(self):
        credential_headers = [
            {}, {"Cookie": "nyxid_session=expired; access_token=broken; refresh_token=revoked"},
            {"Authorization": "Bearer invalid.jwt.signature"}, {"X-API-Key": "nyx_ak_invalid"},
            {"Authorization": "Bearer nyx_ak_revoked", "Cookie": "nyxid_session=bad"},
            {"Authorization": "Basic invalid-credentials"},
        ]
        for headers in credential_headers:
            self.probe("/frontend/health", 200, {"status": "ok", "component": "frontend"}, headers)
            self.probe("/frontend/ready", 200, {"status": "ok", "component": "frontend"}, headers)
        target = "/usr/share/nginx/html/index.html"
        docker("exec", "--user", "0", self.name, "mv", target, target + ".saved")
        try:
            for headers in credential_headers:
                self.probe("/frontend/health", 200, {"status": "ok", "component": "frontend"}, headers)
                self.probe("/frontend/ready", 503, {"status": "unavailable", "component": "frontend", "failing": ["entry_html"]}, headers)
        finally:
            docker("exec", "--user", "0", self.name, "mv", target + ".saved", target)
        self.healthy()

    def test_09_external_rate_exhaustion_does_not_mask_loopback_readiness(self):
        # Use the container's non-loopback address to exhaust the public bucket
        # without Docker exec latency between requests. Forwarded IP headers
        # must not let a public caller impersonate a local healthcheck. The
        # bucket regains a place every 100 ms, so any single request, the last
        # one included, may be admitted again.
        source = """from http.client import HTTPConnection
import json
import socket
address = socket.gethostbyname(socket.gethostname())
assert not address.startswith('127.'), address
refused = 0
for _ in range(100):
 connection = HTTPConnection(address, 8080, timeout=4)
 connection.request('GET', '/frontend/ready', headers={'X-Forwarded-For': '127.0.0.1', 'X-Real-IP': '::1'})
 response = connection.getresponse()
 status, body = response.status, json.loads(response.read())
 connection.close()
 assert status in (200, 503), (status, body)
 refused += (status, body.get('failing')) == (503, ['overloaded'])
assert refused, (status, body)
connection = HTTPConnection('127.0.0.1', 8080, timeout=4)
connection.request('GET', '/frontend/ready')
response = connection.getresponse()
print(json.dumps([response.status, response.getheader('Content-Type'),
                  response.getheader('Cache-Control'), json.loads(response.read())]))
connection.close()
"""
        target = "/usr/share/nginx/html/index.html"
        for missing in (False, True):
            with self.subTest(missing=missing):
                if missing:
                    docker("exec", "--user", "0", self.name, "mv", target, target + ".saved")
                try:
                    response = json.loads(docker("exec", self.name, "python3", "-c", source))
                    body = {"status": "unavailable" if missing else "ok", "component": "frontend"}
                    if missing:
                        body["failing"] = ["entry_html"]
                    self.assertEqual(response, [503 if missing else 200, "application/json", "no-store", body])
                    self.probe("/frontend/health", 200, {"status": "ok", "component": "frontend"})
                finally:
                    if missing:
                        docker("exec", "--user", "0", self.name, "mv", target + ".saved", target)
        self.loopback_probe(200, {"status": "ok", "component": "frontend"})

    def test_10_attachment_upload_ingress_preserves_the_application_limit(self):
        # Exercise the rendered production proxy over real HTTP, including its
        # nested location selection and forwarding of owner credentials. The
        # fixture isolates ingress; document validation remains backend-owned.
        source = '''from http.server import BaseHTTPRequestHandler, HTTPServer
import hashlib, json
class Handler(BaseHTTPRequestHandler):
 def do_POST(self):
  body = self.rfile.read(int(self.headers['Content-Length']))
  status = 201 if len(body) <= 20 * 1024 * 1024 else 400
  self.send_response(status)
  self.send_header('Content-Type', 'application/json')
  self.send_header('X-Request-Id', 'upload-ingress-fixture')
  self.end_headers()
  self.wfile.write(json.dumps({'size': len(body), 'sha256': hashlib.sha256(body).hexdigest(),
    'path': self.path, 'authorization': self.headers.get('Authorization'),
    'cookie': self.headers.get('Cookie'), 'content_type': self.headers.get('Content-Type'),
    'filename': self.headers.get('X-Attachment-Name')}).encode())
 def do_GET(self):
  self.send_response(200)
  self.end_headers()
 def log_message(self, *_): pass
HTTPServer(('127.0.0.1', 18081), Handler).serve_forever()
'''
        docker("exec", "-d", self.name, "python3", "-c", source)
        for _ in range(50):
            if self.request("/health")[0] == 200:
                break
            time.sleep(0.1)
        else:
            self.fail("upload upstream fixture did not start")

        def upload(path, size, *, send_body=True):
            connection = HTTPConnection("127.0.0.1", int(self.base.rsplit(":", 1)[1]), timeout=20)
            self.addCleanup(connection.close)
            connection.putrequest("POST", path)
            for name, value in {"Content-Length": str(size), "Content-Type": "application/octet-stream",
                                "Authorization": "Bearer fixture-person", "Cookie": "fixture=owner",
                                "X-Attachment-Name": "fixture.txt"}.items():
                connection.putheader(name, value)
            connection.endheaders()
            if send_body:
                connection.send(b"x" * size)
            response = connection.getresponse()
            result = response.status, response.headers, response.read()
            connection.close()
            return result

        import hashlib
        routes = ["/api/v1/assistant/nyxagent/conversations/fixture/attachments",
                  "/api/v1/assistant/nyxagent/groups/fixture/attachments"]
        for route in routes:
            for size in [int(1.34 * 1024 * 1024), 2 * 1024 * 1024, 5 * 1024 * 1024, 20 * 1024 * 1024]:
                with self.subTest(route=route, size=size):
                    path = route + "?fixture=upload"
                    status, headers, body = upload(path, size)
                    self.assertEqual(status, 201, body)
                    self.assertEqual(headers["X-Request-Id"], "upload-ingress-fixture")
                    self.assertEqual(json.loads(body), {
                        "size": size, "sha256": hashlib.sha256(b"x" * size).hexdigest(), "path": path,
                        "authorization": "Bearer fixture-person", "cookie": "fixture=owner",
                        "content_type": "application/octet-stream", "filename": "fixture.txt",
                    })
            # A body above 20 MiB still reaches the backend's application check.
            status, headers, _ = upload(route, 20 * 1024 * 1024 + 1)
            self.assertEqual(status, 400)
            self.assertEqual(headers["X-Request-Id"], "upload-ingress-fixture")
            status, headers, body = upload(route, 21 * 1024 * 1024 + 1, send_body=False)
            self.assertEqual(status, 413)
            self.assertEqual(headers["Content-Type"], "application/json")
            self.assertEqual(json.loads(body), {"error": "request_body_too_large", "error_code": 11700,
                                              "message": "Choose a file between 1 byte and 20 MB."})
            self.assertIn("default-src 'none'", headers["Content-Security-Policy"])

        # Keep the small body budget elsewhere, and the existing channel-reply
        # exception. Inbound Telegram/Lark media use their separate gateway.
        for path in ["/api/v1/users/me", routes[0] + "/child", routes[0] + "/"]:
            self.assertEqual(upload(path, 2 * 1024 * 1024, send_body=False)[0], 413)
        for path in ["/api/v1/channel-relay/reply", "/api/v1/channel-relay/thread-reply"]:
            self.assertEqual(upload(path, 2 * 1024 * 1024)[0], 201)


    def test_11_missing_static_assets_are_never_cached(self):
        # A page served by a new replica can request a new asset from an old
        # replica mid-rollout. That 404 must not be cacheable anywhere.
        status, headers, _ = self.request("/assets/app.js")
        self.assertEqual(status, 200)
        self.assertEqual(headers.get_all("Cache-Control"), ["max-age=31536000", "public, immutable"])
        for path in ["/assets/index-0a1b2c3d.js", "/assets/index-0a1b2c3d.css",
                     "/assets/rive-motion.worker-0a1b2c3d.js", "/assets/font-0a1b2c3d.woff2"]:
            with self.subTest(path=path):
                status, headers, body = self.request(path)
                self.assertEqual(status, 404)
                self.assertEqual(headers.get_all("Cache-Control"), ["no-store"])
                self.assertIsNone(headers.get("Expires"))
                self.assertEqual(headers.get("X-Content-Type-Options"), "nosniff")
                self.assertNotIn(b"static fixture", body)
        self.healthy()

if __name__ == "__main__":
    unittest.main(verbosity=2)
