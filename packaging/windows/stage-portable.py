#!/usr/bin/env python3
"""Stage the Windows portable distribution layout (standard library only).

Copies already-built binaries and the notices into a staging directory, refuses any binary
whose PE machine type does not match the requested architecture, adds the `portable.marker`
file that selects portable mode (explicit data root, no system-wide changes), and writes
`inventory.json` with a SHA-256 per file. It never downloads anything and never signs:
signing and the installer are separate, protected release steps (see
docs/delivery/packaging-and-signing.md).
"""
from __future__ import annotations

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import struct
import sys

ROOT = Path(__file__).resolve().parents[2]
MACHINES = {"x86_64": 0x8664, "aarch64": 0xAA64}
REQUIRED_BINARIES = ("asciiwall.exe", "asciiwall-desktop.exe")
OPTIONAL_BINARIES = ("ascii-media-video-worker.exe",)
MAX_BINARY_BYTES = 1024**3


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


def stage(bin_dir: Path, out: Path, arch: str) -> dict:
    if arch not in MACHINES:
        raise StageError(f"unsupported architecture {arch}")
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
    (out / "portable.marker").write_text(
        "portable mode: data root must be passed explicitly (--data-root); "
        "no registry, association or autostart changes are made.\n",
        encoding="utf-8",
    )
    files = sorted(p for p in out.rglob("*") if p.is_file())
    inventory = {
        "schema_version": 1,
        "architecture": arch,
        "signed": False,
        "downloads_at_first_run": False,
        "files": [{"path": p.relative_to(out).as_posix(), "sha256": sha256_file(p), "bytes": p.stat().st_size} for p in files],
    }
    (out / "inventory.json").write_text(json.dumps(inventory, indent=2) + "\n", encoding="utf-8")
    return inventory


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--arch", choices=sorted(MACHINES), default="x86_64")
    args = parser.parse_args(argv)
    try:
        inv = stage(args.bin_dir, args.out, args.arch)
    except StageError as error:
        print(f"error: {error}", file=sys.stderr)
        return 1
    print(f"staged {len(inv['files'])} files to {args.out}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
