"""Regression tests for QA-102 hosted component evidence attribution."""
import json
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from record_qa_102_ci_evidence import (
    EC009_TEST,
    EC010_TEST,
    MEDIA,
    PACKAGE,
    ROOT,
    WORKER_BINARIES,
    UnverifiedTest,
    cargo_artifacts,
    exact_result,
    executable_identity,
    generated_fixture,
    observe_component,
    run_exact_test,
    verify_checkout,
)

PASS = "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s"
FAIL = "test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s"
DIGEST = "a" * 64
WORKER_RECEIPT = f"QA-102 receipt ec=EC-009 fixture_sha256={DIGEST} result=pass outcome=path-free error"
WORKER_PARTS = ("malformed-image-corpus",)
BUILD_FINISHED = json.dumps({"reason": "build-finished", "success": True})


def cargo_message(target, path, *, manifest=None):
    return json.dumps({
        "reason": "compiler-artifact",
        "manifest_path": str(manifest or ROOT / "crates" / target.package / "Cargo.toml"),
        "target": {"kind": [target.kind], "name": target.name, "src_path": str(ROOT / target.source)},
        "executable": str(path),
    })


class ExactTestEvidenceTests(unittest.TestCase):
    def test_one_named_pass_is_recorded(self) -> None:
        self.assertEqual(exact_result(0, [f"test {EC010_TEST} ... ok", PASS], EC010_TEST, ()), [])

    def test_zero_tests_ignored_tests_and_mismatched_exit_cannot_be_passes(self) -> None:
        for exit_code, lines in (
            (0, [PASS.replace("1 passed", "0 passed")]),
            (0, [f"test {EC010_TEST} ... ignored", PASS.replace("1 passed", "0 passed").replace("0 ignored", "1 ignored")]),
            (1, [f"test {EC010_TEST} ... ok", PASS]),
        ):
            with self.subTest(exit_code=exit_code, lines=lines), self.assertRaises(UnverifiedTest):
                exact_result(exit_code, lines, EC010_TEST, ())

    def test_named_failed_case_is_not_counted_as_unobserved(self) -> None:
        with self.assertRaises(UnverifiedTest) as error:
            exact_result(101, [f"test {EC009_TEST} ... FAILED", FAIL], EC009_TEST, WORKER_PARTS)
        self.assertEqual(error.exception.status, "fail")

    def test_wrong_name_and_multiple_summaries_are_rejected(self) -> None:
        for lines in (["test another ... ok", PASS], [f"test {EC010_TEST} ... ok", PASS, FAIL]):
            with self.subTest(lines=lines), self.assertRaises(UnverifiedTest):
                exact_result(0, lines, EC010_TEST, ())

    def test_worker_pass_requires_exactly_one_valid_worker_fixture_digest(self) -> None:
        lines = [f"test {EC009_TEST} ... ok", PASS]
        self.assertEqual(
            exact_result(0, [WORKER_RECEIPT, *lines], EC009_TEST, WORKER_PARTS),
            [{"name": "malformed-image-corpus", "sha256": DIGEST}],
        )
        for markers in (
            [], [WORKER_RECEIPT, WORKER_RECEIPT], [WORKER_RECEIPT.replace("result=pass", "result=fail")],
            [WORKER_RECEIPT.replace("EC-009", "EC-119")], [f"QA102_FIXTURE malformed-image-corpus {DIGEST}"],
        ):
            with self.subTest(markers=markers), self.assertRaises(UnverifiedTest) as error:
                exact_result(0, [*markers, *lines], EC009_TEST, WORKER_PARTS)
            self.assertEqual(error.exception.status, "not-run")

    def test_unobserved_worker_does_not_produce_pass_or_leak_raw_diagnostics(self) -> None:
        result = subprocess.CompletedProcess([], 101, b"", b"C:\\Users\\private\\file\x1b[31m")
        with patch("record_qa_102_ci_evidence.command", return_value=result):
            component, log = observe_component("EC-009", Path("unused-target"), {})
        self.assertEqual(component["status"], "not-run")
        self.assertNotIn("executables", component)
        self.assertNotIn("fixture", component)
        self.assertNotIn("private", log)
        self.assertNotIn("\x1b", log)


    def test_generated_fixture_digest_tracks_observed_bytes_and_generator_inputs(self) -> None:
        inputs = {
            "test_source": {"path": "test.rs", "sha256": "1" * 64},
            "font_generator": {"path": "font.rs", "sha256": "2" * 64},
            "cargo_lock": {"path": "Cargo.lock", "sha256": "3" * 64},
        }
        runs = [{"test": "case", "parts": [{"name": "font", "sha256": DIGEST}]}]
        original = generated_fixture(runs, inputs)["sha256"]
        for key, value in inputs.items():
            changed = {**inputs, key: {**value, "sha256": "e" * 64}}
            self.assertNotEqual(original, generated_fixture(runs, changed)["sha256"])
        changed_runs = [{"test": "case", "parts": [{"name": "font", "sha256": "b" * 64}]}]
        self.assertNotEqual(original, generated_fixture(changed_runs, inputs)["sha256"])


class CargoEvidenceTests(unittest.TestCase):
    def test_exact_cargo_run_binds_only_requested_harness(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            target_dir = Path(temporary).resolve()
            binary = target_dir / "image_decode_jpeg_controls-selected.exe"
            binary.write_bytes(b"selected harness")
            (target_dir / "image_decode_jpeg_controls-stale.exe").write_bytes(b"different harness")
            lines = [cargo_message(MEDIA, binary), BUILD_FINISHED, f"test {EC010_TEST} ... ok", PASS]
            result = subprocess.CompletedProcess([], 0, "\n".join(lines).encode("utf-8"), b"")
            with patch("record_qa_102_ci_evidence.command", return_value=result) as cargo:
                identities, parts = run_exact_test(MEDIA, EC010_TEST, (), target_dir)
            self.assertEqual(identities[0]["path_from_cargo_target_dir"], binary.name)
            self.assertEqual(parts, [])
            args = cargo.call_args.args[0]
            self.assertEqual(args[args.index("-p"):], [
                "-p", "ascii-media", "--test", "image_decode_jpeg_controls", EC010_TEST,
                "--", "--exact", "--show-output", "--color", "never",
            ])

    def test_worker_artifacts_require_both_support_binaries_and_distinct_paths(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            target_dir = Path(temporary).resolve()
            worker, probe = WORKER_BINARIES
            harness_path = target_dir / "harness.exe"
            worker_path = target_dir / "worker.exe"
            probe_path = target_dir / "probe.exe"
            for file in (harness_path, worker_path, probe_path):
                file.write_bytes(file.name.encode("ascii"))
            harness_msg = cargo_message(PACKAGE, harness_path)
            worker_msg = cargo_message(worker, worker_path)
            probe_msg = cargo_message(probe, probe_path)
            targets = (PACKAGE, worker, probe)
            for messages in (
                [harness_msg, worker_msg],
                [harness_msg, worker_msg, cargo_message(probe, worker_path)],
                [harness_msg, worker_msg, probe_msg, cargo_message(PACKAGE, probe_path)],
                [harness_msg, worker_msg, cargo_message(probe, probe_path, manifest=target_dir / "Cargo.toml")],
                [harness_msg, worker_msg, BUILD_FINISHED, probe_msg],
            ):
                with self.subTest(messages=messages), self.assertRaises(UnverifiedTest):
                    cargo_artifacts([*messages, BUILD_FINISHED], targets, target_dir)
            self.assertEqual(
                cargo_artifacts([harness_msg, worker_msg, probe_msg, BUILD_FINISHED], targets, target_dir)[0],
                {PACKAGE: harness_path, worker: worker_path, probe: probe_path},
            )

    def test_worker_receipt_binds_top_level_executable_used_by_harness(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            target_dir = Path(temporary).resolve()
            worker, _ = WORKER_BINARIES
            (target_dir / "debug" / "deps").mkdir(parents=True)
            reported = target_dir / "debug" / "deps" / "worker-hashed.exe"
            reported.write_bytes(b"worker used by cargo")
            worker_path = target_dir / "debug" / f"{worker.name}.exe"
            worker_path.write_bytes(b"different worker")
            with self.assertRaises(UnverifiedTest):
                executable_identity(worker, reported, target_dir)
            worker_path.write_bytes(reported.read_bytes())
            self.assertEqual(
                executable_identity(worker, reported, target_dir)["path_from_cargo_target_dir"],
                f"debug/{worker.name}.exe",
            )

    def test_mismatched_or_dirty_checkout_is_rejected(self) -> None:
        sha = "a" * 40
        for outputs in (("b" * 40,), (sha, " M Cargo.lock")):
            with patch("record_qa_102_ci_evidence.git_text", side_effect=outputs), self.assertRaises(RuntimeError):
                verify_checkout(sha)


if __name__ == "__main__":
    unittest.main()
