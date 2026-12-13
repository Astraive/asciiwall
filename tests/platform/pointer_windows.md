# Pointer and windows scenarios EC-031 to EC-035 [QA-107]

Native manual procedure and receipt index for the "Pointer and windows" group in
`docs/quality/edge-case-matrix.md`. Evidence records follow
`tests/evidence/evidence-record.schema.json` and
`docs/quality/acceptance-criteria.md` ("Evidence policy").

## Status

No scenario has been executed. The Windows click-through wallpaper host and its
pointer feed integration are not present on `main` and no claimed-support host
session was run, so each scenario has a `not-run` receipt in
`tests/evidence/qa-107/`. A `not-run` receipt is never a pass and does not
satisfy the scenario. The portable pointer state machine
(`crates/ascii-platform/src/pointer.rs`) is covered by its own unit tests; that is
implementation status and is not scenario evidence. Scope is Windows plus
portable crates; macOS and Linux variants are deferred by user decision.

Receipt hash fields: `source_hash` is the SHA-256 of this file at the commit that
produced the receipt; `binary_hash` and `fixture_hash` are the SHA-256 of empty
input (`e3b0c442...b855`) because no binary or fixture was exercised.

## Common setup

- Host: Windows 11 x64 claimed-support host; record OS build, session type, GPU/driver, output count, DPI, pointer device.
- Fixture: synthetic rights-cleared reactive scene with license, source revision and SHA-256; no personal media.
- Build under test: record source tree hash, binary SHA-256 and fixture SHA-256.
- Permissions: record state of every capability used (global pointer observation).
- Baseline: capture desktop icon/context menu behaviour with the wallpaper stopped, then with it running.
- Output: sanitize the trace with `python scripts/evidence.py sanitize-log`; store the record with `python scripts/evidence.py record` (level `native-manual`, execution `manual`, `ec_ids` set to the scenario).
- Unavailable capability: verify the safe fallback and record the capability as unavailable; do not claim parity.
- P0 failures (file escape, unauthorized observation, destructive loss, unrecoverable desktop) cannot be waived.

## Scenarios

### EC-031 (P0) Wallpaper is click-through but no observer feed
Procedure `QA107-EC031`. Run with the host click-through and the global pointer
observer unavailable or denied. Require: reactions disabled, diagnostics report
the pointer feed unavailable, and no claim of native pointer delivery; desktop
clicks still reach Explorer.

### EC-032 (P1) 1000 Hz pointer device
Procedure `QA107-EC032`. Move a 1000 Hz mouse continuously for 30 s. Require:
movement is coalesced to the frame cadence, no per-sample 1000 Hz physics loop,
bounded CPU and queue depth recorded in the trace.

### EC-033 (P0) Click over icon/context menu
Procedure `QA107-EC033`. Click, double-click and right-click desktop icons and
open the context menu with a reactive scene active. Require: the desktop action
is preserved (icon opens/selects, menu shows) and the desktop-only scope policy
is applied (no reaction outside the desktop scope).

### EC-034 (P0) Double click or drag-select
Procedure `QA107-EC034`. Double-click an icon and rubber-band drag-select on the
desktop. Require: no events consumed or replayed by the host and no altered
click/drag timing versus the baseline.

### EC-035 (P1) Lost button release after focus/session change
Procedure `QA107-EC035`. Hold a button, then change focus (Alt+Tab) and session
(Win+L) before release. Require: held-button state is cleared when the feed is
invalidated; no stuck press reaction after return.

## QA-107 execution records (all NOT RUN; no native result or acceptance)

| ID | Status | Host | Source/binary/fixture hashes | Reviewer/date | Evidence |
|---|---|---|---|---|---|
| EC-031 | NOT RUN | none | doc/empty/empty | claude-agent / 2026-12-14 | tests/evidence/qa-107/ec-031.json |
| EC-032 | NOT RUN | none | doc/empty/empty | claude-agent / 2026-12-14 | tests/evidence/qa-107/ec-032.json |
| EC-033 | NOT RUN | none | doc/empty/empty | claude-agent / 2026-12-14 | tests/evidence/qa-107/ec-033.json |
| EC-034 | NOT RUN | none | doc/empty/empty | claude-agent / 2026-12-14 | tests/evidence/qa-107/ec-034.json |
| EC-035 | NOT RUN | none | doc/empty/empty | claude-agent / 2026-12-14 | tests/evidence/qa-107/ec-035.json |
