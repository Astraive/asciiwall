#!/usr/bin/env python3
"""Record hosted Windows CI receipts for QA-102 component tests only."""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
RECORDER = "scripts/evidence.py"
SCHEMA = "tests/evidence/evidence-record.schema.json"
LOCKFILE = "Cargo.lock"
FONT_GENERATOR = "crates/ascii-convert/tests/support/synthetic_font.rs"
ZIP_BUILDER = "crates/ascii-package/tests/common/zipbuild.rs"
EC010_FIXTURE = "crates/ascii-media/tests/fixtures/ec010-oversized-budget.jpg"
MAX_ARTIFACT_BYTES = 64 * 1024
SCOPE = "Automated component evidence only; no human sign-off, QA-102 approval, native or product acceptance."
SHA = r"[0-9a-f]{40}"
FIXTURE_MARKER = re.compile(r"QA102_FIXTURE ([a-z-]+) ([0-9a-f]{64})")
WORKER_MARKER = re.compile(r"QA-102 receipt ec=EC-009 fixture_sha256=([0-9a-f]{64}) result=pass outcome=.+")


@dataclass(frozen=True)
class Target:
    package: str
    name: str
    source: str
    kind: str = "test"


CONVERT = Target("ascii-convert", "qa_102_input_conversion", "crates/ascii-convert/tests/qa_102_input_conversion.rs")
MEDIA = Target("ascii-media", "image_decode_jpeg_controls", "crates/ascii-media/tests/image_decode_jpeg_controls.rs")
PACKAGE = Target("ascii-package", "qa_automatable_scenarios", "tests/quality/qa_automatable_scenarios.rs")
WORKER_BINARIES = (
    Target("ascii-package", "ascii-resource-worker", "crates/ascii-package/src/bin/ascii_resource_worker.rs", "bin"),
    Target("ascii-package", "ascii-resource-worker-probe", "crates/ascii-package/src/bin/ascii_resource_worker_probe.rs", "bin"),
)
CONVERT_CASES = {
    "EC-006": (
        ("ec_006_unsupported_hdr_and_profile_errors_are_actionable_through_public_conversion", ("font", "source")),
    ),
    "EC-007": (
        ("ec_007_black_white_and_flat_images_map_stably_by_measured_glyph_coverage", ("font", "source", "png", "source", "png", "source", "png")),
    ),
    "EC-008": (
        ("ec_008_padded_odd_stride_preserves_visible_rows_and_ignores_padding", ("padded", "alternate-padding", "font")),
        ("ec_008_decoder_stride_preserves_odd_width_rows_through_conversion", ("source", "png", "font")),
    ),
}
EC009_TEST = "ec_009_malformed_images_fail_in_the_restricted_worker_with_a_safe_import_error"
EC010_TEST = "oversized_jpeg_fixture_is_rejected_by_public_decoder_with_raster_budget_error"


class UnverifiedTest(RuntimeError):
    def __init__(self, reason: str, status: str = "not-run") -> None:
        super().__init__(reason)
        self.status = status


def sha256(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def json_bytes(value: Any) -> bytes:
    return json.dumps(value, sort_keys=True, separators=(",", ":")).encode("utf-8")


def source_identity(source: str) -> dict[str, str]:
    return {"path": source, "sha256": sha256(ROOT / source)}


def command(args: list[str], *, data: bytes | None = None) -> subprocess.CompletedProcess[bytes]:
    return subprocess.run(args, cwd=ROOT, input=data, capture_output=True, check=False)


def git_text(*args: str) -> str:
    result = command(["git", *args])
    if result.returncode:
        raise RuntimeError("the checked-out Git revision could not be verified")
    return result.stdout.decode("utf-8", errors="replace").strip()


def env_match(name: str, pattern: str) -> str:
    value = os.environ.get(name, "")
    if not re.fullmatch(pattern, value):
        raise RuntimeError(f"required GitHub Actions metadata is invalid: {name}")
    return value


def verify_checkout(expected_sha: str) -> str:
    actual_sha = git_text("rev-parse", "HEAD")
    if actual_sha != expected_sha or git_text("status", "--porcelain=v1", "--untracked-files=all"):
        raise RuntimeError("the source checkout is not clean at the Actions run SHA")
    return actual_sha


def run_identity() -> dict[str, Any]:
    env_match("GITHUB_ACTIONS", "true")
    env_match("RUNNER_ENVIRONMENT", "github-hosted")
    env_match("RUNNER_OS", "Windows")
    if os.name != "nt":
        raise RuntimeError("EC-009 requires a Windows host for the restricted worker")
    repository = env_match("GITHUB_REPOSITORY", r"[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+")
    server = env_match("GITHUB_SERVER_URL", r"https://github\.com")
    event = env_match("GITHUB_EVENT_NAME", r"pull_request|workflow_dispatch")
    run_id = env_match("GITHUB_RUN_ID", r"[0-9]{1,20}")
    attempt = env_match("GITHUB_RUN_ATTEMPT", r"[0-9]{1,10}")
    github_sha = env_match("GITHUB_SHA", SHA)
    checkout_sha = verify_checkout(github_sha)
    pr_head = None
    if event == "pull_request":
        pr_head = env_match("QA102_PR_HEAD_SHA", SHA)
        if git_text("rev-parse", "HEAD^2") != pr_head:
            raise RuntimeError("the checked-out merge revision does not contain the reported PR head")
    return {
        "repository": repository,
        "checkout": {
            "sha": checkout_sha,
            "git_tree_sha": git_text("rev-parse", "HEAD^{tree}"),
            "pr_head_sha": pr_head,
        },
        "workflow_run": {
            "id": run_id,
            "attempt": attempt,
            "url": f"{server}/{repository}/actions/runs/{run_id}",
            "event": event,
            "github_sha": github_sha,
            "workflow_sha": env_match("GITHUB_WORKFLOW_SHA", SHA),
        },
    }


def cargo_artifacts(
    lines: list[str], targets: tuple[Target, ...], target_dir: Path,
) -> tuple[dict[Target, Path], list[str]]:
    """Select executables from Cargo's build messages, not from the target directory listing."""
    candidates: dict[Target, set[Path]] = {target: set() for target in targets}
    for index, line in enumerate(lines):
        if not line.startswith("{"):
            continue
        try:
            message = json.loads(line)
        except json.JSONDecodeError:
            continue
        if message.get("reason") == "build-finished":
            if message.get("success") is not True:
                raise UnverifiedTest("Cargo did not complete the build")
            break
        artifact = message.get("target")
        executable = message.get("executable")
        if message.get("reason") != "compiler-artifact" or not isinstance(artifact, dict) or not isinstance(executable, str):
            continue
        for target in targets:
            if (artifact.get("kind") == [target.kind] and artifact.get("name") == target.name
                    and isinstance(artifact.get("src_path"), str)
                    and Path(artifact["src_path"]).resolve() == ROOT / target.source
                    and isinstance(message.get("manifest_path"), str)
                    and Path(message["manifest_path"]).resolve() == ROOT / "crates" / target.package / "Cargo.toml"):
                candidates[target].add(Path(executable).resolve())
    else:
        raise UnverifiedTest("Cargo did not report a completed build")

    executables = {}
    for target, paths in candidates.items():
        if len(paths) != 1:
            raise UnverifiedTest(f"Cargo did not identify a unique executable for {target.name}")
        binary = paths.pop()
        if not binary.is_relative_to(target_dir) or binary.suffix.lower() != ".exe" or not binary.is_file():
            raise UnverifiedTest(f"Cargo executable is unavailable for {target.name}")
        executables[target] = binary
    if len(set(executables.values())) != len(targets):
        raise UnverifiedTest("Cargo did not identify distinct test and worker executables")
    return executables, lines[index + 1:]


def executable_identity(target: Target, binary: Path, target_dir: Path) -> dict[str, Any]:
    binary_hash = sha256(binary)
    if target.kind == "bin":
        # CARGO_BIN_EXE paths embedded in the integration test refer to the top-level binaries.
        linked = (target_dir / "debug" / f"{target.name}.exe").resolve()
        if (not linked.is_relative_to(target_dir) or not linked.is_file()
                or (linked != binary and sha256(linked) != binary_hash)):
            raise UnverifiedTest(f"the executable used by the test is unavailable for {target.name}")
        binary = linked
    return {
        "target": target.name,
        "path_from_cargo_target_dir": binary.relative_to(target_dir).as_posix(),
        "sha256": binary_hash,
        "source": source_identity(target.source),
    }


def exact_result(
    returncode: int, lines: list[str], name: str, expected_parts: tuple[str, ...],
) -> list[dict[str, str]]:
    """Keep only verified fixture digests; never retain raw Cargo or libtest output."""
    cases = [line for line in lines if line.startswith("test ") and " ... " in line]
    summaries = [line for line in lines if line.startswith("test result: ")]
    if (returncode != 0 and cases == [f"test {name} ... FAILED"] and len(summaries) == 1
            and summaries[0].startswith("test result: FAILED. 0 passed; 1 failed; 0 ignored;")):
        raise UnverifiedTest("the exact test failed", "fail")
    if (returncode != 0 or cases != [f"test {name} ... ok"] or len(summaries) != 1
            or not summaries[0].startswith("test result: ok. 1 passed; 0 failed; 0 ignored;")):
        raise UnverifiedTest("an exact test pass was not observed")

    parts = []
    for line in lines:
        if line.startswith("QA102_FIXTURE"):
            match = FIXTURE_MARKER.fullmatch(line)
            if not match or name == EC009_TEST:
                raise UnverifiedTest("fixture digest output is invalid")
            parts.append({"name": match[1], "sha256": match[2]})
        elif line.startswith("QA-102 receipt"):
            match = WORKER_MARKER.fullmatch(line)
            if not match or name != EC009_TEST:
                raise UnverifiedTest("restricted-worker fixture digest output is invalid")
            parts.append({"name": "malformed-image-corpus", "sha256": match[1]})
    if tuple(part["name"] for part in parts) != expected_parts:
        raise UnverifiedTest("the exact test did not report the expected fixture digests")
    return parts


def run_exact_test(
    target: Target, name: str, expected_parts: tuple[str, ...], target_dir: Path,
) -> tuple[list[dict[str, Any]], list[dict[str, str]]]:
    # Let Cargo supply the runtime environment and worker binary layout. --show-output keeps
    # successful fixture markers separate from the libtest status line, even in a serial run.
    result = command([
        "cargo", "test", "--locked", "--target-dir", str(target_dir), "--message-format=json",
        "-p", target.package, "--test", target.name, name, "--", "--exact", "--show-output", "--color", "never",
    ])
    targets = (target, *WORKER_BINARIES) if target == PACKAGE else (target,)
    executables, lines = cargo_artifacts(result.stdout.decode("utf-8", errors="replace").splitlines(), targets, target_dir)
    parts = exact_result(result.returncode, lines, name, expected_parts)
    identities = [executable_identity(item, executables[item], target_dir) for item in targets]
    if len({item["path_from_cargo_target_dir"] for item in identities}) != len(identities):
        raise UnverifiedTest("the test and embedded worker paths are not distinct")
    return identities, parts


def generated_fixture(
    fixture_runs: list[dict[str, Any]], sources: dict[str, dict[str, str]],
) -> dict[str, Any]:
    manifest = {"kind": "observed-generated-conversion-fixtures", "inputs": sources, "runs": fixture_runs}
    return {**manifest, "sha256": hashlib.sha256(json_bytes(manifest)).hexdigest()}


def observe_component(
    ec_id: str, target_dir: Path, cargo_lock: dict[str, str],
) -> tuple[dict[str, Any], str]:
    if ec_id in CONVERT_CASES:
        target, cases = CONVERT, CONVERT_CASES[ec_id]
    elif ec_id == "EC-009":
        target, cases = PACKAGE, ((EC009_TEST, ("malformed-image-corpus",)),)
    else:
        target, cases = MEDIA, ((EC010_TEST, ()),)

    component = {"status": "not-run", "test_source": source_identity(target.source), "tests": []}
    fixture_runs = []
    identities = None
    log_lines = []
    for name, expected_parts in cases:
        try:
            binaries, parts = run_exact_test(target, name, expected_parts, target_dir)
            if identities is not None and identities != binaries:
                raise UnverifiedTest("test executable identity changed between exact runs")
        except UnverifiedTest as error:
            component["tests"].append({"name": name, "status": error.status, "reason": str(error)})
            log_lines.append(f"test {name}: {error.status}; {error}")
            continue
        identities = binaries
        component["tests"].append({"name": name, "status": "pass"})
        fixture_runs.append({"test": name, "parts": parts})
        log_lines.append(f"test {name}: passed")
        log_lines.extend(f"fixture {part['name']}: sha256={part['sha256']}" for part in parts)

    statuses = {test["status"] for test in component["tests"]}
    if statuses == {"pass"}:
        component.update(status="pass", executables=identities)
        if target == CONVERT:
            component["fixture"] = generated_fixture(fixture_runs, {
                "test_source": component["test_source"],
                "font_generator": source_identity(FONT_GENERATOR),
                "cargo_lock": cargo_lock,
            })
        elif target == PACKAGE:
            component["fixture"] = {
                "kind": "observed-malformed-image-corpus",
                "zip_builder": source_identity(ZIP_BUILDER),
                "sha256": fixture_runs[0]["parts"][0]["sha256"],
            }
        else:
            component["fixture"] = {"kind": "checked-in-jpeg", **source_identity(EC010_FIXTURE)}
    elif "fail" in statuses:
        component["status"] = "fail"
    return component, "\n".join(log_lines) + "\n"


def evidence_command(*args: str, data: bytes | None = None) -> None:
    result = command([sys.executable, str(ROOT / RECORDER), *args], data=data)
    if result.returncode:
        raise RuntimeError(f"the in-tree QA-004 recorder could not {args[0]} component evidence")


def write_artifact(output_dir: Path, manifest: dict[str, Any], logs: dict[str, str]) -> None:
    output_dir.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="qa-102-", dir=output_dir.parent) as temp:
        staging = Path(temp) / "artifact"
        staging.mkdir()
        receipts = []
        for ec_id, component in manifest["components"].items():
            stem = ec_id.lower()
            log_path = staging / f"{stem}.log"
            log_path.write_bytes(logs[ec_id].encode("utf-8"))
            component.update(test_log=log_path.name, test_log_sha256=sha256(log_path))
            if component["status"] != "pass":
                continue
            receipt_path = staging / f"{stem}.json"
            component["receipt"] = receipt_path.name
            evidence_command("record", "-", "--output", str(receipt_path), data=json_bytes({
                "schema_version": 1,
                "level": "integration",
                "execution": "automated",
                "procedure_id": None,
                "ec_ids": [ec_id],
                "source_hash": component["test_source"]["sha256"],
                "binary_hash": component["executables"][0]["sha256"],
                "fixture_hash": component["fixture"]["sha256"],
                "environment": {
                    "availability": "present",
                    "os": "Windows hosted GitHub Actions runner",
                    "session": "headless CI; no interactive session",
                    "compositor": "not exercised",
                    "gpu": "not exercised",
                },
                "permissions": {"state": "granted", "items": ["contents-read"]},
                "result": {"status": "pass", "summary": f"{ec_id} exact test execution passed. {SCOPE}"},
                "evidence_path": "run.json",
                "issue": "QA-102",
                "reviewer": "ci-runner",
                "date": manifest["date"],
            }))
            receipts.append(receipt_path)
        (staging / "run.json").write_bytes(json_bytes(manifest) + b"\n")
        if sum(file.stat().st_size for file in staging.iterdir()) > MAX_ARTIFACT_BYTES:
            raise RuntimeError("the sanitized QA-102 artifact exceeds its size limit")
        # Validate the completed, quiescent tree before exposing it for upload.
        for receipt in receipts:
            evidence_command("validate", str(receipt), "--evidence-root", str(staging))
        staging.rename(output_dir)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output-dir", type=Path, required=True, help="new hosted evidence output directory")
    args = parser.parse_args()
    output_dir = args.output_dir.resolve()
    target_dir = ROOT / "target"
    if target_dir.exists() or output_dir.exists():
        raise RuntimeError("QA-102 requires fresh Cargo target and evidence output directories")
    manifest = {
        "schema_version": 2,
        "scope": SCOPE,
        "date": datetime.now(timezone.utc).date().isoformat(),
        **run_identity(),
        "reporting": "GitHub Actions metadata is not authentication; ci-runner is not a human reviewer.",
        "qa004": {"recorder": source_identity(RECORDER), "schema": source_identity(SCHEMA)},
        "cargo_lock": source_identity(LOCKFILE),
        "components": {},
    }
    logs = {}
    for ec_id in (*CONVERT_CASES, "EC-009", "EC-010"):
        component, logs[ec_id] = observe_component(ec_id, target_dir, manifest["cargo_lock"])
        manifest["components"][ec_id] = component
        print(f"{ec_id}: {component['status']}", flush=True)
    verify_checkout(manifest["checkout"]["sha"])
    write_artifact(output_dir, manifest, logs)
    with Path(os.environ["GITHUB_OUTPUT"]).open("a", encoding="utf-8", newline="\n") as output:
        output.write("evidence_ready=true\n")
    return int(any(component["status"] != "pass" for component in manifest["components"].values()))


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except RuntimeError as error:
        print(f"error: {error}", file=sys.stderr)
        raise SystemExit(2) from None
    except OSError:
        print("error: QA-102 evidence could not access a required input or output", file=sys.stderr)
        raise SystemExit(2) from None
