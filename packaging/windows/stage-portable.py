#!/usr/bin/env python3
"""Stage the Windows distribution payload (standard library only).

Copies already-built binaries and the notices into a staging directory, refuses any binary
whose PE machine type does not match the requested architecture, adds the `portable.marker`
file that selects portable mode (`data-root = data`: an explicit data root next to the
executables, no system-wide changes), and writes `inventory.json` with a SHA-256 per file.

The same folder is both the portable distribution and the payload of the per-user installer
(`asciiwall-setup.exe install` verifies `inventory.json` and installs everything except the
marker). It never downloads anything.

Signing hook (`--sign`): on the protected signing machine, Authenticode-signs every staged
`.exe`/`.dll` with `signtool sign /sha1 <ASCIIWALL_SIGN_CERT_SHA1> /fd SHA256 /tr
<ASCIIWALL_TIMESTAMP_URL> /td SHA256`, verifies each with `signtool verify /pa`, and only then
records `signed: true`. Without `--sign` the inventory says `signed: false` (development). The
detached Ed25519 inventory signature is produced afterwards with `xtask sign-file inventory.json
--key <protected key>`; see docs/delivery/packaging-and-signing.md.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]
MACHINES = {"x86_64": 0x8664, "aarch64": 0xAA64}
REQUIRED_BINARIES = ("asciiwall.exe", "asciiwall-desktop.exe", "asciiwall-setup.exe")
# Restricted workers: the FFmpeg video worker and the PKG-007 resource worker. Without the
# resource worker the apps fall back to in-process decoding of trusted local packages.
OPTIONAL_BINARIES = ("ascii-media-video-worker.exe", "ascii-resource-worker.exe")
MAX_BINARY_BYTES = 1024**3
MARKER_TEXT = (
    "# AsciiWall portable mode: every setting, cache and library lives under data-root,\n"
    "# relative to this folder (or pass --data-root). Nothing is written to the registry,\n"
    "# file associations or sign-in startup. The per-user installer never copies this file.\n"
    "data-root = data\n"
)
VERSION = re.compile(r"^[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.+-]+)?$")
THUMBPRINT = re.compile(r"^[0-9A-Fa-f]{40}$")


class StageError(Exception):
    pass


def pe_machine(path: Path) -> int:
    with path.open("rb") as handle:
        head = handle.read(64)
        if len(head) < 64 or head[:2] != b"MZ":
            raise StageError(f"{path.name}: not a PE file")
        (offset,) = struct.unpack_from("<I", head, 0x3C)
        handle.seek(offset)
        sig = handle.read(6)
    if len(sig) < 6 or sig[:4] != b"PE\0\0":
        raise StageError(f"{path.name}: missing PE signature")
    return struct.unpack_from("<H", sig, 4)[0]


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def sign_binaries(paths: list[Path], run=subprocess.run, env=os.environ) -> None:
    """Authenticode-sign and verify `paths` with signtool; raises StageError on any failure."""
    thumbprint = env.get("ASCIIWALL_SIGN_CERT_SHA1", "")
    timestamp = env.get("ASCIIWALL_TIMESTAMP_URL", "")
    signtool = env.get("ASCIIWALL_SIGNTOOL", "signtool")
    if not THUMBPRINT.match(thumbprint):
        raise StageError("--sign needs ASCIIWALL_SIGN_CERT_SHA1 (certificate SHA-1 thumbprint)")
    if not timestamp.startswith("https://"):
        raise StageError("--sign needs ASCIIWALL_TIMESTAMP_URL (https RFC 3161 timestamp server)")
    for path in paths:
        sign = [signtool, "sign", "/sha1", thumbprint, "/fd", "SHA256", "/tr", timestamp,
                "/td", "SHA256", str(path)]
        verify = [signtool, "verify", "/pa", str(path)]
        for command in (sign, verify):
            if run(command, check=False).returncode != 0:
                raise StageError(f"{path.name}: {command[1]} failed")


def stage(bin_dir: Path, out: Path, arch: str, app_version: str | None = None,
          sign: bool = False, run=subprocess.run, env=os.environ) -> dict:
    if arch not in MACHINES:
        raise StageError(f"unsupported architecture {arch}")
    if app_version is not None and not VERSION.match(app_version):
        raise StageError(f"invalid version {app_version!r}")
    if out.exists() and any(out.iterdir()):
        raise StageError(f"{out} is not empty")
    names = [n for n in REQUIRED_BINARIES if (bin_dir / n).is_file()]
    missing = [n for n in REQUIRED_BINARIES if n not in names]
    if missing:
        raise StageError("missing required binaries: " + ", ".join(missing))
    names += [n for n in OPTIONAL_BINARIES if (bin_dir / n).is_file()]
    for name in names:
        src = bin_dir / name
        if src.stat().st_size > MAX_BINARY_BYTES:
            raise StageError(f"{name}: exceeds size bound")
        if pe_machine(src) != MACHINES[arch]:
            raise StageError(f"{name}: architecture mismatch (expected {arch})")
    out.mkdir(parents=True, exist_ok=True)
    for name in names:
        shutil.copy2(bin_dir / name, out / name)
    notices = out / "notices"
    shutil.copytree(ROOT / "packaging" / "third-party-notices", notices)
    if sign:
        sign_binaries([out / name for name in names], run=run, env=env)
    (out / "portable.marker").write_text(MARKER_TEXT, encoding="utf-8", newline="\n")
    files = sorted(p for p in out.rglob("*") if p.is_file())
    inventory = {
        "schema_version": 1,
        "architecture": arch,
        "signed": bool(sign),
        "downloads_at_first_run": False,
        "files": [{"path": p.relative_to(out).as_posix(), "sha256": sha256_file(p), "bytes": p.stat().st_size} for p in files],
    }
    if app_version is not None:
        inventory["app_version"] = app_version
    (out / "inventory.json").write_text(json.dumps(inventory, indent=2) + "\n", encoding="utf-8")
    return inventory


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--arch", choices=sorted(MACHINES), default="x86_64")
    parser.add_argument("--app-version", default=None)
    parser.add_argument("--sign", action="store_true",
                        help="Authenticode-sign binaries (protected signing machine only)")
    args = parser.parse_args(argv)
    try:
        inv = stage(args.bin_dir, args.out, args.arch, args.app_version, args.sign)
    except StageError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    print(f"staged {len(inv['files'])} files to {args.out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
