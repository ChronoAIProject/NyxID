#!/usr/bin/env python3
"""Run a CI command with optional resource samples, preserving failure/cancellation."""

import argparse
import json
import os
from pathlib import Path
import resource
import signal
import subprocess
import sys
import tempfile
import threading
import time


def read_optional(path):
    try:
        return Path(path).read_text().strip()
    except OSError:
        return None


def snapshot():
    memory = read_optional("/proc/meminfo") or ""
    values = {
        line.split(":", 1)[0]: line.split(":", 1)[1].strip()
        for line in memory.splitlines()
        if line.split(":", 1)[0]
        in {"MemTotal", "MemAvailable", "SwapTotal", "SwapFree"}
    }
    counters = {}
    for name in ("memory.current", "memory.peak", "memory.max", "memory.events",
                 "memory.swap.current", "memory.swap.max", "cpu.max",
                 "memory/memory.limit_in_bytes", "memory/memory.memsw.limit_in_bytes",
                 "memory/memory.max_usage_in_bytes", "memory/memory.failcnt"):
        value = read_optional(Path("/sys/fs/cgroup") / name)
        if value is not None:
            counters[name] = value
    processes = {}
    for entry in Path("/proc").glob("[0-9]*/comm"):
        name = read_optional(entry)
        if name in {"cargo", "rustc", "rust-lld", "ld", "ld.lld", "mongod"}:
            processes[name] = processes.get(name, 0) + 1
    result = {"memory": values, "cgroup_root": counters, "process_counts": processes}
    # CPU counters and pressure distinguish slow execution from memory exhaustion.
    # These are host observations, not per-command resource accounting.
    result["load_average"] = read_optional("/proc/loadavg")
    cpu = (read_optional("/proc/stat") or "").splitlines()
    result["cpu_times"] = cpu[0] if cpu and cpu[0].startswith("cpu ") else None
    result["pressure"] = {
        name: read_optional(Path("/proc/pressure") / name)
        for name in ("cpu", "io", "memory")
    }
    try:
        disk = os.statvfs(".")
        result["disk_available_bytes"] = disk.f_bavail * disk.f_frsize
    except OSError:
        pass
    return result


def command_output(command):
    try:
        result = subprocess.run(command, capture_output=True, text=True, timeout=5)
        return result.stdout.strip() if result.returncode == 0 else "unavailable"
    except (OSError, subprocess.TimeoutExpired):
        return "unavailable"


def metadata():
    # Whitelist metadata: never print the environment or process command lines.
    names = ("ImageOS", "ImageVersion", "GITHUB_RUN_ID", "GITHUB_RUN_ATTEMPT",
             "CARGO_PROFILE_TEST_DEBUG", "CARGO_BUILD_JOBS", "RUST_TEST_THREADS",
             "CARGO_INCREMENTAL", "RUSTFLAGS", "CARGO_TARGET_DIR")
    return {
        "environment": {name: os.environ[name] for name in names if name in os.environ},
        "cpus": os.cpu_count(),
        "checkout_commit_and_tree": command_output(["git", "rev-parse", "HEAD", "HEAD^{tree}"]),
        "rust": command_output(["rustc", "-Vv"]),
        "coverage_tool": command_output(["cargo", "llvm-cov", "--version"]),
        "test_runner": command_output(["cargo", "nextest", "--version"]),
    }


def run(label, command, interval=30, cancellation_grace=10, health_check=None, health_interval=5):
    started = time.monotonic()
    log = None
    try:
        directory = Path(os.environ.get("RUNNER_TEMP") or tempfile.gettempdir()) / "nyxid-ci-resources"
        directory.mkdir(parents=True, exist_ok=True)
        log = (directory / f"{label}.jsonl").open("a", encoding="utf-8")
    except OSError:
        print("ci-resources: artifact unavailable; continuing with live samples", flush=True)

    lock = threading.Lock()

    def emit(event, **data):
        nonlocal log
        line = json.dumps({"phase": label, "event": event,
                           "elapsed_seconds": round(time.monotonic() - started, 2), **data})
        with lock:
            try:
                print(f"[ci-resources] {line}", flush=True)
            except OSError:
                pass
            if log is not None:
                try:
                    log.write(line + "\n")
                    log.flush()
                except OSError:
                    try:
                        log.close()
                    except OSError:
                        pass
                    log = None

    def sample():
        try:
            data = snapshot()
            if health_check is not None and hasattr(getattr(health_check, "__self__", None), "resources"):
                data["test_mongodb"] = health_check.__self__.resources()
            emit("resources", **data)
        except (OSError, ValueError):
            emit("resources_unavailable")

    stop = threading.Event()
    health_failed = threading.Event()

    def check_health():
        if health_check is None:
            return True
        try:
            health_check()
            return True
        except RuntimeError as error:
            if not stop.is_set():
                # Publish failure before logging: printing can block while the
                # child exits, and the main thread must already see the fault.
                health_failed.set()
                emit("dependency_failed", reason=str(error))
            return False

    def monitor():
        next_sample = time.monotonic() + interval
        period = min(interval, health_interval) if health_check else interval
        while not stop.wait(period):
            if not check_health():
                return
            if time.monotonic() >= next_sample:
                sample()
                next_sample = time.monotonic() + interval

    child = None
    received_signal = None
    cancellation_deadline = None
    signal_errors = []

    def signal_child_group(signum):
        try:
            os.killpg(child.pid, signum)
        except ProcessLookupError:
            pass
        except OSError as error:
            # A reparented descendant can be outside our signal permissions.
            # Record this after wait; cancellation still returns a failure.
            signal_errors.append({"signal": signum, "errno": error.errno})

    def forward(signum, _frame):
        nonlocal received_signal, cancellation_deadline
        if received_signal is None:
            received_signal = signum
        if child is not None:
            # Start one group-wide grace period on the first forwarded signal.
            # Further cancellation signals must not extend the shutdown bound.
            if cancellation_deadline is None:
                cancellation_deadline = time.monotonic() + cancellation_grace
            signal_child_group(signum)

    previous_handlers = {sig: signal.signal(sig, forward) for sig in (signal.SIGINT, signal.SIGTERM)}
    sampler = threading.Thread(target=monitor, daemon=True)
    try:
        emit("start", **metadata())
        sample()
        if received_signal is not None:
            return 128 + received_signal
        if not check_health():
            emit("exit", exit_code=125)
            return 125
        try:
            # A separate group lets cancellation reach Cargo's compiler/test children.
            child = subprocess.Popen(command, start_new_session=True)
        except FileNotFoundError:
            emit("exit", exit_code=127)
            return 127
        except OSError:
            emit("exit", exit_code=126)
            return 126
        if received_signal is not None:
            forward(received_signal, None)
        sampler.start()
        while True:
            try:
                code = child.wait(timeout=.1)
                break
            except subprocess.TimeoutExpired:
                if received_signal is not None or health_failed.is_set():
                    if received_signal is None:
                        forward(signal.SIGTERM, None)
                    break
        # Catch database death at the tail of a short suite even if the periodic
        # probe has not fired yet. The probe itself is bounded by its provider.
        if received_signal is None and not health_failed.is_set():
            check_health()
        # A dependency failure must remain a failure even if the test command
        # handles TERM by exiting successfully or finishes during the probe.
        if health_failed.is_set() and received_signal is None:
            forward(signal.SIGTERM, None)
        if received_signal is not None:
            # Reaping the direct child says nothing about its descendants. They
            # received the same signal and must get the remainder of the grace
            # period, even if the parent handles TERM by immediately exiting 0.
            while True:
                child.poll()
                try:
                    os.killpg(child.pid, 0)
                except ProcessLookupError:
                    break
                except OSError as error:
                    signal_errors.append({"signal": 0, "errno": error.errno})
                    break
                remaining = cancellation_deadline - time.monotonic()
                if remaining <= 0:
                    break
                time.sleep(min(.05, remaining))
            signal_child_group(signal.SIGKILL)
            try:
                child.wait(timeout=5)
            except subprocess.TimeoutExpired:
                pass
            code = 125 if health_failed.is_set() else 128 + received_signal
        elif code < 0:
            # A child killed independently of wrapper cancellation still fails
            # the step and must not leave its descendants running.
            signal_child_group(signal.SIGKILL)
            code = 128 - code
        if signal_errors:
            emit("signal_delivery_errors", errors=signal_errors)
        usage = resource.getrusage(resource.RUSAGE_CHILDREN)
        emit("exit", exit_code=code, child_user_seconds=usage.ru_utime,
             child_system_seconds=usage.ru_stime,
             child_max_rss_bytes=int(usage.ru_maxrss * (1 if sys.platform == "darwin" else 1024)))
        return code
    finally:
        stop.set()
        if sampler.is_alive():
            sampler.join(timeout=2)
        sample()
        for sig, handler in previous_handlers.items():
            signal.signal(sig, handler)
        # A bounded Docker probe may still be completing after join's timeout.
        # Serialize close with emit and clear the reference so late telemetry
        # cannot write to a closed stream or affect the command result.
        with lock:
            if log is not None:
                try:
                    log.close()
                except OSError:
                    pass
                log = None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--mongodb", action="store_true",
                        help="check the dedicated test MongoDB before and during execution")
    parser.add_argument("label")
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if not args.command or not args.label.replace("-", "").replace("_", "").isalnum():
        parser.error("use an alphanumeric phase label and a command")
    health_check = None
    if args.mongodb:
        from mongodb_test_runtime import HEALTH_INTERVAL, MongoTestRuntime
        try:
            port = int(os.environ.get("NYXID_TEST_MONGODB_PORT", "27017"))
            if not 1 <= port <= 65535:
                raise ValueError()
        except ValueError:
            parser.error("NYXID_TEST_MONGODB_PORT must be an integer in 1..65535")
        runtime = MongoTestRuntime(
            container=os.environ.get("NYXID_TEST_MONGODB_CONTAINER", "nyxid-test-mongodb"),
            port=port,
        )
        print("[test-mongodb] " + json.dumps(runtime.preflight()), flush=True)
        health_check = runtime.check
    return run(args.label, args.command, health_check=health_check,
               health_interval=HEALTH_INTERVAL if args.mongodb else 5)


if __name__ == "__main__":
    sys.exit(main())
