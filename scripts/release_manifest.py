#!/usr/bin/env python3
"""Generate and verify the hashed release manifest (standard library only).

`generate` records the toolchain, Cargo.lock hash, features, target triples, source
timestamp and a SHA-256 for every artifact. `verify` is the gate used before signing: it
rejects a mismatched manifest digest, path escapes, missing/extra/oversized/modified files.
Reproducibility is measured by comparing two manifests, not promised.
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
SCHEMA_VERSION = 1
MAX_FILES = 10_000
MAX_FILE_BYTES = 2 * 1024**3
MAX_MANIFEST_BYTES = 16 * 1024**2
HEX64 = re.compile(r"^[0-9a-f]{64}$")


class ManifestError(Exception):
    pass


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def read_manifest_bytes(path: Path) -> bytes:
    if path.stat().st_size > MAX_MANIFEST_BYTES:
        raise ManifestError("manifest exceeds size bound")
    return path.read_bytes()


def toolchain_versions() -> dict[str, str]:
    result = {}
    for tool in ("rustc", "cargo"):
        try:
            out = subprocess.run([tool, "--version"], capture_output=True, text=True, check=True, timeout=30)
            result[tool] = out.stdout.strip()
        except (OSError, subprocess.SubprocessError) as error:
            raise ManifestError(f"cannot record {tool} version: {error}") from error
    return result


def pinned_channel() -> str:
    match = re.search(r'^channel\s*=\s*"([^"]+)"', (ROOT / "rust-toolchain.toml").read_text(encoding="utf-8"), re.M)
    if not match:
        raise ManifestError("rust-toolchain.toml has no pinned channel")
    return match.group(1)


def generate(args: argparse.Namespace) -> dict:
    if not re.fullmatch(r"[0-9]{1,12}", args.source_date_epoch or ""):
        raise ManifestError("SOURCE_DATE_EPOCH must be a fixed integer number of seconds")
    root = Path(args.root).resolve()
    files = sorted(p for p in root.glob(args.glob) if p.is_file() and not p.is_symlink())
    if not files:
        raise ManifestError("no artifacts matched; refusing to write an empty manifest")
    if len(files) > MAX_FILES:
        raise ManifestError("too many artifacts")
    artifacts = []
    for path in files:
        size = path.stat().st_size
        if size > MAX_FILE_BYTES:
            raise ManifestError(f"{path.name} exceeds size bound")
        artifacts.append({"path": path.relative_to(root).as_posix(), "bytes": size, "sha256": sha256_file(path)})
    return {
        "schema_version": SCHEMA_VERSION,
        "source_date_epoch": int(args.source_date_epoch),
        "toolchain": {"pinned_channel": pinned_channel(), **toolchain_versions()},
        "cargo_lock_sha256": sha256_file(ROOT / "Cargo.lock"),
        "features": sorted(args.features),
        "targets": sorted(args.target),
        "artifacts": artifacts,
        "reproducibility": "Measured by comparing manifests of independent builds; byte-identical output across arbitrary systems is not promised.",
    }


def verify(manifest_path: Path, root: Path, expected_digest: str | None) -> None:
    raw = read_manifest_bytes(manifest_path)
    if expected_digest is not None:
        if not HEX64.match(expected_digest.lower()):
            raise ManifestError("expected manifest digest is not a SHA-256 hex string")
        if hashlib.sha256(raw).hexdigest() != expected_digest.lower():
            raise ManifestError("manifest digest does not match the value recorded by the preparation run")
    try:
        manifest = json.loads(raw)
    except ValueError as error:
        raise ManifestError(f"manifest is not valid JSON: {error}") from error
    if not isinstance(manifest, dict) or manifest.get("schema_version") != SCHEMA_VERSION:
        raise ManifestError("unsupported manifest schema version")
    for key in ("toolchain", "cargo_lock_sha256", "features", "targets", "source_date_epoch", "artifacts"):
        if key not in manifest:
            raise ManifestError(f"manifest missing {key}")
    artifacts = manifest["artifacts"]
    if not isinstance(artifacts, list) or not artifacts or len(artifacts) > MAX_FILES:
        raise ManifestError("artifact list empty or too large")
    root = root.resolve()
    listed = set()
    for entry in artifacts:
        if not isinstance(entry, dict) or not isinstance(entry.get("path"), str) or not HEX64.match(str(entry.get("sha256", ""))):
            raise ManifestError("malformed artifact entry")
        rel = entry["path"]
        if rel.startswith("/") or "\\" in rel or ".." in rel.split("/") or ":" in rel:
            raise ManifestError(f"unsafe artifact path {rel!r}")
        target = (root / rel)
        if target.is_symlink() or not target.is_file() or root not in target.resolve().parents:
            raise ManifestError(f"artifact {rel} missing or not a regular file inside the root")
        if target.stat().st_size != entry.get("bytes") or sha256_file(target) != entry["sha256"]:
            raise ManifestError(f"artifact {rel} does not match its recorded hash")
        listed.add(target.resolve())
    manifest_resolved = manifest_path.resolve()
    for path in root.rglob("*"):
        if path.is_file() and path.resolve() not in listed and path.resolve() != manifest_resolved:
            raise ManifestError(f"unlisted file {path.relative_to(root).as_posix()} present in the signing input")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    gen = sub.add_parser("generate")
    gen.add_argument("--out", required=True)
    gen.add_argument("--root", required=True)
    gen.add_argument("--glob", required=True)
    gen.add_argument("--features", nargs="+", default=["default"])
    gen.add_argument("--target", nargs="+", required=True)
    gen.add_argument("--source-date-epoch", default=None)
    ver = sub.add_parser("verify")
    ver.add_argument("manifest")
    ver.add_argument("--root", required=True)
    ver.add_argument("--expect-manifest-sha256")
    dig = sub.add_parser("digest")
    dig.add_argument("manifest")
    args = parser.parse_args(argv)
    try:
        if args.command == "generate":
            import os
            args.source_date_epoch = args.source_date_epoch or os.environ.get("SOURCE_DATE_EPOCH", "")
            data = generate(args)
            Path(args.out).write_text(json.dumps(data, indent=2, sort_keys=True) + "\n", encoding="utf-8", newline="\n")
        elif args.command == "verify":
            verify(Path(args.manifest), Path(args.root), args.expect_manifest_sha256)
            print("release manifest verified")
        else:
            print(hashlib.sha256(read_manifest_bytes(Path(args.manifest))).hexdigest())
    except (ManifestError, OSError) as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
