#!/usr/bin/env python3
"""Unit tests for scripts/feature-subsets.py (no cargo invocation)."""
from __future__ import annotations

from pathlib import Path
import dataclasses
import json
import runpy
import unittest

ROOT = Path(__file__).resolve().parents[1]
MODULE = runpy.run_path(str(ROOT / "scripts" / "feature-subsets.py"))
SUBSETS = MODULE["SUBSETS"]
BY_NAME = {subset.name: subset for subset in SUBSETS}
parse_tree = MODULE["parse_tree"]
violations = MODULE["violations"]
validate_matrix = MODULE["validate_matrix"]
workspace_members = MODULE["workspace_members"]
describe = MODULE["describe"]

TREE = """ascii-media v0.1.0 (C:\\repo\\crates\\ascii-media)
ascii-core v0.1.0 (C:\\repo\\crates\\ascii-core)
image v0.25.10
png v0.18.0 (*)

warning: something unrelated
"""


class ParseTests(unittest.TestCase):
    def test_parses_names_and_ignores_noise(self):
        self.assertEqual(parse_tree(TREE), {"ascii-media", "ascii-core", "image", "png"})

    def test_workspace_members_from_metadata(self):
        text = json.dumps({"packages": [{"name": "ascii-core"}, {"name": "ascii-media"}]})
        self.assertEqual(workspace_members(text), {"ascii-core", "ascii-media"})


class AuditTests(unittest.TestCase):
    members = {"ascii-core", "ascii-media", "ascii-convert"}

    def test_core_rejects_any_external_crate(self):
        found = violations(BY_NAME["core-only"], {"ascii-core", "serde"}, self.members)
        self.assertEqual(len(found), 1)
        self.assertIn("serde", found[0])

    def test_core_accepts_only_itself(self):
        self.assertEqual(violations(BY_NAME["core-only"], {"ascii-core"}, self.members), [])

    def test_image_rejects_gpu_and_ffmpeg(self):
        found = violations(BY_NAME["image"], {"ascii-media", "wgpu", "ffmpeg-sys-next"}, self.members)
        self.assertTrue(any("wgpu" in item for item in found))
        self.assertTrue(any("ffmpeg-sys-next" in item for item in found))

    def test_image_allows_codecs(self):
        self.assertEqual(violations(BY_NAME["image"], {"ascii-media", "image", "png"}, self.members), [])

    def test_catalog_rejects_network_stacks(self):
        found = violations(BY_NAME["catalog"], {"ascii-runtime", "reqwest", "tokio"}, self.members)
        self.assertEqual(len(found), 2)

    def test_catalog_allows_os_acl_bindings_but_not_windowing(self):
        self.assertEqual(violations(BY_NAME["catalog"], {"winapi"}, self.members), [])
        self.assertTrue(violations(BY_NAME["catalog"], {"raw-window-handle"}, self.members))

    def test_native_host_may_use_gpu_but_not_ffmpeg(self):
        self.assertEqual(violations(BY_NAME["native-host"], {"wgpu", "windows-sys"}, self.members), [])
        self.assertTrue(violations(BY_NAME["native-host"], {"ffmpeg-sys-next"}, self.members))


class MatrixTests(unittest.TestCase):
    def test_declared_matrix_is_valid(self):
        self.assertEqual(validate_matrix(), [])

    def test_required_subsets_exist(self):
        self.assertEqual(
            {"core-only", "image", "video", "native-host", "catalog", "profiling"},
            set(BY_NAME),
        )

    def test_only_native_host_is_platform_limited(self):
        limited = {subset.name for subset in SUBSETS if subset.platforms}
        self.assertEqual(limited, {"native-host"})
        self.assertTrue(BY_NAME["native-host"].applies_to("windows"))
        self.assertFalse(BY_NAME["native-host"].applies_to("linux"))
        self.assertTrue(BY_NAME["core-only"].applies_to("linux"))

    def test_rejects_all_features(self):
        broken = dataclasses.replace(BY_NAME["image"], tests=(("test", "--all-features"),))
        errors = validate_matrix(tuple(s if s.name != "image" else broken for s in SUBSETS))
        self.assertTrue(any("all-features" in error for error in errors))

    def test_rejects_cpu_subset_that_allows_gpu(self):
        broken = dataclasses.replace(BY_NAME["profiling"], forbidden=frozenset())
        errors = validate_matrix(tuple(s if s.name != "profiling" else broken for s in SUBSETS))
        self.assertTrue(any("GPU" in error for error in errors))
        self.assertTrue(any("FFmpeg" in error for error in errors))

    def test_rejects_missing_subset(self):
        errors = validate_matrix(tuple(s for s in SUBSETS if s.name != "video"))
        self.assertTrue(any("video" in error for error in errors))

    def test_portable_subsets_audit_every_target(self):
        self.assertEqual(BY_NAME["image"].tree_target_args(), ["--target", "all"])
        self.assertEqual(BY_NAME["native-host"].tree_target_args(), [])

    def test_every_subset_is_described(self):
        for subset in SUBSETS:
            description = describe(subset)
            self.assertTrue(description["tests"])
            self.assertTrue(all(test.startswith("cargo test") for test in description["tests"]))

    def test_main_list_json(self):
        self.assertEqual(MODULE["main"](["list", "--json", "core-only"]), 0)

    def test_main_rejects_unknown_subset(self):
        self.assertEqual(MODULE["main"](["list", "nope"]), 2)


if __name__ == "__main__":
    unittest.main()
