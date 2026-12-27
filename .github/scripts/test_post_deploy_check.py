import io
import json
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import unittest
from contextlib import redirect_stdout
from unittest.mock import Mock, patch
from urllib.parse import urlsplit
import uuid

import deploy_acceptance as acceptance
import deploy_notices as notices
import post_deploy_check as check
from deploy_images import RestoreError, load_target
from test_deploy_images import DIGESTS, fake_config, private_values
from workflow_test_helpers import USES_WITH_TAG, load_workflow_with_action_tags


SHA = "1" * 40
PREVIOUS = "2" * 40
NEWER = "3" * 40
DIVERGED = "4" * 40
ACCOUNT = {
    "email": "runner@example.test",
    "password": "secret-password",
    "owner_id": "ad3df9fa-eb5f-4190-a329-f5cb683b36ac",
    "conversation_id": "nyxa-" + "a" * 32,
    "channel_id": "caa90242-05dd-4f70-bea1-6dcab8b21c27",
}
CONFIG = fake_config("a")
ORIGIN = "https://backend-a.example.test"
FRONTEND_ORIGIN = "https://frontend-a.example.test"
WEBHOOK = "https://hooks.example.test/private-target"


class FakeSm01Server:
    """In-memory responder for all SM-01 endpoints, exercising real sm01_get retry logic."""

    def __init__(self, sha=SHA, config=CONFIG):
        self.sha = sha
        self.config = config
        self.backend_commit = sha[:12]
        self.backend_version = "0.79.0"
        self.public_config_version = "0.79.0"
        self.frontend_commit = sha[:12]
        self.frontend_build_id = sha[:12]
        self.crash_app_build = sha[:12]
        self.crash_app_version = "0.79.0"
        self.html_build_id = sha[:12]
        self.assets = ["assets/index-abc123.js", "assets/index-abc123.css"]
        self.overrides = {}
        self.sequences = {}
        self.calls = []

    def send(self, url, *, max_bytes=acceptance.MAX_JSON_BYTES, partial=False):
        parsed = urlsplit(url)
        key = parsed.path if parsed.netloc == urlsplit(self.config["backend"]["version_url"]).netloc else (
            "fe:" + parsed.path
        )
        self.calls.append((url, key))
        for candidate in (url, key, parsed.path):
            if candidate in self.sequences and self.sequences[candidate]:
                item = self.sequences[candidate].pop(0)
                if isinstance(item, Exception):
                    raise item
                return item
            if candidate in self.overrides:
                item = self.overrides[candidate]
                if isinstance(item, Exception):
                    raise item
                return item

        backend_origin = "https://" + urlsplit(self.config["backend"]["version_url"]).netloc
        frontend_origin = "https://" + urlsplit(self.config["frontend"]["version_url"]).netloc
        if url == self.config["backend"]["version_url"]:
            body = json.dumps({
                "status": "ok",
                "commit": self.backend_commit,
                "version": self.backend_version,
                "encryption": {"previous_key_configured": False, "decrypt_stats": {}},
            }).encode()
            return 200, {"content-type": "application/json", "cache-control": "no-store"}, body, False
        if url == backend_origin + "/ready":
            return 200, {"cache-control": "no-store"}, b"", False
        if url == backend_origin + "/api/v1/public/config":
            body = json.dumps({
                "frontend_url": frontend_origin,
                "mcp_url": backend_origin + "/mcp",
                "node_ws_url": "wss://" + parsed.netloc + "/api/v1/nodes/ws",
                "version": self.public_config_version,
                "social_providers": ["github"],
                "invite_code_required": False,
                "email_auth_enabled": True,
                "mobile_new_domains": False,
            }).encode()
            return 200, {"content-type": "application/json"}, body, False
        if url == backend_origin + "/.well-known/openid-configuration":
            body = json.dumps({
                "issuer": backend_origin,
                "nyxid_api_origins": [backend_origin],
                "authorization_endpoint": frontend_origin + "/oauth/authorize",
                "token_endpoint": backend_origin + "/oauth/token",
                "jwks_uri": backend_origin + "/.well-known/jwks.json",
                "response_types_supported": ["code"],
                "id_token_signing_alg_values_supported": ["RS256"],
                "code_challenge_methods_supported": ["S256"],
            }).encode()
            return 200, {"content-type": "application/json"}, body, False
        if url in (frontend_origin + "/frontend/health", frontend_origin + "/frontend/ready"):
            body = json.dumps({"status": "ok", "component": "frontend"}).encode()
            return 200, {"content-type": "application/json", "cache-control": "no-store"}, body, False
        if url == self.config["frontend"]["version_url"]:
            body = json.dumps({
                "commit": self.frontend_commit,
                "buildId": self.frontend_build_id,
                "assets": self.assets,
                "assistant": "a" * 64,
            }).encode()
            return 200, {"content-type": "application/json", "cache-control": "no-store"}, body, False
        if url == frontend_origin + "/crash-build.json":
            body = json.dumps({
                "artifact_id": "ad3df9fa-eb5f-4190-a329-f5cb683b36ac",
                "app_version": self.crash_app_version,
                "app_build": self.crash_app_build,
            }).encode()
            return 200, {"content-type": "application/json"}, body, False
        if url in (frontend_origin + "/", frontend_origin + "/assistant"):
            html = (
                f'<!doctype html><html><head><meta name="nyxid-build-id" content="{self.html_build_id}">'
                "</head><body>ok</body></html>"
            ).encode()
            return 200, {"content-type": "text/html; charset=utf-8"}, html, False
        if url.startswith(frontend_origin + "/assets/"):
            if url.endswith(".css"):
                return 200, {"content-type": "text/css; charset=utf-8"}, b"body{color:#fff}", False
            return 200, {"content-type": "application/javascript; charset=utf-8"}, b"export {};", False
        return 404, {"content-type": "text/plain"}, b"private-diagnostic", False


class CheckTests(unittest.TestCase):
    def setUp(self):
        self.files = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(patch.dict(os.environ, {
            "NYXID_CHECK_ACCOUNT": json.dumps(ACCOUNT),
            "NYXID_CHECK_ALERT_URL": WEBHOOK,
            "GITHUB_SHA": SHA,
            "GITHUB_REPOSITORY": "example/repo",
            "GITHUB_RUN_ID": "7",
            "GITHUB_RUN_ATTEMPT": "1",
            "NYXID_DEPLOY_TARGET": json.dumps(CONFIG),
            "PREVIOUS_COMMIT": PREVIOUS[:12],
            "NYXID_ROLLBACK_PAIR": f"{PREVIOUS}..{SHA}",
            "RUNNER_TEMP": str(self.files),
            "GITHUB_STEP_SUMMARY": str(self.files / "summary"),
            "GITHUB_OUTPUT": str(self.files / "outputs"),
        }, clear=True))
        self.output = self.enterContext(redirect_stdout(io.StringIO()))
        self.enterContext(patch("sys.argv", ["post_deploy_check.py", "staging"]))
        self.calls = []
        self.key = None
        self.terminal = {}
        self.auth_id = ACCOUNT["owner_id"]
        self.uncertain = None
        self.channel = {"message_id": "opaque-msg-id", "platform_message_id": "delivered-platform-id"}
        self.alert = self.enterContext(patch.object(check, "http_request"))
        self.sleep = Mock()
        self.sm01 = FakeSm01Server(SHA, CONFIG)
        self.sm01_sleep = Mock()
        self.enterContext(patch.object(
            check, "sm01_get",
            side_effect=lambda url, **kw: acceptance.sm01_get(url, send=self.sm01.send, sleep=self.sm01_sleep, **kw),
        ))
        probe = check.probe
        self.enterContext(patch.object(
            check, "probe",
            side_effect=lambda origin, account, result: probe(origin, account, result, request=self.request, sleep=self.sleep),
        ))
        self.enterContext(patch.object(check, "resolve_commit", side_effect=self.resolve_commit))
        self.enterContext(patch.object(check, "git_is_ancestor", side_effect=self.is_ancestor))
        self.enterContext(patch.object(check.subprocess, "run", return_value=Mock(returncode=0)))
        self.prior_images = self.enterContext(patch.object(check, "prior_images", return_value=DIGESTS))
        self.restore = self.enterContext(patch.object(check.Rollout, "restore"))

    def resolve_commit(self, _app, observed):
        mapping = {
            PREVIOUS[:12]: PREVIOUS,
            SHA[:12]: SHA,
            NEWER[:12]: NEWER,
            DIVERGED[:12]: DIVERGED,
        }
        if observed not in mapping:
            raise check.DeployError("unknown commit")
        return mapping[observed]

    def is_ancestor(self, ancestor, descendant):
        return (ancestor, descendant) in {(PREVIOUS, SHA), (SHA, NEWER), (PREVIOUS, NEWER)}

    def request(self, method, url, body=None, token=None):
        self.assertTrue(url.startswith(ORIGIN + "/"))
        path = url[len(ORIGIN):]
        self.calls.append((method, path))
        if path == "/api/v1/auth/login":
            self.assertIsNone(token)
            self.assertEqual(body, {"client": "cli", "email": ACCOUNT["email"], "password": ACCOUNT["password"]})
            return {"user_id": self.auth_id, "access_token": "private-token"}
        self.assertEqual(token, "private-token")
        if path == check.INVOCATIONS:
            self.assertEqual(self.key, None, "paid admission was retried")
            self.key = body["idempotency_key"]
            self.assertEqual(body["conversation_id"], ACCOUNT["conversation_id"])
            if self.uncertain:
                raise self.uncertain
            return dict(self.receipt(), terminal=False, status="running", retry_after_ms=1000)
        if path == f"{check.INVOCATIONS}/{self.key}":
            return dict(self.receipt(), **self.terminal)
        if path == "/api/v1/channel-relay/send":
            self.assertEqual((body["conversation_id"], body["idempotency_key"]), (ACCOUNT["channel_id"], self.key))
            return self.channel
        self.assertIn(path, (f"{check.INVOCATIONS}/{self.key}/cancel", "/api/v1/auth/logout"))
        return {}

    def receipt(self):
        reply = {"conversation_id": ACCOUNT["conversation_id"], "turn_id": "root", "status": "completed",
                 "text": "private-model-reply"}
        return {"conversation_id": ACCOUNT["conversation_id"], "invocation_id": self.key, "turn_id": "root",
                "status": "completed", "turn_count": 1, "terminal": True, "replies": [reply]}

    def assert_no_private_leak(self, *blobs):
        visible = "\n".join(blobs)
        forbidden = [
            *ACCOUNT.values(), WEBHOOK, *private_values(CONFIG),
            "backend-a.example.test", "frontend-a.example.test",
            "opaque-msg-id", "delivered-platform-id",
            "private-model-reply", "private-token", "private-diagnostic",
            "Reply with one short greeting", "NyxID deployment check.",
        ]
        for value in forbidden:
            self.assertNotIn(value, visible)

    def execute(self, expected_exit):
        self.assertEqual(check.main(), expected_exit)
        result = (self.files / "nyxbot-deploy.json").read_text()
        report_text = (self.files / acceptance.CHECKS_REPORT_NAME).read_text()
        summary_text = (self.files / "summary").read_text()
        blobs = [result, report_text, self.output.getvalue(), summary_text]
        if self.alert.called:
            args = self.alert.call_args.args
            self.assertEqual(args[:2], ("POST", WEBHOOK))
            blobs.append(json.dumps(args[2]))
        self.assert_no_private_leak(*blobs)
        row = json.loads(result)
        self.assertIn("outcome=" + row["outcome"], (self.files / "outputs").read_text().splitlines())
        self.assertEqual(row["commit"], SHA)
        return row

    def test_pass_requires_completed_root_model_reply_and_platform_receipt(self):
        os.environ.update({role.upper() + "_DEPLOY_DIGEST": digest for role, digest in DIGESTS.items()})
        row = self.execute(0)
        self.assertEqual(row["images"], DIGESTS)
        self.assertIn("image_suffix=-" + "a" * 64 + "-" + "b" * 64, (self.files / "outputs").read_text())
        self.assertEqual(row["outcome"], "passed")
        self.assertEqual(len(self.calls), 5)
        self.assertIn(("POST", "/api/v1/channel-relay/send"), self.calls)
        self.restore.assert_not_called()
        self.alert.assert_not_called()
        expected_key = acceptance.deployment_operation_id("staging", "7", SHA)
        self.assertEqual(self.key, expected_key)
        parsed = uuid.UUID(expected_key)
        self.assertEqual((parsed.version, parsed.variant), (4, uuid.RFC_4122))

    def test_model_failure_rolls_back_and_notifies(self):
        self.terminal = {"status": "failed", "error_code": "private-diagnostic"}
        row = self.execute(1)
        self.assertEqual((row["stage"], row["rollback"], row["notification"]), ("model_reply", "restored", "sent"))
        self.restore.assert_called_once()
        self.assertNotIn(("POST", "/api/v1/channel-relay/send"), self.calls)

    def test_lark_check_alert_checks_code_and_hides_provider_diagnostics(self):
        url = "https://open.feishu.cn/demo-private-hook"
        os.environ["NYXID_CHECK_ALERT_URL"] = url
        self.alert.return_value = {"code": 19001, "msg": url}
        self.channel = {}
        self.assertEqual(check.main(), 1)
        self.restore.assert_called_once()
        self.alert.assert_called_once()
        args, kwargs = self.alert.call_args
        self.assertEqual(args[:2], ("POST", url))
        self.assertEqual(args[2]["msg_type"], "text")
        self.assertIn("Rollback restored", args[2]["content"]["text"])
        self.assertTrue(kwargs["json_response"])
        self.assertIn("::warning::", self.output.getvalue())
        self.assertNotIn(url, self.output.getvalue())
        for path in self.files.iterdir():
            self.assertNotIn(url, path.read_text())
        row = json.loads((self.files / "nyxbot-deploy.json").read_text())
        self.assertEqual(row["notification"], "failed")

    def test_non_lark_check_alert_keeps_plain_text(self):
        self.channel = {}
        self.execute(1)
        self.assertEqual(set(self.alert.call_args.args[2]), {"text"})
        self.assertFalse(self.alert.call_args.kwargs["json_response"])

    def test_admission_timeout_cancels_exact_invocation_without_retry(self):
        self.uncertain = TimeoutError("private-diagnostic")
        row = self.execute(1)
        self.assertEqual((row["stage"], row["reason"], row["cancel"]), ("admit", "timeout", "requested"))
        self.assertIn(("POST", f"{check.INVOCATIONS}/{self.key}/cancel"), self.calls)

    def test_total_deadline_while_polling_cancels_the_root(self):
        self.sleep.side_effect = lambda _: signal.raise_signal(signal.SIGALRM)
        row = self.execute(1)
        self.assertEqual((row["stage"], row["reason"], row["cancel"]), ("model_reply", "timeout", "requested"))
        self.assertIn(("POST", f"{check.INVOCATIONS}/{self.key}/cancel"), self.calls)

    def test_invalid_account_alerts_without_rollback(self):
        os.environ["NYXID_CHECK_ACCOUNT"] = "private-diagnostic"
        row = self.execute(1)
        self.assertEqual((row["stage"], row["rollback"], row["notification"]), ("configuration", "none", "sent"))
        self.assertEqual(self.calls, [])
        self.restore.assert_not_called()

    def test_incomplete_or_cross_turn_reply_fails(self):
        for change in ({"text": " "}, {"turn_id": "other"}, {"conversation_id": "other"}, {"status": "failed"}):
            reply = dict(self.receipt()["replies"][0], **change)
            with self.subTest(change=change), self.assertRaises(check.CheckError):
                check.verify_reply({"status": "completed", "turn_count": 1, "replies": [reply]}, "root",
                                   ACCOUNT["conversation_id"])

    def test_wrong_owner_stops_before_paid_admission(self):
        self.auth_id = "other"
        row = self.execute(1)
        self.assertEqual(row["stage"], "authenticate")
        self.assertIsNone(self.key)

    def test_missing_receipt_and_failed_restore_alert(self):
        self.channel = {"message_id": "opaque-msg-id"}
        self.restore.side_effect = RestoreError("frontend")
        row = self.execute(1)
        self.assertEqual((row["stage"], row["rollback"], row["notification"]), ("channel", "failed", "sent"))
        self.assertEqual(row["rollback_stage"], "frontend")

    def test_unapproved_pair_leaves_failed_release_in_place_and_notifies(self):
        self.channel = {}
        os.environ["NYXID_ROLLBACK_PAIR"] = f"{PREVIOUS}..{'3' * 40}"
        row = self.execute(1)
        self.assertEqual((row["rollback"], row["notification"]), ("blocked_compatibility", "sent"))
        self.prior_images.assert_not_called()
        self.restore.assert_not_called()

    def test_missing_passing_deploy_blocks_even_an_approved_pair(self):
        self.channel = {}
        self.prior_images.return_value = False
        row = self.execute(1)
        self.assertEqual(row["rollback"], "blocked_no_passing_deploy")
        self.restore.assert_not_called()

    def test_unknown_previous_pair_blocks(self):
        self.channel = {}
        os.environ["PREVIOUS_COMMIT"] = ""
        row = self.execute(1)
        self.assertEqual(row["rollback"], "blocked_no_previous_pair")
        self.restore.assert_not_called()

    def test_evidence_and_notification_errors_are_visible_without_provider_text(self):
        self.channel = {}
        self.prior_images.side_effect = TimeoutError("private-diagnostic")
        self.alert.side_effect = OSError("private-diagnostic")
        row = self.execute(1)
        self.assertEqual((row["rollback"], row["notification"]), ("blocked_evidence_unavailable", "failed"))
        self.restore.assert_not_called()

    def test_missing_secrets_skip_with_warning_and_no_io(self):
        for values in ({"NYXID_CHECK_ACCOUNT": ""}, {"NYXID_CHECK_ALERT_URL": ""}, {"NYXID_CHECK_ACCOUNT": "{}"}):
            with self.subTest(values=values), patch.dict(os.environ, values):
                self.assertEqual(check.run("staging")["outcome"], "skipped")
        self.assertIn("::warning::", self.output.getvalue())
        self.assertIn("NyxBot is unverified", self.output.getvalue())
        self.assertEqual(self.calls, [])
        self.restore.assert_not_called()
        self.alert.assert_not_called()

    def test_sm01_passes_without_account_and_verifies_commit_version_and_assets(self):
        os.environ["NYXID_CHECK_ACCOUNT"] = ""
        os.environ["NYXID_CHECK_ALERT_URL"] = ""
        row = self.execute(0)
        self.assertEqual(row["outcome"], "skipped")
        report = json.loads((self.files / acceptance.CHECKS_REPORT_NAME).read_text())
        for check_id in (
            "sm01.backend_health", "sm01.backend_ready", "sm01.public_config", "sm01.oidc_discovery",
            "sm01.frontend_health", "sm01.frontend_ready", "sm01.frontend_build", "sm01.frontend_assets",
        ):
            self.assertEqual(report["checks"][check_id]["status"], "PASS", check_id)
        self.assertEqual(report["checks"]["sm01.frontend_build"]["evidence"]["app_version"], "0.79.0")
        self.assertEqual(report["checks"]["sm01.public_config"]["evidence"]["version_matches_health"], True)
        self.assertEqual(report["checks"]["sm01.frontend_assets"]["evidence"]["assets_checked"], 2)
        self.assertEqual(report["checks"]["nyxbot.turn_and_channel"]["status"], "BLOCKED")
        self.assertEqual(report["checks"]["nyxbot.turn_and_channel"]["reason"], "missing_config")
        self.assertEqual(self.calls, [])

    def test_smoke_runner_and_supersession_defects_never_fail_the_deploy_step(self):
        os.environ["NYXID_CHECK_ACCOUNT"] = ""
        os.environ["NYXID_CHECK_ALERT_URL"] = ""
        with patch.object(check, "run_sm01_checks", side_effect=KeyError("defect")), \
                patch.object(check, "detect_superseding_commit",
                             side_effect=subprocess.TimeoutExpired("git", 10)):
            row = self.execute(0)
        self.assertEqual(row["outcome"], "skipped")
        report = json.loads((self.files / acceptance.CHECKS_REPORT_NAME).read_text())
        self.assertEqual(report["checks"]["sm01.backend_health"]["status"], "BLOCKED")
        self.assertEqual(report["checks"]["sm01.backend_health"]["reason"], "check_error")
        self.assertFalse(report["superseded"]["is_superseded"])
        self.restore.assert_not_called()
        self.alert.assert_not_called()

    def test_sm01_retries_503_and_transport_once_and_never_retries_403_or_assertion_failure(self):
        self.sm01.sequences["/ready"] = [
            (503, {"cache-control": "no-store"}, b"", False),
            (200, {"cache-control": "no-store"}, b"", False),
        ]
        self.sm01.sequences["fe:/frontend/health"] = [
            ConnectionResetError("reset"),
            (200, {"content-type": "application/json", "cache-control": "no-store"},
             b'{"status":"ok","component":"frontend"}', False),
        ]
        self.sm01.overrides["fe:/frontend/ready"] = (403, {"content-type": "text/plain"}, b"error code: 1010", False)
        self.sm01.public_config_version = "0.99.0"  # assertion failure vs /health 0.79.0

        os.environ["NYXID_CHECK_ACCOUNT"] = ""
        os.environ["NYXID_CHECK_ALERT_URL"] = ""
        row = self.execute(1)
        self.assertEqual(row["rollback"], "none")
        report = json.loads((self.files / acceptance.CHECKS_REPORT_NAME).read_text())

        self.assertEqual(report["checks"]["sm01.backend_ready"]["status"], "PASS")
        self.assertTrue(report["checks"]["sm01.backend_ready"]["evidence"]["retried"])
        self.assertEqual(report["checks"]["sm01.backend_ready"]["evidence"]["retry_count"], 1)

        self.assertEqual(report["checks"]["sm01.frontend_health"]["status"], "PASS")
        self.assertTrue(report["checks"]["sm01.frontend_health"]["evidence"]["retried"])

        self.assertEqual(report["checks"]["sm01.frontend_ready"]["status"], "FAIL")
        self.assertEqual(report["checks"]["sm01.frontend_ready"]["reason"], "http_403")
        self.assertFalse(report["checks"]["sm01.frontend_ready"]["evidence"]["retried"])
        self.assertEqual(sum(1 for _, k in self.sm01.calls if k == "fe:/frontend/ready"), 1)

        self.assertEqual(report["checks"]["sm01.public_config"]["status"], "FAIL")
        self.assertEqual(report["checks"]["sm01.public_config"]["reason"], "version_mismatch")
        self.assertFalse(report["checks"]["sm01.public_config"]["evidence"]["retried"])
        self.assertEqual(sum(1 for _, k in self.sm01.calls if k == "/api/v1/public/config"), 1)

    def test_sm01_deadline_and_double_transport_failure_record_retry_and_bound_work(self):
        # Double transport error retries once and records retried=True on the failed check.
        self.sm01.sequences["/ready"] = [ConnectionRefusedError("refused"), ConnectionRefusedError("refused")]
        entries = acceptance.environment_checks(acceptance.load_manifest(), "staging")
        target = load_target("staging", json.dumps(CONFIG))
        sleep = Mock()
        results = acceptance.run_sm01_checks(
            entries, target, SHA,
            get=lambda url, **kw: acceptance.sm01_get(url, send=self.sm01.send, sleep=sleep, **kw),
        )
        self.assertEqual(results["sm01.backend_ready"]["status"], "FAIL")
        self.assertEqual(results["sm01.backend_ready"]["reason"], "transport_ConnectionRefusedError")
        self.assertTrue(results["sm01.backend_ready"]["evidence"]["retried"])
        self.assertEqual(sleep.call_count, 1)

        # Outer SIGALRM DeadlineExpired must NOT retry; active check is FAIL(timeout), rest BLOCKED.
        def expire_on_ready(url, **kw):
            if urlsplit(url).path == "/ready":
                signal.raise_signal(signal.SIGALRM)
            return self.sm01.send(url, **kw)

        sleep.reset_mock()
        results2 = acceptance.run_sm01_checks(
            entries, target, SHA,
            get=lambda url, **kw: acceptance.sm01_get(url, send=expire_on_ready, sleep=sleep, **kw),
        )
        sleep.assert_not_called()
        self.assertEqual(results2["sm01.backend_health"]["status"], "PASS")
        self.assertEqual(results2["sm01.backend_ready"]["status"], "FAIL")
        self.assertEqual(results2["sm01.backend_ready"]["reason"], "timeout")
        self.assertEqual(results2["sm01.public_config"]["status"], "BLOCKED")
        self.assertEqual(results2["sm01.public_config"]["reason"], "deadline_exceeded")

    def test_sm01_assertion_failure_marks_fail_without_rollback_and_withholds_baseline(self):
        cases = [
            ("ready_body", lambda s: s.overrides.update({"/ready": (200, {"cache-control": "no-store"}, b"not-empty", False)}), "sm01.backend_ready"),
            ("version_mismatch", lambda s: setattr(s, "public_config_version", "0.99.0"), "sm01.public_config"),
            ("oidc_missing_rs256", lambda s: s.overrides.update({"/.well-known/openid-configuration": (
                200, {"content-type": "application/json"},
                json.dumps({"issuer": ORIGIN, "authorization_endpoint": FRONTEND_ORIGIN + "/oauth/authorize",
                            "token_endpoint": ORIGIN + "/oauth/token", "jwks_uri": ORIGIN + "/.well-known/jwks.json",
                            "response_types_supported": ["code"], "id_token_signing_alg_values_supported": ["HS256"],
                            "code_challenge_methods_supported": ["S256"]}).encode(), False)}), "sm01.oidc_discovery"),
            ("crash_app_build", lambda s: setattr(s, "crash_app_build", PREVIOUS[:12]), "sm01.frontend_build"),
            ("shell_build_id", lambda s: setattr(s, "html_build_id", PREVIOUS[:12]), "sm01.frontend_assets"),
            ("asset_404", lambda s: s.overrides.update({"fe:/assets/index-abc123.css": (404, {"content-type": "text/plain"}, b"missing", False)}), "sm01.frontend_assets"),
        ]
        for label, mutate, expected_check in cases:
            with self.subTest(case=label):
                self.sm01 = FakeSm01Server(SHA, CONFIG)
                mutate(self.sm01)
                self.calls.clear()
                self.key = None
                self.alert.reset_mock()
                self.restore.reset_mock()
                os.environ.update({role.upper() + "_DEPLOY_DIGEST": digest for role, digest in DIGESTS.items()})
                (self.files / "outputs").write_text("")
                (self.files / "summary").write_text("")
                row = self.execute(1)
                self.assertEqual((row["outcome"], row["stage"], row["rollback"]), ("failed", expected_check, "none"))
                self.assertNotIn("images", row)
                self.assertIn("image_suffix=\n", (self.files / "outputs").read_text())
                self.restore.assert_not_called()
                self.alert.assert_called_once()
                # Continuing collection: NyxBot still ran and passed despite the SM-01 failure.
                report = json.loads((self.files / acceptance.CHECKS_REPORT_NAME).read_text())
                self.assertEqual(report["checks"][expected_check]["status"], "FAIL")
                self.assertEqual(report["checks"]["nyxbot.turn_and_channel"]["status"], "PASS")

    def test_sm01_failure_still_collects_remaining_checks_and_writes_summary_and_archive(self):
        self.sm01.overrides["/ready"] = (500, {"cache-control": "no-store"}, b"err", False)
        os.environ["NYXID_CHECK_ACCOUNT"] = ""
        os.environ["NYXID_CHECK_ALERT_URL"] = ""
        self.execute(1)
        publish = Mock()
        record = acceptance.summarize(
            "staging",
            publish_status=publish,
            get=lambda url, **kw: acceptance.sm01_get(url, send=self.sm01.send, sleep=self.sm01_sleep, **kw),
            resolve=self.resolve_commit,
            is_ancestor=self.is_ancestor,
            find_run=Mock(return_value={}),
        )
        self.assertEqual(record["acceptance"]["verdict"], "FAIL")
        statuses = {c["id"]: c["status"] for c in record["checks"]}
        self.assertEqual(statuses["sm01.backend_ready"], "FAIL")
        self.assertEqual(statuses["sm01.backend_health"], "PASS")
        self.assertEqual(statuses["sm01.frontend_assets"], "PASS")
        self.assertEqual(statuses["nyxbot.turn_and_channel"], "BLOCKED")
        publish.assert_called_once()
        self.assertEqual(publish.call_args.args[1], "failure")
        self.assertEqual(publish.call_args.args[2], "Release acceptance (staging)")

    def test_older_or_diverged_live_commit_fails_instead_of_superseded(self):
        for observed in (PREVIOUS[:12], DIVERGED[:12]):
            with self.subTest(observed=observed):
                self.sm01 = FakeSm01Server(SHA, CONFIG)
                self.sm01.backend_commit = observed
                os.environ["NYXID_CHECK_ACCOUNT"] = ""
                os.environ["NYXID_CHECK_ALERT_URL"] = ""
                (self.files / "outputs").write_text("")
                (self.files / "summary").write_text("")
                row = self.execute(1)
                self.assertEqual(row["outcome"], "failed")
                self.assertEqual(row["stage"], "sm01.backend_health")
                report = json.loads((self.files / acceptance.CHECKS_REPORT_NAME).read_text())
                self.assertFalse(report["superseded"]["is_superseded"])
                self.assertEqual(report["checks"]["sm01.backend_health"]["reason"], "commit_mismatch")

    def test_superseded_run_pre_check_and_mid_run_links_newer_run_without_rollback(self):
        # 1. Pre-check supersession: live backend already serves NEWER before checks begin.
        self.sm01.backend_commit = NEWER[:12]
        row = self.execute(0)
        self.assertEqual((row["outcome"], row["stage"], row["rollback"]), ("superseded", "pre_check", "none"))
        self.assertEqual(self.calls, [])
        self.restore.assert_not_called()
        self.alert.assert_not_called()

        publish = Mock()
        find_run = Mock(return_value={"run_id": "99", "run_url": "https://github.com/example/repo/actions/runs/99"})
        record = acceptance.summarize(
            "staging",
            publish_status=publish,
            get=lambda url, **kw: acceptance.sm01_get(url, send=self.sm01.send, sleep=self.sm01_sleep, **kw),
            resolve=self.resolve_commit,
            is_ancestor=self.is_ancestor,
            find_run=find_run,
        )
        self.assertEqual(record["acceptance"]["verdict"], "SUPERSEDED")
        self.assertEqual(record["superseded"]["superseding_commit"], NEWER)
        self.assertEqual(record["superseded"]["superseding_run_id"], "99")
        self.assertIn("Run #99", (self.files / "summary").read_text())
        publish.assert_not_called()

        # 2. Mid-run supersession: backend rolls forward to NEWER while NyxBot fails.
        self.sm01 = FakeSm01Server(SHA, CONFIG)
        self.calls.clear()
        self.key = None
        self.alert.reset_mock()
        self.restore.reset_mock()
        (self.files / "outputs").write_text("")
        (self.files / "summary").write_text("")

        def probe_while_deploy_advances(_origin, _account, rec):
            rec["stage"] = "model_reply"
            self.sm01.frontend_commit = NEWER[:12]
            raise check.CheckError

        with patch.object(check, "probe", side_effect=probe_while_deploy_advances):
            row2 = self.execute(0)
        self.assertEqual((row2["outcome"], row2["stage"], row2["rollback"]), ("superseded", "post_check", "none"))
        self.restore.assert_not_called()
        self.alert.assert_not_called()


class RerunTests(unittest.TestCase):
    def setUp(self):
        self.files = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(patch.dict(os.environ, {
            "NYXID_CHECK_ACCOUNT": json.dumps(ACCOUNT),
            "NYXID_CHECK_ALERT_URL": WEBHOOK,
            "GITHUB_SHA": SHA,
            "GITHUB_REPOSITORY": "example/repo",
            "GITHUB_RUN_ID": "42",
            "GITHUB_RUN_ATTEMPT": "1",
            "NYXID_DEPLOY_TARGET": json.dumps(CONFIG),
            "PREVIOUS_COMMIT": PREVIOUS[:12],
            "NYXID_ROLLBACK_PAIR": f"{PREVIOUS}..{SHA}",
            "RUNNER_TEMP": str(self.files),
            "GITHUB_STEP_SUMMARY": str(self.files / "summary"),
            "GITHUB_OUTPUT": str(self.files / "outputs"),
        }, clear=True))
        self.output = self.enterContext(redirect_stdout(io.StringIO()))
        self.sm01 = FakeSm01Server(SHA, CONFIG)
        self.enterContext(patch.object(
            check, "sm01_get",
            side_effect=lambda url, **kw: acceptance.sm01_get(url, send=self.sm01.send, sleep=Mock(), **kw),
        ))
        self.enterContext(patch.object(check, "resolve_commit", return_value=PREVIOUS))
        self.enterContext(patch.object(check, "git_is_ancestor", return_value=False))
        self.enterContext(patch.object(check, "http_request"))
        self.enterContext(patch.object(check.Rollout, "restore"))

    def test_same_deployment_rerun_reuses_invocation_and_recovers_channel_receipt_without_duplicate_send(self):
        invocations = {}
        channel_claims = {}
        platform_sends = []

        def backend(method, url, body=None, token=None):
            path = url[len(ORIGIN):]
            if path == "/api/v1/auth/login":
                return {"user_id": ACCOUNT["owner_id"], "access_token": "tok"}
            if path == "/api/v1/auth/logout":
                return {}
            if method == "POST" and path == check.INVOCATIONS:
                key = body["idempotency_key"]
                if key not in invocations:
                    invocations[key] = {
                        "conversation_id": ACCOUNT["conversation_id"],
                        "invocation_id": key,
                        "turn_id": "root-1",
                        "status": "completed",
                        "turn_count": 1,
                        "terminal": True,
                        "replies": [{"conversation_id": ACCOUNT["conversation_id"], "turn_id": "root-1",
                                     "status": "completed", "text": "private-model-reply"}],
                    }
                return invocations[key]
            if method == "GET" and path.startswith(check.INVOCATIONS + "/"):
                key = path.rsplit("/", 1)[1]
                if key not in invocations:
                    raise check.CheckHttpError(404)
                return invocations[key]
            if method == "POST" and path == "/api/v1/channel-relay/send":
                claim_id = f"{body['conversation_id']}:{body['idempotency_key']}"
                if claim_id in channel_claims:
                    return dict(channel_claims[claim_id], delivered_as=None)
                platform_sends.append(body["idempotency_key"])
                channel_claims[claim_id] = {
                    "message_id": "nyx-msg-001",
                    "platform_message_id": "tg-987654",
                }
                return dict(channel_claims[claim_id], delivered_as=["text"])
            raise AssertionError(f"Unexpected call {method} {path}")

        probe = check.probe
        with patch.object(
            check, "probe",
            side_effect=lambda origin, account, rec: probe(origin, account, rec, request=backend, sleep=Mock()),
        ):
            # Attempt 1 runs and succeeds at platform, then imagine crash before archiving.
            record1, report1 = check.run_with_report("staging")
            self.assertEqual(record1["outcome"], "passed")
            self.assertEqual(len(invocations), 1)
            self.assertEqual(len(platform_sends), 1)

            # Attempt 2 (same GITHUB_RUN_ID=42, GITHUB_RUN_ATTEMPT=2) recovers both records.
            os.environ["GITHUB_RUN_ATTEMPT"] = "2"
            record2, report2 = check.run_with_report("staging")

        self.assertEqual(record2["outcome"], "passed")
        self.assertEqual(len(invocations), 1, "rerun must reuse completed invocation without new LLM turn")
        self.assertEqual(len(platform_sends), 1, "rerun must not send a second channel message")
        ev1 = report1["checks"]["nyxbot.turn_and_channel"]["evidence"]
        ev2 = report2["checks"]["nyxbot.turn_and_channel"]["evidence"]
        self.assertEqual(ev1["operation_id"], ev2["operation_id"])
        self.assertEqual(ev1["receipt_sha256"], ev2["receipt_sha256"])
        self.assertEqual(ev1["receipt_sha256"], acceptance.receipt_fingerprint("tg-987654"))
        self.assertTrue(ev2["replayed"])
        self.assertTrue(ev2["invocation_replayed"])
        # Raw platform_message_id and message_id must never appear in archive or summary.
        rendered = json.dumps(report2) + acceptance.render_summary(
            acceptance.evaluate_acceptance("staging", SHA, "42", 2, manifest=acceptance.load_manifest(), report=report2),
        )
        self.assertNotIn("tg-987654", rendered)
        self.assertNotIn("nyx-msg-001", rendered)

    def test_rerun_after_failed_model_turn_recovers_and_channel_409_never_resends(self):
        base_key = acceptance.deployment_operation_id("staging", "42", SHA)
        attempt2_key = acceptance.deployment_operation_id("staging", "42", SHA, attempt=2)
        self.assertNotEqual(base_key, attempt2_key)
        invocations = {
            base_key: {
                "conversation_id": ACCOUNT["conversation_id"],
                "invocation_id": base_key,
                "turn_id": "root-failed",
                "status": "failed",
                "turn_count": 1,
                "terminal": True,
                "error_code": "upstream_timeout",
                "replies": [],
            },
        }
        channel_keys = []
        channel_conflict = False

        def backend(method, url, body=None, token=None):
            path = url[len(ORIGIN):]
            if path == "/api/v1/auth/login":
                return {"user_id": ACCOUNT["owner_id"], "access_token": "tok"}
            if path == "/api/v1/auth/logout":
                return {}
            if method == "GET" and path.startswith(check.INVOCATIONS + "/"):
                key = path.rsplit("/", 1)[1]
                if key not in invocations:
                    raise check.CheckHttpError(404)
                return invocations[key]
            if method == "POST" and path == check.INVOCATIONS:
                key = body["idempotency_key"]
                invocations[key] = {
                    "conversation_id": ACCOUNT["conversation_id"],
                    "invocation_id": key,
                    "turn_id": "root-2",
                    "status": "completed",
                    "turn_count": 1,
                    "terminal": True,
                    "replies": [{"conversation_id": ACCOUNT["conversation_id"], "turn_id": "root-2",
                                 "status": "completed", "text": "ok"}],
                }
                return invocations[key]
            if method == "POST" and path == "/api/v1/channel-relay/send":
                channel_keys.append(body["idempotency_key"])
                if channel_conflict:
                    raise check.CheckHttpError(409)
                return {"message_id": "nyx-msg-2", "platform_message_id": "tg-222"}
            raise AssertionError(f"Unexpected call {method} {path}")

        probe = check.probe
        os.environ["GITHUB_RUN_ATTEMPT"] = "2"
        with patch.object(
            check, "probe",
            side_effect=lambda origin, account, rec: probe(origin, account, rec, request=backend, sleep=Mock()),
        ):
            record, report = check.run_with_report("staging")
        self.assertEqual(record["outcome"], "passed")
        self.assertIn(attempt2_key, invocations)
        self.assertEqual(channel_keys, [base_key], "channel send must keep attempt-independent operation_id")
        self.assertFalse(report["checks"]["nyxbot.turn_and_channel"]["evidence"]["invocation_replayed"])

        # Now simulate HTTP 409 uncertain channel send on attempt 3: must fail safely without retry.
        channel_conflict = True
        channel_keys.clear()
        os.environ["GITHUB_RUN_ATTEMPT"] = "3"
        with patch.object(
            check, "probe",
            side_effect=lambda origin, account, rec: probe(origin, account, rec, request=backend, sleep=Mock()),
        ):
            record3, report3 = check.run_with_report("staging")
        self.assertEqual(record3["outcome"], "failed")
        self.assertEqual(record3["reason"], "channel_delivery_uncertain")
        self.assertEqual(channel_keys, [base_key])
        self.assertEqual(report3["checks"]["nyxbot.turn_and_channel"]["reason"], "channel_delivery_uncertain")


class AcceptanceAndManifestTests(unittest.TestCase):
    def setUp(self):
        self.files = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.enterContext(patch.dict(os.environ, {
            "GITHUB_SHA": SHA,
            "GITHUB_REPOSITORY": "example/repo",
            "GITHUB_RUN_ID": "10",
            "GITHUB_RUN_ATTEMPT": "1",
            "NYXID_DEPLOY_TARGET": json.dumps(CONFIG),
            "ROLLOUT_DEPLOYED": "true",
            "NYXID_CHECK_SECRETS_CONFIGURED": "false",
            "RUNNER_TEMP": str(self.files),
            "GITHUB_STEP_SUMMARY": str(self.files / "summary"),
            "GITHUB_OUTPUT": str(self.files / "outputs"),
        }, clear=True))
        self.sm01 = FakeSm01Server(SHA, CONFIG)

    def _sm01_get(self, url, **kw):
        return acceptance.sm01_get(url, send=self.sm01.send, sleep=Mock(), **kw)

    def _passing_report(self, *, nyxbot_status="PASS", nyxbot_reason=None, nyxbot_outcome="passed"):
        manifest = acceptance.load_manifest()
        checks = {}
        for entry in acceptance.environment_checks(manifest, "staging"):
            if entry["id"] == "nyxbot.turn_and_channel":
                checks[entry["id"]] = {
                    "id": entry["id"], "status": nyxbot_status, "reason": nyxbot_reason,
                    "evidence": {"stage": "complete", "receipt_sha256": "abcdef012345", "replayed": False}
                    if nyxbot_status == "PASS" else {},
                }
            else:
                checks[entry["id"]] = {"id": entry["id"], "status": "PASS", "reason": None, "evidence": {"http_status": 200}}
        return {
            "schema_version": 1,
            "environment": "staging",
            "commit": SHA,
            "run_id": "10",
            "run_attempt": 1,
            "operation_id": acceptance.deployment_operation_id("staging", "10", SHA),
            "nyxbot_outcome": nyxbot_outcome,
            "identity_pre": {"backend_commit": SHA[:12], "backend_version": "0.79.0",
                             "frontend_commit": SHA[:12], "frontend_build_id": SHA[:12]},
            "identity_post": {"backend_commit": SHA[:12], "backend_version": "0.79.0",
                              "frontend_commit": SHA[:12], "frontend_build_id": SHA[:12]},
            "superseded": {"is_superseded": False},
            "rollback": {"disposition": "none", "stage": None, "previous_commit": None, "notification": None},
            "images": DIGESTS if nyxbot_outcome == "passed" else {},
            "checks": checks,
        }

    def test_manifest_validates_environments_runners_and_na_reasons(self):
        manifest = acceptance.load_manifest()
        self.assertEqual(manifest["schema_version"], 1)
        self.assertIn("staging", manifest["environments"])
        self.assertIn("production", manifest["environments"])

        # Disabled check with explicit na_reason renders as N/A and allows overall PASS.
        custom = json.loads(acceptance.MANIFEST_PATH.read_text())
        custom["environments"]["staging"][-1] = {
            "id": "nyxbot.turn_and_channel", "enabled": False, "na_reason": "disabled for unit test",
        }
        custom_path = self.files / "custom.json"
        custom_path.write_text(json.dumps(custom))
        loaded = acceptance.load_manifest(custom_path)
        evaluated = acceptance.evaluate_acceptance(
            "staging", SHA, "10", 1, manifest=loaded, report=self._passing_report(nyxbot_status="BLOCKED"),
        )
        self.assertEqual(evaluated["acceptance"]["verdict"], "PASS")
        self.assertEqual(evaluated["acceptance"]["counts"]["N/A"], 1)
        self.assertEqual(evaluated["checks"][-1]["status"], "N/A")
        self.assertEqual(evaluated["checks"][-1]["reason"], "disabled for unit test")

        # Disabled check without na_reason is rejected.
        bad = json.loads(acceptance.MANIFEST_PATH.read_text())
        bad["environments"]["staging"][-1] = {"id": "nyxbot.turn_and_channel", "enabled": False}
        bad_path = self.files / "bad.json"
        bad_path.write_text(json.dumps(bad))
        with self.assertRaises(ValueError):
            acceptance.load_manifest(bad_path)

        # Unknown runner or unknown check ID is rejected.
        bad2 = json.loads(acceptance.MANIFEST_PATH.read_text())
        bad2["checks"]["sm01.backend_health"]["runner"] = "unknown_runner"
        bad_path.write_text(json.dumps(bad2))
        with self.assertRaises(ValueError):
            acceptance.load_manifest(bad_path)

    def test_missing_configuration_marks_blocked_and_publishes_no_status(self):
        for reason, configured in (("missing_config", "false"), ("incomplete_account", "true")):
            with self.subTest(reason=reason, configured=configured):
                os.environ["NYXID_CHECK_SECRETS_CONFIGURED"] = configured
                (self.files / acceptance.CHECKS_REPORT_NAME).write_text(
                    json.dumps(self._passing_report(nyxbot_status="BLOCKED", nyxbot_reason=reason, nyxbot_outcome="skipped")),
                )
                publish = Mock()
                record = acceptance.summarize("staging", publish_status=publish, get=self._sm01_get)
                self.assertEqual(record["acceptance"]["verdict"], "BLOCKED")
                self.assertIsNone(record["acceptance"]["status_state"])
                self.assertFalse(record["acceptance"]["status_published"])
                publish.assert_not_called()
                self.assertIn("BLOCKED", (self.files / "summary").read_text())
                self.assertIn("verdict=blocked", (self.files / "outputs").read_text())

    def test_blocked_with_secrets_set_publishes_failure_status(self):
        os.environ["NYXID_CHECK_SECRETS_CONFIGURED"] = "true"
        report = self._passing_report(nyxbot_status="BLOCKED", nyxbot_reason="missing_evidence", nyxbot_outcome="skipped")
        (self.files / acceptance.CHECKS_REPORT_NAME).write_text(json.dumps(report))
        publish = Mock()
        record = acceptance.summarize("staging", publish_status=publish, get=self._sm01_get)
        self.assertEqual(record["acceptance"]["verdict"], "BLOCKED")
        self.assertEqual(record["acceptance"]["status_state"], "failure")
        self.assertTrue(record["acceptance"]["status_published"])
        publish.assert_called_once_with(
            SHA, "failure", "Release acceptance (staging)",
            record["acceptance"]["status_description"],
            "https://github.com/example/repo/actions/runs/10",
        )

    def test_missing_or_mismatched_report_marks_required_checks_blocked(self):
        os.environ["NYXID_CHECK_SECRETS_CONFIGURED"] = "true"
        # 1. Missing report file
        publish = Mock()
        record = acceptance.summarize("staging", publish_status=publish, get=self._sm01_get)
        self.assertEqual(record["acceptance"]["verdict"], "BLOCKED")
        self.assertTrue(all(c["status"] == "BLOCKED" and c["reason"] == "missing_report" for c in record["checks"]))
        publish.assert_called_once()
        self.assertEqual(publish.call_args.args[1], "failure")

        # 2. Corrupt JSON
        (self.files / acceptance.CHECKS_REPORT_NAME).write_text("{broken")
        publish.reset_mock()
        record2 = acceptance.summarize("staging", publish_status=publish, get=self._sm01_get)
        self.assertEqual(record2["acceptance"]["verdict"], "BLOCKED")
        self.assertTrue(all(c["reason"] == "missing_report" for c in record2["checks"]))
        publish.assert_called_once()

        # 3. Report for a different commit
        wrong = self._passing_report()
        wrong["commit"] = PREVIOUS
        (self.files / acceptance.CHECKS_REPORT_NAME).write_text(json.dumps(wrong))
        publish.reset_mock()
        record3 = acceptance.summarize("staging", publish_status=publish, get=self._sm01_get)
        self.assertEqual(record3["acceptance"]["verdict"], "BLOCKED")
        self.assertTrue(all(c["reason"] == "missing_report" for c in record3["checks"]))

        # 4. Partial report omitting one required check
        partial = self._passing_report()
        del partial["checks"]["sm01.oidc_discovery"]
        (self.files / acceptance.CHECKS_REPORT_NAME).write_text(json.dumps(partial))
        publish.reset_mock()
        record4 = acceptance.summarize("staging", publish_status=publish, get=self._sm01_get)
        self.assertEqual(record4["acceptance"]["verdict"], "BLOCKED")
        by_id = {c["id"]: c for c in record4["checks"]}
        self.assertEqual(by_id["sm01.oidc_discovery"]["status"], "BLOCKED")
        self.assertEqual(by_id["sm01.oidc_discovery"]["reason"], "missing_evidence")
        self.assertEqual(by_id["sm01.backend_health"]["status"], "PASS")
        publish.assert_called_once()
        self.assertEqual(publish.call_args.args[1], "failure")

    def test_rollout_superseded_outputs_link_newer_run_without_status(self):
        os.environ["ROLLOUT_DEPLOYED"] = ""
        os.environ["ROLLOUT_SUPERSEDED"] = "true"
        os.environ["ROLLOUT_SUPERSEDED_COMMIT"] = NEWER
        publish = Mock()
        find_run = Mock(return_value={"run_id": "55", "run_url": "https://github.com/example/repo/actions/runs/55"})
        record = acceptance.summarize("staging", publish_status=publish, get=self._sm01_get, find_run=find_run)
        self.assertEqual(record["acceptance"]["verdict"], "SUPERSEDED")
        self.assertEqual(record["superseded"]["detected_at"], "rollout")
        self.assertEqual(record["superseded"]["superseding_run_id"], "55")
        publish.assert_not_called()
        self.assertIn("Run #55", (self.files / "summary").read_text())

    def test_acceptance_status_failure_degrades_with_warning_without_failing_step(self):
        os.environ["NYXID_CHECK_SECRETS_CONFIGURED"] = "true"
        (self.files / acceptance.CHECKS_REPORT_NAME).write_text(json.dumps(self._passing_report()))
        stdout = io.StringIO()
        with redirect_stdout(stdout):
            record = acceptance.summarize(
                "staging",
                publish_status=Mock(side_effect=subprocess.CalledProcessError(1, "gh")),
                get=self._sm01_get,
            )
        self.assertEqual(record["acceptance"]["verdict"], "PASS")
        self.assertEqual(record["acceptance"]["status_state"], "success")
        self.assertFalse(record["acceptance"]["status_published"])
        self.assertIn("::warning::", stdout.getvalue())
        self.assertTrue((self.files / acceptance.ACCEPTANCE_ARCHIVE_NAME).is_file())

    def test_acceptance_summary_defect_warns_and_exits_zero(self):
        stdout = io.StringIO()
        with patch.object(acceptance, "summarize", side_effect=RuntimeError("private detail")), \
                patch("sys.argv", ["deploy_acceptance.py", "summarize", "staging"]), redirect_stdout(stdout):
            self.assertEqual(acceptance.main(), 0)
        self.assertIn("::warning::Release acceptance summary failed (RuntimeError).", stdout.getvalue())
        self.assertNotIn("private detail", stdout.getvalue())

    def test_outputs_never_leak_secrets_private_targets_or_bodies(self):
        os.environ["NYXID_CHECK_SECRETS_CONFIGURED"] = "true"
        (self.files / acceptance.CHECKS_REPORT_NAME).write_text(json.dumps(self._passing_report()))
        published = []
        acceptance.summarize(
            "staging",
            publish_status=lambda *args: published.append(args),
            get=self._sm01_get,
        )
        visible = (
            (self.files / acceptance.ACCEPTANCE_ARCHIVE_NAME).read_text()
            + (self.files / "summary").read_text()
            + json.dumps(published)
        )
        for value in (*private_values(CONFIG), "backend-a.example.test", "frontend-a.example.test",
                      *ACCOUNT.values(), WEBHOOK):
            self.assertNotIn(value, visible)

    def test_publish_commit_status_and_find_superseding_run_use_expected_gh_api_contracts(self):
        with patch.object(acceptance.subprocess, "run") as run_mock:
            acceptance.publish_commit_status(
                SHA, "success", "Release acceptance (production)",
                "x" * 200, "https://github.com/example/repo/actions/runs/10",
            )
        argv = run_mock.call_args.args[0]
        self.assertEqual(argv[:5], ["gh", "api", "--method", "POST", f"repos/{{owner}}/{{repo}}/statuses/{SHA}"])
        self.assertIn("state=success", argv)
        self.assertIn("context=Release acceptance (production)", argv)
        desc_arg = next(a for a in argv if a.startswith("description="))
        self.assertEqual(len(desc_arg.removeprefix("description=")), 140)
        self.assertIn("target_url=https://github.com/example/repo/actions/runs/10", argv)

        read = Mock(return_value={"workflow_runs": [
            {"head_sha": NEWER, "head_branch": "main", "event": "pull_request", "id": 1,
             "html_url": "https://github.com/example/repo/actions/runs/1"},
            {"head_sha": NEWER, "head_branch": "main", "event": "push", "id": 88,
             "html_url": "https://github.com/example/repo/actions/runs/88"},
        ]})
        found = acceptance.find_superseding_run("production", "main", NEWER, read=read)
        self.assertEqual(found, {"run_id": "88", "run_url": "https://github.com/example/repo/actions/runs/88"})
        self.assertIn(f"publish-images.yml/runs?branch=main&head_sha={NEWER}", read.call_args.args[0])

    def test_restored_rollback_retains_fail_verdict_and_pre_rollback_identity(self):
        os.environ["NYXID_CHECK_SECRETS_CONFIGURED"] = "true"
        report = self._passing_report(nyxbot_status="FAIL", nyxbot_reason="failed_at_model_reply", nyxbot_outcome="failed")
        report["rollback"] = {"disposition": "restored", "stage": None, "previous_commit": PREVIOUS, "notification": "sent"}
        (self.files / acceptance.CHECKS_REPORT_NAME).write_text(json.dumps(report))
        # Live environment now serves PREVIOUS after rollback restored it.
        self.sm01.backend_commit = PREVIOUS[:12]
        self.sm01.frontend_commit = PREVIOUS[:12]
        publish = Mock()
        record = acceptance.summarize(
            "staging",
            publish_status=publish,
            get=self._sm01_get,
            resolve=lambda _app, obs: PREVIOUS if obs == PREVIOUS[:12] else SHA,
            is_ancestor=lambda a, b: (a, b) == (PREVIOUS, SHA),
        )
        self.assertEqual(record["acceptance"]["verdict"], "FAIL")
        self.assertFalse(record["superseded"]["is_superseded"])
        self.assertEqual(record["rollback"]["disposition"], "restored")
        self.assertEqual(record["identity"]["post_check"]["backend_commit"], SHA[:12])
        publish.assert_called_once()
        self.assertEqual(publish.call_args.args[1], "failure")


class EvidenceTests(unittest.TestCase):
    def production_images(self, *, run_change=None, deploy_change=None, extra_jobs=(), receipts=None):
        target = load_target("production", json.dumps(fake_config("a")))
        run = {"head_sha": PREVIOUS, "head_branch": "main", "conclusion": "failure", "event": "push",
               "id": 42, "run_attempt": 3, "path": ".github/workflows/publish-images.yml", **(run_change or {})}
        deploy = {"name": "deploy-production", "head_sha": PREVIOUS, "run_id": 42, "run_attempt": 3,
                  "status": "completed", "conclusion": "success", **(deploy_change or {})}
        jobs = [deploy, *extra_jobs]
        if receipts is None:
            receipts = [self.passed, self.accepted]
        responses = {
            f"actions/workflows/publish-images.yml/runs?branch=main&head_sha={PREVIOUS}&per_page=1":
                {"workflow_runs": [run]},
            "actions/runs/42/attempts/3/jobs?per_page=100": {"total_count": len(jobs), "jobs": jobs},
            "actions/runs/42/artifacts?per_page=100": {"total_count": len(receipts), "artifacts": receipts},
        }
        return check.prior_images(target, PREVIOUS, responses.__getitem__)

    passed = {"name": "nyxbot-production-passed-3-" + "a" * 64 + "-" + "b" * 64, "expired": False}
    accepted = {"name": "release-acceptance-production-pass-3", "expired": False}

    def test_production_rollback_is_independent_of_publication_failures(self):
        for failed in ("Build backend (linux/arm64)", "Merge frontend manifest"):
            with self.subTest(failed=failed), patch.object(check, "verify_image") as verify:
                self.assertEqual(self.production_images(extra_jobs=[{"name": failed, "conclusion": "failure"}]),
                                 DIGESTS)
                self.assertEqual([call.args for call in verify.call_args_list],
                                 [(role, digest, PREVIOUS, 42, 3) for role, digest in DIGESTS.items()])

    def test_production_requires_unique_successful_deploy_and_passing_checks_on_latest_attempt(self):
        with patch.object(check, "verify_image") as verify:
            for change in ({"conclusion": "failure"}, {"conclusion": "skipped"}, {"name": "other"},
                           {"run_attempt": 2}, {"run_id": 40}, {"head_sha": SHA}, {"status": "in_progress"}):
                with self.subTest(change=change):
                    self.assertIsNone(self.production_images(deploy_change=change))
            self.assertIsNone(self.production_images(extra_jobs=[{"name": "deploy-production"}]))
            for change in ({"event": "pull_request"}, {"head_sha": SHA}, {"head_branch": "dev"},
                           {"path": "other.yml"}):
                self.assertIsNone(self.production_images(run_change=change))
            for receipts in ([], [self.accepted], [self.passed], [self.passed, self.passed, self.accepted],
                             [dict(self.passed, expired=True), self.accepted],
                             [dict(self.passed, name=self.passed["name"].replace("-3-", "-2-")), self.accepted],
                             [self.passed, dict(self.accepted, name="release-acceptance-production-blocked-3")]):
                with self.subTest(receipts=receipts):
                    self.assertIsNone(self.production_images(receipts=receipts))
            verify.assert_not_called()

    def test_green_publish_cannot_substitute_for_provenance(self):
        with patch.object(check, "verify_image", side_effect=[None, ValueError("wrong run")]):
            with self.assertRaisesRegex(ValueError, "wrong run"):
                self.production_images(run_change={"conclusion": "success"})

    def test_incomplete_job_list_cannot_prove_a_unique_deployment(self):
        run = {"id": 42, "run_attempt": 3, "head_sha": PREVIOUS}
        read = Mock(return_value={"total_count": 2, "jobs": [{
            "name": "deploy-production", "head_sha": PREVIOUS, "run_id": 42, "run_attempt": 3,
            "status": "completed", "conclusion": "success",
        }]})
        self.assertFalse(check.successful_production_deploy(run, read))

    def test_matching_successful_publish_run_and_nonexpired_attempt_artifact(self):
        target = load_target("staging", json.dumps(fake_config("a")))
        run = {"head_sha": PREVIOUS, "head_branch": "dev", "conclusion": "success", "event": "push",
               "id": 42, "run_attempt": 3}
        artifact = {"name": "nyxbot-staging-passed-3-" + "a" * 64 + "-" + "b" * 64, "expired": False}
        for run_change, artifact_change, expected in [
            ({}, {}, True), ({"head_branch": "main"}, {}, False), ({"head_sha": SHA}, {}, False),
            ({"conclusion": "failure"}, {}, False), ({"event": "pull_request"}, {}, False),
            ({}, {"expired": True}, False), ({}, {"name": "nyxbot-production-passed-3"}, False),
            ({}, {"name": "nyxbot-staging-skipped-3"}, False), ({}, {"name": "nyxbot-staging-superseded-3"}, False),
            ({}, {"name": "nyxbot-staging-passed-2"}, False),
            ({}, {"name": "release-acceptance-staging-pass-3"}, False),
        ]:
            read = Mock(side_effect=[{"workflow_runs": [dict(run, **run_change)]},
                                     {"artifacts": [dict(artifact, **artifact_change)]}])
            self.assertEqual(check.prior_images(target, PREVIOUS, read), DIGESTS if expected else None)
            self.assertIn(f"publish-dev-images.yml/runs?branch=dev&head_sha={PREVIOUS}", read.call_args_list[0].args[0])
            if read.call_count == 2:
                self.assertIn("actions/runs/42/artifacts?per_page=100", read.call_args.args[0])

    def test_release_acceptance_artifact_coexists_with_rollback_baseline_artifact(self):
        target = load_target("staging", json.dumps(fake_config("a")))
        run = {"head_sha": PREVIOUS, "head_branch": "dev", "conclusion": "success", "event": "push",
               "id": 42, "run_attempt": 3}
        artifacts = [
            {"name": "nyxbot-staging-passed-3-" + "a" * 64 + "-" + "b" * 64, "expired": False},
            {"name": "release-acceptance-staging-pass-3", "expired": False},
        ]
        read = Mock(side_effect=[{"workflow_runs": [run]}, {"artifacts": artifacts}])
        self.assertEqual(check.prior_images(target, PREVIOUS, read), DIGESTS)


class AssetFetchTests(unittest.TestCase):
    """Asset prefixes are fetched concurrently but reported in list order."""

    def test_assets_fetch_concurrently_and_report_the_first_failure_in_list_order(self):
        import threading
        import time

        assets = [f"assets/chunk-{i}.js" for i in range(16)]
        lock = threading.Lock()
        active = peak = 0
        calls = []

        def fetch(url, *, max_bytes, partial):
            nonlocal active, peak
            self.assertEqual((max_bytes, partial), (acceptance.ASSET_PREFIX_BYTES, True))
            with lock:
                active += 1
                peak = max(peak, active)
                calls.append(url)
            # The earlier failure is slower than the later one.
            time.sleep(0.2 if url.endswith("chunk-3.js") else 0.05)
            with lock:
                active -= 1
            status = 404 if url.endswith(("chunk-3.js", "chunk-9.js")) else 200
            return status, {"content-type": "text/javascript"}, b"x", False

        started = time.monotonic()
        results = list(acceptance._fetch_assets("https://fe.example", assets, fetch))
        elapsed = time.monotonic() - started

        self.assertEqual(len(results), len(assets))
        statuses = [status for status, _, _ in results]
        self.assertEqual(statuses.index(404), 3)
        self.assertEqual(sorted(calls), sorted(f"https://fe.example/{a}" for a in assets))
        self.assertGreater(peak, 1)
        self.assertLessEqual(peak, acceptance.ASSET_CONCURRENCY)
        # Sequential fetching would take at least 0.95 s.
        self.assertLess(elapsed, 0.9)

    def test_transport_error_surfaces_when_its_result_is_reached(self):
        def fetch(url, *, max_bytes, partial):
            if url.endswith("b.js"):
                raise acceptance.Sm01TransportError("ConnectionResetError", retried=True)
            return 200, {"content-type": "text/javascript"}, b"x", False

        results = acceptance._fetch_assets("https://fe.example", ["assets/a.js", "assets/b.js"], fetch)
        self.assertEqual(next(results)[0], 200)
        with self.assertRaises(acceptance.Sm01TransportError):
            next(results)


class DeployNoticeTests(unittest.TestCase):
    def setUp(self):
        self.files = Path(self.enterContext(tempfile.TemporaryDirectory()))
        self.url = "https://open.larksuite.com/demo-private-hook"
        self.enterContext(patch.dict(os.environ, {
            "GITHUB_SHA": SHA, "GITHUB_REPOSITORY": "example/repo", "GITHUB_RUN_ID": "7",
            "NYXID_DEPLOY_LARK_URL": self.url, "RUNNER_TEMP": str(self.files),
            "DEPLOY_STARTED": "100", "ROLLOUT_RESULT": "success", "CHECK_RESULT": "success",
        }, clear=True))
        self.output = self.enterContext(redirect_stdout(io.StringIO()))
        self.request = self.enterContext(patch.object(check, "http_request", return_value={"code": 0}))

    def invoke(self, name="production", *args):
        self.request.reset_mock()
        with patch("sys.argv", ["deploy_notices.py", name, *args]):
            notices.main()
        self.assertNotIn(self.url, self.output.getvalue())

    def result(self, outcome, **fields):
        path = self.files / "nyxbot-deploy.json"
        path.write_text(json.dumps({"commit": SHA, "outcome": outcome, **fields}))
        os.utime(path, (145, 145))
        os.environ["CHECK_RESULT"] = "failure" if outcome == "failed" else "success"

    def assert_notice(self, line):
        body = {"msg_type": "text", "content": {"text": line + " https://github.com/example/repo/actions/runs/7"}}
        self.request.assert_called_once_with("POST", self.url, body, json_response=True)
        self.assertEqual(self.output.getvalue(), "")

    def test_production_start_and_success(self):
        with patch.object(notices, "candidate_version", return_value=" v1.2.3"):
            self.invoke("production", "--start", PREVIOUS[:12])
        self.assert_notice("NyxID production 111111111111 v1.2.3 rollout started. Previous 222222222222.")
        for outcome in ("passed", "skipped"):
            self.result(outcome)
            self.invoke()
            self.assert_notice(f"NyxID production 111111111111 deployed in 45s. Check {outcome}.")

    def test_staging_has_no_start_or_success(self):
        self.invoke("staging", "--start", PREVIOUS[:12])
        self.request.assert_not_called()
        for outcome in ("passed", "skipped"):
            self.result(outcome)
            self.invoke("staging")
            self.request.assert_not_called()

    def test_rollout_and_check_failures_in_both_environments(self):
        for name in ("production", "staging"):
            with patch.dict(os.environ, ROLLOUT_RESULT="failure", ROLLOUT_STAGE="backend", DEPLOY_STARTED=""):
                self.invoke(name)
                self.assert_notice(f"NyxID {name} 111111111111 rollout failed at backend. Rollback none.")
            for rollback, stage, expected in (("none", None, "none"), ("restored", None, "restored"),
                                              ("failed", "frontend", "failed at frontend"),
                                              ("blocked_compatibility", None, "none (blocked_compatibility)")):
                self.result("failed", environment=name, stage="channel", rollback=rollback, rollback_stage=stage)
                self.invoke(name)
                self.assert_notice(f"NyxID {name} 111111111111 check failed at channel. Rollback {expected}.")

    def test_check_alert_to_same_group_is_not_repeated(self):
        for status in ("sent", "failed"):
            self.result("failed", environment="production", stage="model_reply", rollback="restored", notification=status)
            os.environ["NYXID_CHECK_ALERT_URL"] = self.url
            self.invoke()
            self.request.assert_not_called()
            os.environ["NYXID_CHECK_ALERT_URL"] = WEBHOOK
            self.invoke()
            self.assert_notice("NyxID production 111111111111 check failed at model_reply. Rollback restored.")

    def test_failed_check_step_cannot_announce_success(self):
        os.environ["CHECK_RESULT"] = "failure"
        self.invoke()
        self.assert_notice("NyxID production 111111111111 check failed at post-deploy. Rollback unknown.")
        self.result("passed", rollback="none")
        os.environ["CHECK_RESULT"] = "failure"
        self.invoke()
        self.assert_notice("NyxID production 111111111111 check failed at post-deploy. Rollback none.")

    def test_quiet_when_disabled_already_current_or_superseded(self):
        self.result("superseded")
        self.invoke()
        self.request.assert_not_called()
        self.result("passed")
        with patch.dict(os.environ, DEPLOY_STARTED=""):
            self.invoke()
            self.request.assert_not_called()
        for value in ("", None):
            if value is None:
                del os.environ["NYXID_DEPLOY_LARK_URL"]
            else:
                os.environ["NYXID_DEPLOY_LARK_URL"] = value
            self.invoke()
            self.request.assert_not_called()
        self.assertEqual(self.output.getvalue(), "")

    def test_invalid_url_and_timeout_only_warn(self):
        self.result("passed")
        with patch.dict(os.environ, NYXID_DEPLOY_LARK_URL=self.url + "?bad"):
            self.invoke()
            self.request.assert_not_called()
        self.request.side_effect = TimeoutError(self.url)
        self.invoke()
        self.request.assert_called_once()
        self.assertEqual(self.output.getvalue().count("::warning::"), 2)

    def test_mask_before_request_and_distinguish_hosts(self):
        os.environ["GITHUB_ACTIONS"] = "true"
        for host, lark in (("custom.larksuite.com", True), ("open.larksuite.com.invalid", False),
                           ("notlarksuite.com", False), ("other.feishu.cn", False)):
            url = f"https://{host}/hook"
            def reply(*args, **kwargs):
                self.assertIn("::add-mask::" + url, self.output.getvalue())
                return {"code": 0}
            self.request.side_effect = reply
            self.assertTrue(check.send_notice(url, "test"))
            self.assertEqual(self.request.call_args.kwargs["json_response"], lark)


class WorkflowContractTests(unittest.TestCase):
    def test_publish_workflows_wire_acceptance_permissions_checkout_and_artifacts(self):
        cases = (
            (".github/workflows/publish-dev-images.yml", "deploy-staging", "staging"),
            (".github/workflows/publish-images.yml", "deploy-production", "production"),
        )
        for path, job_name, env in cases:
            with self.subTest(workflow=path):
                workflow = load_workflow_with_action_tags(path)
                job = workflow["jobs"][job_name]
                self.assertEqual(job["permissions"], {
                    "contents": "read", "actions": "read", "statuses": "write",
                    **({"attestations": "read"} if env == "production" else {}),
                })
                checkout = job["steps"][0]
                self.assertEqual(checkout["with"]["sparse-checkout"], ".github/scripts")
                self.assertNotIn("sparse-checkout-cone-mode", checkout["with"])

                by_id = {step.get("id"): step for step in job["steps"] if step.get("id")}
                self.assertEqual(by_id["nyxbot"]["env"]["NYXID_DEFER_ACCEPTANCE_SUMMARY"], "true")

                notice = job["steps"][-1]
                self.assertTrue(notice["continue-on-error"])
                self.assertIn("!cancelled()", notice["if"])
                self.assertIn(f"deploy_notices.py {env}", notice["run"])
                secret = "${{ secrets.NYXID_DEPLOY_LARK_URL }}"
                self.assertEqual(notice["env"]["NYXID_DEPLOY_LARK_URL"], secret)
                if env == "production":
                    self.assertEqual(by_id["rollout"]["env"]["NYXID_DEPLOY_LARK_URL"], secret)
                self.assertNotIn("NYXID_DEPLOY_LARK_URL", by_id["nyxbot"]["env"])

                acceptance_step = by_id["acceptance"]
                self.assertEqual(acceptance_step["if"], "${{ !cancelled() }}")
                self.assertNotIn("${{", acceptance_step["run"])
                self.assertIn(f"deploy_acceptance.py summarize {env}", acceptance_step["run"])
                self.assertNotIn("NYXID_CHECK_ACCOUNT", acceptance_step["env"])
                self.assertNotIn("NYXID_CHECK_ALERT_URL", acceptance_step["env"])
                self.assertNotIn("NYXID_DEPLOY_LARK_URL", acceptance_step["env"])
                self.assertEqual(
                    acceptance_step["env"]["NYXID_CHECK_SECRETS_CONFIGURED"],
                    "${{ secrets.NYXID_CHECK_ACCOUNT != '' && secrets.NYXID_CHECK_ALERT_URL != '' }}",
                )

                uploads = [step for step in job["steps"] if step.get(USES_WITH_TAG) == "actions/upload-artifact@v7.0.2"]
                self.assertEqual(len(uploads), 2)
                self.assertEqual(
                    uploads[0]["with"]["name"],
                    f"nyxbot-{env}-${{{{ steps.nyxbot.outputs.outcome }}}}-${{{{ github.run_attempt }}}}${{{{ steps.nyxbot.outputs.image_suffix }}}}",
                )
                self.assertEqual(
                    uploads[1]["with"]["name"],
                    f"release-acceptance-{env}-${{{{ steps.acceptance.outputs.verdict }}}}-${{{{ github.run_attempt }}}}",
                )
                self.assertEqual(uploads[1]["if"], "${{ !cancelled() && steps.acceptance.outputs.archive_ready == 'true' }}")
                self.assertEqual(uploads[1]["with"]["path"], "${{ runner.temp }}/release-acceptance.json")


if __name__ == "__main__":
    unittest.main()
