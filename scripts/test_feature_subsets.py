#!/usr/bin/env python3
"""Unit tests for scripts/feature-subsets.py (no cargo invocation)."""
from __future__ import annotations

from contextlib import redirect_stdout
from pathlib import Path
import dataclasses
import io
import json
import runpy
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
MODULE = runpy.run_path(str(ROOT / "scripts" / "feature-subsets.py"))
SUBSETS = MODULE["SUBSETS"]
BY_NAME = {subset.name: subset for subset in SUBSETS}
parse_tree = MODULE["parse_tree"]
violations = MODULE["violations"]
validate_matrix = MODULE["validate_matrix"]
workspace_packages = MODULE["workspace_packages"]
describe = MODULE["describe"]

TREE = """ascii-media v0.1.0 (C:\\repo\\crates\\ascii-media)
ascii-core v0.1.0 (C:\\repo\\crates\\ascii-core)
image v0.25.10
png v0.18.0 (*)

warning: something unrelated
"""

PROFILING_TREE = """0 ascii-runtime v0.1.0 (C:\\repo\\crates\\ascii-runtime)
1 ascii-scene v0.1.0 (C:\\repo\\crates\\ascii-scene)
2 ascii-config v0.1.0 (C:\\repo\\crates\\ascii-config)
3 fs2 v0.4.3
4 winapi v0.3.9
3 winapi v0.3.9
2 ascii-package v0.1.0 (C:\\repo\\crates\\ascii-package)
3 ascii-config v0.1.0 (C:\\repo\\crates\\ascii-config)
4 fs2 v0.4.3
5 winapi v0.3.9
4 winapi v0.3.9
3 windows-sys v0.61.2
"""


class ParseTests(unittest.TestCase):
    def test_parses_names_and_ignores_noise(self):
        self.assertEqual(parse_tree(TREE), {"ascii-media", "ascii-core", "image", "png"})

    def test_workspace_packages_from_metadata(self):
        text = json.dumps({"packages": [{"name": "ascii-core"}, {"name": "ascii-media"}]})
        self.assertEqual(set(workspace_packages(text)), {"ascii-core", "ascii-media"})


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


class ProfilingAuditTests(unittest.TestCase):
    def audit(self, tree=PROFILING_TREE, *, storage_target="cfg(windows)", deduped_tree=None):
        metadata = json.dumps({"packages": [
            {"name": "ascii-config", "dependencies": [
                {"name": "winapi", "kind": None, "target": storage_target},
            ]},
            {"name": "ascii-package", "dependencies": [
                {"name": "windows-sys", "kind": None, "target": "cfg(windows)"},
            ]},
        ]})

        def cargo(args):
            if args[0] == "metadata":
                return metadata
            if deduped_tree is not None and "--no-dedupe" not in args:
                return deduped_tree
            return tree

        main = MODULE["main"]
        output = io.StringIO()
        with patch.dict(main.__globals__, {"cargo": cargo}), redirect_stdout(output):
            status = main(["audit", "profiling"])
        return status, output.getvalue()

    def test_profiling_accepts_the_windows_storage_and_worker_adapters(self):
        status, output = self.audit()
        self.assertEqual(status, 0, output)

    def test_profiling_rejects_a_new_route_to_an_existing_adapter(self):
        adapter = "1 ascii-config v0.1.0"
        deduped = PROFILING_TREE.replace(
            "3 ascii-config v0.1.0 (C:\\repo\\crates\\ascii-config)\n"
            "4 fs2 v0.4.3\n5 winapi v0.3.9\n4 winapi v0.3.9\n",
            "3 ascii-config v0.1.0 (C:\\repo\\crates\\ascii-config) (*)\n",
        ).replace("3 winapi v0.3.9\n", "3 winapi v0.3.9 (*)\n")
        status, output = self.audit(
            PROFILING_TREE + adapter + "\n2 fs2 v0.4.3\n3 winapi v0.3.9\n2 winapi v0.3.9\n",
            deduped_tree=deduped + adapter + " (*)\n",
        )
        self.assertEqual(status, 1, output)
        self.assertIn("ascii-runtime -> ascii-config -> fs2@0.4.3 -> winapi@0.3.9", output)

    def test_profiling_rejects_direct_and_unreviewed_os_bindings(self):
        status, output = self.audit(PROFILING_TREE + """3 windows-sys v0.60.2
1 windows-sys v0.61.2
1 objc2 v0.6.0
""")
        self.assertEqual(status, 1, output)
        self.assertIn("ascii-runtime -> ascii-scene -> ascii-package -> windows-sys@0.60.2", output)
        self.assertIn("ascii-runtime -> windows-sys@0.61.2", output)
        self.assertIn("ascii-runtime -> objc2@0.6.0", output)

    def test_profiling_rejects_an_adapter_binding_without_its_windows_guard(self):
        status, output = self.audit(storage_target=None)
        self.assertEqual(status, 1, output)
        self.assertIn("ascii-config -> winapi@0.3.9 must end in a cfg(windows) edge", output)

    def test_profiling_rejects_a_patched_file_lock_dependency(self):
        tree = PROFILING_TREE.replace("fs2 v0.4.3", "fs2 v0.4.3 (C:\\fork\\fs2)")
        status, output = self.audit(tree)
        self.assertEqual(status, 1, output)
        self.assertIn("ascii-config -> fs2@0.4.3 (C:\\fork\\fs2) -> winapi@0.3.9", output)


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
