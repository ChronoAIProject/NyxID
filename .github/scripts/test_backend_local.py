"""Local backend runner contracts, using fake processes and no Docker daemon."""

import contextlib
import importlib.util
import io
import json
from pathlib import Path
import subprocess
import tempfile
import tomllib
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch
import xml.etree.ElementTree as ET


SOURCE = Path(__file__).resolve().parents[2] / "scripts/backend-tests.py"
SPEC = importlib.util.spec_from_file_location("backend_local", SOURCE)
local = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(local)


def inventory(names=("first",)):
    return {"rust-suites": {"nyxid::bin/nyxid-server": {"testcases": {
        name: {"ignored": False, "filter-match": {"status": "matches"}}
        for name in names
    }}}}


def write_junit(path, cases):
    path.parent.mkdir(parents=True, exist_ok=True)
    root = ET.Element("testsuites")
    suite = ET.SubElement(root, "testsuite")
    for binary, name, children in cases:
        case = ET.SubElement(suite, "testcase", classname=binary, name=name, time="1.5")
        for tag in children:
            ET.SubElement(case, tag)
    ET.ElementTree(root).write(path)


class BackendLocalEvidenceTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        self.junit = self.root / "junit.xml"
        self.binary = "nyxid::bin/nyxid-server"
        self.identities = [(self.binary, "first", False), (self.binary, "second", False),
                           (self.binary, "ignored", True)]

    def test_inventory_retains_binary_and_ignore_identity_and_filter(self):
        source = inventory()
        tests = source["rust-suites"][self.binary]["testcases"]
        tests["ignored"] = {"ignored": True, "filter-match": {"status": "matches"}}
        tests["outside"] = {"ignored": False, "filter-match": {"status": "mismatch"}}
        source["rust-suites"]["adapter"] = {"testcases": {"first": tests["first"]}}
        self.assertEqual(local.inventory_identities(source), [
            ("adapter", "first", False), (self.binary, "first", False),
            (self.binary, "ignored", True),
        ])

    def test_exact_inventory_passes_with_reported_retries(self):
        write_junit(self.junit, [(self.binary, "first", ["flakyFailure", "flakyError", "system-out"]),
                                 (self.binary, "second", ["system-err"])])
        report = ET.parse(self.junit)
        report.find(".//flakyFailure").set("time", "0.25")
        report.find(".//flakyError").set("time", "0.75")
        report.write(self.junit)
        result = local.summarize("scoped", 'NYXID_FIXTURE_METRIC {"schema_ms":125.5}\n',
                                 4.25, self.junit, self.identities)
        self.assertEqual(result["tests"], 2)
        self.assertEqual(result["retries"], 2)
        self.assertEqual(result["fixture_schema_ms"], 125.5)
        self.assertEqual(result["test_seconds_including_setup"], 4)
        self.assertEqual(result["wall_seconds"], 4.25)

    def test_missing_duplicate_unknown_or_wrong_binary_tests_cannot_pass(self):
        normal = (self.binary, "first", [])
        for cases in ([normal], [normal, normal],
                      [normal, (self.binary, "unknown", [])],
                      [normal, ("wrong-binary", "second", [])]):
            with self.subTest(cases=cases):
                write_junit(self.junit, cases)
                with self.assertRaisesRegex(RuntimeError, "identities differ"):
                    local.summarize("scoped", "", 1, self.junit, self.identities)

    def test_uninstrumented_domains_do_not_claim_zero_fixture_time(self):
        write_junit(self.junit, [(self.binary, "first", []), (self.binary, "second", [])])
        result = local.summarize("scoped", "", 4, self.junit, self.identities)
        self.assertEqual(result["tests"], 2)
        self.assertEqual(result["fixture_records"], [])
        self.assertIsNone(result["fixture_schema_ms"])

    def test_nonpassing_or_unknown_junit_results_cannot_pass(self):
        for tag in ("failure", "error", "skipped", "rerunFailure", "unexpected"):
            with self.subTest(tag=tag):
                write_junit(self.junit, [(self.binary, "first", [tag]), (self.binary, "second", [])])
                with self.assertRaisesRegex(RuntimeError, "non-passing"):
                    local.summarize("scoped", "", 1, self.junit, self.identities)

    def test_pool_runs_require_fixture_measurements(self):
        name = "handlers::service_pool_proxy_tests::route"
        write_junit(self.junit, [(self.binary, name, [])])
        with self.assertRaisesRegex(RuntimeError, "fixture metrics missing"):
            local.summarize("full", "ordinary output", 1, self.junit, [(self.binary, name, False)])

    def test_fixture_records_parse_multiple_measurements_and_reject_corruption(self):
        output = ('ordinary log\nNYXID_FIXTURE_METRIC {"schema_ms":2}\n'
                  'prefix NYXID_FIXTURE_METRIC {"schema_ms":3}\n')
        self.assertEqual(local.fixture_records(output), [{"schema_ms": 2}, {"schema_ms": 3}])
        for payload in ("broken", '{"schema_ms":2} trailing',
                        '{"schema_ms":2} {"schema_ms":3}',
                        '\x1b[33m{"schema_ms":2}\x1b[0m trailing',
                        '\x1b[33m{"schema_ms":\x1b[0m'):
            with self.subTest(payload=payload), self.assertRaises(ValueError):
                local.fixture_records("NYXID_FIXTURE_METRIC " + payload)

    def test_fixture_records_accept_nextest_color_resets_without_losing_measurements(self):
        output = ('ordinary log\n'
                  'NYXID_FIXTURE_METRIC {"mode":"full","schema_ms":2}\x1b[0m\n'
                  '\x1b[1;32mprefix NYXID_FIXTURE_METRIC '
                  '{"mode":"full","schema_ms":3}\x1b[0m\n')
        self.assertEqual(local.fixture_records(output), [
            {"mode": "full", "schema_ms": 2}, {"mode": "full", "schema_ms": 3},
        ])

    def test_database_events_count_only_matching_test_namespace_and_messages(self):
        def event(message, namespace):
            return json.dumps({"msg": message, "attr": {"namespace": namespace}})
        log = "\n".join([
            "not JSON", event("createCollection", "nyxid_test_pool.users"),
            event("Index build: done building", "nyxid_test_pool.users"),
            event("Index build: done building", "nyxid_test_pool.users"),
            event("createCollection", "production.users"),
            event("createCollection", "admin.system"),
            event("dropCollection", "nyxid_test_pool.users"),
            json.dumps({"msg": "createCollection"}),
        ])
        self.assertEqual(local.database_events(log), {
            "collection_creation_events": 1, "index_build_events": 2,
        })

    def test_resource_peaks_ignore_events_without_mongodb_measurements(self):
        log = self.root / "resources.jsonl"
        log.write_text("\n".join(json.dumps(row) for row in [
            {"event": "start"}, {"test_mongodb": {"rss_bytes": 20, "open_fds": 40}},
            {"test_mongodb": {"rss_bytes": 10, "open_fds": 50, "swap_bytes": None}},
        ]))
        self.assertEqual(local.resource_peaks(log), {
            "rss_bytes": 20, "peak_rss_bytes": None, "swap_bytes": None, "open_fds": 50,
        })


class BackendLocalLifecycleTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()
        config = self.root / ".config/nextest.toml"
        config.parent.mkdir()
        self.repository_config = (SOURCE.parents[1] / ".config/nextest.toml").read_text()
        config.write_text(self.repository_config)

    def test_invalid_arguments_fail_before_starting_docker(self):
        for args in (["--test-threads", "0"], ["--port", "0"], ["--port", "65536"],
                     ["--container", "borrowed"], ["--benchmark", "--tier", "full"],
                     ["--benchmark", "--container", "borrowed", "--port", "29401"]):
            with self.subTest(args=args), contextlib.redirect_stderr(io.StringIO()):
                with self.assertRaises(SystemExit) as result:
                    local.arguments(args)
                self.assertEqual(result.exception.code, 2)
        args = local.arguments(["--container", "borrowed", "--port", "29401"])
        self.assertEqual(args.port, 29401)

    def test_schema_selection_includes_restart_at_every_write_migrations(self):
        self.assertIn("test(db::startup_migration_tests::)", local.FILTERS["schema"])
        for domain in ("db::tests::", "db::index_tests::", "db::schema::tests::", "startup_signal_tests::"):
            self.assertIn(f"test({domain})", local.FILTERS["schema"])

    def test_docker_published_listening_and_advertised_ports_agree(self):
        with patch.object(local, "checked") as checked:
            local.start_database("owned", 29401, "mongo-pinned")
        launch, initialize = [call.args[0] for call in checked.call_args_list]
        self.assertEqual(launch[launch.index("--publish") + 1], "127.0.0.1:29401:29401")
        self.assertEqual(launch[launch.index("--port") + 1], "29401")
        self.assertIn("mongo-pinned", launch)
        self.assertEqual(initialize[initialize.index("--port") + 1], "29401")
        self.assertIn('host:"127.0.0.1:29401"', initialize[-1])
        self.assertEqual(checked.call_args_list[1].kwargs["timeout"], 5)

    def test_empty_selection_does_not_start_or_inspect_docker(self):
        source = {"rust-suites": {}}
        with patch.object(local, "ROOT", self.root), \
             patch.object(local, "checked", return_value=SimpleNamespace(stdout=json.dumps(source))), \
             patch.object(local.subprocess, "run") as execute:
            with self.assertRaisesRegex(RuntimeError, "no ordinary tests"):
                local.main(["--output", str(self.root / "empty-selection")])
        execute.assert_not_called()

    def test_database_readiness_retries_are_bounded(self):
        error = subprocess.TimeoutExpired("probe", 5)
        with patch.object(local, "checked", side_effect=[Mock(), *([error] * 60)]) as checked, \
             patch.object(local.time, "sleep") as sleep:
            with self.assertRaisesRegex(RuntimeError, "did not become primary"):
                local.start_database("owned", 29401, "mongo-pinned")
        self.assertEqual(checked.call_count, 61)
        self.assertEqual(sleep.call_count, 60)

    def test_preserve_removes_only_owned_containers_even_when_logging_times_out(self):
        for owned in (False, True):
            with self.subTest(owned=owned), \
                 patch.object(local.subprocess, "run", side_effect=[
                     Mock(returncode=0), subprocess.TimeoutExpired("logs", 15), Mock(returncode=0)]) as execute:
                with self.assertRaises(subprocess.TimeoutExpired):
                    local.preserve_database("owned", self.root / "logs", owned)
            self.assertEqual(execute.call_count, 3 if owned else 2)
            self.assertEqual(execute.call_args_list[0].args[0],
                             ["docker", "inspect", "owned", "--format", "{{json .State}}"])
            self.assertTrue((self.root / "logs.state.json").exists())
            if owned:
                self.assertEqual(execute.call_args.args[0], ["docker", "rm", "--force", "--volumes", "owned"])

    def run_fake(self, benchmark=False, failure=False, borrowed=False, startup_failure=False):
        junit = self.root / "target/nextest/ci/junit.xml"
        junit.parent.mkdir(parents=True)
        junit.write_text("stale report")
        output = self.root / "evidence"
        runtime = Mock()
        runtime.preflight.return_value = {"version": "8.0"}
        list_result = SimpleNamespace(stdout=json.dumps(inventory()))
        executed = []

        def execute(command, **kwargs):
            if command[:2] == ["docker", "inspect"]:
                return SimpleNamespace(returncode=0 if failure or startup_failure else 1)
            config = Path(command[command.index("--config-file") + 1])
            parsed = tomllib.loads(config.read_text())
            report = Path(parsed["store"]["dir"]) / "ci/junit.xml"
            self.assertTrue(report.is_relative_to(output))
            self.assertFalse(report.exists(), "stale JUnit reached the execution command")
            env = kwargs["env"]
            executed.append((command, env))
            self.assertEqual(env["NYXID_TEST_MONGODB_PORT"], "29401")
            self.assertIn(":29401/?replicaSet=rs0", env["NYXID_TEST_DATABASE_URL"])
            if failure:
                return SimpleNamespace(returncode=125)
            write_junit(report, [("nyxid::bin/nyxid-server", "first", [])])
            kwargs["stdout"].write('NYXID_FIXTURE_METRIC {"schema_ms":10,"setup_ms":12,"inventory_ms":1}\n')
            samples = output / "nyxid-ci-resources"
            samples.mkdir(exist_ok=True)
            mode = env["NYXID_TEST_POOL_SCHEMA"]
            (samples / f"local-{mode}.jsonl").write_text('{"test_mongodb":{"open_fds":12}}\n')
            return SimpleNamespace(returncode=0)

        def preserve(container, destination, owned):
            destination.write_text("")

        patches = [patch.object(local, "ROOT", self.root),
                   patch.object(local, "checked", return_value=list_result),
                   patch.object(local, "MongoTestRuntime", return_value=runtime),
                   patch.object(local, "start_database", side_effect=(
                       RuntimeError("startup exploded") if startup_failure else None)),
                   patch.object(local, "preserve_database", side_effect=preserve),
                   patch.object(local.subprocess, "run", side_effect=execute)]
        with contextlib.ExitStack() as stack:
            mocks = [stack.enter_context(patch) for patch in patches]
            stack.enter_context(contextlib.redirect_stdout(io.StringIO()))
            args = ["--tier", "schema", "--port", "29401", "--output", str(output)]
            if benchmark:
                args += ["--benchmark", "--filter", "test(first)"]
            if borrowed:
                args += ["--container", "borrowed-mongo"]
            if startup_failure:
                with self.assertRaisesRegex(RuntimeError, "startup exploded"):
                    local.main(args)
            elif failure:
                with self.assertRaisesRegex(RuntimeError, "execution failed \\(125\\)"):
                    local.main(args)
            else:
                self.assertEqual(local.main(args), 0)
        return output, executed, mocks

    def test_benchmark_reuses_inventory_but_starts_fresh_database_each_mode(self):
        output, executed, mocks = self.run_fake(benchmark=True)
        self.assertEqual(mocks[1].call_count, 1, "build/list should be shared by both modes")
        self.assertIsNone(mocks[1].call_args.kwargs["timeout"])
        self.assertEqual(mocks[3].call_count, 2)
        self.assertEqual(mocks[4].call_count, 2)
        self.assertEqual([env["NYXID_TEST_POOL_SCHEMA"] for _, env in executed], ["full", "scoped"])
        result = json.loads((output / "results.json").read_text())
        self.assertEqual(len({mode["identity_sha256"] for mode in result["modes"]}), 1)
        self.assertEqual([mode["mongodb_sampled_peaks"]["open_fds"] for mode in result["modes"]], [12, 12])

    def test_runner_retains_requested_concurrency_and_emits_each_attempt_once(self):
        output, executed, mocks = self.run_fake()
        command, env = executed[0]
        self.assertNotIn("--no-capture", command)
        self.assertEqual(command[command.index("--test-threads") + 1], "2")
        for option in ("--success-output", "--failure-output"):
            self.assertEqual(command.count(option), 1)
            self.assertEqual(command[command.index(option) + 1], "immediate")
        self.assertIn("--no-output-indent", command)

    def test_generated_config_retains_every_repository_override_and_isolates_store(self):
        output, executed, mocks = self.run_fake()
        generated = tomllib.loads((output / "nextest.toml").read_text())
        self.assertEqual(generated.pop("store"), {"dir": str(output / "nextest")})
        self.assertEqual(generated, tomllib.loads(self.repository_config))
        self.assertEqual((self.root / "target/nextest/ci/junit.xml").read_text(), "stale report")
        self.assertTrue((output / "scoped.xml").exists())
        self.assertIn("first", (output / "scoped.xml").read_text())

    def test_database_startup_failure_preserves_owned_container_diagnostics(self):
        output, executed, mocks = self.run_fake(startup_failure=True)
        self.assertFalse(executed)
        self.assertFalse((output / "scoped.xml").exists())
        self.assertEqual(mocks[4].call_args.args[1:], (output / "remaining-mongodb.log", True))

    def test_borrowed_container_failure_preserves_diagnostics_without_removal(self):
        output, executed, mocks = self.run_fake(failure=True, borrowed=True)
        mocks[3].assert_not_called()
        self.assertEqual(mocks[4].call_args.args,
                         ("borrowed-mongo", output / "remaining-mongodb.log", False))

    def test_database_failure_preserves_diagnostics_without_reusing_old_report(self):
        output, executed, mocks = self.run_fake(failure=True)
        self.assertEqual(len(executed), 1)
        self.assertFalse((output / "scoped.xml").exists())
        self.assertFalse((output / "results.json").exists())
        self.assertEqual(mocks[4].call_count, 1)
        self.assertEqual(mocks[4].call_args.args[1:], (output / "remaining-mongodb.log", True))


if __name__ == "__main__":
    unittest.main()
