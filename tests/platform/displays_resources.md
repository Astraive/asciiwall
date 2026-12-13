# Displays and resources scenarios EC-051 to EC-055 [QA-111]

This is the native manual procedure and receipt index for the scenarios in
`docs/quality/edge-case-matrix.md` ("Displays and resources"). Evidence records
follow `tests/evidence/evidence-record.schema.json` and
`docs/quality/acceptance-criteria.md` ("Evidence policy").

## Status

No scenario has been executed. Every scenario needs a named claimed-support
Windows host with specific display hardware (a hot-unpluggable monitor, mixed
DPI outputs, rotation, identical-EDID monitors, two GPUs) and a named reviewer;
none is available to this run, and the monitor/surface and GPU-per-output
integration (MON-001, MON-002, MON-003, PWR-001, PERF-006) is not confirmed on
`main`. Each scenario therefore has a `not-run` receipt in
`tests/evidence/qa-111/` recording the absent environment. A `not-run` receipt
is never a pass and does not satisfy the scenario. Scope is Windows plus portable
crates; macOS and Linux variants are deferred by user decision.

Receipt hash fields: `source_hash` is the SHA-256 of this file at the commit that
produced the receipt; `binary_hash` and `fixture_hash` are the SHA-256 of empty
input (`e3b0c442...b855`) because no binary or fixture was exercised.

## Common procedure

1. Name the claimed-support host: Windows 11 build, GPU(s)/driver, every output
   with resolution, scale, rotation and EDID identity, permission state.
2. Prepare a synthetic, rights-cleared fixture; record its SHA-256, license and
   source revision. Never use personal media.
3. Capture a baseline (output list, bounds, scale, assignment, diagnostics).
4. Trigger the condition during an active wallpaper workflow.
5. Verify the required outcome, save a sanitized trace
   (`python scripts/evidence.py sanitize-log`) and record the result with
   `python scripts/evidence.py record` (level `native-manual`, a `procedure_id`),
   including source/binary/fixture hashes, host/GPU/permission state, observed
   outcome, pass/fail, reviewer, date and evidence link.
6. A scenario passes only on its own recorded outcome, never inferred from
   implementation status. Unavailable capability is verified for safe fallback,
   not fabricated parity. P0 file escape, unauthorized observation, destructive
   loss and unrecoverable desktop failures cannot be waived.

## Scenarios

### EC-051 (P0) Monitor unplugged during Apply
Procedure `QA111-EC051`. Start applying an assignment to a two-monitor layout
and unplug the second monitor (or disable it in Display settings) while Apply is
in flight. Require: the candidate for the removed surface is cancelled, the
assignment is parked (not lost, not applied to another screen), no draw into a
dead surface, and the other monitor stays correct. Replug and verify the parked
assignment can be restored.

### EC-052 (P1) Mixed 100/125/200 percent scaling
Procedure `QA111-EC052`. With three outputs at 100%, 125% and 200%, apply a
wallpaper spanning them and drag pointer and click targets across outputs.
Require: no double scaling, no clipped input, no wrong bounds on any output;
compare reported bounds/scale to the baseline.

### EC-053 (P1) Portrait rotation and fractional scale
Procedure `QA111-EC053`. Rotate one output to portrait and set a fractional scale
(for example 150% or 175%) during playback. Require: transforms and the grid are
recomputed for the new size and orientation, no stale-size frame, and grid cell
alignment matches the new bounds.

### EC-054 (P1) Duplicate EDID/display identity
Procedure `QA111-EC054`. Connect two monitors of the same model reporting an
identical EDID/identity (or swap ports). Require: the app asks for a local remap
and never silently selects the wrong screen; the confirmed mapping persists and
nothing about it leaves the machine.

### EC-055 (P0) Different GPU per output
Procedure `QA111-EC055`. On a host with two GPUs driving different outputs, run
the wallpaper on both. Require: separate compatible devices per output, no
resource shared across incompatible devices, no device-lost loop, and a clean
fallback if one adapter is unsupported.

## Execution records (all NOT RUN; no receipts claimed as passes, no native result or acceptance)

| ID | Status | Host | Source/binary/fixture hashes | Reviewer/date | Evidence |
|---|---|---|---|---|---|
| EC-051 | NOT RUN | none | none | none | tests/evidence/qa-111/ec-051.json |
| EC-052 | NOT RUN | none | none | none | tests/evidence/qa-111/ec-052.json |
| EC-053 | NOT RUN | none | none | none | tests/evidence/qa-111/ec-053.json |
| EC-054 | NOT RUN | none | none | none | tests/evidence/qa-111/ec-054.json |
| EC-055 | NOT RUN | none | none | none | tests/evidence/qa-111/ec-055.json |
