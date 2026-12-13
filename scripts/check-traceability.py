#!/usr/bin/env python3
"""Read-only audit of the R01..R36 requirement traceability matrix (DOC-002).

Checks that every requirement row links an existing specification, only cites work units
defined in the implementation backlog and edge cases inside EC-001..EC-120, that every edge
case and work unit is referenced by at least one requirement, that the summary crosswalk
agrees with the product matrix, and that the documentation index lists every document.
"""
from __future__ import annotations

from pathlib import Path
import re
import sys

ROOT = Path(__file__).resolve().parents[1]
DOCS = ROOT / "docs"
MATRIX = DOCS / "product" / "requirements-traceability.md"
SUMMARY = DOCS / "requirements-traceability.md"
BACKLOG = DOCS / "delivery" / "implementation-backlog.md"
EDGE = DOCS / "quality" / "edge-case-matrix.md"
INDEX = DOCS / "documentation-index.md"
EC_RANGE = re.compile(r"EC-(\d{3})(?:-(\d{3}))?")
EC_MAX = 120


def read(path: Path) -> str:
    return path.read_text(encoding="utf-8-sig")


def expand_ec(text: str) -> set[int]:
    found: set[int] = set()
    for first, last in EC_RANGE.findall(text):
        found.update(range(int(first), int(last or first) + 1))
    return found


def matrix_rows() -> dict[str, list[str]]:
    rows: dict[str, list[str]] = {}
    for line in read(MATRIX).splitlines():
        cells = [cell.strip() for cell in line.strip().strip("|").split("|")]
        if re.fullmatch(r"R\d\d", cells[0]):
            rows[cells[0]] = cells
    return rows


def main() -> int:
    errors: list[str] = []
    rows = matrix_rows()
    expected = [f"R{n:02d}" for n in range(1, 37)]
    if sorted(rows) != expected:
        errors.append(f"matrix must contain exactly R01..R36; missing={sorted(set(expected) - set(rows))} extra={sorted(set(rows) - set(expected))}")
    units = set(re.findall(r"^\| ([EDPH]\d\d) \|", read(BACKLOG), re.M))
    used_units: set[str] = set()
    used_ec: set[int] = set()
    for rid, cells in rows.items():
        if len(cells) != 7:
            errors.append(f"{rid}: expected 7 columns (ID, requirement, specification, work units, responsible issues, failure coverage, evidence status), found {len(cells)}")
            continue
        _, _, spec, work, owners, failures, evidence = cells
        link = re.search(r"\]\(([^)#]+)", spec)
        if not link or not (MATRIX.parent / link.group(1)).is_file():
            errors.append(f"{rid}: specification link missing or broken: {spec}")
        cited = set(re.findall(r"[EDPH]\d\d", work))
        if not cited or not cited <= units:
            errors.append(f"{rid}: work units {sorted(cited - units) or 'none'} not defined in implementation backlog")
        used_units |= cited
        if not re.search(r"[A-Z]+-\d{3}|[A-Z]+-EPIC", owners):
            errors.append(f"{rid}: no responsible issue/epic")
        ecs = expand_ec(failures)
        if not ecs or any(n < 1 or n > EC_MAX for n in ecs):
            errors.append(f"{rid}: failure coverage must cite EC-001..EC-{EC_MAX}")
        used_ec |= ecs
        if not re.match(r"(Planned|Partial|Exercised)\b", evidence):
            errors.append(f"{rid}: evidence status must start with Planned, Partial or Exercised: {evidence}")
    declared = {int(n) for n in re.findall(r"^\| EC-(\d{3}) \|", read(EDGE), re.M)}
    if declared != set(range(1, EC_MAX + 1)):
        errors.append("edge-case matrix must declare EC-001..EC-120 exactly")
    if sorted(set(range(1, EC_MAX + 1)) - used_ec):
        errors.append(f"orphan edge cases not mapped to any requirement: {sorted(set(range(1, EC_MAX + 1)) - used_ec)}")
    if sorted(units - used_units):
        errors.append(f"orphan work units not mapped to any requirement: {sorted(units - used_units)}")

    crosswalk: dict[str, set] = {}
    for line in read(SUMMARY).splitlines():
        match = re.match(r"\| `(R\d\d)` \|", line)
        if match:
            cells = [cell.strip() for cell in line.strip().strip("|").split("|")]
            crosswalk[match[1]] = (set(re.findall(r"[EDPH]\d\d", cells[2])), expand_ec(cells[4].replace("`", "").replace("EC-", "EC-").replace("–", "-")))
    for rid, cells in rows.items():
        if len(cells) == 7 and rid in crosswalk:
            if crosswalk[rid][0] != set(re.findall(r"[EDPH]\d\d", cells[3])):
                errors.append(f"{rid}: work units differ between product matrix and docs/requirements-traceability.md")
    if sorted(crosswalk) != expected:
        errors.append("docs/requirements-traceability.md crosswalk must contain R01..R36")

    indexed = set(re.findall(r"\]\(([^)#]+\.md)\)", read(INDEX)))
    for path in DOCS.rglob("*.md"):
        relative = path.relative_to(DOCS).as_posix()
        if "/" in relative and relative not in indexed:
            errors.append(f"docs/{relative}: not listed in documentation-index.md")
    for target in indexed:
        if not (DOCS / target).is_file():
            errors.append(f"documentation-index.md: listed document does not exist: {target}")

    if errors:
        for error in errors:
            print(f"ERROR {error}", file=sys.stderr)
        print(f"FAIL: traceability audit found {len(errors)} error(s).", file=sys.stderr)
        return 1
    print(f"PASS: {len(rows)} requirements, {len(units)} work units, {EC_MAX} edge cases fully linked.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
