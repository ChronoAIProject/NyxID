import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from ci_gate_reuse import strict_load_workflow
from production_images import main, verify_image


SHA = "a" * 40
DIGEST = "sha256:" + "b" * 64
IMAGE = "ghcr.io/org/nyxid/backend"
ORIGIN = "https://github.com/Org/Repo"
INVOCATION = f"{ORIGIN}/actions/runs/123/attempts/2"


def provenance(invocation=INVOCATION, image=IMAGE, digest=DIGEST):
    return {"verificationResult": {
        "signature": {"certificate": {"runInvocationURI": invocation}},
        "statement": {"subject": [{"name": image, "digest": {"sha256": digest[7:]}}]},
    }}


class PlatformTests(unittest.TestCase):
    def setUp(self):
        self.enterContext(patch.dict(os.environ, GITHUB_REPOSITORY="Org/Repo"))
        self.manifest = {"mediaType": "application/vnd.oci.image.manifest.v1+json", "digest": DIGEST}
        self.config = {"Labels": {"org.opencontainers.image.revision": SHA},
                       "Env": ["NYXID_GIT_HASH=" + SHA[:12]]}
        self.image = {"architecture": "amd64", "os": "linux", "config": self.config}
        self.command = self.enterContext(patch("production_images.subprocess.check_output"))

    def responses(self, results):
        self.command.side_effect = [json.dumps({"manifest": self.manifest, "image": self.image}),
                                    json.dumps(results)]

    def test_exports_only_the_verified_component_from_the_current_bundle(self):
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp, "out")
            self.enterContext(patch.dict(os.environ, COMPONENT="backend", DIGEST=DIGEST, GITHUB_SHA=SHA,
                                         GITHUB_REF="refs/heads/main", GITHUB_RUN_ID="123",
                                         GITHUB_RUN_ATTEMPT="2", BUNDLE="signed.json", GITHUB_OUTPUT=str(output)))
            self.responses([provenance(invocation=INVOCATION[:-1] + "1")])
            with self.assertRaises(ValueError):
                main()
            self.assertFalse(output.exists())
            self.responses([provenance()])
            main()
            self.assertEqual(output.read_text(), "backend=" + DIGEST + "\n")
            inspect, verify = self.command.call_args_list[-2:]
            self.assertIn(f"{IMAGE}@{DIGEST}", inspect.args[0])
            self.assertEqual(verify.args[0], [
                "gh", "attestation", "verify", f"oci://{IMAGE}@{DIGEST}", "--repo", "Org/Repo",
                "--cert-identity", f"{ORIGIN}/.github/workflows/publish-images.yml@refs/heads/main",
                "--source-ref", "refs/heads/main", "--source-digest", SHA, "--format", "json",
                "--bundle", "signed.json",
            ])

    def test_rollback_accepts_build_retained_across_rerun_and_ignores_unrelated_runs(self):
        self.responses([provenance(invocation=INVOCATION.replace("/123/", "/42/")), provenance()])
        verify_image("backend", DIGEST, SHA, 123, 3)
        self.assertNotIn("--bundle", self.command.call_args.args[0])

    def test_rejects_missing_ambiguous_and_mismatched_proof(self):
        for results in ([], [provenance(), provenance()], [provenance(image="other")],
                        [provenance(digest="sha256:" + "c" * 64)], [provenance(invocation="wrong")],
                        [provenance(invocation=INVOCATION[:-1] + "3")]):
            self.responses(results)
            with self.subTest(results=results), self.assertRaises(ValueError):
                verify_image("backend", DIGEST, SHA, 123, 2)
        self.command.side_effect = subprocess.CalledProcessError(1, ["docker"])
        with self.assertRaises(subprocess.CalledProcessError):
            verify_image("backend", DIGEST, SHA, 123, 2)

    def test_rejects_index_other_platform_or_wrong_revision_and_stamp(self):
        for obj, change in (
            (self.manifest, {"mediaType": "application/vnd.oci.image.index.v1+json"}),
            (self.manifest, {"digest": "sha256:" + "d" * 64}),
            (self.image, {"architecture": "arm64"}), (self.image, {"os": "windows"}),
            (self.config, {"Labels": {"org.opencontainers.image.revision": "wrong"}}),
            (self.config, {"Env": ["NYXID_GIT_HASH=wrong"]}),
        ):
            with self.subTest(change=change), patch.dict(obj, change):
                self.responses([provenance()])
                with self.assertRaises(ValueError):
                    verify_image("backend", DIGEST, SHA, 123, 2)


class WorkflowTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.jobs = strict_load_workflow(Path(".github/workflows/publish-images.yml").read_text())["jobs"]

    def test_public_merge_uses_verified_digest_and_requires_both_platforms(self):
        step, = [s for s in self.jobs["merge"]["steps"] if s.get("name") == "Create manifest list and push"]
        self.assertEqual(step["env"]["AMD64"], "${{ needs.build-amd64.outputs[matrix.component] }}")
        arm = "c" * 64
        for role, amd, files, success in (
            ("backend", DIGEST, [arm], True), ("frontend", DIGEST, [arm], True),
            ("node-agent", "", [arm, DIGEST[7:]], True), ("backend", "", [arm], False),
            ("frontend", DIGEST, [], False), ("node-agent", "", [arm], False),
        ):
            with self.subTest(role=role, files=files), tempfile.TemporaryDirectory() as tmp:
                for file in files:
                    Path(tmp, file).touch()
                image = f"ghcr.io/org/nyxid/{role}"
                command = step["run"].replace("${{ matrix.component }}", role)
                command = command.replace("${{ steps.repo.outputs.image }}", image)
                result = subprocess.run(
                    ["bash", "-ec", 'docker() { printf "%s\\n" "$@"; }\n' + command],
                    cwd=tmp, capture_output=True, text=True,
                    env={"AMD64": amd, "PATH": os.environ["PATH"],
                         "DOCKER_METADATA_OUTPUT_JSON": json.dumps({"tags": [image + ":main"]})},
                )
                if success:
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(result.stdout.splitlines(), [
                        "buildx", "imagetools", "create", "-t", image + ":main",
                        image + "@" + DIGEST, image + "@sha256:" + arm,
                    ])
                else:
                    self.assertNotEqual(result.returncode, 0)
                    self.assertFalse(result.stdout)

    def test_visibility_is_best_effort(self):
        step, = self.jobs["make-public"]["steps"]
        script = step["run"].replace("${GITHUB_REPOSITORY_OWNER,,}", "org")
        # The workflow token cannot see the org packages API (HTTP 404).
        fake = 'gh() { return 1; }\n'
        result = subprocess.run(["bash", "-ec", fake + script], text=True, capture_output=True,
                                env={"PATH": os.environ["PATH"]})
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_deploy_only_waits_for_gate_and_two_verified_native_images(self):
        jobs = self.jobs
        deploy = jobs["deploy-production"]
        self.assertEqual(deploy["needs"], ["ci-gate", "build-amd64"])
        self.assertEqual(deploy["if"], "github.ref == 'refs/heads/main'")
        self.assertEqual(deploy["environment"]["name"], "production")
        self.assertEqual(deploy["concurrency"], {"group": "deploy-nyxid-production", "queue": "max"})
        rollout, = [s for s in deploy["steps"] if s.get("id") == "rollout"]
        self.assertNotIn("NYXID_PIN_CHECK_IMAGES", rollout["env"])
        production = jobs["build-amd64"]
        self.assertEqual(production["runs-on"], "ubuntu-24.04")
        self.assertEqual(production["needs"], "frontend-identity")
        matrix = production["strategy"]["matrix"]
        self.assertEqual(matrix["component"], ["backend", "frontend"])
        self.assertEqual(matrix["platform"], ["linux/amd64"])
        for role in matrix["component"]:
            self.assertEqual(production["outputs"][role], "${{ steps.verified.outputs." + role + " }}")
            self.assertEqual(rollout["env"][role.upper() + "_DEPLOY_DIGEST"],
                             "${{ needs.build-amd64.outputs." + role + " }}")
        steps = {s.get("id"): s for s in production["steps"]}
        self.assertEqual(steps["verified"]["env"]["DIGEST"], "${{ steps.published.outputs.digest }}")
        self.assertEqual(steps["verified"]["env"]["BUNDLE"], "${{ steps.attest.outputs.bundle-path }}")
        self.assertEqual(steps["verified"]["run"], "python3 .github/scripts/production_images.py")
        self.assertLess(production["steps"].index(steps["attest"]), production["steps"].index(steps["verified"]))
        self.assertNotIn("continue-on-error", steps["verified"])
        public = jobs["build"]["strategy"]["matrix"]
        self.assertEqual(public["exclude"], [{"component": role, "platform": "linux/amd64"}
                                            for role in matrix["component"]])
        self.assertEqual(public["platform"], ["linux/amd64", "linux/arm64"])
        self.assertEqual(public["component"], ["backend", "frontend", "node-agent", "nyxid-node-machine",
                                                "nyxid-machine-updater"])
        self.assertEqual(jobs["merge"]["strategy"]["matrix"]["component"], public["component"])
        self.assertEqual(jobs["merge"]["needs"], ["ci-gate", "build-amd64", "build"])
        self.assertEqual(jobs["make-public"]["needs"], "merge")
        for name, source in (("build-amd64", "published"), ("build", "published"), ("merge", "merged")):
            job = jobs[name]
            self.assertFalse(job["strategy"]["fail-fast"])
            self.assertNotIn("continue-on-error", job)
            attest, = [s for s in job["steps"] if "attest-build-provenance" in s.get("uses", "")]
            self.assertNotIn("continue-on-error", attest)
            self.assertEqual(attest["with"]["subject-digest"], "${{ steps." + source + ".outputs.digest }}")
            self.assertTrue(attest["with"]["push-to-registry"])
