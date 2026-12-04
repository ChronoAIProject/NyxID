#!/usr/bin/env python3
"""Admit staging only after the same commit's current push/dev CI succeeds."""

from __future__ import annotations

import argparse
import json
import math
import os
import re
import subprocess
import sys
import time
import uuid
from dataclasses import dataclass
from urllib.parse import urlsplit


WORKFLOW_PATH = ".github/workflows/ci.yml"
PENDING_STATUSES = {"queued", "in_progress", "requested", "waiting", "pending"}


class GateError(Exception):
    """Safe, locally generated diagnostic; never includes upstream bodies."""


class ApiError(GateError):
    """A bounded request failed and may be retried."""


@dataclass(frozen=True)
class CiSuccess:
    run_id: int
    attempt: int
    sha: str


class GitHubApi:
    def __init__(self, hostname):
        if not isinstance(hostname, str) or not re.fullmatch(r"[A-Za-z0-9.-]+", hostname):
            raise GateError("Invalid GitHub API hostname")
        self.hostname = hostname

    def __call__(self, path, *, timeout, paginate=False):
        command = ["gh", "api", "--hostname", self.hostname,
                   "-H", "Accept: application/vnd.github+json",
                   "-H", "X-GitHub-Api-Version: 2022-11-28"]
        if paginate:
            command.extend(["--paginate", "--slurp"])
        command.append(path)
        try:
            result = subprocess.run(command, capture_output=True, text=True, timeout=timeout)
        except (OSError, subprocess.SubprocessError):
            raise ApiError("GitHub API request failed") from None
        if result.returncode:
            raise ApiError("GitHub API request failed")
        try:
            return json.loads(result.stdout)
        except (ValueError, TypeError):
            raise GateError("Invalid GitHub API JSON response") from None


def _positive_int(value):
    return type(value) is int and value > 0


def _matches(run, repository, sha, workflow_id):
    return (
        isinstance(run, dict)
        and run.get("head_sha") == sha
        and run.get("head_branch") == "dev"
        and run.get("event") == "push"
        and run.get("workflow_id") == workflow_id
        and run.get("path") == WORKFLOW_PATH
        and isinstance(run.get("repository"), dict)
        and run["repository"].get("full_name") == repository
        and isinstance(run.get("head_repository"), dict)
        and run["head_repository"].get("full_name") == repository
    )


def _validate_run_numbers(run):
    if not all(_positive_int(run.get(key)) for key in ("id", "run_number", "run_attempt")):
        raise GateError("Invalid CI run identity in GitHub response")


def _latest_run(read, repository, sha, workflow_id):
    pages = read(
        f"repos/{repository}/actions/workflows/ci.yml/runs"
        f"?event=push&branch=dev&head_sha={sha}&per_page=100",
        paginate=True,
    )
    if not isinstance(pages, list) or not pages:
        raise GateError("Invalid CI run listing in GitHub response")
    candidates = []
    for page in pages:
        if not isinstance(page, dict) or not isinstance(page.get("workflow_runs"), list):
            raise GateError("Invalid CI run listing in GitHub response")
        for run in page["workflow_runs"]:
            if not isinstance(run, dict):
                raise GateError("Invalid CI run listing in GitHub response")
            if _matches(run, repository, sha, workflow_id):
                _validate_run_numbers(run)
                candidates.append(run)
    return max(candidates, key=lambda run: (run["run_number"], run["id"]), default=None)


def _current_run(read, repository, sha, workflow_id, listed):
    current = read(f"repos/{repository}/actions/runs/{listed['id']}")
    if (not _matches(current, repository, sha, workflow_id)
            or current.get("id") != listed["id"]
            or current.get("run_number") != listed["run_number"]):
        raise GateError("CI run identity changed in GitHub response")
    _validate_run_numbers(current)
    return current


def _succeeded(run, minimum_attempt):
    # A list may already expose a rerun while the detail endpoint is stale.
    if run["run_attempt"] < minimum_attempt:
        return False
    if run.get("status") == "completed":
        if run.get("conclusion") != "success":
            raise GateError(f"CI run {run['id']} attempt {run['run_attempt']} did not succeed")
        return True
    if run.get("status") not in PENDING_STATUSES:
        raise GateError("Unknown CI run status in GitHub response")
    return False


def _inspect_ci(read, repository, sha):
    workflow = read(f"repos/{repository}/actions/workflows/ci.yml")
    if (not isinstance(workflow, dict) or not _positive_int(workflow.get("id"))
            or workflow.get("path") != WORKFLOW_PATH or workflow.get("state") != "active"):
        raise GateError("The required CI workflow is missing, disabled or invalid")
    workflow_id = workflow["id"]
    latest = _latest_run(read, repository, sha, workflow_id)
    if latest is None:
        return None
    current = _current_run(read, repository, sha, workflow_id, latest)
    if not _succeeded(current, latest["run_attempt"]):
        return None

    # Re-read both the latest run and its authoritative current attempt. Never
    # search only successful runs: that can hide a newer failed run or rerun.
    latest = _latest_run(read, repository, sha, workflow_id)
    if (latest is None or latest["id"] != current["id"]
            or latest["run_number"] != current["run_number"]
            or latest["run_attempt"] > current["run_attempt"]):
        return None
    confirmed = _current_run(read, repository, sha, workflow_id, latest)
    if (not _succeeded(confirmed, current["run_attempt"])
            or confirmed["run_attempt"] != current["run_attempt"]):
        return None
    return CiSuccess(confirmed["id"], confirmed["run_attempt"], sha)


def wait_for_ci(repository, sha, ref, api, *, timeout_seconds=5400, check_once=False,
                clock=time.monotonic, sleep=time.sleep, log=print):
    if (not isinstance(repository, str)
            or not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9-]*/[A-Za-z0-9][A-Za-z0-9_.-]*", repository)):
        raise GateError("Invalid GITHUB_REPOSITORY")
    if not isinstance(sha, str) or not re.fullmatch(r"[0-9a-f]{40}", sha):
        raise GateError("Invalid GITHUB_SHA")
    if ref != "refs/heads/dev":
        raise GateError("Staging CI gate requires refs/heads/dev")
    if (type(timeout_seconds) not in (int, float) or not math.isfinite(timeout_seconds)
            or not 1 <= timeout_seconds <= 7200):
        raise GateError("CI gate timeout must be between 1 and 7200 seconds")
    deadline = clock() + timeout_seconds

    def read(path, *, paginate=False):
        remaining = deadline - clock()
        if remaining <= 0:
            raise GateError("CI gate timed out")
        value = api(path, timeout=min(30, remaining), paginate=paginate)
        if clock() >= deadline:
            raise GateError("CI gate timed out")
        return value

    delay = 10
    api_failures = 0
    while clock() < deadline:
        try:
            success = _inspect_ci(read, repository, sha)
            api_failures = 0
            if success is not None:
                return success
            log("Waiting for the current push/dev CI run and attempt to succeed")
        except ApiError:
            api_failures += 1
            if check_once or api_failures >= 5:
                raise GateError("GitHub API unavailable; staging CI gate remains closed") from None
            log("GitHub API unavailable; retrying the CI check")
        if check_once:
            raise GateError("Current push/dev CI is not successful; staging CI gate remains closed")
        remaining = deadline - clock()
        if remaining > 0:
            sleep(min(delay, remaining))
        delay = min(delay * 1.5, 60)
    raise GateError("CI gate timed out")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--timeout-seconds", type=int, default=5400)
    parser.add_argument("--check-once", action="store_true",
                        help="Fail closed without polling, for the final deployment-slot recheck")
    args = parser.parse_args(argv)
    trace_id = uuid.uuid4().hex
    try:
        server = urlsplit(os.environ.get("GITHUB_SERVER_URL", ""))
        if (server.scheme != "https" or not server.hostname or server.username
                or server.password or server.port or server.path not in ("", "/")
                or server.query or server.fragment):
            raise GateError("Invalid GITHUB_SERVER_URL")
        success = wait_for_ci(
            os.environ.get("GITHUB_REPOSITORY", ""), os.environ.get("GITHUB_SHA", ""),
            os.environ.get("GITHUB_REF", ""), GitHubApi(server.hostname),
            timeout_seconds=args.timeout_seconds, check_once=args.check_once,
        )
        print(f"CI gate passed: run={success.run_id} attempt={success.attempt} "
              f"sha={success.sha} trace_id={trace_id}")
        return 0
    except (GateError, ValueError) as error:
        message = str(error) if isinstance(error, GateError) else "Invalid GitHub server configuration"
        print(f"CI gate rejected: {message}; trace_id={trace_id}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
