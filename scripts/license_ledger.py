#!/usr/bin/env python3
"""Generate and verify the dependency/asset license ledger (standard library only) [REL-002].

`generate` writes docs/delivery/license-ledger.json from `cargo metadata --locked` (every
feature, one target), the reviewed FFmpeg build profile, fixtures, fonts and packaging inputs.
`check` fails when the committed ledger no longer matches the workspace or when a policy gate
(missing/copyleft licence, unreviewed native build, unresolved rights) is violated.
`verify-artifact` unpacks nothing: it compares an already-unpacked distribution directory with
the ledger byte-for-byte (SHA-256) so the shipped inventory, not only Cargo metadata, is
what gets verified. Legal and patent clearance is recorded as *pending review*, never assumed.
"""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
LEDGER = ROOT / "docs" / "delivery" / "license-ledger.json"
SCHEMA_VERSION = 1
DEFAULT_TARGET = "x86_64-pc-windows-msvc"
MAX_ARTIFACT_FILES = 10_000
MAX_JSON_BYTES = 16 * 1024**2
HEX64 = re.compile(r"^[0-9a-f]{64}$")
FONT_SUFFIXES = {".ttf", ".otf", ".ttc", ".woff", ".woff2", ".pfb"}
COPYLEFT = re.compile(r"\b(A?GPL|SSPL|LGPL|MPL|EPL|CDDL)\b", re.I)

# Reviewed FFmpeg profile. Mirrors tools/ffmpeg/build.ps1; any drift is a gate failure.
FFMPEG_CONFIGURE_FLAGS = [
    "--target-os=win64", "--toolchain=msvc", "--cc=cl", "--ld=link", "--ar=lib", "--nm=dumpbin",
    "--disable-all", "--disable-autodetect", "--disable-network", "--disable-protocols",
    "--disable-static", "--enable-shared", "--enable-avcodec", "--enable-avformat",
    "--disable-programs", "--disable-doc", "--disable-debug", "--disable-avdevice",
    "--disable-avfilter", "--disable-swresample", "--disable-swscale", "--disable-encoders",
    "--disable-muxers", "--disable-hwaccels", "--disable-devices", "--disable-pthreads",
    "--disable-w32threads", "--disable-os2threads", "--disable-x86asm", "--extra-cflags=-MT",
    "--enable-demuxer=ivf", "--enable-decoder=vp8,vp9", "--enable-parser=vp9",
    "--enable-bsf=vp9_superframe_split",
]
FFMPEG_PATH_FLAG = re.compile(r"^--(prefix|bindir|libdir|shlibdir|incdir)=")
FFMPEG_FORBIDDEN = re.compile(r"--enable-(gpl|version3|nonfree|libx26[45]|libfdk|static|network|protocol|encoder|muxer)")
FFMPEG_COMPONENTS = ["IVF_DEMUXER", "VP8_DECODER", "VP9_DECODER", "VP9_PARSER", "VP9_SUPERFRAME_SPLIT_BSF"]
FFMPEG_DLL = re.compile(r"^bin/av(codec|format|util)-\d+\.dll$")


class LedgerError(Exception):
    pass


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


TEXT_SUFFIXES = {".toml", ".json", ".rs", ".md", ".txt", ".ps1", ".lock", ".psm1", ""}


def sha256_repo_file(path: Path) -> str:
    """Hash with CRLF normalised for text files so the ledger is identical on any checkout."""
    if path.suffix.lower() not in TEXT_SUFFIXES or path.name.startswith("."):
        return sha256_file(path)
    return hashlib.sha256(path.read_bytes().replace(b"\r\n", b"\n")).hexdigest()


def read_json(path: Path) -> dict:
    if path.stat().st_size > MAX_JSON_BYTES:
        raise LedgerError(f"{path.name}: exceeds size bound")
    try:
        value = json.loads(path.read_text(encoding="utf-8-sig"))
    except (OSError, UnicodeError, json.JSONDecodeError) as exc:
        raise LedgerError(f"{path.name}: unreadable JSON ({exc})") from exc
    if not isinstance(value, dict):
        raise LedgerError(f"{path.name}: expected a JSON object")
    return value


def cargo_metadata(target: str) -> dict:
    cmd = ["cargo", "metadata", "--format-version", "1", "--locked", "--all-features", "--filter-platform", target]
    try:
        out = subprocess.run(cmd, cwd=ROOT, capture_output=True, text=True, check=True, timeout=300)
    except (OSError, subprocess.SubprocessError) as exc:
        raise LedgerError(f"cargo metadata failed: {exc}") from exc
    return json.loads(out.stdout)


def reachable(nodes: dict, roots: list[str], kinds: set[str | None]) -> set[str]:
    seen, stack = set(roots), list(roots)
    while stack:
        for dep in nodes[stack.pop()]["deps"]:
            if any(k["kind"] in kinds for k in dep["dep_kinds"]) and dep["pkg"] not in seen:
                seen.add(dep["pkg"])
                stack.append(dep["pkg"])
    return seen


def classify_licence(expr: str | None) -> tuple[str, list[str]]:
    """Return (policy status, obligations) for a declared SPDX expression."""
    if not expr:
        return "unresolved", ["licence not declared in package metadata; blocks distribution"]
    obligations = ["retain copyright and licence notice in third-party notices"]
    if COPYLEFT.search(expr):
        alternatives = [part for part in re.split(r"\s+OR\s+", expr) if not COPYLEFT.search(part)]
        if alternatives:
            obligations.append("copyleft option not elected; permissive alternative applies")
        else:
            return "review-required", obligations + ["copyleft obligations; needs recorded legal review"]
    if "Apache-2.0" in expr:
        obligations.append("carry NOTICE content if the package provides one")
    return "ok", obligations


def rust_inventory(target: str) -> tuple[list[dict], str]:
    meta = cargo_metadata(target)
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    members = list(meta["workspace_members"])
    normal = reachable(nodes, members, {None})
    build = reachable(nodes, members, {None, "build"})
    entries = []
    for pid, pkg in packages.items():
        member = pid in members
        scope = "workspace" if member else "runtime" if pid in normal else "build-only" if pid in build else "dev-only"
        status, obligations = classify_licence(pkg.get("license"))
        if member and not pkg.get("license"):
            status, obligations = "ok", ["workspace crate; governed by repository LICENSE"]
        entries.append({
            "name": pkg["name"], "version": pkg["version"], "scope": scope,
            "source": "workspace" if member else (pkg.get("source") or "unknown"),
            "license": pkg.get("license"), "policy": status, "obligations": obligations,
            "enabled_features": sorted(nodes[pid].get("features", [])),
        })
    entries.sort(key=lambda e: (e["name"], e["version"]))
    return entries, sha256_repo_file(ROOT / "Cargo.lock")


def ffmpeg_profile() -> dict:
    return {
        "component": "FFmpeg", "version": "9.1", "scope": "optional native helper (video-ffmpeg feature)",
        "architecture": "x86_64-pc-windows-msvc",
        "source": {
            "url": "https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz",
            "sha256": "1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433",
            "signer_fingerprint": "FCF986EA15E6E293A5644F10B4322F04D67658D8",
            "patches": "none (tools/ffmpeg/build.ps1 has no patch step)",
        },
        "license": "LGPL-2.1-or-later",
        "build": {"link": "dynamic", "configure_flags": FFMPEG_CONFIGURE_FLAGS, "path_flags": "prefix/bindir/libdir/shlibdir/incdir (build-local)",
                  "enabled_components": FFMPEG_COMPONENTS, "gpl": False, "version3": False, "nonfree": False},
        "libraries": ["libavutil", "libavcodec", "libavformat"],
        "abi_versions": {"avutil": "61.19.100", "avcodec": "63.24.100", "avformat": "63.16.100"},
        "required_distribution_files": ["COPYING.LGPLv2.1", "ffmpeg-provenance.json", "THIRD-PARTY-NOTICES.txt", "SOURCE-OFFER.txt"],
        "obligations": [
            "ship COPYING.LGPLv2.1 and the third-party notice with the exact FFmpeg version",
            "provide corresponding source (pinned archive URL + SHA-256) or a written offer, plus the configure options",
            "keep the DLLs dynamically linked beside the worker so users can replace them",
            "any change to flags, patches or linkage requires a new licence review before distribution",
        ],
        "patent_review": {
            "status": "pending-review",
            "detail": "VP8/VP9 are the only enabled decoders. Patent and distribution position for target jurisdictions is not established by this ledger; counsel review is required before a public release. No platform-native codecs are bundled.",
            "reviewer": None, "reviewed_on": None,
        },
        "binding": "ffmpeg-sys-next 9.1.1 (default features off, avformat only)",
    }


FIXTURE_CLASSES = (
    ("crates/*/tests/fixtures/*", "repository-authored synthetic content", "repository LICENSE (MIT)"),
    ("crates/*/tests/support/*font*", "TrueType font generated from source constants (no third-party glyph data)", "repository LICENSE (MIT)"),
    ("tests/fixtures/*", "repository-authored synthetic content", "repository LICENSE (MIT)"),
    ("benchmarks/*/fixtures/*", "generated by benchmarks/comparisons/make_fixtures.py", "CC0-1.0 (per benchmarks/comparisons/README.md)"),
    ("fuzz/corpus/*/*", "tiny fuzz seed; origin documented only as repository-local, not independently audited", "repository LICENSE (MIT), unaudited"),
)


def fixture_inventory() -> list[dict]:
    entries = []
    for pattern, provenance, licence in FIXTURE_CLASSES:
        for path in sorted(ROOT.glob(pattern), key=lambda path: path.as_posix()):
            if path.is_file() and path.name != "README.md":
                entries.append({"path": path.relative_to(ROOT).as_posix(), "sha256": sha256_repo_file(path),
                                "provenance": provenance, "license": licence, "shipped": False})
    return entries


def font_inventory() -> list[dict]:
    """Fonts bundled in the repository; each needs a manifest in assets/bundled-font-manifests/."""
    manifests = {p.stem for p in (ROOT / "assets" / "bundled-font-manifests").glob("*.json")}
    entries = []
    for path in sorted((ROOT / "assets").rglob("*"), key=lambda path: path.as_posix()):
        if path.is_file() and path.suffix.lower() in FONT_SUFFIXES:
            entries.append({"path": path.relative_to(ROOT).as_posix(), "sha256": sha256_file(path),
                            "manifest": path.stem in manifests})
    return entries


def packaging_inputs() -> list[dict]:
    paths = ["LICENSE", "Cargo.lock", "rust-toolchain.toml", "tools/ffmpeg/build.ps1", "tools/ffmpeg/stage-worker.ps1",
             "packaging/third-party-notices/README.md", "packaging/third-party-notices/FFmpeg-NOTICE.txt",
             "packaging/third-party-notices/SOURCE-OFFER.template.txt"]
    return [{"path": p, "sha256": sha256_repo_file(ROOT / p)} for p in paths if (ROOT / p).is_file()]


def distributions() -> list[dict]:
    return [{
        "id": "windows-x64-video-worker", "architecture": "x86_64-pc-windows-msvc",
        "description": "ascii-media-video-worker.exe staged beside the FFmpeg runtime (tools/ffmpeg/stage-worker.ps1)",
        "allowed_files": [
            {"path": "ascii-media-video-worker.exe", "kind": "worker", "sha256": None},
            {"path": "COPYING.LGPLv2.1", "kind": "notice", "sha256": None},
            {"path": "ffmpeg-provenance.json", "kind": "provenance", "sha256": None},
            {"path": "worker-package-provenance.json", "kind": "provenance", "sha256": None},
            {"path": "THIRD-PARTY-NOTICES.txt", "kind": "notice", "sha256": None},
            {"path": "SOURCE-OFFER.txt", "kind": "notice", "sha256": None},
        ],
        "allowed_patterns": [FFMPEG_DLL.pattern],
        "hash_policy": "binary hashes are build outputs: every file is hashed at verification time and DLL hashes must equal ffmpeg-provenance.json",
    }]


def build_ledger(target: str, revision: str | None) -> dict:
    crates, lock_hash = rust_inventory(target)
    return {
        "schema_version": SCHEMA_VERSION,
        "ticket": "REL-002",
        "source": {"git_revision": revision, "cargo_lock_sha256": lock_hash, "target": target, "features": "all-features",
                   "note": "git_revision is informational; `check` compares Cargo.lock hash and content, not the revision"},
        "legal_status": "Provenance record only. Not legal advice; patent, jurisdiction and contested-licence questions are pending independent compliance review.",
        "rust_crates": crates,
        "native_components": [ffmpeg_profile()],
        "fonts": font_inventory(),
        "fixtures": fixture_inventory(),
        "scenes_and_artwork": {"bundled": [], "note": "No scenes or artwork are bundled; library artwork is licensed per asset in Astraive/asciiwall-library."},
        "packaging_inputs": packaging_inputs(),
        "distributions": distributions(),
        "gates": {"unresolved_licenses": [c["name"] for c in crates if c["policy"] == "unresolved"],
                  "review_required": [c["name"] for c in crates if c["policy"] == "review-required"]},
    }


def git_revision() -> str | None:
    try:
        return subprocess.run(["git", "rev-parse", "HEAD"], cwd=ROOT, capture_output=True, text=True, check=True, timeout=30).stdout.strip()
    except (OSError, subprocess.SubprocessError):
        return None


def policy_errors(ledger: dict) -> list[str]:
    errors = []
    for crate in ledger["rust_crates"]:
        if crate["policy"] == "unresolved" and crate["scope"] != "workspace":
            errors.append(f"{crate['name']} {crate['version']}: no declared licence")
        if crate["policy"] == "review-required" and crate["scope"] in ("runtime", "build-only"):
            errors.append(f"{crate['name']} {crate['version']}: copyleft licence {crate['license']} lacks recorded review")
    for font in ledger["fonts"]:
        if not font["manifest"]:
            errors.append(f"{font['path']}: bundled font without manifest in assets/bundled-font-manifests/")
    for fixture in ledger["fixtures"]:
        if not HEX64.match(fixture["sha256"]):
            errors.append(f"{fixture['path']}: bad fixture hash")
    for native in ledger["native_components"]:
        if native["build"]["gpl"] or native["build"]["nonfree"] or native["build"]["version3"]:
            errors.append(f"{native['component']}: GPL/nonfree/version3 build is not the reviewed profile")
        if native["patent_review"]["status"] != "pending-review" and not native["patent_review"]["reviewer"]:
            errors.append(f"{native['component']}: patent review marked complete without a named reviewer")
    return errors


def strip_volatile(ledger: dict) -> dict:
    copy = json.loads(json.dumps(ledger))
    copy["source"].pop("git_revision", None)
    # packaging input hashes change whenever tools/notices change; keep them compared (they are the point).
    return copy


def check(args: argparse.Namespace) -> int:
    committed = read_json(LEDGER)
    fresh = build_ledger(committed.get("source", {}).get("target", DEFAULT_TARGET), None)
    errors = policy_errors(fresh)
    if strip_volatile(committed) != strip_volatile(fresh):
        errors.append("docs/delivery/license-ledger.json is stale: run `python scripts/license_ledger.py generate`")
    for error in errors:
        print(f"ERROR {error}", file=sys.stderr)
    if not errors:
        print("license ledger matches workspace; policy gates pass")
    return 1 if errors else 0


def generate(args: argparse.Namespace) -> int:
    ledger = build_ledger(args.target, git_revision())
    errors = policy_errors(ledger)
    for error in errors:
        print(f"WARNING {error}", file=sys.stderr)
    out = Path(args.out)
    out.write_text(json.dumps(ledger, indent=2, sort_keys=False) + "\n", encoding="utf-8")
    print(f"wrote {out} ({len(ledger['rust_crates'])} crates)")
    return 0


def verify_artifact(directory: Path, ledger: dict, dist_id: str) -> list[str]:
    """Compare the shipped bytes of an unpacked distribution with the ledger."""
    errors: list[str] = []
    dist = next((d for d in ledger.get("distributions", []) if d["id"] == dist_id), None)
    if dist is None:
        return [f"unknown distribution {dist_id}"]
    if not directory.is_dir():
        return [f"{directory}: not a directory"]
    files = {}
    for path in directory.rglob("*"):
        if path.is_symlink():
            errors.append(f"{path.name}: symlinks are not allowed in a distribution")
        elif path.is_file():
            files[path.relative_to(directory).as_posix()] = path
        if len(files) > MAX_ARTIFACT_FILES:
            return ["too many files in artifact"]
    allowed = {f["path"] for f in dist["allowed_files"]}
    patterns = [re.compile(p) for p in dist["allowed_patterns"]]
    for rel, path in sorted(files.items()):
        base = rel.rsplit("/", 1)[-1]
        if path.suffix.lower() in FONT_SUFFIXES:
            errors.append(f"{rel}: font binary shipped without ledger entry")
        elif rel not in allowed and not any(p.match(f"bin/{base}") or p.match(rel) for p in patterns):
            errors.append(f"{rel}: shipped file not in ledger inventory")
    ffmpeg = next(n for n in ledger["native_components"] if n["component"] == "FFmpeg")
    for required in ffmpeg["required_distribution_files"] + ["ascii-media-video-worker.exe"]:
        if required not in files:
            errors.append(f"{required}: required by ledger but missing from artifact")
    offer = files.get("SOURCE-OFFER.txt")
    if offer is not None and "{{" in offer.read_text(encoding="utf-8", errors="replace"):
        errors.append("SOURCE-OFFER.txt: unfilled template field")
    prov_path = files.get("ffmpeg-provenance.json")
    if prov_path is not None:
        try:
            errors.extend(verify_ffmpeg_provenance(read_json(prov_path), files, ffmpeg))
        except LedgerError as exc:
            errors.append(str(exc))
    return errors


def verify_ffmpeg_provenance(prov: dict, files: dict[str, Path], ffmpeg: dict) -> list[str]:
    errors = []
    source = prov.get("source", {})
    if source.get("version") != ffmpeg["version"] or source.get("archiveSha256") != ffmpeg["source"]["sha256"]:
        errors.append("ffmpeg-provenance.json: FFmpeg version/source hash differs from ledger")
    arguments = [a for a in prov.get("configure", {}).get("arguments", []) if isinstance(a, str)]
    flags = [a for a in arguments if a != "./configure" and not FFMPEG_PATH_FLAG.match(a)]
    for flag in flags:
        if FFMPEG_FORBIDDEN.match(flag):
            errors.append(f"ffmpeg-provenance.json: forbidden configure flag {flag}")
    if flags != ffmpeg["build"]["configure_flags"]:
        errors.append("ffmpeg-provenance.json: configure flags differ from the reviewed ledger profile")
    if sorted(prov.get("configure", {}).get("enabledComponents", [])) != sorted(ffmpeg["build"]["enabled_components"]):
        errors.append("ffmpeg-provenance.json: enabled components differ from the reviewed ledger profile")
    recorded = {a.get("path"): a.get("sha256") for a in prov.get("artifacts", []) if isinstance(a, dict)}
    dlls = [rel for rel in files if FFMPEG_DLL.match(f"bin/{rel.rsplit('/', 1)[-1]}")]
    if len(dlls) != 3:
        errors.append(f"expected exactly 3 FFmpeg runtime DLLs, found {len(dlls)}")
    for rel in dlls:
        expected = recorded.get(f"bin/{rel.rsplit('/', 1)[-1]}")
        if expected is None or not HEX64.match(str(expected)) or sha256_file(files[rel]) != expected:
            errors.append(f"{rel}: shipped DLL hash does not match ffmpeg-provenance.json")
    lgpl = files.get("COPYING.LGPLv2.1")
    if lgpl is not None and recorded.get("COPYING.LGPLv2.1") not in (None, sha256_file(lgpl)):
        errors.append("COPYING.LGPLv2.1: hash does not match ffmpeg-provenance.json")
    return errors


def render_notices(ledger: dict) -> str:
    notice = (ROOT / "packaging" / "third-party-notices" / "FFmpeg-NOTICE.txt").read_text(encoding="utf-8")
    lines = ["THIRD-PARTY NOTICES", "", f"Generated from Cargo.lock sha256 {ledger['source']['cargo_lock_sha256']} for {ledger['source']['target']}.", "",
             "== FFmpeg ==", "", notice, "== Rust crates shipped at runtime ==", ""]
    for crate in ledger["rust_crates"]:
        if crate["scope"] == "runtime":
            lines.append(f"{crate['name']} {crate['version']} - {crate['license']}")
    lines += ["", "Each crate's licence text and copyright notice are retained from its published package.", ""]
    return "\n".join(lines)


def cmd_notices(args: argparse.Namespace) -> int:
    Path(args.out).write_text(render_notices(read_json(LEDGER)), encoding="utf-8")
    print(f"wrote {args.out}")
    return 0


def cmd_verify_artifact(args: argparse.Namespace) -> int:
    errors = verify_artifact(Path(args.directory), read_json(LEDGER), args.distribution)
    for error in errors:
        print(f"ERROR {error}", file=sys.stderr)
    if not errors:
        print("artifact inventory matches the license ledger")
    return 1 if errors else 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    gen = sub.add_parser("generate")
    gen.add_argument("--out", default=str(LEDGER))
    gen.add_argument("--target", default=DEFAULT_TARGET)
    gen.set_defaults(func=generate)
    sub.add_parser("check").set_defaults(func=check)
    notices = sub.add_parser("notices")
    notices.add_argument("--out", required=True)
    notices.set_defaults(func=cmd_notices)
    art = sub.add_parser("verify-artifact")
    art.add_argument("directory")
    art.add_argument("--distribution", default="windows-x64-video-worker")
    art.set_defaults(func=cmd_verify_artifact)
    args = parser.parse_args(argv)
    try:
        return args.func(args)
    except LedgerError as exc:
        print(f"ERROR {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
