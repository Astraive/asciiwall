#!/usr/bin/env python3
"""Pinned Rust advisory/license scan with an advisory-database receipt [REL-001, REL-002, REL-009].

Runs the pinned `cargo-deny` policy (`deny.toml`) and `cargo-audit` over `Cargo.lock` and writes a
receipt that records what the result is worth: the exact tool versions, the advisory database
revision and commit time each tool used, the lockfile digest, every finding id, and whether the
database was older than the freshness window. A clean result against a stale database is
reported as `stale`, never as `pass`.

    python scripts/advisory_receipt.py [--fetch] [--max-age-days 7] [--allow-stale] [--out FILE]

Without `--fetch` both tools run offline against the databases already on disk (nothing is
downloaded). Exit status: 0 pass (or stale with --allow-stale), 1 findings, stale database or
wrong tool version, 2 a tool or database could not be run or read.
"""
from __future__ import annotations

import argparse
from datetime import datetime, timedelta, timezone
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
RECEIPT_VERSION = 1
# Reviewed tool pins; CI installs exactly these with `cargo install --locked --version`.
PINNED_TOOLS = {"cargo-deny": "0.20.2", "cargo-audit": "0.22.2"}
DEFAULT_MAX_AGE_DAYS = 7
VERSION = re.compile(r"(\d+\.\d+\.\d+)\s*$")


class ScanError(Exception):
    """A tool or database could not be run or read (exit 2)."""


def parse_tool_version(output: str) -> str:
    """Last `x.y.z` on the first line of `<tool> --version` output."""
    first = output.strip().splitlines()[0] if output.strip() else ""
    match = VERSION.search(first)
    if not match:
        raise ScanError(f"unrecognized version output: {first!r}")
    return match[1]


def parse_deny_summary(stderr: str) -> dict:
    """The per-check error/warning counts from `cargo deny --format json check`."""
    summary = None
    for line in stderr.splitlines():
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            record = json.loads(line)
        except json.JSONDecodeError:
            continue
        if record.get("type") == "summary":
            summary = record.get("fields")
    if not isinstance(summary, dict):
        raise ScanError("cargo-deny produced no summary record")
    checks = {}
    for name in ("advisories", "bans", "licenses", "sources"):
        counts = summary.get(name)
        if not isinstance(counts, dict):
            raise ScanError(f"cargo-deny summary lacks the {name} check")
        checks[name] = {"errors": int(counts.get("errors", 0)), "warnings": int(counts.get("warnings", 0))}
    return checks


def parse_audit_report(stdout: str) -> dict:
    """Vulnerability ids and warning ids from `cargo audit --json`."""
    try:
        report = json.loads(stdout)
        vulnerabilities = report["vulnerabilities"]["list"]
        warnings = report.get("warnings", {})
        dependency_count = report["lockfile"]["dependency-count"]
    except (json.JSONDecodeError, KeyError, TypeError) as error:
        raise ScanError(f"unreadable cargo-audit report: {error}") from error

    def ident(entry: dict) -> str:
        advisory = entry.get("advisory") or {}
        package = entry.get("package") or {}
        return advisory.get("id") or f"{package.get('name')}@{package.get('version')}"

    return {
        "dependency_count": dependency_count,
        "vulnerabilities": sorted(ident(v) for v in vulnerabilities),
        "warnings": {kind: sorted(ident(w) for w in entries) for kind, entries in sorted(warnings.items())},
    }


def database_age(committed: str, now: datetime) -> timedelta:
    return now - datetime.fromisoformat(committed)


def evaluate(receipt: dict, now: datetime, max_age: timedelta) -> tuple[str, list[str]]:
    """Overall status (`pass`, `stale`, `fail`) and the reasons behind it."""
    reasons = []
    for tool, pinned in PINNED_TOOLS.items():
        found = receipt["tools"].get(tool)
        if found != pinned:
            reasons.append(f"{tool} {found} is not the pinned {pinned}")
    for name, counts in receipt["cargo_deny"]["checks"].items():
        if counts["errors"]:
            reasons.append(f"cargo-deny {name}: {counts['errors']} error(s)")
    for advisory in receipt["cargo_audit"]["vulnerabilities"]:
        reasons.append(f"cargo-audit vulnerability {advisory}")
    if reasons:
        return "fail", reasons
    stale = []
    for tool, database in receipt["databases"].items():
        age = database_age(database["committed"], now)
        if age > max_age:
            stale.append(f"{tool} advisory database is {age.days} day(s) old (limit {max_age.days})")
    return ("stale", stale) if stale else ("pass", [])


def git_revision(path: Path) -> dict:
    result = subprocess.run(
        ["git", "-C", str(path), "log", "-1", "--format=%H %cI"],
        capture_output=True, text=True, check=False,
    )
    parts = result.stdout.split()
    if result.returncode != 0 or len(parts) != 2:
        raise ScanError(f"advisory database at {path} is not a readable git checkout")
    return {"revision": parts[0], "committed": parts[1]}


def cargo_home() -> Path:
    return Path(os.environ.get("CARGO_HOME") or Path.home() / ".cargo")


def deny_database() -> dict:
    """The cargo-deny database: the single checkout under `$CARGO_HOME/advisory-dbs`."""
    candidates = sorted(p for p in (cargo_home() / "advisory-dbs").glob("advisory-db-*") if p.is_dir())
    if len(candidates) != 1:
        raise ScanError(f"expected one cargo-deny advisory database, found {len(candidates)}")
    return git_revision(candidates[0])


def audit_database() -> dict:
    return git_revision(cargo_home() / "advisory-db")


def run(arguments: list[str]) -> subprocess.CompletedProcess:
    try:
        return subprocess.run(arguments, cwd=ROOT, capture_output=True, text=True, check=False)
    except OSError as error:
        raise ScanError(f"could not run {arguments[0]} {arguments[1]}: {error}") from error


def scan(fetch: bool) -> dict:
    tools = {
        tool: parse_tool_version(run(["cargo", tool.removeprefix("cargo-"), "--version"]).stdout)
        for tool in PINNED_TOOLS
    }
    deny_arguments = ["cargo", "deny", "--locked", "--format", "json"]
    if not fetch:
        deny_arguments.append("--offline")
    deny = run(deny_arguments + ["check"])
    audit_arguments = ["cargo", "audit", "--json"]
    if not fetch:
        audit_arguments += ["--no-fetch", "--stale"]
    audit = run(audit_arguments)
    lockfile = (ROOT / "Cargo.lock").read_bytes()
    return {
        "receipt_version": RECEIPT_VERSION,
        "tickets": ["REL-001", "REL-002", "REL-009"],
        "lockfile_sha256": hashlib.sha256(lockfile).hexdigest(),
        "policy_sha256": hashlib.sha256((ROOT / "deny.toml").read_bytes()).hexdigest(),
        "fetched": fetch,
        "tools": tools,
        "databases": {"cargo-deny": deny_database(), "cargo-audit": audit_database()},
        "cargo_deny": {"exit_code": deny.returncode, "checks": parse_deny_summary(deny.stderr)},
        "cargo_audit": {"exit_code": audit.returncode, **parse_audit_report(audit.stdout)},
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--fetch", action="store_true", help="update the advisory databases first")
    parser.add_argument("--max-age-days", type=int, default=DEFAULT_MAX_AGE_DAYS)
    parser.add_argument("--allow-stale", action="store_true", help="exit 0 for a clean scan on an old database")
    parser.add_argument("--out", type=Path, help="write the receipt here instead of standard output")
    arguments = parser.parse_args(argv)
    if arguments.max_age_days < 0:
        parser.error("--max-age-days must not be negative")
    try:
        receipt = scan(arguments.fetch)
    except ScanError as error:
        print(f"advisory scan unavailable: {error}", file=sys.stderr)
        return 2
    now = datetime.now(timezone.utc)
    status, reasons = evaluate(receipt, now, timedelta(days=arguments.max_age_days))
    receipt["scanned_at"] = now.replace(microsecond=0).isoformat()
    receipt["max_age_days"] = arguments.max_age_days
    receipt["status"] = status
    receipt["reasons"] = reasons
    text = json.dumps(receipt, indent=2, sort_keys=True) + "\n"
    if arguments.out:
        arguments.out.write_text(text, encoding="utf-8")
    else:
        sys.stdout.write(text)
    for reason in reasons:
        print(f"{status}: {reason}", file=sys.stderr)
    if status == "pass" or (status == "stale" and arguments.allow_stale):
        return 0
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
