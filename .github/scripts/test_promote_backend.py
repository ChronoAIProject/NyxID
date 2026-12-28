import json
import os
import tempfile
import unittest
from pathlib import Path
from unittest.mock import Mock, patch

from ci_gate_reuse import strict_load_workflow
from promote_backend import SERVER_COPY, dev_digest, main, prepare, promoted_recipe


MAIN = "a" * 40
DEV = "b" * 40
ROLLUP = "e" * 40
TREE = "c" * 40
HASH = "d" * 64
IMAGE = "ghcr.io/o/nyxid/backend"
RUN = {
    "id": 71, "head_sha": DEV, "event": "push", "head_branch": "dev",
    "repository": {"full_name": "O/R"}, "head_repository": {"full_name": "O/R"},
    "path": ".github/workflows/publish-dev-images.yml", "run_attempt": 2, "run_number": 3,
    "status": "completed", "conclusion": "success",
}
RECORD = {"name": "dev-backend-2-" + HASH, "expired": False}
CONFIG = {
    "os": "linux", "architecture": "amd64",
    "config": {"Labels": {"org.opencontainers.image.revision": DEV},
               "Env": ["NYXID_GIT_HASH=" + DEV[:12]]},
}
MANIFEST = {"mediaType": "application/vnd.oci.image.manifest.v1+json", "digest": "sha256:" + HASH}


def runs_of(commit):
    return ("repos/O/R/actions/workflows/publish-dev-images.yml/runs"
            f"?event=push&branch=dev&head_sha={commit}&per_page=100")


def github(runs, artifacts, history=()):
    return {
        runs_of(DEV): {"workflow_runs": runs},
        runs_of(ROLLUP): {"workflow_runs": []},
        "repos/O/R/actions/runs/71/artifacts?per_page=100": {"artifacts": artifacts},
        "repos/O/R/commits?sha=dev&per_page=100": list(history),
    }.__getitem__


def dev_commit(sha, tree, *parents):
    return {"sha": sha, "commit": {"tree": {"sha": tree}}, "parents": [{"sha": parent} for parent in parents]}


class BackendPromotionTests(unittest.TestCase):
    def test_rollup_reuses_only_server_and_pins_verified_digest(self):
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, RUNNER_TEMP=tmp), patch(
            "promote_backend.subprocess.check_output",
            side_effect=[f"{MAIN} {TREE} parent {DEV}", TREE, json.dumps({"image": CONFIG, "manifest": MANIFEST})]
        ) as command:
            prepare("O/R", MAIN, github([RUN], [RECORD]))
            reference = f"{IMAGE}@sha256:{HASH}"
            self.assertIn(reference, command.call_args.args[0])
            recipe = Path(tmp, "Dockerfile.backend").read_text()
            replacement = f"COPY --from={reference} /usr/local/bin/nyxid-server /usr/local/bin/nyxid-server"
            self.assertIn(replacement, recipe)
            self.assertNotIn("--from=builder ", recipe)
            self.assertEqual(recipe.replace(replacement, SERVER_COPY), Path("backend/Dockerfile").read_text())

    def test_rollup_commit_reuses_the_merge_that_brought_its_tree_to_dev(self):
        history = [dev_commit("f" * 40, "9" * 40, "1" * 40, ROLLUP), dev_commit(DEV, TREE, "1" * 40, ROLLUP),
                   dev_commit(ROLLUP, TREE, "1" * 40)]
        with tempfile.TemporaryDirectory() as tmp, patch.dict(os.environ, RUNNER_TEMP=tmp), patch(
            "promote_backend.subprocess.check_output",
            side_effect=[f"{MAIN} {TREE} parent {ROLLUP}", TREE, json.dumps({"image": CONFIG, "manifest": MANIFEST})]
        ):
            prepare("O/R", MAIN, github([RUN], [RECORD], history))
            self.assertIn(f"{IMAGE}@sha256:{HASH}", Path(tmp, "Dockerfile.backend").read_text())

    def test_only_a_merge_of_the_same_commit_and_tree_counts(self):
        for item in (dev_commit(DEV, "9" * 40, "1" * 40, ROLLUP), dev_commit(DEV, TREE, "1" * 40, "2" * 40),
                     dev_commit(DEV, TREE, ROLLUP, "2" * 40), dev_commit(DEV, TREE, ROLLUP)):
            with self.subTest(item=item), patch("promote_backend.subprocess.check_output",
                                                side_effect=[f"{MAIN} {TREE} parent {ROLLUP}", TREE]) as command:
                with self.assertRaises(ValueError):
                    prepare("O/R", MAIN, github([RUN], [RECORD], [item]))
                self.assertEqual(command.call_count, 2)

    def test_missing_merge_parent_or_unequal_tree_skips_registry(self):
        for head in (f"{MAIN} {TREE} parent", f"{MAIN} {TREE} parent {DEV}", f"{DEV} {TREE} parent {DEV}"):
            with self.subTest(head=head), patch("promote_backend.subprocess.check_output",
                                                side_effect=[head, "different"]):
                api = Mock()
                with self.assertRaises(ValueError):
                    prepare("O/R", MAIN, api)
                api.assert_not_called()

    def test_requires_trusted_successful_dev_push(self):
        for changes in (
            {"event": "workflow_dispatch"}, {"head_branch": "main"}, {"head_sha": MAIN},
            {"repository": {"full_name": "fork/R"}}, {"head_repository": {"full_name": "fork/R"}},
            {"status": "in_progress"}, {"conclusion": "failure"}, {"path": "other.yml"},
        ):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                dev_digest(github([{**RUN, **changes}], [RECORD]), "O/R", DEV)
        with self.assertRaises(ValueError):
            dev_digest(github([RUN, dict(RUN, run_number=4, conclusion="cancelled")], [RECORD]), "O/R", DEV)

    def test_requires_exactly_one_unexpired_digest_from_successful_attempt(self):
        for records in ([], [RECORD, RECORD], [dict(RECORD, expired=True)],
                        [dict(RECORD, name="dev-backend-1-" + HASH)],
                        [dict(RECORD, name="dev-backend-2-invalid")]):
            with self.subTest(records=records), self.assertRaises(ValueError):
                dev_digest(github([RUN], records), "O/R", DEV)

    def test_image_identity_and_copy_contract(self):
        for config in (
            dict(CONFIG, architecture="arm64"), dict(CONFIG, os="windows"),
            dict(CONFIG, config=dict(CONFIG["config"], Env=["NYXID_GIT_HASH=" + MAIN[:12]])),
            dict(CONFIG, config=dict(CONFIG["config"], Labels={})),
            dict(CONFIG, config=dict(CONFIG["config"], Labels={"org.opencontainers.image.revision": MAIN})),
        ):
            responses = [f"{MAIN} {TREE} parent {DEV}", TREE, json.dumps({"image": config, "manifest": MANIFEST})]
            with self.subTest(config=config), tempfile.TemporaryDirectory() as tmp, \
                    patch.dict(os.environ, GITHUB_REPOSITORY="O/R", GITHUB_SHA=MAIN, RUNNER_TEMP=tmp,
                               GITHUB_OUTPUT=str(Path(tmp, "out"))), \
                    patch("promote_backend.GitHubApi", return_value=github([RUN], [RECORD])), \
                    patch("promote_backend.subprocess.check_output", side_effect=responses):
                main()
                self.assertFalse(Path(tmp, "out").exists())
                self.assertFalse(Path(tmp, "Dockerfile.backend").exists())
        with self.assertRaises(ValueError):
            promoted_recipe("COPY new-server /app", IMAGE, "sha256:" + HASH)

    def test_build_inputs_and_release_boundaries(self):
        def workflow(name):
            return strict_load_workflow(Path(".github/workflows", name).read_text())["jobs"]

        main = workflow("publish-images.yml")
        dev = workflow("build-dev-images.yml")
        action = strict_load_workflow(Path(".github/scripts/build-platform/action.yml").read_text())
        steps = {s.get("id"): s for s in action["runs"]["steps"]}
        source = steps["build"]["with"]
        dev_build, = [s["with"] for s in dev["build"]["steps"] if s.get("id") == "build"]
        for settings in (source, steps["promote"]["with"], dev_build):
            self.assertEqual(settings["context"], ".")
            self.assertNotIn("target", settings)
            self.assertFalse(settings["provenance"])
            self.assertIn("NYXID_GIT_HASH=", settings["build-args"])
        self.assertEqual(source["file"], "${{ inputs.file }}")
        self.assertEqual(source["platforms"], "${{ inputs.platform }}")
        self.assertIn("${{ inputs.build-args }}", source["build-args"])
        self.assertEqual(dev_build["file"], "${{ matrix.file }}")
        self.assertEqual(dev_build["platforms"], "linux/amd64")
        self.assertIn("${{ matrix.cargo_build_args }}", dev_build["build-args"])
        self.assertIn("org.opencontainers.image.revision=${{ github.sha }}", dev_build["labels"])
        for job in (dev["build"], main["build-amd64"], main["build"]):
            matrix = job["strategy"]["matrix"]
            backend, = [entry for entry in matrix["include"] if entry.get("component") == "backend"]
            self.assertEqual(backend["file"], "backend/Dockerfile")
            self.assertEqual(backend["cargo_build_args"], "CARGO_BUILD_JOBS=4")
            self.assertNotIn("frontend_build_args", backend)
        recipe = Path("backend/Dockerfile").read_text()
        self.assertNotIn("NYXID_GIT_HASH", recipe.split("AS credential-builder")[0])
        self.assertNotIn("CRASH_ARTIFACT_ID", recipe)
        self.assertIn("ENV SOURCE_COMMIT=${NYXID_GIT_HASH}", recipe)
        self.assertIn("ENV NYXID_GIT_HASH=${NYXID_GIT_HASH}", recipe)
        for condition in ("inputs.component == 'backend'", "inputs.platform == 'linux/amd64'",
                          "github.event_name == 'push'", "github.ref == 'refs/heads/main'"):
            self.assertIn(condition, steps["dev"]["if"])
        self.assertTrue(steps["dev"]["continue-on-error"])
        self.assertTrue(steps["promote"]["continue-on-error"])
        self.assertEqual(steps["repackaged"]["if"], "steps.promote.outcome == 'success'")
        self.assertEqual(steps["build"]["if"], "steps.repackaged.outputs.digest == ''")
        self.assertEqual(steps["published"]["env"]["DIGEST"],
                         "${{ steps.repackaged.outputs.digest || steps.build.outputs.digest }}")


if __name__ == "__main__":
    unittest.main()
