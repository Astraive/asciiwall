#!/usr/bin/env python3
"""Trust-separation lint for .github/workflows (standard library, text based, read-only)."""
from __future__ import annotations

from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[1]
WORKFLOWS = ROOT / ".github" / "workflows"
PROTECTED_RELEASES = {"release-prepare.yml", "release-sign-publish.yml", "library-release.yml"}
INTEGRATION = "integration.yml"
USES = re.compile(r"^\s*(?:-\s*)?uses:\s*(\S+)")
PINNED = re.compile(r"^[\w.-]+/[\w./-]+@[0-9a-f]{40}$")
PR_TRIGGER = re.compile(r"^\s{2}pull_request(?:_target)?:|^on:\s*\[?.*pull_request|^\s{2}pull_request_target\b", re.M)
SECRET = re.compile(r"\$\{\{\s*secrets\.(?!GITHUB_TOKEN)")
WRITE = re.compile(r"^\s+(?:contents|packages|id-token|attestations|actions|deployments|pull-requests|checks|statuses):\s*write", re.M)


def check(path: Path) -> list[str]:
    text = path.read_text(encoding="utf-8")
    name = path.name
    errors = []
    for number, line in enumerate(text.splitlines(), 1):
        match = USES.match(line)
        if match and not match[1].startswith("./") and not PINNED.match(match[1]):
            errors.append(f"{name}:{number}: external action {match[1]} is not pinned to a full commit SHA")
        if "--all-features" in line and not line.lstrip().startswith("#"):
            errors.append(f"{name}:{number}: unconditional --all-features is not allowed; use named feature sets")
    if re.search(r"^\s{2}pull_request_target\b|pull_request_target:", text, re.M):
        errors.append(f"{name}: pull_request_target is forbidden")
    pr_triggered = bool(re.search(r"^\s{2}pull_request:", text, re.M))
    if pr_triggered:
        if WRITE.search(text):
            errors.append(f"{name}: pull-request workflow requests a write permission")
        if SECRET.search(text):
            errors.append(f"{name}: pull-request workflow references a non-default secret")
        if "upload-artifact" in text and "release" in name:
            errors.append(f"{name}: pull-request workflow must not feed the release artifact channel")
    protected_release = name in PROTECTED_RELEASES
    if protected_release or name == INTEGRATION:
        kind = "privileged workflow" if protected_release else "integration CI"
        if PR_TRIGGER.search(text):
            errors.append(f"{name}: {kind} must not run on pull_request")
        if re.search(r"^\s{2}workflow_run:", text, re.M):
            errors.append(f"{name}: {kind} must not be chained from untrusted workflow_run")
    if protected_release and "environment:" not in text:
        errors.append(f"{name}: privileged workflow must name a protected environment")
    if name == INTEGRATION:
        if re.search(r"^\s+environment:", text, re.M):
            errors.append(f"{name}: integration CI must not create deployments")
        if WRITE.search(text) or SECRET.search(text):
            errors.append(f"{name}: integration CI must not use write permissions or custom secrets")
    if re.search(r"^permissions:", text, re.M) is None:
        errors.append(f"{name}: missing top-level permissions block (default token must be explicit)")
    if "persist-credentials: false" not in text and "actions/checkout" in text:
        errors.append(f"{name}: checkout must set persist-credentials: false")
    if name == "release-sign-publish.yml" and "release_manifest.py verify" not in text:
        errors.append(f"{name}: signing must verify the manifest before attesting")
    return errors


def main() -> int:
    errors = []
    for path in sorted(WORKFLOWS.glob("*.yml")):
        errors.extend(check(path))
    for error in errors:
        print(error, file=sys.stderr)
    if not errors:
        print("workflow trust policy OK")
    return 1 if errors else 0


if __name__ == "__main__":
    raise SystemExit(main())
