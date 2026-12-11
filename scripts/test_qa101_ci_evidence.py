"""Regression tests for QA-101 hosted evidence manifest failures."""
from __future__ import annotations

import unittest
from pathlib import Path
from subprocess import CompletedProcess
from unittest.mock import patch

import qa101_ci_evidence


class FixtureIntegrityTests(unittest.TestCase):
    def test_requires_each_expected_fixture_with_one_distinct_hash(self):
        lines = [
            f"fixture={name} sha256={'a' * 64}"
            for name in sorted(qa101_ci_evidence.EXPECTED_FIXTURES)
        ]
        # Repeated identical font reports from different scenarios are expected.
        complete, malformed = qa101_ci_evidence.fixture_records("\n".join(lines + [lines[0]]))
        self.assertFalse(malformed)
        self.assertTrue(qa101_ci_evidence.fixture_records_complete(complete))

        missing, _ = qa101_ci_evidence.fixture_records("\n".join(lines[1:]))
        self.assertFalse(qa101_ci_evidence.fixture_records_complete(missing))

        conflicting, _ = qa101_ci_evidence.fixture_records(
            "\n".join(lines + [lines[0].replace("a" * 64, "b" * 64)])
        )
        self.assertFalse(qa101_ci_evidence.fixture_records_complete(conflicting))

        unexpected, _ = qa101_ci_evidence.fixture_records(
            "\n".join(lines + [f"fixture=unexpected sha256={'a' * 64}"])
        )
        self.assertFalse(qa101_ci_evidence.fixture_records_complete(unexpected))

    def test_malformed_fixture_fields_are_not_ignored(self):
        digest = "a" * 64
        for line in [
            f"fixture=expected sha256={digest}0",
            f"fixture=expected sha256={digest}xyz",
            f"fixture=expected sha256={digest}\x85unexpected",
            f"fixture=expected sha256={digest}\x1b[0m",
            "fixture=expected sha256=short",
            f"fixture=expected sha256={digest} sha256={digest}",
            f"fixture=expected fixture=other sha256={digest}",
            f"fixture= sha256={digest}",
            "fixture=unexpected",
            f"prefixfixture=expected sha256={digest}",
        ]:
            with self.subTest(line=line):
                _, malformed = qa101_ci_evidence.fixture_records(line)
                self.assertTrue(malformed)


class ProvenanceTests(unittest.TestCase):
    def test_requires_consistent_hosted_environment(self):
        commit = "a" * 40
        environment = {
            "GITHUB_ACTIONS": "true", "CI": "true", "RUNNER_ENVIRONMENT": "github-hosted",
            "GITHUB_REPOSITORY": "Astraive/asciiwall", "GITHUB_EVENT_NAME": "pull_request",
            "GITHUB_RUN_ID": "123", "GITHUB_RUN_ATTEMPT": "1", "GITHUB_SHA": commit,
        }
        qa101_ci_evidence.require_hosted_ci(environment, commit)
        for key in environment:
            with self.subTest(missing=key):
                incomplete = dict(environment)
                del incomplete[key]
                with self.assertRaises(RuntimeError):
                    qa101_ci_evidence.require_hosted_ci(incomplete, commit)
        with self.assertRaises(RuntimeError):
            qa101_ci_evidence.require_hosted_ci(environment, "b" * 40)

    def test_rejects_modified_tracked_and_untracked_or_ignored_source(self):
        success = CompletedProcess([], 0, b"", b"")
        modified = CompletedProcess([], 1, b"", b"")
        untracked = CompletedProcess([], 0, b"?? crates/extra.rs\n", b"")
        ignored = CompletedProcess([], 0, b"!! crates/hidden.rs\n", b"")
        with patch.object(qa101_ci_evidence, "command", side_effect=[success, success]):
            qa101_ci_evidence.require_clean_source(Path("."))
        for responses in ([modified], [success, untracked], [success, ignored]):
            with self.subTest(responses=responses):
                with patch.object(qa101_ci_evidence, "command", side_effect=responses):
                    with self.assertRaises(RuntimeError):
                        qa101_ci_evidence.require_clean_source(Path("."))


class SanitizedEvidenceTests(unittest.TestCase):
    def test_summary_omits_raw_paths_and_terminal_controls(self):
        digest = "a" * 64
        output = (
            "test ec_001_example ... fixture=ec001-zero-width sha256=" + digest + "\n"
            "ok\n"
            "\x1b[31mC:\\Users\\private\\file /home/private/media.png\x1b[0m\n"
            "test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n"
        )
        log, fixtures, malformed, cases, result = qa101_ci_evidence.evidence_summary(output, 0)
        self.assertNotIn("\x1b", log)
        self.assertNotIn("private", log)
        self.assertIn(digest, log)
        self.assertEqual(fixtures, [{"name": "ec001-zero-width", "sha256": digest}])
        self.assertFalse(malformed)
        self.assertEqual(cases, {"ec_001_example": "EC-001: ok"})
        self.assertIn("5 passed; 0 failed; 0 ignored;", result)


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
