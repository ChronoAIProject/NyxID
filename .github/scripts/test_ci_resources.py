import contextlib
import io
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import threading
import time
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

import ci_resources


SCRIPT = Path(ci_resources.__file__).resolve()


class ResourceWrapperTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory(prefix="ci resources ")
        self.addCleanup(self.directory.cleanup)
        self.root = Path(self.directory.name)
        probes = self.root / "probes"
        probes.mkdir()
        for tool in ("rustc", "cargo"):
            stub = probes / tool
            stub.write_text("#!/bin/sh\nexit 1\n")
            stub.chmod(0o755)
        self.environment = {**os.environ, "RUNNER_TEMP": str(self.root),
                            "PATH": str(probes) + os.pathsep + os.environ.get("PATH", "")}

    def invoke(self, source, *args):
        return subprocess.run(
            [sys.executable, str(SCRIPT), "test", sys.executable, "-c", source, *args],
            env=self.environment, capture_output=True, text=True, timeout=20,
        )

    def test_dependency_failure_before_execution_never_starts_tests(self):
        with patch.dict(os.environ, self.environment, clear=True), \
             patch.object(ci_resources, "metadata", return_value={}), \
             patch.object(ci_resources, "snapshot", return_value={}), \
             patch.object(ci_resources.subprocess, "Popen") as launch, \
             contextlib.redirect_stdout(io.StringIO()):
            def failed():
                raise RuntimeError("database exited")
            self.assertEqual(ci_resources.run("unready", ["unused"], health_check=failed), 125)
        launch.assert_not_called()

    def test_tail_dependency_failure_cannot_turn_into_a_successful_exit(self):
        checks = 0
        def check():
            nonlocal checks
            checks += 1
            if checks > 1:
                raise RuntimeError("database died after short suite")
        with patch.dict(os.environ, self.environment, clear=True), \
             patch.object(ci_resources, "metadata", return_value={}), \
             patch.object(ci_resources, "snapshot", return_value={}), \
             patch.object(ci_resources.os, "killpg", side_effect=ProcessLookupError()), \
             contextlib.redirect_stdout(io.StringIO()):
            code = ci_resources.run("tail", [sys.executable, "-c", "pass"], health_check=check)
        self.assertEqual(code, 125)
        self.assertEqual(checks, 2)

    def test_final_mongodb_probe_retries_before_failing_a_green_child(self):
        from mongodb_test_runtime import MongoTestRuntime
        for recovers in (True, False):
            with self.subTest(recovers=recovers):
                runtime = MongoTestRuntime()
                timeout = RuntimeError("mongosh start timed out")
                replies = ['{"Running":true}', 'ready', '{"Running":true}', timeout]
                replies += (['{"Running":true}', 'ready'] if recovers else
                            ['{"Running":true}', timeout] * 2)
                output = io.StringIO()
                with patch.dict(os.environ, self.environment, clear=True), \
                     patch.object(ci_resources, "metadata", return_value={}), \
                     patch.object(ci_resources, "snapshot", return_value={}), \
                     patch.object(runtime, "resources", return_value={}), \
                     patch("mongodb_test_runtime.docker_output", side_effect=replies) as probe, \
                     patch("mongodb_test_runtime.sleep") as delay, \
                     contextlib.redirect_stdout(output):
                    code = ci_resources.run("mongo-tail", [sys.executable, "-c", "pass"],
                                            health_check=runtime.check, health_interval=60)
                self.assertEqual(code, 0 if recovers else 125)
                self.assertEqual(probe.call_count, 6 if recovers else 8)
                self.assertEqual(delay.call_count, 1 if recovers else 2)
                self.assertEqual('"event": "dependency_failed"' in output.getvalue(), not recovers)

    def test_periodic_mongodb_timeout_does_not_cancel_the_child(self):
        from mongodb_test_runtime import MongoTestRuntime
        runtime = MongoTestRuntime()
        recovered = threading.Event()
        calls = 0
        def probe(*args):
            nonlocal calls
            calls += 1
            if args[0] == "inspect":
                return '{"Running":true}'
            if calls == 4:
                raise RuntimeError("mongosh start timed out")
            if calls >= 6:
                recovered.set()
            return 'ready'
        def finish(timeout):
            self.assertTrue(recovered.wait(2), "periodic probe did not recover")
            return 0
        child = Mock(pid=123, wait=Mock(side_effect=finish))
        output = io.StringIO()
        with patch.dict(os.environ, self.environment, clear=True), \
             patch.object(ci_resources, "metadata", return_value={}), \
             patch.object(ci_resources, "snapshot", return_value={}), \
             patch.object(runtime, "resources", return_value={}), \
             patch.object(ci_resources.subprocess, "Popen", return_value=child), \
             patch.object(ci_resources.os, "killpg") as cancel, \
             patch("mongodb_test_runtime.docker_output", side_effect=probe), \
             patch("mongodb_test_runtime.sleep"), \
             contextlib.redirect_stdout(output):
            code = ci_resources.run("mongo-transient", ["unused"], health_check=runtime.check,
                                    health_interval=.01)
        self.assertEqual(code, 0)
        cancel.assert_not_called()
        self.assertNotIn('"event": "dependency_failed"', output.getvalue())

    def test_dependency_failure_is_visible_before_its_log_finishes(self):
        logging = threading.Event()
        release = threading.Event()
        calls = 0
        def check():
            nonlocal calls
            calls += 1
            if calls == 2:
                raise RuntimeError("database died while child finished")
        def print_event(*args, **kwargs):
            if any('"event": "dependency_failed"' in str(arg) for arg in args):
                logging.set()
                if not release.wait(2):
                    raise AssertionError("main did not continue during blocked logging")
        def wait(timeout):
            self.assertTrue(logging.wait(2), "monitor never observed database failure")
            return 0
        child = Mock(pid=123, wait=Mock(side_effect=wait))
        usage = SimpleNamespace(ru_utime=0, ru_stime=0, ru_maxrss=0)
        def finish_usage(*args):
            release.set()
            return usage
        with patch.dict(os.environ, self.environment, clear=True), \
             patch.object(ci_resources, "metadata", return_value={}), \
             patch.object(ci_resources, "snapshot", return_value={}), \
             patch.object(ci_resources.subprocess, "Popen", return_value=child), \
             patch.object(ci_resources.os, "killpg", side_effect=ProcessLookupError()), \
             patch.object(ci_resources.resource, "getrusage", side_effect=finish_usage), \
             patch("builtins.print", side_effect=print_event):
            try:
                code = ci_resources.run("log-race", ["unused"], health_check=check, health_interval=.01)
            finally:
                release.set()
        self.assertEqual(code, 125)

    def test_database_exit_stops_a_successful_term_handler(self):
        ready = self.root / "ready"
        checks = 0
        def check():
            nonlocal checks
            checks += 1
            if ready.exists():
                raise RuntimeError("database exited: oom_killed=True")
        source = (
            "import signal,sys,time; from pathlib import Path; "
            "signal.signal(signal.SIGTERM,lambda *_: sys.exit(0)); "
            "Path(sys.argv[1]).touch(); time.sleep(60)"
        )
        output = io.StringIO()
        with patch.dict(os.environ, self.environment, clear=True), \
             patch.object(ci_resources, "metadata", return_value={}), \
             patch.object(ci_resources, "snapshot", return_value={}), \
             contextlib.redirect_stdout(output):
            started = time.monotonic()
            code = ci_resources.run("database-exit", [sys.executable, "-c", source, str(ready)],
                                    health_check=check, health_interval=.02, cancellation_grace=.2)
        self.assertEqual(code, 125)
        self.assertLess(time.monotonic() - started, 5)
        self.assertGreaterEqual(checks, 2)
        self.assertIn('"event": "dependency_failed"', output.getvalue())
        self.assertIn("oom_killed=True", output.getvalue())

    def test_success_and_nonzero_exit_are_preserved(self):
        for code in (0, 7, 101):
            with self.subTest(code=code):
                result = self.invoke(f"raise SystemExit({code})")
                self.assertEqual(result.returncode, code, result.stderr)
                self.assertIn(f'"exit_code": {code}', result.stdout)

    def test_arguments_environment_and_working_directory_are_preserved(self):
        output = self.root / "argument output.json"
        args = ["argument with spaces", "$(false)", "literal;argument", "--flag"]
        result = self.invoke(
            "import json,os,sys; "
            "json.dump([sys.argv[2:], os.getcwd(), os.environ['RUNNER_TEMP']], open(sys.argv[1], 'w'))",
            str(output), *args,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(output.read_text()), [args, os.getcwd(), str(self.root)])
        self.assertNotIn("literal;argument", result.stdout)

    def test_child_signal_is_a_failure(self):
        result = self.invoke("import os,signal; os.kill(os.getpid(), signal.SIGTERM)")
        self.assertEqual(result.returncode, 143, result.stderr)

    def test_cleanup_permission_error_preserves_signal_failure(self):
        output = io.StringIO()
        with patch.dict(os.environ, self.environment, clear=True), \
             patch.object(ci_resources, "metadata", return_value={}), \
             patch.object(ci_resources.os, "killpg", side_effect=PermissionError(1, "denied")), \
             contextlib.redirect_stdout(output):
            code = ci_resources.run("permission", [sys.executable, "-c",
                "import os,signal; os.kill(os.getpid(), signal.SIGTERM)"])
        self.assertEqual(code, 143)
        self.assertIn('"event": "signal_delivery_errors"', output.getvalue())

    def test_unavailable_telemetry_and_artifact_preserve_failure(self):
        blocked = self.root / "not a directory"
        blocked.write_text("blocked")
        with patch.dict(os.environ, {"RUNNER_TEMP": str(blocked)}), \
             patch.object(ci_resources, "snapshot", side_effect=OSError("unavailable")), \
             patch.object(ci_resources, "metadata", return_value={}), \
             contextlib.redirect_stdout(io.StringIO()):
            self.assertEqual(ci_resources.run("test", [sys.executable, "-c", "raise SystemExit(23)"]), 23)

    def test_periodic_samples_are_written_while_command_runs(self):
        sampled = self.root / "sampled"
        count = 0

        def record_sample():
            nonlocal count
            count += 1
            if count >= 3:
                sampled.touch()
            return {}

        source = (
            "import sys,time; from pathlib import Path\n"
            "deadline=time.monotonic()+10\n"
            "while not Path(sys.argv[1]).exists() and time.monotonic()<deadline: time.sleep(.01)\n"
            "sys.exit(0 if Path(sys.argv[1]).exists() else 1)"
        )
        with patch.dict(os.environ, self.environment, clear=True), \
             patch.object(ci_resources, "metadata", return_value={}), \
             patch.object(ci_resources, "snapshot", side_effect=record_sample), \
             contextlib.redirect_stdout(io.StringIO()):
            code = ci_resources.run("periodic", [sys.executable, "-c", source, str(sampled)], .02)
        self.assertEqual(code, 0)
        events = [json.loads(line) for line in
                  (self.root / "nyxid-ci-resources/periodic.jsonl").read_text().splitlines()]
        self.assertGreaterEqual(sum(event["event"] == "resources" for event in events), 3)

    def test_wrapper_cancellation_reaches_descendants_and_cannot_succeed(self):
        ready = self.root / "ready"
        terminated = self.root / "terminated"
        # Install the handler before fork, with TERM blocked until each process
        # is ready. The descendant can only handle TERM after the direct child
        # exits and closes the pipe: parent-first shutdown is intentional.
        source = """
import os, signal, sys, time
from pathlib import Path
signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGTERM})
reader, writer = os.pipe()
pid = None
def terminate(*_):
    if pid == 0:
        Path(sys.argv[2]).write_text('stopped')
    sys.exit(0)
signal.signal(signal.SIGTERM, terminate)
pid = os.fork()
if pid == 0:
    os.close(writer)
    Path(sys.argv[1]).write_text('ready')
    os.read(reader, 1)  # EOF proves that the parent has exited.
else:
    os.close(reader)
signal.pthread_sigmask(signal.SIG_UNBLOCK, {signal.SIGTERM})
time.sleep(120)
"""
        wrapper = (
            "import sys; sys.path.insert(0,sys.argv[1]); from ci_resources import run; "
            "sys.exit(run('cancel', [sys.executable, '-c', sys.argv[2], *sys.argv[3:]], cancellation_grace=1))"
        )
        child = subprocess.Popen(
            [sys.executable, "-c", wrapper, str(SCRIPT.parent), source,
             str(ready), str(terminated)], env=self.environment, stdout=subprocess.PIPE,
            stderr=subprocess.PIPE, text=True,
        )
        try:
            deadline = time.monotonic() + 15
            while not ready.exists() and child.poll() is None and time.monotonic() < deadline:
                time.sleep(.02)
            self.assertTrue(ready.exists(), "wrapped descendant did not start")
            child.send_signal(signal.SIGTERM)
            stdout, stderr = child.communicate(timeout=15)
            self.assertEqual(child.returncode, 143, stderr)
            self.assertTrue(terminated.exists(), stdout)
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()

    def test_parent_exit_does_not_shorten_or_restart_descendant_grace(self):
        # Force the exact losing schedule without relying on OS scheduling:
        # wait() reaps a successful parent before the descendant handles TERM.
        for cooperative in (True, False):
            with self.subTest(cooperative=cooperative):
                now = 0.0
                handlers = {}
                signals = []
                received = False
                repeated = False

                def install(sig, handler):
                    previous = handlers.get(sig, signal.SIG_DFL)
                    handlers[sig] = handler
                    return previous

                def wait(timeout):
                    nonlocal received
                    if not received:
                        received = True
                        handlers[signal.SIGTERM](signal.SIGTERM, None)
                    return 0  # The parent exits successfully on TERM.

                def sleep(seconds):
                    nonlocal now, repeated
                    now += seconds
                    if now >= .1 and not repeated:
                        repeated = True
                        handlers[signal.SIGTERM](signal.SIGTERM, None)

                def killpg(pid, sig):
                    self.assertEqual(pid, 123)
                    if sig == 0:
                        # The cooperative descendant completes at t=.2; an
                        # uncooperative one stays until the wrapper kills it.
                        if cooperative and now >= .2:
                            raise ProcessLookupError()
                    else:
                        signals.append((sig, now))

                child = Mock(pid=123)
                child.wait.side_effect = wait
                child.poll.return_value = 0
                with patch.dict(os.environ, self.environment, clear=True), \
                     patch.object(ci_resources, "metadata", return_value={}), \
                     patch.object(ci_resources, "snapshot", return_value={}), \
                     patch.object(ci_resources.signal, "signal", side_effect=install), \
                     patch.object(ci_resources.os, "killpg", side_effect=killpg), \
                     patch.object(ci_resources.subprocess, "Popen", return_value=child), \
                     patch.object(ci_resources, "time", SimpleNamespace(
                         monotonic=lambda: now, sleep=sleep)), \
                     contextlib.redirect_stdout(io.StringIO()):
                    code = ci_resources.run("scheduled", ["unused"], cancellation_grace=1)
                self.assertEqual(code, 143)
                self.assertEqual(signals[0], (signal.SIGTERM, 0))
                killed = [at for sig, at in signals if sig == signal.SIGKILL]
                self.assertEqual(len(killed), 1)
                self.assertGreaterEqual(killed[0], .2 if cooperative else 1)
                self.assertLessEqual(killed[0], .25 if cooperative else 1.05)
                self.assertTrue(repeated, "repeat cancellation cannot extend the deadline")

    def test_uncooperative_descendants_are_killed_within_bounded_grace(self):
        for parent_exits in (False, True):
            with self.subTest(parent_exits=parent_exits):
                self.check_uncooperative_descendant(parent_exits)

    def check_uncooperative_descendant(self, parent_exits):
        ready = self.root / f"uncooperative-{parent_exits}"
        source = (
            "import os,signal,sys,time; from pathlib import Path; "
            f"signal.signal(signal.SIGTERM, {'lambda *_: sys.exit(0)' if parent_exits else 'signal.SIG_IGN'}); pid=os.fork(); "
            "signal.signal(signal.SIGTERM, signal.SIG_IGN) if pid == 0 else None; "
            "Path(sys.argv[1]).write_text(str(os.getpid())) if pid == 0 else None; time.sleep(120)"
        )
        wrapper = (
            "import sys; sys.path.insert(0,sys.argv[1]); from ci_resources import run; "
            "sys.exit(run('ignore', [sys.executable, '-c', sys.argv[2], sys.argv[3]], cancellation_grace=.1))"
        )
        child = subprocess.Popen(
            [sys.executable, "-c", wrapper, str(SCRIPT.parent), source, str(ready)],
            env=self.environment, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )
        try:
            deadline = time.monotonic() + 15
            while not ready.exists() and child.poll() is None and time.monotonic() < deadline:
                time.sleep(.02)
            self.assertTrue(ready.exists(), "wrapped descendant did not start")
            child.send_signal(signal.SIGTERM)
            _, stderr = child.communicate(timeout=5)
            self.assertEqual(child.returncode, 143, stderr)
            deadline = time.monotonic() + 2
            while True:
                state = subprocess.run(["ps", "-o", "stat=", "-p", ready.read_text()],
                                       capture_output=True, text=True).stdout.strip()
                if not state or state.startswith("Z") or time.monotonic() >= deadline:
                    break
                time.sleep(.02)
            self.assertTrue(not state or state.startswith("Z"), f"descendant survived: {state}")
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()
            if ready.exists():
                try:
                    os.kill(int(ready.read_text()), signal.SIGKILL)
                except ProcessLookupError:
                    pass


class MongoRuntimeTests(unittest.TestCase):
    def test_cli_uses_local_container_and_port(self):
        with patch.dict(os.environ, {"NYXID_TEST_MONGODB_CONTAINER": "owned-mongo",
                                    "NYXID_TEST_MONGODB_PORT": "29401"}), \
             patch.object(sys, "argv", ["ci_resources.py", "--mongodb", "local", "unused"]), \
             patch("mongodb_test_runtime.MongoTestRuntime") as runtime, \
             patch.object(ci_resources, "run", return_value=0) as run, \
             contextlib.redirect_stdout(io.StringIO()):
            runtime.return_value.preflight.return_value = {}
            self.assertEqual(ci_resources.main(), 0)
        runtime.assert_called_once_with(container="owned-mongo", port=29401)
        self.assertEqual(run.call_args.kwargs["health_check"], runtime.return_value.check)
        self.assertEqual(run.call_args.kwargs["health_interval"], 15)

    def test_cli_rejects_invalid_ports_before_execution(self):
        for port in ("bad", "0", "65536"):
            with self.subTest(port=port), \
                 patch.dict(os.environ, {"NYXID_TEST_MONGODB_PORT": port}), \
                 patch.object(sys, "argv", ["ci_resources.py", "--mongodb", "local", "unused"]), \
                 patch.object(ci_resources, "run") as run, \
                 contextlib.redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit) as result:
                    ci_resources.main()
                self.assertEqual(result.exception.code, 2)
            run.assert_not_called()

    def test_custom_container_and_port_are_preserved(self):
        from mongodb_test_runtime import MongoTestRuntime
        with patch("mongodb_test_runtime.docker_output", side_effect=['{"Running":true}', 'ready']) as execute:
            MongoTestRuntime(container="owned-mongo", port=29401).check()
        self.assertEqual(execute.call_args_list[0].args[:2], ("inspect", "owned-mongo"))
        self.assertEqual(execute.call_args_list[1].args[:5],
                         ("exec", "owned-mongo", "mongosh", "--port", "29401"))
        self.assertIn("!h.setName", execute.call_args_list[1].args[-1])

    def test_resource_measurements_have_explicit_units(self):
        from mongodb_test_runtime import MongoTestRuntime
        with patch("mongodb_test_runtime.command_output", return_value=
                   "VmRSS: 123 kB\nVmHWM: 456 kB\nVmSwap: 7 kB\nmongod_open_fds=51\n"):
            resources = MongoTestRuntime().resources()
        self.assertEqual(resources["rss_bytes"], 123 * 1024)
        self.assertEqual(resources["peak_rss_bytes"], 456 * 1024)
        self.assertEqual(resources["swap_bytes"], 7 * 1024)
        self.assertEqual(resources["open_fds"], 51)

    def test_stopped_container_reports_oom_and_does_not_retry(self):
        from mongodb_test_runtime import MongoTestRuntime
        with patch("mongodb_test_runtime.docker_output", return_value='{"Running":false,"OOMKilled":true,"ExitCode":137}') as probe:
            with self.assertRaisesRegex(RuntimeError, "oom_killed=True, exit_code=137"):
                MongoTestRuntime().check()
        self.assertEqual(probe.call_count, 1)

    def test_writable_primary_is_required(self):
        from mongodb_test_runtime import MongoTestRuntime
        for response in ("not ready", ""):
            with self.subTest(response=response), patch("mongodb_test_runtime.docker_output", side_effect=['{"Running":true}', response] * 3), \
                 patch("mongodb_test_runtime.sleep"):
                with self.assertRaisesRegex(RuntimeError, "writable replica-set primary"):
                    MongoTestRuntime().check()
        with patch("mongodb_test_runtime.docker_output", side_effect=['{"Running":true}', 'ready']):
            MongoTestRuntime().check()

    def test_probe_timeout_is_bounded_and_sanitized(self):
        from mongodb_test_runtime import docker_output, PROBE_TIMEOUT
        with patch("mongodb_test_runtime.subprocess.run", side_effect=subprocess.TimeoutExpired("sensitive", 5)) as execute:
            with self.assertRaisesRegex(RuntimeError, "unavailable or timed out"):
                docker_output("inspect", "nyxid-test-mongodb")
        self.assertEqual(execute.call_args.kwargs["timeout"], PROBE_TIMEOUT)

    def test_malformed_container_state_fails_closed(self):
        from mongodb_test_runtime import MongoTestRuntime
        for state in ("bad json", "[]", "null"):
            with self.subTest(state=state), patch("mongodb_test_runtime.docker_output", return_value=state), \
                 patch("mongodb_test_runtime.sleep"):
                with self.assertRaises(RuntimeError):
                    MongoTestRuntime().check()

    def test_transient_probe_failures_recover_and_reset_between_checks(self):
        from mongodb_test_runtime import MongoTestRuntime, RETRY_DELAY
        runtime = MongoTestRuntime()
        timeout = RuntimeError("test MongoDB probe unavailable or timed out")
        # A slow inspect, a slow mongosh, then success. The next incident gets
        # its own retry budget rather than inheriting the earlier failures.
        replies = [timeout, '{"Running":true}', timeout, '{"Running":true}', 'ready',
                   '{"Running":true}', timeout, '{"Running":true}', 'ready']
        with patch("mongodb_test_runtime.docker_output", side_effect=replies) as probe, \
             patch("mongodb_test_runtime.sleep") as delay:
            runtime.check()
            runtime.check()
        self.assertEqual(probe.call_count, 9)
        self.assertEqual([call.args for call in delay.call_args_list], [(RETRY_DELAY,)] * 3)

    def test_persistent_probe_failure_is_bounded_to_three_attempts(self):
        from mongodb_test_runtime import MongoTestRuntime, CHECK_ATTEMPTS
        with patch("mongodb_test_runtime.docker_output", side_effect=RuntimeError("probe timed out")) as probe, \
             patch("mongodb_test_runtime.sleep") as delay:
            with self.assertRaisesRegex(RuntimeError, "after 3 consecutive probes"):
                MongoTestRuntime().check()
        self.assertEqual(probe.call_count, CHECK_ATTEMPTS)
        self.assertEqual(delay.call_count, CHECK_ATTEMPTS - 1)

    def test_confirmed_exit_during_retry_fails_without_more_attempts(self):
        from mongodb_test_runtime import MongoTestRuntime
        with patch("mongodb_test_runtime.docker_output", side_effect=[
                RuntimeError("probe timed out"), '{"Running":false,"OOMKilled":true,"ExitCode":137}'
             ]) as probe, patch("mongodb_test_runtime.sleep") as delay:
            with self.assertRaisesRegex(RuntimeError, "oom_killed=True, exit_code=137"):
                MongoTestRuntime().check()
        self.assertEqual(probe.call_count, 2)
        delay.assert_called_once()

    def test_overlapping_checks_never_launch_parallel_probes(self):
        from mongodb_test_runtime import MongoTestRuntime
        runtime = MongoTestRuntime()
        first_probe = threading.Event()
        release = threading.Event()
        calls = []
        def probe(*args):
            calls.append(args[0])
            if len(calls) == 1:
                first_probe.set()
                self.assertTrue(release.wait(2))
            return '{"Running":true}' if args[0] == "inspect" else 'ready'
        errors = []
        def check():
            try:
                runtime.check()
            except BaseException as error:
                errors.append(error)
        with patch("mongodb_test_runtime.docker_output", side_effect=probe):
            first = threading.Thread(target=check)
            second = threading.Thread(target=check)
            first.start()
            try:
                self.assertTrue(first_probe.wait(2))
                second.start()
                self.assertEqual(calls, ["inspect"])
            finally:
                release.set()
                first.join(2)
                if second.ident is not None:
                    second.join(2)
        self.assertEqual(errors, [])
        self.assertFalse(first.is_alive())
        self.assertFalse(second.is_alive())
        self.assertEqual(calls, ["inspect", "exec", "inspect", "exec"])

    def test_stale_reports_are_removed_before_database_setup(self):
        workflow = (SCRIPT.parents[1] / "workflows/backend-tests.yml").read_text()
        run_job = workflow.split("  run:\n", 1)[1].split("  report:\n", 1)[0]
        self.assertLess(run_job.index("Discard reports"), run_job.index("Start transaction-capable MongoDB"))
        self.assertIn("rm -f target/nextest/ci/junit.xml shard-evidence/junit.xml", run_job)
        for label in ("billing-smoke", "backend-test", "coverage-test"):
            self.assertIn(f"ci_resources.py --mongodb {label}", workflow)


if __name__ == "__main__":
    unittest.main()
