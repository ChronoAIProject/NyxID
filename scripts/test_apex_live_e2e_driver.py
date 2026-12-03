"""Credential persistence and redirect regressions for the local HTTP driver."""
import argparse
import http.server
import importlib.util
import json
import pathlib
import subprocess
import tempfile
import threading
import unittest
import urllib.parse
from unittest.mock import patch

spec = importlib.util.spec_from_file_location(
    "apex_live_driver", pathlib.Path(__file__).with_name("test-apex-live-e2e.py")
)
driver = importlib.util.module_from_spec(spec)
spec.loader.exec_module(driver)


class DriverSecurityTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.args = argparse.Namespace(
            root=self.temp.name, api_port=None, internal_port=None, fake_port=None,
            database_url="mongodb://127.0.0.1:27169/nyxid_apex3169_e2e_unit",
            cli="fixture-cli", layer="b", mongo_container=None,
        )
        self.journey = driver.Journey(self.args)

    def server(self, handler):
        server = http.server.ThreadingHTTPServer(("127.0.0.1", self.journey.fake_port), handler)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        def stop():
            server.shutdown()
            server.server_close()
            thread.join(timeout=3)
        self.addCleanup(stop)

    def test_credentials_and_raw_http_payloads_remain_in_memory(self):
        observed = []
        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass
            def do_POST(self):
                observed.append((self.headers.get("Authorization"), self.headers.get("Cookie"),
                                 json.loads(self.rfile.read(int(self.headers["Content-Length"])))))
                payload = json.dumps({"access_token": "returned-disposable-token"}).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Set-Cookie", "fixture=disposable-cookie; HttpOnly")
                self.send_header("Set-Cookie", "second=disposable-second-cookie; HttpOnly")
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)
        self.server(Handler)
        self.journey.token = "disposable-bearer"
        for _ in range(2):
            _, value, _ = self.journey.http("POST", self.journey.origin + "/fixture?code=hidden-code",
                                          {"password": "disposable-password", "client_signing_key_pem": "fake-pem"}, expected=[200])
            self.assertEqual(value["access_token"], "returned-disposable-token")
        self.assertEqual(observed[0][0], "Bearer disposable-bearer")
        self.assertEqual(observed[0][2]["password"], "disposable-password")
        self.assertEqual(observed[1][1], "fixture=disposable-cookie; second=disposable-second-cookie")
        report = json.dumps(self.journey.records)
        for secret in ["disposable-bearer", "disposable-password", "fake-pem", "hidden-code", "returned-disposable-token", "disposable-cookie"]:
            self.assertNotIn(secret, report)
        self.assertEqual(list(pathlib.Path(self.temp.name).iterdir()), [])
        self.journey.check_storage()

    def test_cli_raw_output_is_checked_without_persistence(self):
        output = b'{"access_token":"disposable-output"}'
        with patch.object(driver.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, output, b"")):
            result = self.journey.cli(["admin", "provider", "show", "fixture"])
        self.assertEqual(result.stdout, output)
        self.assertNotIn("disposable-output", json.dumps(self.journey.records))
        self.assertEqual(list(pathlib.Path(self.temp.name).iterdir()), [])

    def test_private_canary_is_refused_in_cli_output(self):
        self.journey.canaries = ["private-material-sentinel"]
        with patch.object(driver.subprocess, "run", return_value=subprocess.CompletedProcess([], 0, b"private-material-sentinel", b"")):
            with self.assertRaisesRegex(AssertionError, "Private-key canary"):
                self.journey.cli(["admin", "provider", "show", "fixture"])
        self.assertEqual(list(pathlib.Path(self.temp.name).iterdir()), [])

    def test_private_canary_is_refused_in_body_and_headers(self):
        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass
            def do_GET(self):
                payload = b"private-material-sentinel" if self.path == "/body" else b"{}"
                self.send_response(200)
                if self.path == "/header":
                    self.send_header("X-Fixture", "private-material-sentinel")
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)
        self.server(Handler)
        self.journey.canaries = ["private-material-sentinel"]
        for surface in ("body", "header"):
            with self.subTest(surface=surface):
                with self.assertRaisesRegex(AssertionError, "Private-key canary"):
                    self.journey.http("GET", self.journey.origin + "/" + surface, auth=False)

    def test_fake_redirect_uses_only_the_fixed_callback_and_bounded_state(self):
        self.journey.start_fake()
        self.addCleanup(self.journey.finish)
        callback = self.journey.base + "/api/v1/providers/callback"
        cases = [(callback + "/other", "valid-state"), (callback, "bad\r\nHeader: value"), (callback, "a" * 257)]
        for redirect, state in cases:
            query = urllib.parse.urlencode({"redirect_uri": redirect, "state": state, "code_challenge_method": "S256", "code_challenge": "fixture"})
            _, _, headers = self.journey.http("GET", self.journey.origin + "/authorize?" + query, auth=False, expected=[400])
            self.assertNotIn("location", headers)
        self.journey.http("GET", self.journey.origin + "/authorize?redirect_uri=untrusted", auth=False, expected=[400])
        self.assertEqual(len(self.journey.fake_errors), len(cases) + 1)
        query = urllib.parse.urlencode({"redirect_uri": callback, "state": "valid-state_123", "code_challenge_method": "S256", "code_challenge": "fixture"})
        _, _, headers = self.journey.http("GET", self.journey.origin + "/authorize?" + query, auth=False, expected=[302])
        location = urllib.parse.urlsplit(headers["location"])
        self.assertEqual(location.scheme + "://" + location.netloc + location.path, callback)
        self.assertEqual(urllib.parse.parse_qs(location.query)["state"], ["valid-state_123"])
        self.assertNotIn("\r", headers["location"])
        self.assertNotIn("\n", headers["location"])

    def test_nonlocal_peer_is_refused_before_transport(self):
        with self.assertRaisesRegex(AssertionError, "Only local HTTP peers"):
            self.journey.http("GET", "http://fixture.example/", auth=False)


if __name__ == "__main__":
    unittest.main()
