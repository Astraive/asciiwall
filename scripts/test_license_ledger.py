#!/usr/bin/env python3
"""Artifact-inventory and policy scenarios for scripts/license_ledger.py [REL-002]."""
from __future__ import annotations

import copy
import hashlib
import json
from pathlib import Path, PureWindowsPath
import runpy
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
L = runpy.run_path(str(ROOT / "scripts" / "license_ledger.py"))
LEDGER = json.loads((ROOT / "docs" / "delivery" / "license-ledger.json").read_text(encoding="utf-8"))
FFMPEG = next(n for n in LEDGER["native_components"] if n["component"] == "FFmpeg")


def sha(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def build(tmp: Path, mutate=None) -> Path:
    root = tmp / "dist"
    root.mkdir()
    dlls = {f"{n}-1.dll": n.encode() for n in ("avcodec", "avformat", "avutil")}
    for name, data in dlls.items():
        (root / name).write_bytes(data)
    (root / "ascii-media-video-worker.exe").write_bytes(b"worker")
    (root / "COPYING.LGPLv2.1").write_bytes(b"lgpl")
    (root / "THIRD-PARTY-NOTICES.txt").write_text("notices")
    (root / "SOURCE-OFFER.txt").write_text("offer for ffmpeg")
    (root / "worker-package-provenance.json").write_text("{}")
    prov = {
        "source": {"version": FFMPEG["version"], "archiveSha256": FFMPEG["source"]["sha256"]},
        "configure": {"arguments": ["./configure", *FFMPEG["build"]["configure_flags"], "--prefix=/x/p"],
                      "enabledComponents": list(FFMPEG["build"]["enabled_components"])},
        "artifacts": [{"path": f"bin/{n}", "sha256": sha(d)} for n, d in dlls.items()]
        + [{"path": "COPYING.LGPLv2.1", "sha256": sha(b"lgpl")}],
    }
    if mutate:
        mutate(root, prov)
    (root / "ffmpeg-provenance.json").write_text(json.dumps(prov))
    return root


def errors_for(mutate=None) -> list[str]:
    with tempfile.TemporaryDirectory() as tmp:
        return L["verify_artifact"](build(Path(tmp), mutate), LEDGER, "windows-x64-video-worker")


class ArtifactInventory(unittest.TestCase):
    def test_matching_artifact_passes(self):
        self.assertEqual(errors_for(), [])

    def test_unlisted_file_rejected(self):
        self.assertTrue(any("not in ledger" in e for e in errors_for(lambda r, p: (r / "extra.dll").write_bytes(b"x"))))

    def test_font_binary_rejected(self):
        self.assertTrue(any("font binary" in e for e in errors_for(lambda r, p: (r / "Mystery.ttf").write_bytes(b"x"))))

    def test_missing_notice_rejected(self):
        self.assertTrue(any("SOURCE-OFFER.txt" in e for e in errors_for(lambda r, p: (r / "SOURCE-OFFER.txt").unlink())))

    def test_unfilled_source_offer_rejected(self):
        self.assertTrue(any("unfilled" in e for e in errors_for(lambda r, p: (r / "SOURCE-OFFER.txt").write_text("{{CONTACT}}"))))

    def test_tampered_dll_rejected(self):
        self.assertTrue(any("DLL hash" in e for e in errors_for(lambda r, p: (r / "avcodec-1.dll").write_bytes(b"evil"))))

    def test_gpl_flag_rejected(self):
        self.assertTrue(any("forbidden" in e for e in errors_for(lambda r, p: p["configure"]["arguments"].append("--enable-gpl"))))

    def test_extra_codec_flag_rejected(self):
        def mutate(r, p):
            p["configure"]["arguments"].append("--enable-decoder=h264")
        self.assertTrue(any("differ from the reviewed" in e for e in errors_for(mutate)))

    def test_component_drift_rejected(self):
        def mutate(r, p):
            p["configure"]["enabledComponents"].append("H264_DECODER")
        self.assertTrue(any("enabled components" in e for e in errors_for(mutate)))

    def test_source_hash_drift_rejected(self):
        def mutate(r, p):
            p["source"]["archiveSha256"] = "0" * 64
        self.assertTrue(any("source hash" in e for e in errors_for(mutate)))

    def test_fourth_dll_rejected(self):
        self.assertTrue(errors_for(lambda r, p: (r / "avcodec-2.dll").write_bytes(b"x")))

    def test_unknown_distribution(self):
        with tempfile.TemporaryDirectory() as tmp:
            self.assertTrue(L["verify_artifact"](Path(tmp), LEDGER, "nope"))


class FixtureInventory(unittest.TestCase):
    def test_mixed_case_fixtures_sort_by_posix_path(self):
        class WindowsFixturePath(PureWindowsPath):
            def glob(self, pattern):
                if pattern == "fuzz/corpus/*/*":
                    return [self / "fuzz/corpus/image_decode" / name for name in ("alpha", "MANIFEST.json")]
                return []

            def is_file(self):
                return True

            def read_bytes(self):
                return b"{}"

        inventory = L["fixture_inventory"]
        with patch.dict(inventory.__globals__, ROOT=WindowsFixturePath("repo")):
            self.assertEqual(
                [entry["path"] for entry in inventory()],
                ["fuzz/corpus/image_decode/MANIFEST.json", "fuzz/corpus/image_decode/alpha"],
            )


class LedgerPolicy(unittest.TestCase):
    def test_committed_ledger_has_no_policy_errors(self):
        self.assertEqual(L["policy_errors"](LEDGER), [])

    def test_missing_licence_blocks(self):
        led = copy.deepcopy(LEDGER)
        led["rust_crates"].append({"name": "x", "version": "1", "scope": "runtime", "policy": "unresolved", "license": None})
        self.assertTrue(L["policy_errors"](led))

    def test_copyleft_without_review_blocks(self):
        status, _ = L["classify_licence"]("GPL-3.0-only")
        self.assertEqual(status, "review-required")
        self.assertEqual(L["classify_licence"]("MIT OR LGPL-2.1-or-later")[0], "ok")
        self.assertEqual(L["classify_licence"](None)[0], "unresolved")

    def test_font_without_manifest_blocks(self):
        led = copy.deepcopy(LEDGER)
        led["fonts"].append({"path": "assets/x.ttf", "sha256": "0" * 64, "manifest": False})
        self.assertTrue(any("manifest" in e for e in L["policy_errors"](led)))

    def test_patent_review_not_claimed_without_reviewer(self):
        led = copy.deepcopy(LEDGER)
        led["native_components"][0]["patent_review"]["status"] = "cleared"
        self.assertTrue(L["policy_errors"](led))

    def test_ffmpeg_profile_is_lgpl_only(self):
        self.assertFalse(FFMPEG["build"]["gpl"] or FFMPEG["build"]["nonfree"])
        self.assertEqual(FFMPEG["patent_review"]["status"], "pending-review")


if __name__ == "__main__":
    unittest.main(verbosity=1)
