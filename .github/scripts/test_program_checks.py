"""Exercise the command boundaries without downloading verification tools."""

import json
import os
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / "scripts"
CRATE = Path("crates/nyxid-programs")
sys.path.insert(0, str(SCRIPTS))
import check_programs_proofs as proofs


class ProgramChecks(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.work = Path(directory.name)

    def test_both_commands_identify_their_own_checkout(self):
        subprocess.run(["git", "init", "-q", self.work], check=True)
        own = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
        env = dict(os.environ, GIT_DIR=str(self.work / ".git"), GIT_WORK_TREE=str(self.work),
                   GIT_INDEX_FILE=str(self.work / "index"), GIT_CONFIG_COUNT="1",
                   GIT_CONFIG_KEY_0="core.bare", GIT_CONFIG_VALUE_0="true",
                   GIT_OBJECT_DIRECTORY=str(self.work / ".git/objects"), CHECK_COMMIT="0" * 40)
        for name in ("rules", "prove"):
            result = subprocess.run([SCRIPTS / name], env=env, cwd=self.work, capture_output=True, text=True)
            self.assertEqual(result.returncode, 1)
            self.assertIn(f"CHECK_COMMIT does not match HEAD {own}", result.stderr)
            self.assertNotIn("status=passed", result.stdout)

    def test_scripts_in_a_subdirectory_cannot_certify_parent(self):
        subprocess.run(["git", "init", "-q", self.work], check=True)
        scripts = self.work / "nested/scripts"
        scripts.mkdir(parents=True)
        for name in ("rules", "openchrono.py"):
            shutil.copy(SCRIPTS / name, scripts)
        result = subprocess.run([scripts / "rules"], capture_output=True, text=True)
        self.assertIn("root of the checked Git worktree", result.stderr)

    def boundary(self):
        return subprocess.run(["bash", SCRIPTS / "check-rci-backend-boundary.sh"], cwd=self.work,
                              env=dict(os.environ, PATH=str(self.work) + os.pathsep + os.environ["PATH"],
                                       RIPGREP_CONFIG_PATH=str(self.work / "rg.conf")),
                              capture_output=True, text=True)

    def tool(self, name, body):
        path = self.work / name
        path.write_text("#!/bin/sh\n" + body + "\n")
        path.chmod(0o700)

    def sources(self):
        self.tool("cargo", "exit 0")
        for crate in ("backend", "nyxid-core"):
            (self.work / crate / "src").mkdir(parents=True)
            (self.work / crate / "Cargo.toml").touch()
        (self.work / "rg.conf").write_text("--broken-personal-option\n")

    @unittest.skipUnless(shutil.which("rg"), "real ripgrep required")
    def test_unreadable_source_fails_with_search_diagnostic(self):
        self.sources()
        source = self.work / "backend/Cargo.toml"
        source.chmod(0)
        if os.access(source, os.R_OK):  # Privileged test processes can read mode 000.
            source.unlink()
        result = self.boundary()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("backend/Cargo.toml", result.stderr)

    @unittest.skipUnless(shutil.which("rg"), "real ripgrep required")
    def test_broken_user_configuration_cannot_hide_a_match(self):
        self.sources()
        (self.work / "backend/src/lib.rs").write_text("use nyxid_crypto;\n")
        result = self.boundary()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("nyxid_crypto", result.stdout)
        self.assertNotIn("broken-personal-option", result.stderr)

    def test_failed_search_never_counts_as_no_matches(self):
        self.sources()
        self.tool("rg", 'echo "configuration failed" >&2; exit 2')
        result = self.boundary()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("configuration failed", result.stderr)
        self.tool("rg", "exit 1")
        self.tool("grep", "exit 2")
        self.assertNotEqual(self.boundary().returncode, 0)
        self.tool("grep", "exit 1")
        self.assertEqual(self.boundary().returncode, 0)

    def prove(self, incorrect_id=False):
        manifest = self.work / CRATE / "proof-controls.json"
        manifest.parent.mkdir(parents=True)
        shutil.copytree(ROOT / CRATE / "src", manifest.parent / "src")
        charge = json.loads((ROOT / CRATE / manifest.name).read_text())["proof_controls"][0]
        manifest.write_text(json.dumps({"proof_controls": [charge]}))

        def verify(command, **kwargs):
            # Change the public list after validation and before running the tool.
            charge["id"] = "not_in_snapshot"
            manifest.write_text(json.dumps({"proof_controls": [charge]}))
            work = command[-1]
            (work / "coverage.json").write_text(json.dumps(
                {"rules": ["program_rules::budget::charge"], "lemmas": []}))
            proofs.challenge(work)
            if incorrect_id:
                (work / "controls.json").write_text('["different"]')

        def tool(command, **kwargs):
            if command[0] == "scripts/verify-programs.sh":
                return verify(command)
            config = command[command.index("--root") + 1] / command[-1]
            names = [c["id"] for c in json.loads(config.read_text())["proof_controls"]]
            (self.work / "seen").write_text(",".join(names))
            return subprocess.CompletedProcess(command, 0, json.dumps(
                {"status": "passed", "results": {"proof_controls": {"controls_verified": len(names)}}}))

        old = Path.cwd()
        self.addCleanup(os.chdir, old)
        os.chdir(self.work)
        with patch("openchrono.run_check"), patch("subprocess.run", side_effect=tool), \
                patch("subprocess.check_output", return_value='{"packages": []}'):
            return runpy.run_path(str(SCRIPTS / "prove"))["prove"](self.work / "openchrono")

    def test_control_list_is_snapshotted(self):
        self.assertIn("rejected=1:charge", self.prove())
        self.assertEqual((self.work / "seen").read_text(), "charge")

    def test_repeated_key_cannot_hide_a_control(self):
        path = self.work / "proof-controls.json"
        for text, key in [('{"proof_controls": [{"id": "a"}], "proof_controls": []}', "proof_controls"),
                          ('{"proof_controls": [{"id": "a", "replace": "x", "replace": "y"}]}', "replace")]:
            path.write_text(text)
            with self.subTest(key=key), self.assertRaisesRegex(SystemExit, f"Duplicate key in {path.name}: {key}"):
                proofs.read_controls(path)

    def test_both_readers_of_the_control_list_refuse_a_repeated_key(self):
        text = '{"proof_controls": [{"id": "a"}], "proof_controls": []}'
        for crate in ("list/crate", CRATE):
            (self.work / crate / "src").mkdir(parents=True)
            (self.work / crate / "proof-controls.json").write_text(text)
        (self.work / "copy").mkdir()
        self.addCleanup(os.chdir, Path.cwd())
        os.chdir(self.work)
        prove = runpy.run_path(str(SCRIPTS / "prove"))["prove"]
        for name, read in [("challenge", lambda: proofs.challenge(self.work / "list")),
                           ("prove", lambda: prove(self.work / "copy/openchrono"))]:
            with self.subTest(name=name), patch("subprocess.run", side_effect=AssertionError("ran a tool")), \
                    self.assertRaisesRegex(SystemExit, "Duplicate key in proof-controls.json: proof_controls"):
                read()

    def test_equal_count_wrong_name_is_rejected(self):
        with self.assertRaisesRegex(SystemExit, "different"):
            self.prove(incorrect_id=True)

    def test_controls_cannot_change_contracts_or_ghost_code(self):
        for name, file, find in [
            ("requires", "budget", "balances.len() == costs.len() + 1"),
            ("ensures", "budget", "sum is Some <==> used + cost <= limit"),
            ("invariant", "schedule", "i <= calls.len(), i <= 50"),
            ("decreases", "schedule", "decreases 8 - count"),
            ("spec", "budget", "total(costs, n - 1) + costs[n - 1]"),
            ("proof", "budget", "assert(accounted(balances[n - 1]"),
        ]:
            text = (ROOT / CRATE / f"src/rules/{file}.rs").read_text()
            with self.subTest(name=name):
                self.assertEqual(text.count(find), 1)
                with self.assertRaisesRegex(SystemExit, name + ":"):
                    proofs.check_edit({"id": name, "find": find, "replace": "false"}, text)

    def test_edit_adds_only_plain_code(self):
        for name, file, find, replacement in [
            ("next", "schedule", "let mut wait_end = 0usize;",
             "let mut wait_end = 0usize; use crate::schedule::settled as parked;"),
            ("position", "schedule", "marker.position\n}",
             "proof_decl!{ assert_by(false, {}); } marker.position\n}"),
            ("position", "schedule", "marker.position\n}", "let marker = marker; marker.position\n}"),
            ("position", "schedule", "marker.position\n}", "return marker.position;\n}"),
        ]:
            text = (ROOT / CRATE / f"src/rules/{file}.rs").read_text()
            with self.subTest(name=name):
                self.assertEqual(text.count(find), 1)
                with self.assertRaisesRegex(SystemExit, name + ": an edit adds no "):
                    proofs.check_edit({"id": name, "find": find, "replace": replacement}, text)

    def test_replacement_cannot_add_a_contract_or_hide_one(self):
        text = (ROOT / CRATE / "src/rules/budget.rs").read_text()
        for replacement in ["#[cfg_attr(verus_only, verus_spec(ensures true))] false",
                            "false } proof fn planted() {", "false /*", "true //"]:
            with self.subTest(replacement=replacement), self.assertRaisesRegex(SystemExit, "charge:"):
                proofs.check_edit({"id": "charge", "find": "cost > limit - used",
                                   "replace": replacement}, text)
