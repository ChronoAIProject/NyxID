import copy
import io
import json
import subprocess
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch

from wait_dev_ci import ApiError, GateError, GitHubApi, main, wait_for_ci


REPOSITORY = "owner/nyxid"
SHA = "a" * 40
WORKFLOW = {"id": 7, "path": ".github/workflows/ci.yml", "state": "active"}


def run(**overrides):
    value = {
        "id": 101, "run_number": 12, "run_attempt": 1,
        "head_sha": SHA, "head_branch": "dev", "event": "push",
        "workflow_id": 7, "path": ".github/workflows/ci.yml",
        "repository": {"full_name": REPOSITORY},
        "head_repository": {"full_name": REPOSITORY},
        "status": "completed", "conclusion": "success",
    }
    value.update(overrides)
    return value


def pages(*runs):
    return [{"workflow_runs": list(runs)}]


def successful_probe(value=None):
    value = value or run()
    return [WORKFLOW, pages(value), value, pages(value), value]


class FakeClock:
    def __init__(self):
        self.now = 0
        self.sleeps = []

    def clock(self):
        return self.now

    def sleep(self, seconds):
        self.sleeps.append(seconds)
        self.now += seconds


class ScriptedApi:
    def __init__(self, *responses):
        self.responses = list(responses)
        self.calls = []

    def __call__(self, path, *, timeout, paginate=False):
        self.calls.append((path, timeout, paginate))
        if not self.responses:
            raise AssertionError("Unexpected extra API request")
        value = self.responses.pop(0)
        if isinstance(value, Exception):
            raise value
        return copy.deepcopy(value)


class DevCiGateTests(unittest.TestCase):
    def wait(self, responses, **kwargs):
        self.timer = FakeClock()
        self.api = ScriptedApi(*responses)
        return wait_for_ci(
            REPOSITORY, SHA, "refs/heads/dev", self.api,
            clock=self.timer.clock, sleep=self.timer.sleep, log=lambda _: None,
            **kwargs,
        )

    def test_accepts_exact_push_run_after_current_attempt_recheck(self):
        result = self.wait(successful_probe())
        self.assertEqual((result.run_id, result.attempt, result.sha), (101, 1, SHA))
        self.assertEqual(self.timer.sleeps, [])
        paths = [path for path, _, _ in self.api.calls]
        self.assertIn("event=push&branch=dev&head_sha=" + SHA, paths[1])
        self.assertEqual(paths[2], "repos/owner/nyxid/actions/runs/101")
        self.assertEqual(paths[2], paths[4])
        self.assertTrue(self.api.calls[1][2])

    def test_rejects_success_with_wrong_identity(self):
        for changes in (
            {"event": "pull_request"}, {"head_sha": "b" * 40},
            {"head_branch": "main"}, {"workflow_id": 8},
            {"path": ".github/workflows/other.yml"},
            {"repository": {"full_name": "fork/nyxid"}},
            {"head_repository": {"full_name": "fork/nyxid"}},
        ):
            with self.subTest(changes=changes), self.assertRaises(GateError):
                self.wait([WORKFLOW, pages(run(**changes))], check_once=True)

    def test_missing_run_has_bounded_exponential_backoff(self):
        with self.assertRaisesRegex(GateError, "timed out"):
            self.wait([WORKFLOW, pages()] * 3, timeout_seconds=40)
        self.assertEqual(self.timer.sleeps, [10, 15, 15])
        self.assertEqual(self.timer.now, 40)

    def test_backoff_caps_at_sixty_seconds(self):
        with self.assertRaisesRegex(GateError, "timed out"):
            self.wait([WORKFLOW, pages()] * 20, timeout_seconds=300)
        self.assertEqual(sum(self.timer.sleeps), 300)
        self.assertEqual(max(self.timer.sleeps), 60)

    def test_deadline_includes_api_request_time(self):
        timer = FakeClock()
        def slow_api(path, *, timeout, paginate=False):
            self.assertEqual(timeout, 5)
            timer.now += 5
            return WORKFLOW
        with self.assertRaisesRegex(GateError, "timed out"):
            wait_for_ci(REPOSITORY, SHA, "refs/heads/dev", slow_api,
                        timeout_seconds=5, clock=timer.clock, sleep=timer.sleep)
        self.assertEqual(timer.sleeps, [])

    def test_pending_run_can_complete_on_later_poll(self):
        pending = run(status="in_progress", conclusion=None)
        result = self.wait([WORKFLOW, pages(pending), pending] + successful_probe())
        self.assertEqual(result.run_id, 101)
        self.assertEqual(self.timer.sleeps, [10])

    def test_newest_run_failure_overrides_older_success_across_pages(self):
        failed = run(id=102, run_number=13, conclusion="failure")
        with self.assertRaisesRegex(GateError, "102 attempt 1"):
            self.wait([WORKFLOW, pages(run()) + pages(failed), failed])

    def test_every_non_success_terminal_conclusion_blocks(self):
        for conclusion in ("failure", "cancelled", "timed_out", "neutral",
                           "skipped", "action_required", "stale", None):
            with self.subTest(conclusion=conclusion), self.assertRaises(GateError):
                self.wait([WORKFLOW, pages(run()), run(conclusion=conclusion)])

    def test_successful_old_attempt_cannot_hide_new_attempt_failure(self):
        latest = run(run_attempt=2, conclusion="failure")
        with self.assertRaisesRegex(GateError, "attempt 2"):
            self.wait([WORKFLOW, pages(run()), latest])

    def test_old_success_waits_for_new_in_progress_attempt(self):
        pending = run(run_attempt=2, status="in_progress", conclusion=None)
        current = run(run_attempt=2)
        result = self.wait([WORKFLOW, pages(run()), pending] + successful_probe(current))
        self.assertEqual(result.attempt, 2)
        self.assertEqual(self.timer.sleeps, [10])

    def test_stale_list_failure_does_not_override_authoritative_new_success(self):
        current = run(run_attempt=2)
        result = self.wait([WORKFLOW, pages(run(conclusion="failure")), current,
                            pages(current), current])
        self.assertEqual(result.attempt, 2)

    def test_new_run_appearing_during_success_recheck_blocks_old_success(self):
        newer = run(id=102, run_number=13, status="queued", conclusion=None)
        with self.assertRaises(GateError):
            self.wait([WORKFLOW, pages(run()), run(), pages(newer)], check_once=True)

    def test_new_attempt_during_success_recheck_blocks_old_success(self):
        current = run(run_attempt=2, conclusion="failure")
        with self.assertRaisesRegex(GateError, "attempt 2"):
            self.wait([WORKFLOW, pages(run()), run(), pages(run()), current])

    def test_stale_detail_cannot_override_newer_list_attempt(self):
        with self.assertRaises(GateError):
            self.wait([WORKFLOW, pages(run(run_attempt=2)), run()], check_once=True)

    def test_detail_identity_mismatch_fails_closed(self):
        for changes in ({"event": "pull_request"}, {"id": 999},
                        {"run_number": 99}, {"head_sha": "b" * 40}):
            with self.subTest(changes=changes), self.assertRaises(GateError):
                self.wait([WORKFLOW, pages(run()), run(**changes)])

    def test_invalid_workflow_and_run_data_fail_closed(self):
        for workflow in ({}, {**WORKFLOW, "path": ".github/workflows/evil.yml"},
                         {**WORKFLOW, "state": "disabled_manually"}):
            with self.subTest(workflow=workflow), self.assertRaises(GateError):
                self.wait([workflow])
        for changes in ({"run_attempt": 0}, {"id": True}, {"run_number": "12"},
                        {"status": "unknown"}):
            with self.subTest(changes=changes), self.assertRaises(GateError):
                self.wait([WORKFLOW, pages(run(**changes)), run(**changes)])
        for response in ({"workflow_runs": []}, [{}], [{"workflow_runs": [None]}]):
            with self.subTest(response=response), self.assertRaises(GateError):
                self.wait([WORKFLOW, response])

    def test_transient_api_failure_retries_with_backoff(self):
        result = self.wait([ApiError("API request failed")] + successful_probe())
        self.assertEqual(result.attempt, 1)
        self.assertEqual(self.timer.sleeps, [10])

    def test_repeated_api_failures_stop_after_five_attempts(self):
        with self.assertRaisesRegex(GateError, "API unavailable"):
            self.wait([ApiError("API request failed")] * 5)
        self.assertEqual(len(self.api.calls), 5)
        self.assertEqual(len(self.timer.sleeps), 4)

    def test_slot_recheck_never_waits_or_deploys_on_api_failure(self):
        with self.assertRaises(GateError):
            self.wait([ApiError("API request failed")], check_once=True)
        self.assertEqual(self.timer.sleeps, [])

    def test_input_validation_happens_before_api_access(self):
        for repository, sha, ref in (
            ("../owner/repo", SHA, "refs/heads/dev"),
            (REPOSITORY, "abc", "refs/heads/dev"),
            (REPOSITORY, "g" * 40, "refs/heads/dev"),
            (REPOSITORY, SHA, "refs/heads/main"),
        ):
            api = ScriptedApi()
            with self.subTest(repository=repository, sha=sha, ref=ref), self.assertRaises(GateError):
                wait_for_ci(repository, sha, ref, api)
            self.assertEqual(api.calls, [])
        for timeout in (0, -1, 7201, float("nan"), float("inf"), True):
            with self.subTest(timeout=timeout), self.assertRaises(GateError):
                self.wait([], timeout_seconds=timeout)


class GitHubApiTests(unittest.TestCase):
    def test_paginates_all_candidate_runs_with_bounded_request_time(self):
        payload = pages(run()) + pages(run(id=102, run_number=13))
        with patch("wait_dev_ci.subprocess.run", return_value=subprocess.CompletedProcess(
            [], 0, json.dumps(payload), ""
        )) as request:
            self.assertEqual(GitHubApi("github.com")("repos/owner/nyxid/actions/runs",
                             timeout=12, paginate=True), payload)
        command = request.call_args.args[0]
        self.assertIn("--paginate", command)
        self.assertIn("--slurp", command)
        self.assertEqual(request.call_args.kwargs["timeout"], 12)
        self.assertTrue(request.call_args.kwargs["capture_output"])

    def test_api_error_payload_is_never_exposed(self):
        secret = "SENSITIVE-API-BODY"
        failures = (
            subprocess.CompletedProcess([], 1, secret, secret),
            subprocess.TimeoutExpired("gh", 30, output=secret, stderr=secret),
            OSError(secret),
        )
        for failure in failures:
            with self.subTest(failure=type(failure).__name__):
                options = {"side_effect": failure} if isinstance(failure, Exception) else {"return_value": failure}
                with patch("wait_dev_ci.subprocess.run", **options), self.assertRaises(ApiError) as caught:
                    GitHubApi("github.com")("repos/owner/nyxid/actions/runs", timeout=30)
                self.assertNotIn(secret, str(caught.exception))

    def test_malformed_json_is_not_logged_or_accepted(self):
        with patch("wait_dev_ci.subprocess.run", return_value=subprocess.CompletedProcess(
            [], 0, "SENSITIVE-NOT-JSON", ""
        )), self.assertRaises(GateError) as caught:
            GitHubApi("github.com")("repos/owner/nyxid/actions/runs", timeout=30)
        self.assertNotIn("SENSITIVE", str(caught.exception))

    def test_cli_error_has_trace_id_without_environment_secrets(self):
        stdout, stderr = io.StringIO(), io.StringIO()
        with patch.dict("os.environ", {"GITHUB_REPOSITORY": REPOSITORY,
             "GITHUB_SHA": "invalid", "GITHUB_REF": "refs/heads/dev",
             "GH_TOKEN": "SENSITIVE-TOKEN", "GITHUB_SERVER_URL": "https://github.com"}), \
             redirect_stdout(stdout), redirect_stderr(stderr):
            code = main([])
        self.assertEqual(code, 1)
        self.assertRegex(stderr.getvalue(), r"trace_id=[0-9a-f]{32}")
        self.assertNotIn("SENSITIVE", stdout.getvalue() + stderr.getvalue())


class DevCiWorkflowTests(unittest.TestCase):
    def test_staging_waits_for_gate_and_rechecks_inside_deployment_slot(self):
        from ci_gate_reuse import strict_load_workflow
        jobs = strict_load_workflow(Path(".github/workflows/publish-dev-images.yml").read_text())["jobs"]
        self.assertNotIn("needs", jobs["build"])
        self.assertFalse(any(job.get("uses", "").endswith("/ci.yml") for job in jobs.values()))
        gate = jobs["ci-gate"]
        deploy = jobs["deploy-staging"]
        self.assertIn("ci-gate", deploy["needs"])
        self.assertIn("build", deploy["needs"])
        self.assertNotIn("continue-on-error", gate)
        self.assertNotIn("always()", deploy.get("if", ""))
        gate_steps = [step for step in gate["steps"] if "wait_dev_ci.py" in step.get("run", "")]
        self.assertEqual(len(gate_steps), 1)
        self.assertNotIn("continue-on-error", gate_steps[0])
        self.assertIn("--timeout-seconds", gate_steps[0]["run"])
        self.assertNotIn("--check-once", gate_steps[0]["run"])
        steps = deploy["steps"]
        rechecks = [i for i, step in enumerate(steps) if "wait_dev_ci.py" in step.get("run", "")]
        rollouts = [i for i, step in enumerate(steps) if "deploy_images.py staging" in step.get("run", "")]
        self.assertEqual(len(rechecks), 1)
        self.assertEqual(len(rollouts), 1)
        self.assertLess(rechecks[0], rollouts[0])
        self.assertIn("--check-once", steps[rechecks[0]]["run"])
        self.assertNotIn("continue-on-error", steps[rechecks[0]])
        self.assertEqual(deploy["concurrency"]["group"], "deploy-nyxid-staging")
        for job, step in ((gate, gate_steps[0]), (deploy, steps[rechecks[0]])):
            self.assertEqual(job["permissions"], {"contents": "read", "actions": "read"})
            self.assertEqual(step["env"], {"GH_TOKEN": "${{ github.token }}"})


if __name__ == "__main__":
    unittest.main()
