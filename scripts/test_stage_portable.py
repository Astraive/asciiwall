#!/usr/bin/env python3
"""Staging and signing-hook scenarios for packaging/windows/stage-portable.py (REL-003)."""
from __future__ import annotations

import json
from pathlib import Path
import runpy
import struct
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
M = runpy.run_path(str(ROOT / "packaging" / "windows" / "stage-portable.py"))
stage, StageError = M["stage"], M["StageError"]
THUMB = "0123456789abcdef0123456789abcdef01234567"


def fake_pe(machine: int) -> bytes:
    head = bytearray(64)
    head[:2] = b"MZ"
    struct.pack_into("<I", head, 0x3C, 64)
    return bytes(head) + b"PE\0\0" + struct.pack("<H", machine) + b"\0" * 32


def bins(tmp: Path, machine: int = 0x8664, skip: str | None = None) -> Path:
    directory = tmp / "bin"
    directory.mkdir()
    for name in ("asciiwall.exe", "asciiwall-desktop.exe", "asciiwall-setup.exe"):
        if name != skip:
            (directory / name).write_bytes(fake_pe(machine))
    return directory


class Result:
    def __init__(self, code: int) -> None:
        self.returncode = code


class StagePortableTests(unittest.TestCase):
    def test_stages_installer_payload_with_explicit_data_root_marker(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            tmp = Path(raw)
            inventory = stage(bins(tmp), tmp / "out", "x86_64", "1.2.3")
            paths = {entry["path"] for entry in inventory["files"]}
            self.assertTrue({"asciiwall.exe", "asciiwall-desktop.exe", "asciiwall-setup.exe",
                             "portable.marker"} <= paths)
            self.assertTrue(any(path.startswith("notices/") for path in paths))
            self.assertEqual(inventory["app_version"], "1.2.3")
            self.assertFalse(inventory["signed"])
            self.assertFalse(inventory["downloads_at_first_run"])
            marker = (tmp / "out" / "portable.marker").read_text(encoding="utf-8")
            self.assertIn("\ndata-root = data\n", marker)
            on_disk = json.loads((tmp / "out" / "inventory.json").read_text(encoding="utf-8"))
            # Exactly the fields the Rust verifier accepts (deny_unknown_fields).
            self.assertEqual(set(on_disk), {"schema_version", "architecture", "signed",
                                            "downloads_at_first_run", "files", "app_version"})

    def test_missing_setup_architecture_mismatch_and_bad_version_are_refused(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            tmp = Path(raw)
            with self.assertRaisesRegex(StageError, "asciiwall-setup.exe"):
                stage(bins(tmp, skip="asciiwall-setup.exe"), tmp / "a", "x86_64")
        with tempfile.TemporaryDirectory() as raw:
            tmp = Path(raw)
            with self.assertRaisesRegex(StageError, "architecture mismatch"):
                stage(bins(tmp, machine=0xAA64), tmp / "b", "x86_64")
        with tempfile.TemporaryDirectory() as raw:
            tmp = Path(raw)
            with self.assertRaisesRegex(StageError, "invalid version"):
                stage(bins(tmp), tmp / "c", "x86_64", "latest")

    def test_signing_hook_signs_then_verifies_every_binary_before_marking_signed(self) -> None:
        calls: list[list[str]] = []

        def run(command, check=False):
            calls.append(command)
            return Result(0)

        env = {"ASCIIWALL_SIGN_CERT_SHA1": THUMB, "ASCIIWALL_TIMESTAMP_URL": "https://ts.example"}
        with tempfile.TemporaryDirectory() as raw:
            tmp = Path(raw)
            inventory = stage(bins(tmp), tmp / "out", "x86_64", sign=True, run=run, env=env)
        self.assertTrue(inventory["signed"])
        self.assertEqual(len(calls), 6)
        self.assertEqual([c[1] for c in calls], ["sign", "verify"] * 3)
        self.assertIn("/pa", calls[1])
        self.assertEqual(calls[0][2:8], ["/sha1", THUMB, "/fd", "SHA256", "/tr", "https://ts.example"])

    def test_signing_hook_refuses_without_certificate_or_on_failed_verification(self) -> None:
        with tempfile.TemporaryDirectory() as raw:
            tmp = Path(raw)
            with self.assertRaisesRegex(StageError, "ASCIIWALL_SIGN_CERT_SHA1"):
                stage(bins(tmp), tmp / "out", "x86_64", sign=True, run=None, env={})

        def failing_verify(command, check=False):
            return Result(1 if command[1] == "verify" else 0)

        env = {"ASCIIWALL_SIGN_CERT_SHA1": THUMB, "ASCIIWALL_TIMESTAMP_URL": "https://ts.example"}
        with tempfile.TemporaryDirectory() as raw:
            tmp = Path(raw)
            with self.assertRaisesRegex(StageError, "verify failed"):
                stage(bins(tmp), tmp / "out", "x86_64", sign=True, run=failing_verify, env=env)
            self.assertFalse((tmp / "out" / "inventory.json").exists())


if __name__ == "__main__":
    unittest.main()
