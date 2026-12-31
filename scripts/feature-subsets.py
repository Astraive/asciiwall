#!/usr/bin/env python3
"""Named Cargo feature subsets and their dependency-boundary audit (PRJ-001).

Each subset names the packages and features that exercise one interface family, the tests
that prove it, and the crate families that must never appear in its normal dependency tree.
The subsets are additive: no subset relies on ``--all-features`` and no two subsets are
mutually exclusive, so the portable union (``combined``) builds in one invocation.

Usage::

    python scripts/feature-subsets.py list [--json]
    python scripts/feature-subsets.py audit [SUBSET ...]
    python scripts/feature-subsets.py run [SUBSET ...] [--dry-run]

``audit`` only runs ``cargo tree`` (no compilation). ``run`` audits, then executes each
subset's test commands with ``--locked``. Subsets limited to another platform are reported
as skipped rather than failed.
"""
from __future__ import annotations

from dataclasses import dataclass, field
import argparse
import json
import platform
import re
import subprocess
import sys

# Crate families that would make CPU contract tests require GPU drivers.
GPU = frozenset(
    {
        "wgpu", "wgpu-core", "wgpu-hal", "wgpu-types", "naga", "ash", "metal", "d3d12",
        "glow", "gpu-alloc", "gpu-allocator", "gpu-descriptor", "khronos-egl", "vulkano",
    }
)
# System FFmpeg bindings; only the restricted native video worker may link them.
FFMPEG = frozenset({"ffmpeg-sys-next", "ffmpeg-next", "ffmpeg-sys", "rsmpeg", "rusty_ffmpeg"})
# Networking stacks; catalog transport is supplied by the host, never by engine crates.
NETWORK = frozenset(
    {
        "reqwest", "hyper", "hyper-util", "h2", "ureq", "curl", "curl-sys", "tokio", "async-std",
        "mio", "socket2", "rustls", "native-tls", "openssl", "openssl-sys", "attohttpc", "isahc",
    }
)
# Native windowing/UI handles; only adapter crates and apps may reach them.
NATIVE_UI = frozenset(
    {
        "raw-window-handle", "winit", "cocoa", "core-graphics", "x11", "x11rb", "x11-dl",
        "wayland-client", "wayland-sys", "gtk", "egui", "iced", "rfd", "tray-icon", "muda",
    }
)
# Raw OS API bindings. CPU media subsets forbid them; profiling additionally checks
# the narrowly scoped Windows storage and restricted-worker adapter paths.
OS_BINDINGS = frozenset({"windows", "windows-sys", "winapi", "objc", "objc2", "core-foundation"})
# Media codecs; core stays codec-free.
CODECS = frozenset({"image", "png", "gif", "jpeg-decoder", "zune-jpeg", "ruzstd", "zstd", "flate2"})

HOST_OS = {"Windows": "windows", "Darwin": "macos", "Linux": "linux"}.get(platform.system(), "other")


@dataclass(frozen=True)
class Package:
    name: str
    features: tuple[str, ...] = ()
    no_default_features: bool = False

    def tree_args(self) -> list[str]:
        args = ["-p", self.name]
        if self.no_default_features:
            args.append("--no-default-features")
        if self.features:
            args += ["--features", ",".join(self.features)]
        return args


@dataclass(frozen=True)
class Subset:
    name: str
    purpose: str
    packages: tuple[Package, ...]
    tests: tuple[tuple[str, ...], ...]
    forbidden: frozenset[str]
    # Empty means every platform. Only native adapters may restrict this.
    platforms: tuple[str, ...] = ()
    # When true the subset's whole tree must be the workspace packages themselves.
    no_external: bool = False
    notes: tuple[str, ...] = field(default=())

    def tree_target_args(self) -> list[str]:
        """Portable subsets are audited for every target; native adapters for the host only."""
        return ["--target", "all"] if not self.platforms else []

    def applies_to(self, host: str) -> bool:
        return not self.platforms or host in self.platforms


SUBSETS: tuple[Subset, ...] = (
    Subset(
        name="core-only",
        purpose="Dependency-free portable contracts: frames, ids, budgets, events, coordinates.",
        packages=(Package("ascii-core", no_default_features=True),),
        tests=(("test", "-p", "ascii-core", "--no-default-features"),),
        forbidden=GPU | FFMPEG | NETWORK | NATIVE_UI | OS_BINDINGS | CODECS,
        no_external=True,
    ),
    Subset(
        name="image",
        purpose="Bounded still/animated image decoding and CPU conversion without GPU or FFmpeg.",
        packages=(Package("ascii-media"), Package("ascii-convert")),
        tests=(("test", "-p", "ascii-convert"), ("test", "-p", "ascii-media")),
        forbidden=GPU | FFMPEG | NETWORK | NATIVE_UI | OS_BINDINGS,
    ),
    Subset(
        name="video",
        purpose="Clip container, codec capabilities and restricted-worker video contracts.",
        packages=(Package("ascii-media", ("clip-zstd",)),),
        tests=(("test", "-p", "ascii-media", "--features", "clip-zstd"),),
        forbidden=GPU | FFMPEG | NETWORK | NATIVE_UI | OS_BINDINGS,
        notes=(
            "The native decoder is the additive `video-ffmpeg` feature; it links only the "
            "repository's restricted worker package and is never needed by CPU contract tests.",
        ),
    ),
    Subset(
        name="native-host",
        purpose="Windows wallpaper host, display adapter and passive observers.",
        packages=(Package("ascii-platform"),),
        tests=(("test", "-p", "ascii-platform"),),
        forbidden=FFMPEG | NETWORK,
        platforms=("windows",),
        notes=("macOS/Linux hosts are deferred by user decision.",),
    ),
    Subset(
        name="catalog",
        purpose="Manual catalog refresh policy and signed local-library trust without transport.",
        packages=(Package("ascii-runtime", ("catalog",)), Package("ascii-library")),
        tests=(
            ("test", "-p", "ascii-runtime", "--features", "catalog", "--lib", "catalog"),
            ("test", "-p", "ascii-runtime", "--features", "catalog", "--test",
             "catalog_distribution_ec091_095"),
            ("test", "-p", "ascii-library"),
        ),
        forbidden=GPU | FFMPEG | NETWORK | NATIVE_UI,
        notes=(
            "HTTPS transport is supplied by the host application, so no network crate is allowed.",
            "Settings storage may bind OS ACL APIs behind cfg; windowing crates stay forbidden.",
        ),
    ),
    Subset(
        name="profiling",
        purpose="Versioned runtime metrics and cold/warm benchmark reports.",
        packages=(Package("ascii-runtime"),),
        tests=(
            ("test", "-p", "ascii-runtime", "--lib", "metrics"),
            ("test", "-p", "ascii-runtime", "--test", "benchmark_report", "--test", "benchmark_runner"),
        ),
        forbidden=GPU | FFMPEG | NETWORK | NATIVE_UI | OS_BINDINGS,
        notes=(
            "Only the Windows-only settings ACL/file lock and restricted resource-worker "
            "bindings reached through ascii-scene are exempt from the OS API ban.",
        ),
    ),
)

# Every portable (non-native) feature enabled at once: proves the subsets are additive.
COMBINED = ("check", "--workspace", "--all-targets", "--features",
            "ascii-runtime/catalog,ascii-media/clip-zstd")

TREE_LINE = re.compile(r"^(?:(?P<depth>\d+) +)?(?P<name>[A-Za-z0-9_.-]+) v(?P<version>\S+)")

# Only these complete paths may reach OS bindings in profiling. In particular, another
# path to either of the same adapter crates must not inherit the exemption.
PROFILING_SCENE = ("ascii-runtime", "ascii-scene")
PROFILING_STORAGE = (
    (*PROFILING_SCENE, "ascii-config"),
    (*PROFILING_SCENE, "ascii-package", "ascii-config"),
)
PROFILING_OS_PATHS = frozenset({
    (*PROFILING_SCENE, "ascii-package", "windows-sys@0.61.2"),
    *(path + ("winapi@0.3.9",) for path in PROFILING_STORAGE),
    *(path + ("fs2@0.4.3", "winapi@0.3.9") for path in PROFILING_STORAGE),
})


def parse_tree(text: str) -> set[str]:
    """Crate names from ``cargo tree --prefix none --format {p}`` output."""
    names = set()
    for line in text.splitlines():
        match = TREE_LINE.match(line.strip())
        if match:
            names.add(match["name"])
    return names


def workspace_packages(text: str) -> dict[str, dict]:
    """Workspace package declarations from ``cargo metadata --no-deps`` JSON."""
    return {package["name"]: package for package in json.loads(text)["packages"]}


def profiling_tree(text: str, workspace: dict[str, dict]) -> tuple[set[str], list[str]]:
    """Check every OS binding occurrence in the expanded all-target profiling tree."""
    crates = set()
    path: list[str] = []
    problems = set()
    for line in text.splitlines():
        line = line.strip()
        match = TREE_LINE.match(line)
        if not match:
            continue
        name = match["name"]
        crates.add(name)
        del path[int(match["depth"]):]
        # Cargo appends the source for non-crates.io packages. Keep it for the pinned
        # crates so patches or alternate sources cannot inherit the reviewed identity.
        path.append(f"{name}@{match['version']}{line[match.end():]}"
                    if name in OS_BINDINGS or name == "fs2" else name)
        if name not in OS_BINDINGS:
            continue
        if tuple(path) not in PROFILING_OS_PATHS:
            problems.add(f"profiling: forbidden crate `{name}` on normal dependency path {' -> '.join(path)}")
            continue

        parent = path[-2]
        # The locked fs2 0.4.3 release declares winapi under cfg(windows).
        # For workspace adapters, also reject moving the approved edge out of cfg(windows).
        if parent != "fs2@0.4.3" and {
            dep["target"] for dep in workspace[parent]["dependencies"]
            if dep["kind"] is None and dep["name"] == name
        } != {"cfg(windows)"}:
            problems.add(f"profiling: normal dependency path {' -> '.join(path)} must end in a cfg(windows) edge")
    return crates, sorted(problems)


def violations(
    subset: Subset, crates: set[str], members: set[str], *, path_checked: frozenset[str] = frozenset()
) -> list[str]:
    found = [f"{subset.name}: forbidden crate `{name}` in normal dependency tree"
             for name in sorted((crates & subset.forbidden) - path_checked)]
    if subset.no_external:
        found += [f"{subset.name}: external crate `{name}` crosses the dependency-free boundary"
                  for name in sorted(crates - members)]
    return found


def validate_matrix(subsets: tuple[Subset, ...] = SUBSETS) -> list[str]:
    """Static checks on the declared matrix itself."""
    errors = []
    names = [subset.name for subset in subsets]
    if len(set(names)) != len(names):
        errors.append("subset names must be unique")
    required = {"core-only", "image", "video", "native-host", "catalog", "profiling"}
    missing = required - set(names)
    if missing:
        errors.append(f"missing required subsets: {sorted(missing)}")
    for subset in subsets:
        commands = [list(command) for command in subset.tests]
        if any("--all-features" in command for command in commands):
            errors.append(f"{subset.name}: --all-features is never required")
        if not commands:
            errors.append(f"{subset.name}: subset has no exercising test command")
        if subset.platforms and subset.name != "native-host":
            errors.append(f"{subset.name}: only native adapters may be platform-limited")
        if subset.name != "native-host" and not GPU <= subset.forbidden:
            errors.append(f"{subset.name}: CPU subsets must forbid GPU crates")
        if subset.name != "native-host" and not FFMPEG <= subset.forbidden:
            errors.append(f"{subset.name}: CPU subsets must forbid FFmpeg bindings")
    if "--all-features" in COMBINED:
        errors.append("combined build must name features explicitly")
    return errors


def cargo(args: list[str]) -> str:
    result = subprocess.run(["cargo", *args], check=False, capture_output=True, text=True)
    if result.returncode != 0:
        raise SystemExit(f"cargo {' '.join(args)} failed:\n{result.stderr}")
    return result.stdout


def audit(selected: list[Subset]) -> int:
    workspace = workspace_packages(cargo(["metadata", "--locked", "--no-deps", "--format-version", "1"]))
    members = set(workspace)
    failures = 0
    for subset in selected:
        if not subset.applies_to(HOST_OS):
            print(f"SKIP {subset.name}: limited to {', '.join(subset.platforms)}")
            continue
        crates: set[str] = set()
        problems: list[str] = []
        profiling = subset.name == "profiling"
        # Cargo normally elides already-shown subtrees. Expand profiling so an approved
        # first occurrence cannot conceal the same bindings on an unapproved path.
        tree_format = (["--no-dedupe", "--prefix", "depth", "--format", " {p}"] if profiling
                       else ["--prefix", "none", "--format", "{p}"])
        for package in subset.packages:
            tree = cargo(["tree", "--locked", *package.tree_args(), "-e", "normal",
                          *subset.tree_target_args(), *tree_format])
            if profiling:
                names, path_problems = profiling_tree(tree, workspace)
                crates |= names
                problems += path_problems
            else:
                crates |= parse_tree(tree)
        problems += violations(subset, crates, members, path_checked=OS_BINDINGS if profiling else frozenset())
        failures += len(problems)
        for problem in problems:
            print(f"FAIL {problem}")
        if not problems:
            print(f"OK   {subset.name}: {len(crates)} crates, dependency boundaries satisfied")
    return failures


def run(selected: list[Subset], dry_run: bool) -> int:
    commands = [["cargo", *command[:1], "--locked", *command[1:]]
                for subset in selected if subset.applies_to(HOST_OS) for command in subset.tests]
    if len(selected) == len(SUBSETS):
        commands.append(["cargo", COMBINED[0], "--locked", *COMBINED[1:]])
    for command in commands:
        print("+ " + " ".join(command), flush=True)
        if not dry_run and subprocess.run(command, check=False).returncode != 0:
            return 1
    return 0


def describe(subset: Subset) -> dict:
    return {
        "name": subset.name,
        "purpose": subset.purpose,
        "packages": [{"name": p.name, "features": list(p.features),
                      "no_default_features": p.no_default_features} for p in subset.packages],
        "tests": [" ".join(["cargo", *command]) for command in subset.tests],
        "forbidden": sorted(subset.forbidden),
        "platforms": list(subset.platforms) or ["all"],
        "dependency_free": subset.no_external,
        "notes": list(subset.notes),
    }


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("command", choices=["list", "audit", "run"], nargs="?", default="list")
    parser.add_argument("subsets", nargs="*")
    parser.add_argument("--json", action="store_true")
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_intermixed_args(argv)

    errors = validate_matrix()
    if errors:
        for error in errors:
            print(f"matrix error: {error}", file=sys.stderr)
        return 2
    by_name = {subset.name: subset for subset in SUBSETS}
    unknown = [name for name in args.subsets if name not in by_name]
    if unknown:
        print(f"unknown subsets: {unknown}; known: {sorted(by_name)}", file=sys.stderr)
        return 2
    selected = [by_name[name] for name in args.subsets] or list(SUBSETS)

    if args.command == "list":
        if args.json:
            print(json.dumps([describe(subset) for subset in selected], indent=2))
        else:
            for subset in selected:
                print(f"{subset.name:12} {subset.purpose}")
                for command in subset.tests:
                    print(f"{'':12}   cargo {' '.join(command)}")
        return 0
    if args.command == "audit":
        return 1 if audit(selected) else 0
    if audit(selected):
        return 1
    return run(selected, args.dry_run)


if __name__ == "__main__":
    sys.exit(main())
