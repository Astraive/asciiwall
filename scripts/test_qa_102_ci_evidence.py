"""Regression tests for QA-102 component evidence result attribution."""
import subprocess
import unittest
from pathlib import Path
from unittest.mock import patch

from record_qa_102_ci_evidence import run_exact_test


class ExactTestEvidenceTests(unittest.TestCase):
    def run_with_result(self, returncode: int, stdout: str) -> str:
        result = subprocess.CompletedProcess([], returncode, stdout, "")
        with patch("record_qa_102_ci_evidence.subprocess.run", return_value=result) as run:
            output = run_exact_test(Path("test-binary"), "scenario")
        self.assertEqual(run.call_args.args[0], ["test-binary", "--exact", "scenario", "--color", "never"])
        return output

    def test_one_pass_is_recorded(self) -> None:
        output = "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out\n"
        self.assertEqual(self.run_with_result(0, output), output)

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


if __name__ == "__main__":
    unittest.main()
