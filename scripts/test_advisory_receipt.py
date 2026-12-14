#!/usr/bin/env python3
"""Parsing and policy scenarios for scripts/advisory_receipt.py [REL-001]."""
from __future__ import annotations

from datetime import datetime, timedelta, timezone
import json
from pathlib import Path
import runpy
import unittest

ROOT = Path(__file__).resolve().parents[1]
A = runpy.run_path(str(ROOT / "scripts" / "advisory_receipt.py"))
NOW = datetime(2026, 12, 15, 12, 0, tzinfo=timezone.utc)
WEEK = timedelta(days=7)


def deny_stderr(**errors: int) -> str:
    fields = {
        name: {"errors": errors.get(name, 0), "helps": 3, "notes": 1, "warnings": 2}
        for name in ("advisories", "bans", "licenses", "sources")
    }
    noise = json.dumps({"type": "diagnostic", "fields": {"severity": "warning", "message": "duplicate"}})
    return "\n".join(["Compiling policy", noise, json.dumps({"type": "summary", "fields": fields})])


def receipt(**changes) -> dict:
    base = {
        "tools": dict(A["PINNED_TOOLS"]),
        "databases": {
            "cargo-deny": {"revision": "a" * 40, "committed": "2026-12-14T08:00:00+02:00"},
            "cargo-audit": {"revision": "b" * 40, "committed": "2026-12-13T08:00:00+00:00"},
        },
        "cargo_deny": {"checks": A["parse_deny_summary"](deny_stderr())},
        "cargo_audit": {"vulnerabilities": []},
    }
    base.update(changes)
    return base


class ParsingTests(unittest.TestCase):
    def test_tool_versions_come_from_the_first_line(self):
        self.assertEqual(A["parse_tool_version"]("cargo-deny 0.20.2\n"), "0.20.2")
        # cargo-audit prints its own name twice through the cargo subcommand shim.
        self.assertEqual(A["parse_tool_version"]("cargo-audit-audit 0.22.2"), "0.22.2")
        for bad in ("", "cargo-deny", "error: no such command: `deny`"):
            with self.assertRaises(A["ScanError"]):
                A["parse_tool_version"](bad)

    def test_deny_summary_needs_every_check(self):
        checks = A["parse_deny_summary"](deny_stderr(licenses=2))
        self.assertEqual(checks["licenses"], {"errors": 2, "warnings": 2})
        self.assertEqual(set(checks), {"advisories", "bans", "licenses", "sources"})
        with self.assertRaises(A["ScanError"]):
            A["parse_deny_summary"]("error: failed to load advisory database\n")
        partial = json.dumps({"type": "summary", "fields": {"advisories": {"errors": 0}}})
        with self.assertRaises(A["ScanError"]):
            A["parse_deny_summary"](partial)

    def test_audit_report_lists_vulnerability_and_warning_ids(self):
        report = {
            "database": {"advisory-count": 3},
            "lockfile": {"dependency-count": 12},
            "vulnerabilities": {"found": True, "count": 1, "list": [{"advisory": {"id": "RUSTSEC-2099-0001"}}]},
            "warnings": {
                "yanked": [{"advisory": None, "package": {"name": "crate", "version": "1.0.0"}}],
                "unmaintained": [{"advisory": {"id": "RUSTSEC-2024-0436"}}],
            },
        }
        parsed = A["parse_audit_report"](json.dumps(report))
        self.assertEqual(parsed["dependency_count"], 12)
        self.assertEqual(parsed["vulnerabilities"], ["RUSTSEC-2099-0001"])
        self.assertEqual(parsed["warnings"], {"unmaintained": ["RUSTSEC-2024-0436"], "yanked": ["crate@1.0.0"]})
        for bad in ("", "{}", "[1]"):
            with self.assertRaises(A["ScanError"]):
                A["parse_audit_report"](bad)


class PolicyTests(unittest.TestCase):
    def test_clean_scan_on_a_fresh_database_passes(self):
        self.assertEqual(A["evaluate"](receipt(), NOW, WEEK), ("pass", []))

    def test_a_clean_scan_on_an_old_database_is_stale_not_pass(self):
        old = receipt()
        old["databases"]["cargo-audit"]["committed"] = "2026-10-13T12:39:39+02:00"
        status, reasons = A["evaluate"](old, NOW, WEEK)
        self.assertEqual(status, "stale")
        self.assertEqual(len(reasons), 1)
        self.assertIn("cargo-audit advisory database is 63 day(s) old", reasons[0])

    def test_findings_and_unpinned_tools_fail_before_freshness(self):
        failing = receipt(
            tools={"cargo-deny": "0.20.1", "cargo-audit": "0.22.2"},
            cargo_deny={"checks": A["parse_deny_summary"](deny_stderr(bans=1, advisories=2))},
            cargo_audit={"vulnerabilities": ["RUSTSEC-2099-0001"]},
        )
        failing["databases"]["cargo-deny"]["committed"] = "2020-01-01T00:00:00+00:00"
        status, reasons = A["evaluate"](failing, NOW, WEEK)
        self.assertEqual(status, "fail")
        self.assertEqual(
            reasons,
            [
                "cargo-deny 0.20.1 is not the pinned 0.20.2",
                "cargo-deny advisories: 2 error(s)",
                "cargo-deny bans: 1 error(s)",
                "cargo-audit vulnerability RUSTSEC-2099-0001",
            ],
        )
        missing = receipt(tools={"cargo-deny": "0.20.2"})
        self.assertEqual(A["evaluate"](missing, NOW, WEEK)[0], "fail")

    def test_the_policy_file_pins_the_reviewed_tool_and_sources(self):
        policy = (ROOT / "deny.toml").read_text(encoding="utf-8")
        self.assertIn(f"cargo-deny {A['PINNED_TOOLS']['cargo-deny']}", policy)
        self.assertIn('unknown-git = "deny"', policy)
        self.assertIn('yanked = "deny"', policy)
        workflow = (ROOT / ".github" / "workflows" / "security-analysis.yml").read_text(encoding="utf-8")
        for tool, version in A["PINNED_TOOLS"].items():
            self.assertIn(f"cargo install --locked {tool} --version {version}", workflow)


if __name__ == "__main__":
    unittest.main()
