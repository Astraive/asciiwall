#!/usr/bin/env python3
"""Fork-PR style violations must be rejected by scripts/check-workflows.py."""
from __future__ import annotations

from pathlib import Path
import runpy
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
check = runpy.run_path(str(ROOT / "scripts" / "check-workflows.py"))["check"]
HEAD = "name: x\npermissions:\n  contents: read\n"


def errors_for(name: str, body: str) -> list[str]:
    with tempfile.TemporaryDirectory() as raw:
        path = Path(raw) / name
        path.write_text(HEAD + body, encoding="utf-8")
        return check(path)


class PolicyTests(unittest.TestCase):
    def test_unpinned_action(self):
        self.assertTrue(any("pinned" in e for e in errors_for("a.yml", "on:\n  push:\njobs:\n  j:\n    steps:\n      - uses: actions/checkout@v4\n")))

    def test_pull_request_target(self):
        self.assertTrue(any("pull_request_target" in e for e in errors_for("a.yml", "on:\n  pull_request_target:\n")))

    def test_pr_secret_and_write(self):
        body = "on:\n  pull_request:\njobs:\n  j:\n    permissions:\n      contents: write\n    steps:\n      - run: echo ${{ secrets.SIGNING_KEY }}\n"
        found = errors_for("a.yml", body)
        self.assertTrue(any("write" in e for e in found) and any("secret" in e for e in found))

    def test_release_workflow_rejects_pr_and_requires_an_environment(self):
        found = errors_for("release-prepare.yml", "on:\n  pull_request:\n")
        self.assertTrue(any("must not run on pull_request" in e for e in found))
        self.assertTrue(any("must name a protected environment" in e for e in found))

    def test_integration_cannot_create_deployments(self):
        found = errors_for("integration.yml", "on:\n  push:\njobs:\n  test:\n    environment: production\n")
        self.assertTrue(any("must not create deployments" in e for e in found))

    def test_integration_rejects_pr_and_release_credentials(self):
        body = "on:\n  pull_request:\njobs:\n  test:\n    permissions:\n      id-token: write\n"
        found = errors_for("integration.yml", body)
        self.assertTrue(any("must not run on pull_request" in e for e in found))
        self.assertTrue(any("must not use write permissions" in e for e in found))

    def test_all_features(self):
        self.assertTrue(any("all-features" in e for e in errors_for("a.yml", "on:\n  push:\njobs:\n  j:\n    steps:\n      - run: cargo test --all-features\n")))

    def test_real_workflows_pass(self):
        for path in sorted((ROOT / ".github" / "workflows").glob("*.yml")):
            self.assertEqual(check(path), [], path.name)


if __name__ == "__main__":
    unittest.main()
