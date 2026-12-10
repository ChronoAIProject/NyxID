"""Enforce the frontend's single npm lockfile before CI installs dependencies."""

import unittest
from pathlib import Path


FRONTEND = Path(__file__).resolve().parents[2] / "frontend"


class FrontendLockfileTests(unittest.TestCase):
    def test_npm_is_the_only_frontend_lockfile(self):
        self.assertTrue(
            (FRONTEND / "package-lock.json").is_file(),
            "Keep frontend/package-lock.json for reproducible npm ci installs.",
        )
        competing_lockfiles = {
            "pnpm-lock.yaml",
            "yarn.lock",
            "bun.lock",
            "bun.lockb",
            "npm-shrinkwrap.json",
        }
        present = sorted(
            entry.name for entry in FRONTEND.iterdir()
            if entry.name in competing_lockfiles
        )
        self.assertEqual(
            present,
            [],
            "Remove competing frontend lockfiles and use npm with package-lock.json.",
        )
