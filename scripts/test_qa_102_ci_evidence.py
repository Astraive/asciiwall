"""Regression tests for QA-102 component evidence result attribution."""
import subprocess
import unittest
from pathlib import Path
from unittest.mock import patch

from record_qa_102_ci_evidence import EC010_TEST, fixture_manifest, run_exact_test


class ExactTestEvidenceTests(unittest.TestCase):
    def run_with_result(self, returncode: int, stdout: str, stderr: str = "") -> str:
        result = subprocess.CompletedProcess([], returncode, stdout, stderr)
        with patch("record_qa_102_ci_evidence.subprocess.run", return_value=result) as run:
            output = run_exact_test(Path("test-binary"), EC010_TEST)
        self.assertEqual(
            run.call_args.args[0],
            ["test-binary", "--exact", EC010_TEST, "--nocapture", "--color", "never"],
        )
        return output

    def test_one_named_pass_is_recorded(self) -> None:
        output = f"test {EC010_TEST} ... ok\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n"
        self.assertEqual(self.run_with_result(0, output), f"test {EC010_TEST}: passed\n")

    def test_zero_tests_and_ignored_tests_cannot_be_recorded_as_passes(self) -> None:
        for output in (
            "test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 1 filtered out\n",
            "test result: ok. 0 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out\n",
        ):
            with self.subTest(output=output), self.assertRaises(RuntimeError):
                self.run_with_result(0, output)

    def test_failure_exit_cannot_be_recorded_as_pass(self) -> None:
        with self.assertRaises(RuntimeError):
            self.run_with_result(1, "test result: ok. 1 passed; 0 failed; 0 ignored;\n")

    def test_failure_does_not_expose_paths_or_control_sequences(self) -> None:
        malicious = "C:\\Users\\private\\file\x1b[31m\n" * 1000
        with self.assertRaises(RuntimeError) as error:
            self.run_with_result(1, malicious, malicious)
        self.assertEqual(str(error.exception), f"QA-102 exact test failed validation: {EC010_TEST}")

    def test_wrong_name_and_multiple_summaries_are_rejected(self) -> None:
        summary = "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n"
        for output in (f"test another ... ok\n{summary}", f"test {EC010_TEST} ... ok\n{summary}{summary}"):
            with self.subTest(output=output), self.assertRaises(RuntimeError):
                self.run_with_result(0, output)

    def test_manifest_tracks_fixture_and_generator_changes(self) -> None:
        first = "QA102_FIXTURE font " + "a" * 64 + "\n"
        changed = "QA102_FIXTURE font " + "b" * 64 + "\n"
        manifest = fixture_manifest(first, "source", "generator", "lock")
        self.assertNotEqual(manifest, fixture_manifest(changed, "source", "generator", "lock"))
        self.assertNotEqual(manifest, fixture_manifest(first, "source", "changed", "lock"))
        self.assertNotEqual(manifest, fixture_manifest(first, "source", "generator", "changed"))


if __name__ == "__main__":
    unittest.main()
