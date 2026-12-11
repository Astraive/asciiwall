"""Regression tests for QA-101 hosted evidence manifest failures."""
from __future__ import annotations

import unittest

import qa101_ci_evidence


class FixtureIntegrityTests(unittest.TestCase):
    def test_requires_each_expected_fixture_with_one_distinct_hash(self):
        lines = [
            f"fixture={name} sha256={'a' * 64}"
            for name in sorted(qa101_ci_evidence.EXPECTED_FIXTURES)
        ]
        # Repeated identical font reports from different scenarios are expected.
        complete = qa101_ci_evidence.fixture_records("\n".join(lines + [lines[0]]))
        self.assertTrue(qa101_ci_evidence.fixture_records_complete(complete))

        missing = qa101_ci_evidence.fixture_records("\n".join(lines[1:]))
        self.assertFalse(qa101_ci_evidence.fixture_records_complete(missing))

        conflicting = qa101_ci_evidence.fixture_records(
            "\n".join(lines + [lines[0].replace("a" * 64, "b" * 64)])
        )
        self.assertFalse(qa101_ci_evidence.fixture_records_complete(conflicting))

        unexpected = qa101_ci_evidence.fixture_records(
            "\n".join(lines + [f"fixture=unexpected sha256={'a' * 64}"])
        )
        self.assertFalse(qa101_ci_evidence.fixture_records_complete(unexpected))


class RunnerFailureResultTests(unittest.TestCase):
    def test_preserves_observed_scenario_status_after_evidence_failure(self):
        manifest = {"test": {"status": "fail"}}

        qa101_ci_evidence.runner_failure_result(
            manifest,
            stage="qa004-validation",
            error_type="RuntimeError",
            observed_status="fail",
            observed_summary="Scenario ran and failed.",
        )

        self.assertEqual(manifest["result"], {"status": "fail", "summary": "Scenario ran and failed."})
        self.assertEqual(manifest["test"]["status"], "fail")
        self.assertEqual(
            manifest["evidence_processing_failure"],
            {"stage": "qa004-validation", "error_type": "RuntimeError"},
        )

    def test_records_not_run_when_scenario_never_ran(self):
        manifest = {}

        qa101_ci_evidence.runner_failure_result(
            manifest,
            stage="cargo-build",
            error_type="RuntimeError",
            observed_status=None,
            observed_summary=None,
        )

        self.assertEqual(manifest["result"], {"status": "not-run"})
        self.assertEqual(
            manifest["evidence_processing_failure"],
            {"stage": "cargo-build", "error_type": "RuntimeError"},
        )


if __name__ == "__main__":
    unittest.main()
