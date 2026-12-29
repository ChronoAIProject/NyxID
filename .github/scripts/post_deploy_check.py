"""Run SM-01 smoke checks, one NyxBot turn and channel delivery inside the deploy slot."""

import argparse
from datetime import datetime, timezone
import http.client
import json
import os
from pathlib import Path
import re
import subprocess
import time
from urllib.parse import urlsplit
import uuid

from ci_gate_reuse import GitHubApi
from deploy_acceptance import (
    CHECKS_REPORT_NAME,
    deployment_operation_id,
    detect_superseding_commit,
    environment_checks,
    evaluate_acceptance,
    git_is_ancestor,
    load_manifest,
    read_live_identity,
    receipt_fingerprint,
    render_summary,
    run_sm01_checks,
    sm01_get,
    time_limit,
)
from deploy_images import DIGEST, DeployError, RestoreError, Rollout, TARGETS, https_url, load_target, mask, resolve_commit
from production_images import verify_image


INVOCATIONS = "/api/v1/assistant/nyxagent/invocations"
CHECK_SECONDS = 90
MAX_RESPONSE = 256 * 1024
MAX_PRIOR_ATTEMPTS = 5


class CheckError(Exception):
    pass


class CheckHttpError(CheckError):
    def __init__(self, status):
        super().__init__()
        self.status = status


def http_request(method, url, body=None, token=None, *, json_response=True):
    _, value = _http_exchange(method, url, body=body, token=token, json_response=json_response)
    return value


def _http_exchange(method, url, body=None, token=None, *, json_response=True):
    parsed = urlsplit(url)
    connection = http.client.HTTPSConnection(parsed.netloc, timeout=10)
    headers = {"Cache-Control": "no-store"}
    if token:
        headers["Authorization"] = "Bearer " + token
    if body is not None:
        headers["Content-Type"] = "application/json"
    try:
        connection.request(method, parsed.path, json.dumps(body) if body is not None else None, headers)
        response = connection.getresponse()
        if not 200 <= response.status < 300:
            raise CheckHttpError(response.status)
        if json_response:
            raw = response.read(MAX_RESPONSE + 1)
            if len(raw) > MAX_RESPONSE:
                raise CheckError
            value = json.loads(raw)
            if not isinstance(value, dict):
                raise CheckError
            return response.status, value
        return response.status, None
    finally:
        connection.close()


def account_settings(raw):
    fields = json.loads(raw)
    required = ("email", "password", "owner_id", "conversation_id", "channel_id")
    if not isinstance(fields, dict):
        raise ValueError
    if any(not fields.get(k) for k in required):
        return None
    if not all(isinstance(fields[k], str) for k in required):
        raise ValueError
    for name in ("owner_id", "channel_id"):
        if str(uuid.UUID(fields[name])) != fields[name]:
            raise ValueError
    if not re.fullmatch(r"nyxa-[a-f0-9]{32}", fields["conversation_id"]):
        raise ValueError
    return fields


def verify_reply(row, root_turn, conversation):
    if row.get("status") == "completed" and row.get("turn_count") == 1 and not row.get("error_code"):
        for reply in row.get("replies", []):
            if (isinstance(reply, dict) and reply.get("conversation_id") == conversation
                    and reply.get("turn_id") == root_turn and reply.get("status") == "completed"
                    and not reply.get("error_code") and isinstance(reply.get("text"), str) and reply["text"].strip()):
                return
    raise CheckError


def _parse_run_attempt():
    try:
        attempt = int(os.getenv("GITHUB_RUN_ATTEMPT", "1"))
        return attempt if attempt >= 1 else 1
    except ValueError:
        return 1


def _operation_key(record, *, attempt=None):
    env = record.get("environment")
    sha = record.get("commit")
    run_id = os.getenv("GITHUB_RUN_ID", "")
    if env and run_id and isinstance(sha, str) and re.fullmatch(r"[0-9a-f]{40}", sha):
        return deployment_operation_id(env, run_id, sha, attempt=attempt)
    return str(uuid.uuid4())


def _is_valid_invocation_header(row, key, conversation_id):
    root_turn = row.get("turn_id")
    return (
        isinstance(root_turn, str)
        and bool(root_turn)
        and row.get("invocation_id") == key
        and row.get("conversation_id") == conversation_id
    )


def _find_prior_invocation(origin, account, record, run_attempt, request, token):
    """On reruns, recover any prior completed or active invocation before admitting a new one."""
    if run_attempt <= 1:
        return None, None, None
    first_unadmitted = None
    upper = min(run_attempt - 1, MAX_PRIOR_ATTEMPTS)
    for prior in range(1, upper + 1):
        candidate_key = _operation_key(record, attempt=prior)
        try:
            row = request("GET", origin + INVOCATIONS + "/" + candidate_key, token=token)
        except CheckHttpError as error:
            if error.status == 404:
                if first_unadmitted is None:
                    first_unadmitted = candidate_key
                continue
            raise
        if not isinstance(row, dict) or not _is_valid_invocation_header(row, candidate_key, account["conversation_id"]):
            raise CheckError
        if row.get("terminal") is True:
            try:
                verify_reply(row, row["turn_id"], account["conversation_id"])
            except CheckError:
                if row.get("status") in ("failed", "cancelled"):
                    continue
                raise
            return candidate_key, row, True
        if row.get("status") in ("running", "waiting") and row.get("turn_count") == 1:
            return candidate_key, row, False
        raise CheckError
    return first_unadmitted, None, None


def probe(origin, account, record, *, request=http_request, sleep=time.sleep):
    run_attempt = _parse_run_attempt()
    channel_key = _operation_key(record)
    invocation_key = channel_key
    receipt_url = origin + INVOCATIONS + "/" + invocation_key
    token = None
    may_be_running = False
    invocation_replayed = False
    try:
        with time_limit(CHECK_SECONDS):
            record["stage"] = "authenticate"
            login = request("POST", origin + "/api/v1/auth/login", {
                "client": "cli", "email": account["email"], "password": account["password"],
            })
            token = login.get("access_token")
            if login.get("user_id") != account["owner_id"] or not isinstance(token, str) or not token:
                raise CheckError

            record["stage"] = "admit"
            recovered_key, recovered_row, completed = _find_prior_invocation(
                origin, account, record, run_attempt, request, token,
            )
            if recovered_row is not None:
                invocation_key = recovered_key
                receipt_url = origin + INVOCATIONS + "/" + invocation_key
                invocation_replayed = True
                row = recovered_row
                if not completed:
                    may_be_running = True
            else:
                if run_attempt > 1:
                    invocation_key = recovered_key or _operation_key(record, attempt=run_attempt)
                    receipt_url = origin + INVOCATIONS + "/" + invocation_key
                may_be_running = True
                payload = {
                    "idempotency_key": invocation_key,
                    "conversation_id": account["conversation_id"],
                    "text": "Reply with one short greeting. Use no tools.",
                }
                if request is http_request:
                    admit_status, row = _http_exchange("POST", origin + INVOCATIONS, payload, token)
                    invocation_replayed = admit_status == 200
                else:
                    row = request("POST", origin + INVOCATIONS, payload, token)

            record["stage"] = "model_reply"
            root_turn = row.get("turn_id")
            while True:
                if (not isinstance(root_turn, str) or not root_turn or row.get("turn_id") != root_turn
                        or row.get("invocation_id") != invocation_key
                        or row.get("conversation_id") != account["conversation_id"]):
                    raise CheckError
                if row.get("terminal") is True:
                    may_be_running = False
                    break
                if row.get("status") not in ("running", "waiting") or row.get("turn_count") != 1:
                    raise CheckError
                delay = row.get("retry_after_ms")
                if type(delay) is not int or not 0 <= delay <= CHECK_SECONDS * 1000:
                    raise CheckError
                sleep(max(1, delay / 1000))
                row = request("GET", receipt_url, token=token)
            verify_reply(row, root_turn, account["conversation_id"])

            record["stage"] = "channel"
            try:
                sent = request("POST", origin + "/api/v1/channel-relay/send", {
                    "conversation_id": account["channel_id"],
                    "idempotency_key": channel_key,
                    "message": {"text": "NyxID deployment check."},
                }, token)
            except CheckHttpError as error:
                if error.status == 409:
                    record["reason"] = "channel_delivery_uncertain"
                raise
            if not all(isinstance(sent.get(k), str) and sent[k].strip() for k in ("message_id", "platform_message_id")):
                raise CheckError
            delivered_as = sent.get("delivered_as")
            channel_replayed = bool(invocation_replayed and not delivered_as)
            return {
                "stage": "complete",
                "operation_id": channel_key,
                "receipt_sha256": receipt_fingerprint(sent["platform_message_id"]),
                "invocation_replayed": invocation_replayed,
                "replayed": bool(invocation_replayed or channel_replayed),
            }
    finally:
        if may_be_running:
            try:
                with time_limit(5):
                    request("POST", receipt_url + "/cancel", token=token)
                record["cancel"] = "requested"
            except (CheckError, OSError, http.client.HTTPException, ValueError, RecursionError):
                record["cancel"] = "unconfirmed"
        if isinstance(token, str) and token:
            try:
                with time_limit(5):
                    request("POST", origin + "/api/v1/auth/logout", token=token)
            except (CheckError, OSError, http.client.HTTPException, ValueError, RecursionError):
                record["logout"] = "unconfirmed"


def github_read(endpoint):
    response = subprocess.run(["gh", "api", "repos/{owner}/{repo}/" + endpoint],
                              capture_output=True, timeout=10, check=True)
    return json.loads(response.stdout)


def github_pages(endpoint):
    return GitHubApi(os.environ["GITHUB_REPOSITORY"])("repos/{repo}/" + endpoint)


def successful_production_deploy(run, read):
    attempt = run["run_attempt"]
    # GitHub answers a full page of 100 with 502 once parts of the run were repeated.
    response = read(f"actions/runs/{run['id']}/attempts/{attempt}/jobs?per_page=30")
    if response["total_count"] != len(response["jobs"]):
        return False
    jobs = [job for job in response["jobs"] if job["name"] == "deploy-production"]
    if len(jobs) != 1:
        return False
    job = jobs[0]
    return (job["run_id"] == run["id"] and job["run_attempt"] == attempt
            and job["head_sha"] == run["head_sha"] and job["status"] == "completed"
            and job["conclusion"] == "success")


def prior_images(target, sha, read=None):
    workflow = "publish-dev-images.yml" if target.name == "staging" else "publish-images.yml"
    production = target.name == "production"
    endpoint = f"actions/workflows/{workflow}/runs?branch={target.branch}&head_sha={sha}&per_page=1"
    runs = (read or github_read)(endpoint)
    if len(runs["workflow_runs"]) != 1:
        return None
    run = runs["workflow_runs"][0]
    if (run["head_sha"] != sha or run["head_branch"] != target.branch
            or (not production and run["conclusion"] != "success")
            or run["event"] not in ("push", "workflow_dispatch")):
        return None
    if production and (run["path"] != f".github/workflows/{workflow}"
                       or type(run["run_attempt"]) is not int or run["run_attempt"] < 1
                       or type(run["id"]) is not int or run["id"] < 1):
        return None
    prefix = f"nyxbot-{target.name}-passed-{run['run_attempt']}-"
    read = read or (github_pages if production else github_read)
    artifacts = read(f"actions/runs/{run['id']}/artifacts?per_page=100")
    if production:
        if artifacts["total_count"] != len(artifacts["artifacts"]):
            return None
        # A successful NyxBot probe can coexist with a blocked smoke check.
        acceptance = [item for item in artifacts["artifacts"]
                      if item["name"] == f"release-acceptance-production-pass-{run['run_attempt']}"
                      and item["expired"] is False]
        if len(acceptance) != 1:
            return None
    pairs = []
    for artifact in artifacts["artifacts"]:
        match = re.fullmatch(prefix + r"([a-f0-9]{64})-([a-f0-9]{64})", artifact["name"])
        if match and artifact["expired"] is False:
            pairs.append({"backend": "sha256:" + match[1], "frontend": "sha256:" + match[2]})
    if len(pairs) != 1:
        return None
    if production:
        if not successful_production_deploy(run, read):
            return None
        for role, digest in pairs[0].items():
            verify_image(role, digest, sha, run["id"], run["run_attempt"])
    return pairs[0]


def rollback(target, sha, observed, record):
    if not re.fullmatch(r"[a-f0-9]{12}", observed) or observed == sha[:12]:
        return "blocked_no_previous_pair"
    previous = resolve_commit(target.backend, observed)
    record["previous"] = previous
    if os.getenv("NYXID_ROLLBACK_PAIR") != f"{previous}..{sha}":
        return "blocked_compatibility"
    if subprocess.run(["git", "merge-base", "--is-ancestor", previous, sha], capture_output=True).returncode:
        return "blocked_history"
    digests = prior_images(target, previous)
    if not digests:
        return "blocked_no_passing_deploy"
    record["rollback"] = "failed"
    credentials = f"NYXID_{target.name.upper()}_DEPLOY_CLIENT"
    with time_limit(target.timeout + 5):
        Rollout(target).restore(sha, previous, digests, os.getenv(credentials + "_ID"), os.getenv(credentials + "_SECRET"))
    return "restored"


def run_url():
    return f"https://github.com/{os.getenv('GITHUB_REPOSITORY', '')}/actions/runs/{os.getenv('GITHUB_RUN_ID', '')}"


def failure_message(record):
    disposition = record["rollback"]
    if disposition.startswith("blocked_"):
        disposition = f"none ({disposition})"
    if record.get("rollback_stage"):
        disposition += " at " + record["rollback_stage"]
    return (f"NyxID {record['environment']} {record['commit'][:12]} check failed at {record['stage']}. "
            f"Rollback {disposition}. {run_url()}")


def send_notice(webhook, message):
    """Keep even malformed replies and transport diagnostics out of the job log."""
    try:
        https_url(webhook, "webhook")
        mask(webhook)
        host = urlsplit(webhook).hostname.rstrip(".")
        lark = host.endswith(".larksuite.com") or host == "open.feishu.cn"
        body = {"msg_type": "text", "content": {"text": message}} if lark else {"text": message}
        with time_limit(10):
            reply = http_request("POST", webhook, body, json_response=lark)
        if lark and (type(reply.get("code")) is not int or reply["code"] != 0):
            raise CheckError
        return True
    except Exception:  # A failed POST may already have delivered the message.
        print("::warning::Deployment notice delivery failed.")
        return False


def notify(record, webhook):
    record["notification"] = "sent" if send_notice(webhook, failure_message(record)) else "failed"


def _build_check_report(
    name, sha, run_id, run_attempt, operation_id, record, checks,
    *, identity_pre=None, identity_post=None, superseded=None,
):
    return {
        "schema_version": 1,
        "environment": name,
        "commit": sha,
        "run_id": str(run_id),
        "run_attempt": run_attempt,
        "operation_id": operation_id,
        "nyxbot_outcome": record["outcome"],
        "identity_pre": identity_pre,
        "identity_post": identity_post,
        "superseded": superseded or {"is_superseded": False},
        "rollback": {
            "disposition": record.get("rollback", "none"),
            "stage": record.get("rollback_stage"),
            "previous_commit": record.get("previous"),
            "notification": record.get("notification"),
        },
        "images": record.get("images") or {},
        "checks": checks,
    }


def _check_superseded(identity, target, sha):
    # An unexpected comparison error must not fail the deploy; treat the release as current.
    try:
        return detect_superseding_commit(
            identity, target, sha, resolve=resolve_commit, is_ancestor=git_is_ancestor,
        )
    except Exception:  # noqa: BLE001
        return None


def _run_sm01(entries, target, sha):
    # A defect in the smoke runner records BLOCKED evidence instead of failing the deploy step.
    try:
        return run_sm01_checks(entries, target, sha, get=sm01_get)
    except Exception:  # noqa: BLE001
        return {
            entry["id"]: (
                {"id": entry["id"], "status": "N/A", "reason": entry["na_reason"], "evidence": {}}
                if not entry["enabled"]
                else {"id": entry["id"], "status": "BLOCKED", "reason": "check_error", "evidence": {}}
            )
            for entry in entries
            if not entry["requires_account"]
        }


def run_with_report(name, *, manifest_path=None):
    sha = os.environ["GITHUB_SHA"]
    if not re.fullmatch(r"[0-9a-f]{40}", sha):
        raise ValueError("Expected full deploy SHA")
    run_id = os.getenv("GITHUB_RUN_ID", "0")
    run_attempt = _parse_run_attempt()
    operation_id = deployment_operation_id(name, run_id, sha)
    manifest = load_manifest() if manifest_path is None else load_manifest(manifest_path)
    entries = environment_checks(manifest, name)

    record = {
        "timestamp": datetime.now(timezone.utc).isoformat(),
        "environment": name,
        "commit": sha,
        "outcome": "skipped",
        "stage": "configuration",
        "rollback": "none",
    }

    raw_target = os.getenv("NYXID_DEPLOY_TARGET")
    target = None
    target_error = None
    if raw_target:
        try:
            target = load_target(name, raw_target)
        except DeployError:
            target_error = "invalid_deploy_target"
    else:
        target_error = "missing_deploy_target"

    identity_pre = None
    if target is not None:
        identity_pre = read_live_identity(target, get=sm01_get)
        pre_superseded = _check_superseded(identity_pre, target, sha)
        if pre_superseded:
            record.update(outcome="superseded", stage="pre_check", rollback="none")
            superseded = {
                "is_superseded": True,
                "detected_at": "pre_check",
                "observed_backend_commit": identity_pre.get("backend_commit"),
                "observed_frontend_commit": identity_pre.get("frontend_commit"),
                "superseding_commit": pre_superseded,
            }
            return record, _build_check_report(
                name, sha, run_id, run_attempt, operation_id, record, {},
                identity_pre=identity_pre, superseded=superseded,
            )

    checks = {}
    if target is not None:
        checks.update(_run_sm01(entries, target, sha))
    else:
        for entry in entries:
            if entry["requires_account"]:
                continue
            if not entry["enabled"]:
                checks[entry["id"]] = {
                    "id": entry["id"], "status": "N/A", "reason": entry["na_reason"], "evidence": {},
                }
            else:
                status = "BLOCKED" if target_error == "missing_deploy_target" else "FAIL"
                checks[entry["id"]] = {
                    "id": entry["id"], "status": status, "reason": target_error, "evidence": {},
                }

    nyxbot_entry = next((e for e in entries if e["runner"] == "nyxbot_turn_and_channel"), None)
    raw, webhook = os.getenv("NYXID_CHECK_ACCOUNT"), os.getenv("NYXID_CHECK_ALERT_URL")
    valid_webhook = None
    if webhook:
        try:
            https_url(webhook, "NYXID_CHECK_ALERT_URL")
            valid_webhook = webhook
        except DeployError:
            valid_webhook = None

    nyxbot_probe_failed = False
    nyxbot_config_failed = False
    nyxbot_status = "N/A"
    if nyxbot_entry is not None:
        if not nyxbot_entry["enabled"]:
            checks[nyxbot_entry["id"]] = {
                "id": nyxbot_entry["id"], "status": "N/A", "reason": nyxbot_entry["na_reason"], "evidence": {},
            }
        elif not raw or not webhook:
            print("::warning::NyxBot deployment check skipped. Configure both NYXID_CHECK_ACCOUNT "
                  "and NYXID_CHECK_ALERT_URL in this deployment environment; NyxBot is unverified.")
            nyxbot_status = "BLOCKED"
            checks[nyxbot_entry["id"]] = {
                "id": nyxbot_entry["id"], "status": "BLOCKED", "reason": "missing_config", "evidence": {},
            }
        elif valid_webhook is None:
            print("::error::Invalid NyxBot alert URL.")
            record["notification"] = "unavailable"
            nyxbot_config_failed = True
            nyxbot_status = "FAIL"
            checks[nyxbot_entry["id"]] = {
                "id": nyxbot_entry["id"], "status": "FAIL", "reason": "invalid_alert_url", "evidence": {},
            }
        else:
            account = None
            try:
                account = account_settings(raw)
            except (ValueError, RecursionError):
                print("::error::Invalid NyxBot check account configuration.")
                nyxbot_config_failed = True
                nyxbot_status = "FAIL"
                checks[nyxbot_entry["id"]] = {
                    "id": nyxbot_entry["id"], "status": "FAIL", "reason": "invalid_account_config", "evidence": {},
                }
            if not nyxbot_config_failed:
                if account is None:
                    print("::notice::NyxBot deployment check skipped. Test account settings are incomplete.")
                    nyxbot_status = "BLOCKED"
                    checks[nyxbot_entry["id"]] = {
                        "id": nyxbot_entry["id"], "status": "BLOCKED", "reason": "incomplete_account", "evidence": {},
                    }
                elif target is None:
                    nyxbot_status = "BLOCKED" if target_error == "missing_deploy_target" else "FAIL"
                    checks[nyxbot_entry["id"]] = {
                        "id": nyxbot_entry["id"], "status": nyxbot_status, "reason": target_error, "evidence": {},
                    }
                else:
                    origin = "https://" + urlsplit(target.backend.version_url).netloc
                    try:
                        evidence = probe(origin, account, record)
                    except (CheckError, OSError, http.client.HTTPException, ValueError, TypeError, RecursionError) as error:
                        nyxbot_probe_failed = True
                        nyxbot_status = "FAIL"
                        if isinstance(error, TimeoutError):
                            record["reason"] = "timeout"
                        reason = record.get("reason") or f"failed_at_{record['stage']}"
                        checks[nyxbot_entry["id"]] = {
                            "id": nyxbot_entry["id"],
                            "status": "FAIL",
                            "reason": reason,
                            "evidence": {"stage": record["stage"], "operation_id": operation_id},
                        }
                    else:
                        nyxbot_status = "PASS"
                        ev = evidence if isinstance(evidence, dict) else {"stage": "complete", "operation_id": operation_id}
                        checks[nyxbot_entry["id"]] = {
                            "id": nyxbot_entry["id"], "status": "PASS", "reason": None, "evidence": ev,
                        }

    identity_post = None
    if target is not None:
        identity_post = read_live_identity(target, get=sm01_get)
        post_superseded = _check_superseded(identity_post, target, sha)
        if post_superseded:
            record.update(outcome="superseded", stage="post_check", rollback="none")
            superseded = {
                "is_superseded": True,
                "detected_at": "post_check",
                "observed_backend_commit": identity_post.get("backend_commit"),
                "observed_frontend_commit": identity_post.get("frontend_commit"),
                "superseding_commit": post_superseded,
            }
            return record, _build_check_report(
                name, sha, run_id, run_attempt, operation_id, record, checks,
                identity_pre=identity_pre, identity_post=identity_post, superseded=superseded,
            )

    sm01_failures = [
        entry["id"] for entry in entries
        if not entry["requires_account"] and checks.get(entry["id"], {}).get("status") == "FAIL"
    ]
    if nyxbot_probe_failed:
        record["outcome"] = "failed"
        print(f"::error::NyxBot deployment check failed at {record['stage']}.", flush=True)
        record["rollback"] = "blocked_evidence_unavailable"
        try:
            record["rollback"] = rollback(target, sha, os.getenv("PREVIOUS_COMMIT", ""), record)
        except RestoreError as error:
            record["rollback_stage"] = str(error)
        except (DeployError, OSError, subprocess.SubprocessError, http.client.HTTPException,
                KeyError, ValueError, TypeError, RecursionError):
            pass  # Keep the evidence/restore phase. Provider diagnostics can contain private data.
        notify(record, valid_webhook)
    elif nyxbot_config_failed:
        record["outcome"] = "failed"
        record["stage"] = "configuration"
        if valid_webhook:
            notify(record, valid_webhook)
    elif sm01_failures:
        # PQ2 Option A: SM-01 failure fails the step and withholds the rollback baseline without rolling back.
        record["outcome"] = "failed"
        record["stage"] = sm01_failures[0]
        record["rollback"] = "none"
        print(f"::error::SM-01 deployment smoke check failed at {record['stage']}.", flush=True)
        if valid_webhook:
            notify(record, valid_webhook)
    elif nyxbot_status == "PASS":
        record.update(outcome="passed", stage="complete", rollback="none")
    else:
        record.update(outcome="skipped", stage="configuration", rollback="none")

    return record, _build_check_report(
        name, sha, run_id, run_attempt, operation_id, record, checks,
        identity_pre=identity_pre, identity_post=identity_post,
    )


def run(name):
    record, _ = run_with_report(name)
    return record


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", choices=TARGETS)
    name = parser.parse_args().target
    record, report = run_with_report(name)
    suffix = ""
    if record["outcome"] == "passed":
        images = {role: os.getenv(role.upper() + "_DEPLOY_DIGEST", "") for role in ("backend", "frontend")}
        if all(re.fullmatch(DIGEST, value) for value in images.values()):
            record["images"] = images
            report["images"] = images
            suffix = "-" + "-".join(value.removeprefix("sha256:") for value in images.values())
    serialized = json.dumps(record, sort_keys=True)
    print(serialized)
    runner_temp = Path(os.environ["RUNNER_TEMP"])
    (runner_temp / "nyxbot-deploy.json").write_text(serialized + "\n")
    (runner_temp / CHECKS_REPORT_NAME).write_text(json.dumps(report, sort_keys=True) + "\n")
    if os.getenv("NYXID_DEFER_ACCEPTANCE_SUMMARY") != "true" and os.getenv("GITHUB_STEP_SUMMARY"):
        acceptance = evaluate_acceptance(
            name,
            record["commit"],
            report["run_id"],
            report["run_attempt"],
            manifest=load_manifest(),
            report=report,
            secrets_configured=bool(os.getenv("NYXID_CHECK_ACCOUNT") and os.getenv("NYXID_CHECK_ALERT_URL")),
        )
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary:
            summary.write(render_summary(acceptance))
    with open(os.environ["GITHUB_OUTPUT"], "a") as output:
        print("outcome=" + record["outcome"], "image_suffix=" + suffix, sep="\n", file=output)
    return int(record["outcome"] == "failed")


if __name__ == "__main__":
    raise SystemExit(main())
