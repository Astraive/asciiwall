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

## QA-108 scenarios EC-036 to EC-040

Status: procedures authored; no scenario executed. The common setup above applies. macOS/Linux variants deferred by user decision.

### EC-036 Pointer crosses negative-origin monitor (P1)

Required: correct scene coordinate transform.
1. Arrange a secondary monitor left of or above the primary so its virtual-desktop origin is negative.
2. Run a pointer-reactive fixture scene spanning both monitors and sweep the pointer across the seam.
3. Verify scene-space pointer coordinates are continuous across the seam, equal (virtual position minus the wallpaper surface origin) / DPI scale per the coordinate transform, and the reaction tracks the cursor on both monitors with no offset or mirroring.

### EC-037 Overlapping application rectangles (P1)

Required: use union coverage, not sum.
1. Open two application windows whose rectangles partially overlap, then a third fully inside the overlap.
2. Read the window-coverage observation for the wallpaper region.
3. Verify the reported covered fraction equals the area of the union (overlap counted once) and never exceeds 100%; a window nested inside another adds nothing.

### EC-038 Window handle destroyed then reused (P0)

Required: generation prevents stale object mutation.
1. Track a window by handle; record its object id and generation.
2. Close it and force handle reuse by opening and closing windows until the OS reissues the same HWND value for a different window.
3. Verify the reissued handle is assigned a new generation, scene objects bound to the old generation are removed or left unchanged, and no mutation from the new window reaches the stale object.

### EC-039 Translucent window and unknown shape (P1)

Required: treat coverage as estimate, no exact-occlusion claim.
1. Open a layered/translucent window and a window with a non-rectangular region (shaped or rounded) over the wallpaper.
2. Read the coverage observation and diagnostics.
3. Verify coverage is labelled an estimate (bounding-rectangle based), no exact-occlusion or per-pixel visibility claim is made, and scene behavior that depends on exact occlusion is not enabled.

### EC-040 Wayland toplevel list without rectangles (P0)

Required: state-only features may work; geometry effects disabled.
Wayland-only scenario: out of scope on this machine (macOS/Linux deferred by user decision). Windows-side substitute: with a feed that supplies window state (title/focus/minimized) but no rectangles, verify state-only features work and geometry-dependent effects (coverage, collision) are disabled with a diagnostic. The Wayland run itself stays NOT RUN.

### QA-108 execution records (all NOT RUN)

| ID | Status | Host | Source/binary/fixture hashes | Reviewer/date | Evidence |
|---|---|---|---|---|---|
| EC-036 | NOT RUN | none | none | none | none |
| EC-037 | NOT RUN | none | none | none | none |
| EC-038 | NOT RUN | none | none | none | none |
| EC-039 | NOT RUN | none | none | none | none |
| EC-040 | NOT RUN | none | none | none | none |
