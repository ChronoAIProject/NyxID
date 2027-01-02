#!/usr/bin/env python3
"""Domain regression and comparable fixture measurements on disposable Docker MongoDB.

Requires Docker and cargo-nextest, not a host MongoDB installation. Never changes
the ordinary CI inventory. Output is fresh evidence in a new directory per run.
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import uuid

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / ".github/scripts"))
from mongodb_test_runtime import MongoTestRuntime

IMAGE = "mongo:8.0@sha256:4968f22d0c6c10ef29952f3e807f62872ba22b3312f25803564fbfc08255efc2"
FILTERS = {
    "pool": "test(handlers::service_pool_proxy_tests::) | test(handlers::service_pool_ai_tests::)",
    "schema": "test(db::tests::) | test(db::index_tests::) | test(db::schema::tests::) | test(db::startup_migration_tests::) | test(startup_signal_tests::)",
    "capacity": "test(services::account_export_service::query_tests::)",
    "full": "all()",
}


def checked(command, timeout=120, **kwargs):
    return subprocess.run(command, check=True, text=True, timeout=timeout, **kwargs)


def inventory_identities(inventory):
    """Include ignored status and binary identity, not unstable executable paths."""
    return sorted(
        (binary, name, test["ignored"])
        for binary, suite in inventory["rust-suites"].items()
        for name, test in suite["testcases"].items()
        if test["filter-match"]["status"] == "matches"
    )


def fixture_records(output):
    # Nextest may append an ANSI color reset to captured test output. Remove
    # presentation codes while keeping strict JSON validation of every record.
    output = re.sub(r"\x1b\[[0-9;]*m", "", output)
    prefix = "NYXID_FIXTURE_METRIC "
    return [json.loads(line.split(prefix, 1)[1]) for line in output.splitlines() if prefix in line]


def database_events(log):
    counts = {"collection_creation_events": 0, "index_build_events": 0}
    for line in log.splitlines():
        try:
            row = json.loads(line)
        except ValueError:
            continue
        namespace = row.get("attr", {}).get("namespace", "")
        if not namespace.startswith("nyxid_test_"):
            continue
        if row.get("msg") == "createCollection":
            counts["collection_creation_events"] += 1
        elif row.get("msg") == "Index build: done building":
            counts["index_build_events"] += 1
    return counts


def resource_peaks(path):
    rows = [json.loads(line) for line in path.read_text().splitlines()]
    peaks = {}
    for key in ("rss_bytes", "peak_rss_bytes", "swap_bytes", "open_fds"):
        values = [row.get("test_mongodb", {}).get(key) for row in rows]
        peaks[key] = max((value for value in values if value is not None), default=None)
    return peaks


def comparison(before, after):
    def reduction(key):
        return 1 - after[key] / before[key] if before[key] else None

    indexes = reduction("index_build_events")
    setup = reduction("fixture_setup_ms")
    return {"index_build_event_reduction": indexes,
            "fixture_setup_time_reduction": setup,
            "index_target_met": indexes is not None and indexes >= .70,
            "setup_target_met": setup is not None and setup >= .40}


def start_database(container, port, image):
    # Disk-backed data avoids assuming an 8 GiB tmpfs fits Docker Desktop.
    # A replica advertises the actual published port, also serving tests that
    # intentionally use replica discovery without directConnection=true.
    checked(["docker", "run", "--detach", "--name", container,
             "--publish", f"127.0.0.1:{port}:{port}", "--ulimit", "nofile=1048576:1048576",
             "--env", "GLIBC_TUNABLES=glibc.pthread.rseq=1", image,
             "--port", str(port), "--bind_ip_all", "--replSet", "rs0",
             "--wiredTigerCacheSizeGB", "2", "--setParameter", "minSnapshotHistoryWindowInSeconds=0",
             "--setParameter", "enableTestCommands=1"], capture_output=True)
    for attempt in range(60):
        try:
            checked(["docker", "exec", container, "mongosh", "--port", str(port),
                     "--quiet", "--eval", 'if(!db.hello().setName) rs.initiate({_id:"rs0",'
                     f'members:[{{_id:0,host:"127.0.0.1:{port}"}}]}}); '
                     'if(!db.hello().isWritablePrimary) quit(1)'], timeout=5, capture_output=True)
            return
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
            time.sleep(1)
    raise RuntimeError("test MongoDB did not become primary")


def preserve_database(container, destination, owned):
    try:
        # Preserve terminal OOM/exit evidence before removing an owned container.
        # A death between inspect and mongosh can otherwise look like a generic
        # probe failure; raw server logs alone cannot establish an OOM kill.
        with destination.with_suffix(".state.json").open("w") as state:
            subprocess.run(["docker", "inspect", container, "--format", "{{json .State}}"],
                           stdout=state, stderr=subprocess.STDOUT, timeout=5)
        with destination.open("w") as log:
            subprocess.run(["docker", "logs", container], stdout=log, stderr=subprocess.STDOUT, timeout=15)
    finally:
        if owned:
            subprocess.run(["docker", "rm", "--force", "--volumes", container],
                           capture_output=True, timeout=30)


def summarize(mode, log, elapsed, junit, identities):
    import xml.etree.ElementTree as ET

    records = fixture_records(log)
    root = ET.parse(junit).getroot()
    cases = root.findall(".//testcase")
    expected = {(binary, name) for binary, name, ignored in identities if not ignored}
    actual = [(case.get("classname"), case.get("name")) for case in cases]
    if len(actual) != len(set(actual)) or set(actual) != expected:
        raise RuntimeError("fresh JUnit identities differ from selected inventory")
    if any({child.tag for child in case} - {"system-out", "system-err", "flakyFailure", "flakyError"}
           for case in cases):
        raise RuntimeError("fresh JUnit contains non-passing tests")
    if any(row.get("mode", mode) != mode for row in records):
        raise RuntimeError("fixture measurements do not match the requested schema mode")
    if mode in {"full", "scoped"} and not records and any(
            name.startswith(("handlers::service_pool_proxy_tests::", "handlers::service_pool_ai_tests::"))
            for _, name in actual):
        raise RuntimeError("pool fixture metrics missing from completed run")
    return {
        "mode": mode,
        "wall_seconds": elapsed,
        "fixture_records": records,
        "fixture_schema_ms": sum(row["schema_ms"] for row in records) if records else None,
        "tests": len(cases),
        "retries": sum(len(case.findall("flakyFailure")) + len(case.findall("flakyError")) for case in cases),
        # JUnit includes setup. The remainder includes all assertions, upstream
        # setup and teardown; it is deliberately not labelled pure assertion CPU.
        "test_seconds_including_setup": sum(
            float(case.get("time", "0"))
            + sum(float(attempt.get("time", "0")) for attempt in case
                  if attempt.tag in {"flakyFailure", "flakyError"})
            for case in cases
        ),
    }


def arguments(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tier", choices=FILTERS, default="pool")
    parser.add_argument("--filter", help="explicit nextest expression, replaces the tier selection")
    parser.add_argument("--benchmark", action="store_true", help="same binary/filter, full then scoped schema")
    parser.add_argument("--output", type=Path, help="new evidence directory (must not exist)")
    parser.add_argument("--container", help="reuse an explicitly named disposable test container; never removed")
    parser.add_argument("--port", type=int, help="mongod and published host port; defaults to a free port")
    parser.add_argument("--image", default=IMAGE)
    parser.add_argument("--test-threads", type=int, default=2)
    parser.add_argument("--nextest", default="cargo", help="cargo or path to cargo-nextest binary")
    parser.add_argument("--archive-file", type=Path, help="reuse a built nextest archive, including in CI")
    parser.add_argument("--pdf-renderer", type=Path, help="optional absolute pdftoppm path for PDF tests")
    args = parser.parse_args(argv)
    if args.test_threads < 1 or (args.port is not None and not 1 <= args.port <= 65535):
        parser.error("test threads must be positive and port must be 1..65535")
    if args.container and not args.port:
        parser.error("--container requires its published --port (mongod must listen on that port)")
    if args.benchmark and args.tier != "pool" and not args.filter:
        parser.error("fixture benchmark requires --tier pool or an explicit pool --filter")
    if args.benchmark and args.container:
        parser.error("benchmark requires fresh owned containers for comparable RSS/FD peaks")
    return args


def main(argv=None):
    args = arguments(argv)
    output = args.output or Path(tempfile.gettempdir()) / f"nyxid-backend-{uuid.uuid4().hex}"
    output = output.resolve()
    output.mkdir(parents=True, exist_ok=False)
    expression = args.filter or FILTERS[args.tier]
    runner = [args.nextest, "nextest"]
    build_options = (["--archive-file", str(args.archive_file.resolve()),
                      "--workspace-remap", str(ROOT)] if args.archive_file else ["-p", "nyxid"])
    env = {**os.environ, "RUST_MIN_STACK": os.environ.get("RUST_MIN_STACK", "16777216")}
    if args.pdf_renderer:
        if not args.pdf_renderer.is_absolute() or not os.access(args.pdf_renderer, os.X_OK):
            raise RuntimeError("--pdf-renderer must be an executable absolute path")
        checked([str(args.pdf_renderer), "-v"], capture_output=True)
        env["NYXID_PDF_RENDERER"] = str(args.pdf_renderer)
    # Build before starting the database: compilation must not poll a DB or count
    # against the fixture timing, and may take hours on constrained machines.
    print("Building and listing tests; MongoDB starts after compilation.", file=sys.stderr, flush=True)
    listed = checked([*runner, "list", *build_options, "-E", expression,
                      "--message-format", "json"], timeout=None, cwd=ROOT, env=env, stdout=subprocess.PIPE)
    inventory = json.loads(listed.stdout)
    identities = inventory_identities(inventory)
    if not identities or not any(not row[2] for row in identities):
        raise RuntimeError("filter selected no ordinary tests")
    (output / "inventory.json").write_text(listed.stdout)
    (output / "identities.json").write_text(json.dumps(identities, indent=2) + "\n")
    # Retain every repository timeout/exclusive-test/wrapper override while
    # making the report store independent of Cargo's target-dir and archives.
    config = output / "nextest.toml"
    config.write_text((ROOT / ".config/nextest.toml").read_text()
                      + "\n[store]\ndir = " + json.dumps(str(output / "nextest")) + "\n")
    junit = output / "nextest/ci/junit.xml"
    identity_hash = hashlib.sha256(json.dumps(identities).encode()).hexdigest()
    if args.port:
        port = args.port
    else:
        with socket.socket() as listener:
            listener.bind(("127.0.0.1", 0))
            port = listener.getsockname()[1]
    container = args.container or f"nyxid-test-{uuid.uuid4().hex}"
    env["NYXID_TEST_DATABASE_URL"] = f"mongodb://127.0.0.1:{port}/?replicaSet=rs0&directConnection=true"
    owned = not args.container
    result = {"identity_sha256": identity_hash, "identities": len(identities),
              "filter": expression, "tier": args.tier, "modes": []}
    try:
        runtime = MongoTestRuntime(container=container, port=port)
        for mode in (["full", "scoped"] if args.benchmark else ["scoped"]):
            if owned:
                start_database(container, port, args.image)
            runtime.check()
            (output / f"{mode}-preflight.json").write_text(json.dumps(runtime.preflight(), indent=2) + "\n")
            junit.unlink(missing_ok=True)
            env["NYXID_TEST_POOL_SCHEMA"] = mode
            env["NYXID_TEST_FIXTURE_METRICS"] = "1"
            started = time.monotonic()
            with (output / f"{mode}.log").open("w") as log:
                # CI guard owns cancellation and DB-death handling. Its own
                # fresh log includes periodic RSS/FD/storage samples.
                command = [sys.executable, str(ROOT / ".github/scripts/ci_resources.py"),
                           "--mongodb", f"local-{mode}", *runner, "run", *build_options,
                           "--config-file", str(config), "--profile", "ci", "--test-threads", str(args.test_threads),
                           "--success-output", "immediate", "--failure-output", "immediate",
                           "--no-output-indent", "--no-tests=fail", "-E", expression]
                run_env = {**env, "NYXID_TEST_MONGODB_CONTAINER": container,
                           "NYXID_TEST_MONGODB_PORT": str(port), "RUNNER_TEMP": str(output)}
                completed = subprocess.run(command, cwd=ROOT, env=run_env, stdout=log, stderr=subprocess.STDOUT)
            elapsed = time.monotonic() - started
            if junit.exists():
                shutil.copyfile(junit, output / f"{mode}.xml")
            if completed.returncode:
                raise RuntimeError(f"{mode} test execution failed ({completed.returncode}); see {output}")
            summary = summarize(mode, (output / f"{mode}.log").read_text(), elapsed,
                                output / f"{mode}.xml", identities)
            preserve_database(container, output / f"{mode}-mongodb.log", owned)
            summary.update(database_events((output / f"{mode}-mongodb.log").read_text()))
            summary["mongodb_sampled_peaks"] = resource_peaks(output / "nyxid-ci-resources" / f"local-{mode}.jsonl")
            summary["fixture_setup_ms"] = (
                sum(row["setup_ms"] for row in summary["fixture_records"])
                if summary["fixture_records"] else None
            )
            summary["test_seconds_after_fixture_and_inventory"] = (
                summary["test_seconds_including_setup"]
                - sum(row["setup_ms"] + row["inventory_ms"] for row in summary["fixture_records"]) / 1000
            ) if summary["fixture_records"] else None
            summary["identity_sha256"] = identity_hash
            result["modes"].append(summary)
            if len(result["modes"]) == 2:
                result["comparison"] = comparison(*result["modes"])
            (output / "results.json").write_text(json.dumps(result, indent=2) + "\n")
        print(f"Fresh test evidence: {output}")
        return 0
    finally:
        # Preserve DB diagnostics even if startup, test execution, or report
        # validation fails. Only the container created above may be removed.
        # A successful owned mode was already removed. Do not overwrite its
        # log with docker's subsequent "container not found" response. Borrowed
        # containers retain diagnostics too, and always remain running.
        state = subprocess.run(["docker", "inspect", container], capture_output=True, timeout=5)
        if state.returncode == 0:
            preserve_database(container, output / "remaining-mongodb.log", owned)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"backend-tests: {error}", file=sys.stderr)
        sys.exit(1)
