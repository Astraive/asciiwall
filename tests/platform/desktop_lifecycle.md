# Desktop lifecycle scenarios EC-046 to EC-050 [QA-110]

This is the native manual procedure and receipt index for the desktop lifecycle
scenarios in `docs/quality/edge-case-matrix.md` ("Desktop lifecycle"). Evidence
records follow `tests/evidence/evidence-record.schema.json` and
`docs/quality/acceptance-criteria.md` ("Evidence policy").

## Status

No scenario has been executed. The Windows host/tray/session integration that
these scenarios exercise (WND-002, PWR-002) is not present on `main`, so each
scenario has a `not-run` receipt in `tests/evidence/qa-110/` recording the
absent environment. A `not-run` receipt is never a pass and does not satisfy
the scenario. Scope is Windows plus portable crates; macOS and Linux are
deferred by user decision.

Receipt hash fields: `source_hash` is the SHA-256 of this file at the commit that
produced the receipt; `binary_hash` and `fixture_hash` are the SHA-256 of empty
input (`e3b0c442...b855`) because no binary or fixture was exercised.

## Common procedure

1. Name the claimed-support host (Windows 11 build, session type, GPU/driver).
2. Prepare a synthetic, rights-cleared fixture; record its SHA-256, license and
   source revision. Never use personal media.
3. Capture a baseline (placement, icon visibility, input passthrough, process list).
4. Trigger the condition during an active wallpaper workflow.
5. Verify the required outcome, save a sanitized trace
   (`python scripts/evidence.py sanitize-log`) and record the result with
   `python scripts/evidence.py record` (level `native-manual`, a `procedure_id`).
6. A scenario passes only on its own recorded outcome, never inferred from
   implementation status. P0 file escape, unauthorized observation,
   destructive loss and unrecoverable desktop failures cannot be waived.

## Scenarios

### EC-046 (P0) Fast user switch or remote disconnect
Procedure `QA110-EC046`. With a wallpaper running in session A, fast-switch to
session B (and separately disconnect an RDP session). Require: per-session
isolation (session B never sees or controls A's wallpaper, no capture or input
data crosses sessions) and a bounded pause (pause reason set within the
documented bound, resume after return, no busy decode while inactive).

### EC-047 (P0) App killed during exit transition
Procedure `QA110-EC047`. Start a user-requested stop with an exit animation and
kill the process mid-transition (`taskkill /F`). Require: no promise of the
animation, the native surface and handles disappear safely, the previous
desktop is revealed, no topmost/fullscreen remnant, relaunch recovers.

### EC-048 (P0) GNOME/Plasma extension disabled repeatedly
Procedure `QA110-EC048`. Linux shell extension scenario: out of scope on this
machine (macOS/Linux deferred by user decision). Receipt is `not-run`.

### EC-049 (P1) Unsupported shell/compositor version
Procedure `QA110-EC049`. Windows variant: run on an unsupported/unknown shell
or build and require an explained "unsupported adapter" result with preview and
export still usable. The GNOME/Plasma variant is deferred by user decision.

### EC-050 (P0) Tray unavailable
Procedure `QA110-EC050`. With the notification area unavailable (Explorer not
running or tray icon creation failing), require that relaunching the app or the
CLI can open the controls and stop all wallpapers.
