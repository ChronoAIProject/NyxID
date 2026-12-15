"""Best-effort group notices for the image publish workflows."""

import argparse
import json
import os
from pathlib import Path
import tomllib
from urllib.parse import urlsplit

from deploy_images import TARGETS
from post_deploy_check import failure_message, run_url, send_notice


def candidate_version():
    # The sparse checkout includes the workspace lockfile, but not backend/.
    try:
        with open("Cargo.lock", "rb") as lock:
            packages = tomllib.load(lock)["package"]
        return next(f" v{p['version']}" for p in packages if p["name"] == "nyxid" and "source" not in p)
    except (OSError, ValueError, KeyError, StopIteration):
        return ""


def destination(url):
    parts = urlsplit(url)
    return parts.hostname.rstrip("."), parts.port or 443, parts.path


def message(name, webhook, previous=None):
    sha = os.environ["GITHUB_SHA"][:12]
    prefix = f"NyxID {name} {sha}"
    if previous:
        if name == "production":
            return f"{prefix}{candidate_version()} rollout started. Previous {previous}. {run_url()}"
        return None

    if os.getenv("ROLLOUT_RESULT") == "failure":
        stage = os.getenv("ROLLOUT_STAGE") or "rollout"
        return f"{prefix} rollout failed at {stage}. Rollback none. {run_url()}"

    started = os.getenv("DEPLOY_STARTED")
    if not started:  # No forward PATCH, including superseded or already-current runs.
        return None
    path = Path(os.environ["RUNNER_TEMP"]) / "nyxbot-deploy.json"
    record = json.loads(path.read_text()) if path.exists() else {}
    outcome = record.get("outcome")
    if outcome == "superseded":
        return None
    if outcome == "failed":
        # Even a failed delivery may have reached the group.
        if record.get("notification") in ("sent", "failed") and (
            destination(webhook) == destination(os.environ["NYXID_CHECK_ALERT_URL"])
        ):
            return None
        return failure_message(record)
    if os.getenv("CHECK_RESULT") == "failure":
        return f"{prefix} check failed at post-deploy. Rollback {record.get('rollback', 'unknown')}. {run_url()}"
    if name == "production" and outcome in ("passed", "skipped"):
        # Stop at check completion, excluding the archive and acceptance steps.
        seconds = max(0, round(path.stat().st_mtime - float(started)))
        return f"{prefix} deployed in {seconds}s. Check {outcome}. {run_url()}"
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", choices=TARGETS)
    parser.add_argument("--start", metavar="PREVIOUS_COMMIT")
    args = parser.parse_args()
    webhook = os.getenv("NYXID_DEPLOY_LARK_URL")
    if not webhook:
        return
    try:
        text = message(args.target, webhook, args.start)
        if text:
            send_notice(webhook, text)
    except Exception:
        print("::warning::Could not prepare deployment notice.")


if __name__ == "__main__":
    main()
