"""Exercise the frontend coverage gate and its PR report path."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

from ci_gate_reuse import strict_load_workflow


ROOT = Path(__file__).resolve().parents[2]


class FrontendCoverageGateTest(unittest.TestCase):
    def setUp(self):
        self.ci = strict_load_workflow((ROOT / ".github/workflows/ci.yml").read_text())
        self.comment = strict_load_workflow(
            (ROOT / ".github/workflows/coverage-comment.yml").read_text()
        )

    def test_report_eligibility_includes_failed_pr_coverage(self):
        self.assertIn("dev", self.ci["on"]["pull_request"]["branches"])
        jobs = self.ci["jobs"]
        producer = jobs["coverage-comment"]
        self.assertEqual(
            producer["if"],
            "always() && github.event_name == 'pull_request' && "
            "(needs.coverage-frontend.result != 'skipped' || "
            "needs.coverage-backend-summary.result != 'skipped' || "
            "needs.coverage-cli-summary.result != 'skipped')",
        )
        self.assertIn("coverage-frontend", producer["needs"])
        self.assertEqual(producer["permissions"], {"contents": "read"})
        measure_upload = jobs["coverage-frontend"]["steps"][-1]
        self.assertEqual(measure_upload["if"], "always()")
        self.assertIn("coverage-frontend.json", measure_upload["with"]["path"].splitlines())
        payload_upload = producer["steps"][-1]
        self.assertIn("'coverage-artifacts/coverage-frontend.json'", payload_upload["if"])
        self.assertEqual(payload_upload["with"]["name"], "pr-coverage-comment")
        self.assertEqual(
            self.comment["on"], {"workflow_run": {"workflows": [self.ci["name"]], "types": ["completed"]}}
        )
        self.assertEqual(self.comment["permissions"], {"actions": "read", "pull-requests": "write"})
        consumer = self.comment["jobs"]["comment"]
        self.assertEqual(
            consumer["if"],
            "github.event.workflow_run.event == 'pull_request' && "
            "github.event.workflow_run.path == '.github/workflows/ci.yml' && "
            "github.event.workflow_run.repository.id == github.event.repository.id",
        )
        download, post = consumer["steps"]
        self.assertTrue(download["uses"].startswith("actions/download-artifact@"))
        self.assertEqual(download["with"]["name"], payload_upload["with"]["name"])
        self.assertEqual(download["with"]["run-id"], "${{ github.event.workflow_run.id }}")
        self.assertEqual(post["if"], "steps.download.outcome == 'success'")
        self.assertTrue(post["uses"].startswith("actions/github-script@"))

    def test_summary_gate_and_comment_at_the_threshold(self):
        threshold = json.loads(
            (ROOT / "frontend/coverage-thresholds.json").read_text()
        )["lines"]
        self.assertIsInstance(threshold, int)
        self.assertGreaterEqual(threshold, 75)
        self.assertLessEqual(threshold, 100)
        steps = {
            step.get("name"): step["run"]
            for step in self.ci["jobs"]["coverage-frontend"]["steps"]
            if "run" in step
        }
        producer_steps = {
            step["name"]: step["run"]
            for step in self.ci["jobs"]["coverage-comment"]["steps"]
            if "run" in step
        }
        consumer_script = self.comment["jobs"]["comment"]["steps"][-1]["with"]["script"]
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "frontend/coverage").mkdir(parents=True)
            (root / ".github/scripts").mkdir(parents=True)
            (root / "coverage-artifacts").mkdir()
            (root / "payload").mkdir()
            shutil.copy(ROOT / "frontend/coverage-thresholds.json", root / "frontend")
            for name in ("coverage_summary.py", "coverage_merge_base.py", "coverage_comment.py"):
                shutil.copy(ROOT / ".github/scripts" / name, root / ".github/scripts")
            (root / "frontend-coverage-base.json").write_text(
                json.dumps({"total": {"lines": {"pct": threshold}}})
            )
            for pct, exit_code in ((threshold - 0.01, 1), (threshold, 0)):
                with self.subTest(pct=pct):
                    (root / "frontend/coverage/coverage-summary.json").write_text(
                        json.dumps({"total": {"lines": {"pct": pct}}})
                    )
                    subprocess.run(
                        ["bash", "-c", steps["Build head summary JSON"]],
                        cwd=root, check=True, capture_output=True,
                    )
                    summary = json.loads((root / "coverage-frontend.json").read_text())
                    self.assertEqual(summary["threshold"], threshold)
                    self.assertEqual(summary["head_pct"], pct)
                    subprocess.run(
                        ["bash", "-c", steps["Merge base line % into summary"]],
                        cwd=root, check=True, capture_output=True,
                    )
                    result = subprocess.run(
                        ["bash", "-c", steps["Enforce coverage gate (head)"]],
                        cwd=root, capture_output=True,
                    )
                    self.assertEqual(result.returncode, exit_code, result.stderr.decode())

                    shutil.copy(root / "coverage-frontend.json", root / "coverage-artifacts")
                    subprocess.run(
                        ["bash", "-c", producer_steps["Build comment body"]],
                        cwd=root, check=True, capture_output=True,
                    )
                    subprocess.run(
                        ["bash", "-c", producer_steps["Record PR number"]],
                        cwd=root, env={**os.environ, "PR_NUMBER": "42"}, check=True,
                    )
                    for name in ("coverage-comment.md", "pr-number.txt"):
                        shutil.move(root / name, root / "payload" / name)
                    for head_repository_id in (1, 2):
                        with self.subTest(fork=head_repository_id != 1):
                            conclusion = "failure" if exit_code else "success"
                            body = self.run_comment_script(
                                root, consumer_script, head_repository_id, conclusion
                            )
                            status = "❌" if exit_code else "✅"
                            delta = "🔻 -0.01" if exit_code else "—  0.00"
                            self.assertIn("<!-- nyxid-coverage-report -->", body)
                            self.assertIn(
                                f"| Frontend (vitest) | {pct:.2f}% | {threshold}% | {status} | {delta} |",
                                body,
                            )
            for head_repository_id, event_change in (
                (1, "base-changed"),
                (2, "head-changed"),
                (2, "multiple-open-prs"),
            ):
                with self.subTest(event_change=event_change):
                    self.assertEqual(
                        self.run_comment_script(
                            root, consumer_script, head_repository_id, "success", event_change
                        ),
                        "",
                    )

    def run_comment_script(self, root, script, head_repository_id, conclusion, event_change=""):
        harness = """
const assert = require('node:assert/strict');
const [headRepositoryId, conclusion, eventChange] = process.argv.slice(1);
const head = {
  ref: 'coverage-report',
  sha: 'a'.repeat(40),
  repo: { id: Number(headRepositoryId), owner: { login: 'contributor' } },
};
const base = { ref: 'dev', repo: { id: 1 } };
const pr = { number: 42, state: 'open', head, base };
const context = {
  repo: { owner: 'example', repo: 'project' },
  payload: {
    repository: base.repo,
    workflow_run: {
      event: 'pull_request',
      conclusion,
      head_repository: head.repo,
      head_branch: head.ref,
      head_sha: head.sha,
      pull_requests: head.repo.id === base.repo.id ? [pr] : [],
    },
  },
};
const core = { info: () => {} };
const marker = '<!-- nyxid-coverage-report -->';
const fork = head.repo.id !== base.repo.id;
const github = { rest: {
  pulls: {
    get: async ({ pull_number }) => {
      assert.equal(pull_number, pr.number);
      if (eventChange === 'base-changed') {
        return { data: { ...pr, base: { ...base, ref: 'main' } } };
      }
      if (eventChange === 'head-changed') {
        return { data: { ...pr, head: { ...head, sha: 'b'.repeat(40) } } };
      }
      return { data: pr };
    },
    list: async ({ state, head: headFilter, per_page }) => {
      assert.equal(fork, true);
      assert.equal(state, 'open');
      assert.equal(headFilter, 'contributor:coverage-report');
      assert.equal(per_page, 2);
      return { data: eventChange === 'multiple-open-prs' ? [pr, { number: 43 }] : [pr] };
    },
  },
  issues: {
    listComments: async () => {
      assert.equal(eventChange, '');
      return { data: fork ? [{ id: 9, body: marker }] : [] };
    },
    createComment: async ({ issue_number, body }) => {
      assert.equal(fork, false);
      assert.equal(issue_number, pr.number);
      process.stdout.write(body);
    },
    updateComment: async ({ comment_id, body }) => {
      assert.equal(fork, true);
      assert.equal(comment_id, 9);
      process.stdout.write(body);
    },
  },
} };
"""
        return subprocess.run(
            [
                "node", "-e", harness + "\n(async () => {\n" + script + "\n})();",
                str(head_repository_id), conclusion, event_change,
            ],
            cwd=root, check=True, capture_output=True, text=True,
        ).stdout


if __name__ == "__main__":
    unittest.main()
