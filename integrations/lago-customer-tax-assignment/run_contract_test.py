#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Run only through the parent's resource/E2E admission; no internal build gate.

Fresh private dependencies, no host ports; on any failure preserve all resources.
Never retries a failed command. Passing cleanup verifies exact IDs and labels.
"""
import argparse
import datetime
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time
import uuid

ROOT = Path(__file__).resolve().parent
p = argparse.ArgumentParser()
p.add_argument("--expected-sha", required=True)
p.add_argument("--output", required=True, type=Path)
p.add_argument("--docker", default=str(Path.home() / ".docker/bin/docker") if (Path.home() / ".docker/bin/docker").is_file() else "docker")
args = p.parse_args()
if not re.fullmatch(r"[0-9a-f]{40}", args.expected_sha):
    p.error("expected-sha must be a full lowercase commit SHA")
args.output = args.output.resolve()
os.umask(0o077)
args.output.mkdir(mode=0o700, parents=True, exist_ok=False)
run_id = uuid.uuid4().hex[:12]
prefix = "nyxid-3236-tax-" + run_id
labels = {"nyxid.issue": "3236", "nyxid.role": "customer-tax-contract", "nyxid.run": run_id}
resources = {}
manifest = {"run_id": run_id, "source_sha": args.expected_sha, "cwd": str(ROOT), "complete": False,
            "success": False, "resources": resources, "commands": [], "labels": labels}

def utc():
    return datetime.datetime.now(datetime.timezone.utc).isoformat()

def save():
    (args.output / "result.json").write_text(json.dumps(manifest, indent=2) + "\n")

def guard():
    sha = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    dirty = subprocess.check_output(["git", "status", "--porcelain"], cwd=ROOT, text=True)
    if sha != args.expected_sha or dirty:
        raise RuntimeError("exact source pin/clean-tree guard failed")

def run(label, command, timeout=300, sensitive=False, safe_output=None):
    entry = {"label": label, "started_utc": utc(), "argv": ["REDACTED_LOCAL_FIXTURE_ENV"] if sensitive else command}
    manifest["commands"].append(entry)
    save()
    try:
        result = subprocess.run(command, cwd=ROOT, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=timeout)
    except subprocess.TimeoutExpired as error:
        (args.output / (label + ".log")).write_bytes(b"Partial inspect output omitted" if safe_output else (error.output or b""))
        entry.update(ended_utc=utc(), timeout=True)
        save()
        raise RuntimeError("bounded command timed out: " + label) from None
    output = safe_output(result.stdout) if safe_output else result.stdout
    (args.output / (label + ".log")).write_bytes(output)
    entry.update(ended_utc=utc(), exit_code=result.returncode, log_sha256=hashlib.sha256(output).hexdigest())
    save()
    if result.returncode:
        raise RuntimeError("command failed: " + label)
    return output.decode()

def docker(label, *command, **kwargs):
    return run(label, [args.docker, *command], **kwargs)

def label_args():
    return [item for key, value in labels.items() for item in ("--label", key + "=" + value)]

def inspect_owned(name, resource_id):
    def redact(raw):
        values = json.loads(raw)
        safe = [{key: row.get(key) for key in ("Id", "Name", "Image", "State")} |
                {"Config": {"Image": row["Config"].get("Image"), "Labels": row["Config"].get("Labels", {})}}
                for row in values]
        return (json.dumps(safe, indent=2) + "\n").encode()
    inspected = json.loads(docker("inspect-" + name, "inspect", resource_id, timeout=30, safe_output=redact))[0]
    if inspected["Id"] != resource_id or any(inspected["Config"]["Labels"].get(k) != v for k, v in labels.items()):
        raise RuntimeError("resource ownership changed: " + name)
    return inspected

manifest["started_utc"] = utc()
save()
try:
    guard()
    manifest["files"] = {str(f.relative_to(ROOT)): hashlib.sha256(f.read_bytes()).hexdigest()
                         for f in ROOT.rglob("*") if f.is_file()}
    image = prefix + ":local"
    docker("build", "build", *label_args(), "-f", "Dockerfile.test", "-t", image, ".", timeout=1200)
    manifest["image"] = image
    manifest["image_id"] = docker("image-id", "image", "inspect", "--format", "{{.Id}}", image).strip()
    manifest["network"] = {"name": prefix, "id": docker("network-create", "network", "create", *label_args(), prefix).strip()}
    save()
    secret = uuid.uuid4().hex + uuid.uuid4().hex
    rsa = subprocess.check_output(["openssl", "genrsa", "2048"], cwd=ROOT, stderr=subprocess.DEVNULL, timeout=15).decode()
    import base64
    rsa = base64.b64encode(rsa.encode()).decode()
    # Local-only synthetic secrets are not put in commands/manifests/logs.
    env = {"DATABASE_URL": "postgresql://fixture:" + secret + "@" + prefix + "-db:5432/fixture",
           "REDIS_URL": "redis://" + prefix + "-redis:6379", "LAGO_REDIS_CACHE_URL": "redis://" + prefix + "-redis:6379",
           "RAILS_ENV": "production", "RAILS_MAX_THREADS": "8", "LAGO_DISABLE_SEGMENT": "true",
           "LAGO_DISABLE_SCHEMA_DUMP": "true", "LAGO_RSA_PRIVATE_KEY": rsa, "SECRET_KEY_BASE": uuid.uuid4().hex * 4,
           "LAGO_ENCRYPTION_PRIMARY_KEY": uuid.uuid4().hex * 2,
           "LAGO_ENCRYPTION_DETERMINISTIC_KEY": uuid.uuid4().hex * 2,
           "LAGO_ENCRYPTION_KEY_DERIVATION_SALT": uuid.uuid4().hex * 2}
    env_args = [item for key, value in env.items() for item in ("-e", key + "=" + value)]
    for role, options, image_name in [
        ("db", ["--memory=1g", "--cpus=1", "-e", "POSTGRES_USER=fixture", "-e", "POSTGRES_DB=fixture", "-e", "POSTGRES_PASSWORD=" + secret], "getlago/postgres-partman:15.0-alpine"),
        ("redis", ["--memory=128m", "--cpus=0.25"], "redis:7-alpine")]:
        name = prefix + "-" + role
        container_id = docker("create-" + role, "run", "-d", "--name", name, "--network", prefix,
                              *label_args(), *options, image_name, sensitive=True).strip()
        resources[role] = {"name": name, "id": container_id}
        save()
    # pg_isready is bounded and is readiness polling, never a test retry.
    ready = False
    for index in range(60):
        probe = subprocess.run([args.docker, "exec", resources["db"]["id"], "pg_isready", "-h", "127.0.0.1", "-p", "5432", "-U", "fixture", "-d", "fixture"],
                               cwd=ROOT, capture_output=True, timeout=10)
        with (args.output / "postgres-ready.log").open("ab") as log:
            log.write(probe.stdout + probe.stderr)
        if probe.returncode == 0:
            ready = True
            break
        time.sleep(1)
    if not ready:
        raise RuntimeError("PostgreSQL did not become ready")
    for role, command in [("migrate", ["bundle", "exec", "rails", "db:migrate"]),
                          ("contract", ["bundle", "exec", "rails", "runner", "/app/nyxid_customer_tax_contract_test.rb"])]:
        guard()
        name = prefix + "-" + role
        container_id = docker("create-" + role, "create", "--name", name, "--network", prefix,
                              "--memory=2g", "--cpus=2", *label_args(), *env_args, image, *command, sensitive=True).strip()
        resources[role] = {"name": name, "id": container_id}
        save()
        output = docker(role, "start", "-a", container_id, timeout=600)
        state = inspect_owned(role, container_id)["State"]
        if state.get("OOMKilled") is not False or state.get("ExitCode") != 0:
            raise RuntimeError("provider process did not exit cleanly: " + role)
        if role == "contract":
            expected = re.findall(r'^check\("([^"\n]+)"\) do$', (ROOT / "contract_test.rb").read_text(), re.M)
            actual = re.findall(r"^CASE ([^\n]+) PASS$", output, re.M)
            summary = re.findall(r"^NYXID_CUSTOMER_TAX_CONTRACT_PASS cases=(\d+)$", output, re.M)
            if not expected or actual != expected or summary != [str(len(expected))]:
                raise RuntimeError("exact provider contract case proofs missing")
            manifest["cases"] = actual
    guard()
    for role, resource in resources.items():
        inspected = inspect_owned(role + "-final", resource["id"])
        if inspected["State"].get("OOMKilled") is not False:
            raise RuntimeError("OOM survivor cannot count as pass: " + role)
    # Only after ALL ownership/OOM proofs pass may cleanup begin.
    for role, resource in resources.items():
        inspected = inspect_owned(role + "-before-stop", resource["id"])
        if inspected["State"].get("Running"):
            docker("stop-" + role, "stop", "--time", "20", resource["id"], timeout=30)
        inspect_owned(role + "-before-remove", resource["id"])
        docker("remove-" + role, "rm", "-v", resource["id"], timeout=30)
        resource["removed_owned_container_and_anonymous_volumes"] = True
    network = json.loads(docker("network-proof", "network", "inspect", prefix))[0]
    if network["Id"] != manifest["network"]["id"] or any(network.get("Labels", {}).get(k) != v for k, v in labels.items()):
        raise RuntimeError("network ownership changed")
    docker("network-remove", "network", "rm", manifest["network"]["id"])
    image_id = docker("image-final-id", "image", "inspect", "--format", "{{.Id}}", image).strip()
    image_labels = json.loads(docker("image-final-labels", "image", "inspect", "--format", "{{json .Config.Labels}}", image))
    if image_id != manifest["image_id"] or any(image_labels.get(k) != v for k, v in labels.items()):
        raise RuntimeError("image ownership changed")
    docker("image-remove", "image", "rm", image)
    manifest["image_removed"] = True
    manifest.update(complete=True, success=True, ended_utc=utc())
    save()
    print("Provider contract PASS: " + str(len(manifest["cases"])) + " cases; " + str(args.output / "result.json"))
except BaseException as error:
    manifest.update(complete=False, success=False, ended_utc=utc(), failure_type=type(error).__name__,
                    failure=str(error) if isinstance(error, RuntimeError) else "See retained bounded command evidence",
                    preservation="All surviving task-owned resources are preserved; no automatic retry/cleanup")
    save()
    print("Provider contract STOPPED; retain resources and inspect " + str(args.output / "result.json"), file=sys.stderr)
    sys.exit(1)
