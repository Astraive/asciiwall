#!/usr/bin/env python3
"""Check installed production npm dependencies against the settings app licence policy."""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys

ALLOWED = frozenset({"MIT", "Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "ISC"})
TOKEN = re.compile(r"\(|\)|[A-Za-z0-9][A-Za-z0-9.+-]*")


def permitted(expression: str) -> bool:
    """Accept an SPDX expression only if a branch uses entirely approved licences."""
    if len(expression) > 512:
        return False
    # Tokenize without skipping punctuation we do not understand (including legacy `A/B`).
    tokens = TOKEN.findall(expression)
    if "".join(tokens) != re.sub(r"\s+", "", expression):
        return False
    tokens.append("")
    index = 0

    def atom() -> bool:
        nonlocal index
        token = tokens[index]
        index += 1
        if token == "(":
            allowed = alternatives()
            if tokens[index] != ")":
                raise ValueError
            index += 1
            return allowed
        if token in {"", ")", "OR", "AND", "WITH"}:
            raise ValueError
        return token in ALLOWED

    def conjunction() -> bool:
        nonlocal index
        allowed = atom()
        while tokens[index] == "AND":
            index += 1
            allowed = atom() and allowed
        return allowed

    def alternatives() -> bool:
        nonlocal index
        allowed = conjunction()
        while tokens[index] == "OR":
            index += 1
            allowed = conjunction() or allowed
        return allowed

    try:
        return alternatives() and tokens[index] == ""
    except ValueError:
        return False


def check(directory: Path) -> int:
    manifest = json.loads((directory / "package.json").read_text(encoding="utf-8"))
    expected = set(manifest.get("dependencies", {})) | set(manifest.get("optionalDependencies", {}))
    pnpm = shutil.which("pnpm")
    if not pnpm:
        raise ValueError("pnpm was not found")
    result = subprocess.run([pnpm, "licenses", "list", "--prod", "--json"], cwd=directory,
                            check=True, capture_output=True, text=True, encoding="utf-8", timeout=60)
    groups = json.loads(result.stdout)
    if not isinstance(groups, dict):
        raise ValueError("pnpm did not report a licence inventory")
    found = set()
    errors = []
    for expression, entries in groups.items():
        if not isinstance(entries, list) or not entries:
            raise ValueError(f"invalid pnpm licence inventory for {expression!r}")
        allowed = permitted(expression)
        for entry in entries:
            name = entry.get("name") if isinstance(entry, dict) else None
            if not isinstance(name, str) or not name:
                raise ValueError("pnpm reported an unnamed dependency")
            found.add(name)
            if not allowed:
                errors.append(f"{name}: production licence {expression!r} is not approved")
    errors.extend(f"{name}: not listed; run pnpm install --frozen-lockfile" for name in sorted(expected - found))
    for error in errors:
        print(f"ERROR {error}", file=sys.stderr)
    if errors:
        return 1
    print(f"PASS: {len(found)} production npm dependencies use approved licences.")
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    try:
        return check(args.directory.resolve())
    except (OSError, ValueError, subprocess.SubprocessError) as exc:
        print(f"ERROR {exc}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
