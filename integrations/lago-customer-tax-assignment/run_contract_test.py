#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-only
"""Run only through the parent's resource/E2E admission; no internal build gate.

Fresh private dependencies, loopback-only bridge port; preserve resources on failure.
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
from bridge_environment import native_environment, assert_minimal_environment

ROOT = Path(__file__).resolve().parent
p = argparse.ArgumentParser()
p.add_argument("--expected-sha", required=True)
p.add_argument("--output", required=True, type=Path)
p.add_argument("--rust-binary", required=True, type=Path)
p.add_argument("--rust-binary-sha256", required=True)
p.add_argument("--docker", default=str(Path.home() / ".docker/bin/docker") if (Path.home() / ".docker/bin/docker").is_file() else "docker")
args = p.parse_args()
if not re.fullmatch(r"[0-9a-f]{40}", args.expected_sha):
    p.error("expected-sha must be a full lowercase commit SHA")
args.rust_binary = args.rust_binary.resolve(strict=True)
if not re.fullmatch(r"[0-9a-f]{64}", args.rust_binary_sha256):
    p.error("rust-binary-sha256 must be exact lowercase SHA256")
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

def file_sha256(path):
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(block)
    return digest.hexdigest()

def guard():
    sha = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
    dirty = subprocess.check_output(["git", "status", "--porcelain"], cwd=ROOT, text=True)
    if sha != args.expected_sha or dirty:
        raise RuntimeError("exact source pin/clean-tree guard failed")
    if file_sha256(args.rust_binary) != args.rust_binary_sha256:
        raise RuntimeError("Rust binary fingerprint changed")

def run(label, command, timeout=300, sensitive=False, safe_output=None, cwd=None, child_env=None):
    entry = {"label": label, "started_utc": utc(), "argv": ["REDACTED_LOCAL_FIXTURE_ENV"] if sensitive else command}
    manifest["commands"].append(entry)
    save()
    try:
        result = subprocess.run(command, cwd=cwd or ROOT, env=child_env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=timeout)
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
    # Mandatory Rust -> real HTTP -> pinned Rails -> PG interoperability lane.
    # No Cargo invocation, test skip, ignored case, or Stripe endpoint override.
    guard()
    case = "services::billing::lago_client::country_assignment::tests::country_assignment_http_contract"
    backend = ROOT.parents[1] / "backend"
    native_env = native_environment(os.environ)
    listed = run("rust-bridge-list", [str(args.rust_binary), "--exact", case, "--list", "--format", "terse"],
                 cwd=backend, child_env=native_env, timeout=30)
    names = re.findall(r"^(.+): test$", listed, re.M)
    if names != [case]:
        raise RuntimeError("exact nonempty Rust bridge list proof missing")
    ignored = run("rust-bridge-list-ignored", [str(args.rust_binary), "--exact", case, "--ignored", "--list", "--format", "terse"],
                  cwd=backend, child_env=native_env, timeout=30)
    if re.findall(r"^(.+): test$", ignored, re.M):
        raise RuntimeError("required Rust bridge cannot be ignored")
    bridge_dir = args.output / "bridge"
    bridge_dir.mkdir(mode=0o700)
    role = "bridge-fixture"
    cid = docker("create-" + role, "create", "--name", prefix + "-" + role, "--network", prefix,
                 "--memory=2g", "--cpus=2", *label_args(), *env_args,
                 "-v", str(bridge_dir) + ":/bridge", image, "bundle", "exec", "rails", "runner",
                 "/app/nyxid_customer_tax_bridge_fixture.rb", sensitive=True).strip()
    resources[role] = {"name": prefix + "-" + role, "id": cid}
    save()
    output = docker(role, "start", "-a", cid, timeout=300)
    state = inspect_owned(role, cid)["State"]
    if state.get("OOMKilled") is not False or state.get("ExitCode") != 0 or "NYXID_CUSTOMER_TAX_BRIDGE_FIXTURE_READY" not in output:
        raise RuntimeError("real Rails bridge fixture did not complete")
    fixture_file = bridge_dir / "fixture.json"
    fixture = json.loads(fixture_file.read_text())
    live_env = env_args + ["-e", "NYXID_CUSTOMER_TAX_ASSIGNMENT_API_KEY_ID=" + fixture["api_key_id"],
                           "-e", "NYXID_CUSTOMER_TAX_ASSIGNMENT_SECRET=" + fixture["secret"]]
    cid = docker("create-bridge-api", "run", "-d", "--name", prefix + "-bridge-api", "--network", prefix,
                 "--memory=2g", "--cpus=2", *label_args(), *live_env, "-p", "127.0.0.1::3000", image,
                 "bundle", "exec", "rails", "server", "-b", "0.0.0.0", "-p", "3000", sensitive=True).strip()
    resources["bridge-api"] = {"name": prefix + "-bridge-api", "id": cid}
    save()
    port_text = docker("bridge-port", "port", cid, "3000/tcp", timeout=15).strip()
    if not re.fullmatch(r"127\.0\.0\.1:[0-9]+", port_text):
        raise RuntimeError("Rails bridge must bind only an ephemeral loopback port")
    url = "http://" + port_text
    import urllib.request
    import urllib.error
    ready = False
    for _ in range(60):
        request = urllib.request.Request(url + "/api/v1/nyxid/customer_tax_assignment/capabilities",
            headers={"Authorization": "Bearer " + fixture["api_key"], "X-NyxID-Customer-Tax-Assignment-Key": fixture["secret"]})
        try:
            with urllib.request.urlopen(request, timeout=2) as response:
                data = json.load(response)
                if response.status == 200 and data.get("supported") is True:
                    ready = True
                    break
        except (OSError, urllib.error.URLError, ValueError):
            pass
        time.sleep(1)
    if not ready:
        raise RuntimeError("real authenticated Rails capability never became ready")
    guard()
    native_env.update(NYXID_COUNTRY_TAX_BRIDGE_FIXTURE=str(fixture_file), NYXID_COUNTRY_TAX_BRIDGE_URL=url)
    assert_minimal_environment(native_env)
    output = run("rust-bridge", [str(args.rust_binary), "--exact", case, "--nocapture", "--test-threads=2", "--color", "never"],
                 cwd=backend, child_env=native_env, timeout=120)
    passed = re.findall(r"^test (.+) \.\.\. ok$", output, re.M)
    if passed != [case] or not re.search(r"^running 1 test$", output, re.M) or not re.search(r"^test result: ok\. 1 passed; 0 failed; 0 ignored;", output, re.M):
        raise RuntimeError("exact one-case Rust native pass proof missing")
    marker = "NYXID_COUNTRY_TAX_RUST_HTTP_BRIDGE_PASS mode=rails_pg protocol=1 apply=1 replay=1 receipt=1 receipt_scope=1 conflict=1 auth_refusal=1 customer_tax_count=1"
    if output.splitlines().count(marker) != 1:
        raise RuntimeError("Rust real Rails/PG transport marker missing")
    manifest["rust_http_bridge"] = {"success": True, "case": case, "cwd": str(backend), "binary": str(args.rust_binary),
        "binary_sha256": args.rust_binary_sha256, "loopback_url": url, "selected": 1, "passed": 1, "ignored": 0,
        "fixture_sha256": hashlib.sha256(fixture_file.read_bytes()).hexdigest(), "source_sha": args.expected_sha}
    docker("bridge-api-logs", "logs", cid, timeout=30)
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
