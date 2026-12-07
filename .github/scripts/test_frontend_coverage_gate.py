"""Exercise the actual frontend coverage gate and report commands."""

import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

from ci_gate_reuse import strict_load_workflow


ROOT = Path(__file__).resolve().parents[2]


class FrontendCoverageGateTest(unittest.TestCase):
    def test_summary_and_gate_share_the_ratchet(self):
        threshold = json.loads(
            (ROOT / "frontend/coverage-thresholds.json").read_text()
        )["lines"]
        self.assertIsInstance(threshold, int)
        self.assertGreaterEqual(threshold, 75)
        self.assertLessEqual(threshold, 100)
        workflow = strict_load_workflow(
            (ROOT / ".github/workflows/ci.yml").read_text()
        )
        steps = {
            step.get("name"): step["run"]
            for step in workflow["jobs"]["coverage-frontend"]["steps"]
            if "run" in step
        }
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "frontend/coverage").mkdir(parents=True)
            (root / ".github/scripts").mkdir(parents=True)
            shutil.copy(ROOT / "frontend/coverage-thresholds.json", root / "frontend")
            shutil.copy(ROOT / ".github/scripts/coverage_summary.py", root / ".github/scripts")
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
                    result = subprocess.run(
                        ["bash", "-c", steps["Enforce coverage gate (head)"]],
                        cwd=root, capture_output=True,
                    )
                    self.assertEqual(result.returncode, exit_code, result.stderr.decode())


if __name__ == "__main__":
    unittest.main()
