#!/usr/bin/env python3
"""Poisoned/mismatched signing-input scenarios for scripts/release_manifest.py."""
from __future__ import annotations

import hashlib
import json
from pathlib import Path
import runpy
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
M = runpy.run_path(str(ROOT / "scripts" / "release_manifest.py"))
verify, ManifestError = M["verify"], M["ManifestError"]


def build(tmp: Path, mutate=None) -> tuple[Path, Path, str]:
    root = tmp / "incoming"
    root.mkdir()
    (root / "a.bin").write_bytes(b"artifact")
    manifest = {
        "schema_version": 1, "source_date_epoch": 1, "toolchain": {}, "cargo_lock_sha256": "0" * 64,
        "features": ["default"], "targets": ["t"],
        "artifacts": [{"path": "a.bin", "bytes": 8, "sha256": hashlib.sha256(b"artifact").hexdigest()}],
    }
    if mutate:
        mutate(manifest)
    path = root / "release-manifest.json"
    path.write_text(json.dumps(manifest), encoding="utf-8")
    return path, root, hashlib.sha256(path.read_bytes()).hexdigest()


class VerifyTests(unittest.TestCase):
    def check_rejected(self, mutate=None, tamper=None, digest=None):
        with tempfile.TemporaryDirectory() as raw:
            tmp = Path(raw)
            path, root, good = build(tmp, mutate)
            if tamper:
                tamper(root)
            with self.assertRaises(ManifestError):
                verify(path, root, digest or good)

    def test_accepts_matching_input(self):
        with tempfile.TemporaryDirectory() as raw:
            path, root, digest = build(Path(raw))
            verify(path, root, digest)

    def test_rejects_substituted_artifact(self):
        self.check_rejected(tamper=lambda r: (r / "a.bin").write_bytes(b"poisoned!"))

    def test_rejects_wrong_manifest_digest(self):
        self.check_rejected(digest="1" * 64)

    def test_rejects_extra_unlisted_file(self):
        self.check_rejected(tamper=lambda r: (r / "extra.bin").write_bytes(b"x"))

    def test_rejects_path_escape(self):
        self.check_rejected(mutate=lambda m: m["artifacts"][0].update(path="../a.bin"))

    def test_rejects_missing_artifact(self):
        self.check_rejected(tamper=lambda r: (r / "a.bin").unlink())

    def test_rejects_malformed_hash(self):
        self.check_rejected(mutate=lambda m: m["artifacts"][0].update(sha256="zz"))


if __name__ == "__main__":
    unittest.main()
